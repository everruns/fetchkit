//! Tool builder and toolkit-library contract for Fetchkit.
//
// DECISION: keep the legacy typed `execute`/`llmtxt` surface as wrappers around the
// toolkit-library contract so existing fetchkit callers can migrate incrementally.

#[cfg(feature = "bot-auth")]
use crate::bot_auth::BotAuthConfig;
use crate::client::{fetch_with_options, FetchOptions};
use crate::content::ContentProcessor;
use crate::dns::DnsPolicy;
use crate::documents::DocumentConversion;
use crate::error::{FetchError, ToolError};
use crate::fetchers::FetcherRegistry;
use crate::file_saver::FileSaver;
use crate::probe_cache::AgentProbeCache;
use crate::transport::HttpTransport;
use crate::types::{FetchRequest, FetchResponse};
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Instant;
use tower::Service;

const DEFAULT_LOCALE: &str = "en-US";
const TOOL_NAME: &str = "web_fetch";

/// Status update during tool execution
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolStatus {
    /// Current phase (e.g., "validate", "connect", "fetch", "convert")
    pub phase: String,
    /// Optional message
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Estimated completion percentage (0-100)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent_complete: Option<f32>,
    /// Estimated time remaining in milliseconds
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eta_ms: Option<u64>,
}

impl ToolStatus {
    /// Create a new status with phase
    pub fn new(phase: impl Into<String>) -> Self {
        Self {
            phase: phase.into(),
            message: None,
            percent_complete: None,
            eta_ms: None,
        }
    }

    /// Set message
    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }

    /// Set completion percentage
    pub fn with_percent(mut self, percent: f32) -> Self {
        self.percent_complete = Some(percent);
        self
    }

    /// Set ETA
    pub fn with_eta(mut self, eta_ms: u64) -> Self {
        self.eta_ms = Some(eta_ms);
        self
    }
}

/// Output image returned by the toolkit-library contract.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolImage {
    pub base64: String,
    pub media_type: String,
}

/// Consumer-only metadata returned by the toolkit-library contract.
#[derive(Debug, Clone)]
pub struct ToolOutputMetadata {
    pub duration: std::time::Duration,
    pub extra: Value,
}

impl Default for ToolOutputMetadata {
    fn default() -> Self {
        Self {
            duration: std::time::Duration::default(),
            extra: json!({}),
        }
    }
}

/// Structured tool output for the toolkit-library contract.
#[derive(Debug, Clone, Default)]
pub struct ToolOutput {
    pub result: Value,
    pub images: Vec<ToolImage>,
    pub metadata: ToolOutputMetadata,
}

/// Builder for configuring the Fetchkit tool
///
/// # Examples
///
/// ```
/// use fetchkit::ToolBuilder;
///
/// let tool = ToolBuilder::new()
///     .enable_markdown(true)
///     .enable_text(false)
///     .user_agent("MyBot/1.0")
///     .allow_prefix("https://docs.example.com")
///     .block_prefix("https://internal.example.com")
///     .build();
///
/// assert_eq!(tool.name(), "web_fetch");
/// ```
#[derive(Clone, Default)]
pub struct ToolBuilder {
    locale: String,
    /// Enable as_markdown option
    enable_markdown: bool,
    /// Enable as_text option
    enable_text: bool,
    /// Custom User-Agent
    user_agent: Option<String>,
    /// Allow list of URL prefixes
    allow_prefixes: Vec<String>,
    /// Block list of URL prefixes
    block_prefixes: Vec<String>,
    /// DNS resolution policy for SSRF prevention
    dns_policy: DnsPolicy,
    /// Maximum response body size in bytes
    max_body_size: Option<usize>,
    /// Enable save_to_file parameter (opt-in)
    enable_save_to_file: bool,
    /// Whether to honor proxy environment variables
    respect_proxy_env: bool,
    /// Restrict outbound requests to these ports. Empty means any port.
    allowed_ports: Vec<u16>,
    /// Block exact hosts and suffix rules. Leading '.' means suffix match.
    blocked_hosts: Vec<String>,
    /// Restrict redirects to the original host only.
    same_host_redirects_only: bool,
    /// Enable rakers-rendered HTML fetching. Requests still opt in with render=rakers.
    enable_render_rakers: bool,
    /// Web Bot Authentication config.
    #[cfg(feature = "bot-auth")]
    bot_auth: Option<BotAuthConfig>,
    /// Pluggable HTTP transport. None => default ReqwestTransport.
    transport: Option<Arc<dyn HttpTransport>>,
    /// Document conversion config. None => DocumentConversion::default().
    document_conversion: Option<DocumentConversion>,
    /// Custom content processors, consulted before built-in ones.
    content_processors: Vec<Arc<dyn ContentProcessor>>,
    /// Longest Retry-After waited out. None => retry::DEFAULT_MAX_RETRY_WAIT.
    max_retry_wait: Option<std::time::Duration>,
    /// How long agent-resource probes are cached per origin. None => 10 minutes.
    agent_probe_ttl: Option<std::time::Duration>,
    /// Set by `hardened()`: remote document converters never run.
    deny_remote_conversion: bool,
}

// Manual Debug: `transport` is a trait object that does not implement Debug
// (same pattern as FetchOptions).
impl std::fmt::Debug for ToolBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut d = f.debug_struct("ToolBuilder");
        d.field("locale", &self.locale)
            .field("enable_markdown", &self.enable_markdown)
            .field("enable_text", &self.enable_text)
            .field("user_agent", &self.user_agent)
            .field("allow_prefixes", &self.allow_prefixes)
            .field("block_prefixes", &self.block_prefixes)
            .field("dns_policy", &self.dns_policy)
            .field("max_body_size", &self.max_body_size)
            .field("enable_save_to_file", &self.enable_save_to_file)
            .field("respect_proxy_env", &self.respect_proxy_env)
            .field("allowed_ports", &self.allowed_ports)
            .field("blocked_hosts", &self.blocked_hosts)
            .field("same_host_redirects_only", &self.same_host_redirects_only)
            .field("enable_render_rakers", &self.enable_render_rakers);
        #[cfg(feature = "bot-auth")]
        d.field("bot_auth", &self.bot_auth);
        d.field(
            "transport",
            &self
                .transport
                .as_ref()
                .map(|_| "<custom>")
                .unwrap_or("None"),
        )
        .field("document_conversion", &self.document_conversion)
        .field(
            "content_processors",
            &self
                .content_processors
                .iter()
                .map(|processor| processor.name())
                .collect::<Vec<_>>(),
        );
        d.finish()
    }
}

impl ToolBuilder {
    /// Create a new tool builder with all options enabled
    pub fn new() -> Self {
        Self {
            locale: DEFAULT_LOCALE.to_string(),
            enable_markdown: true,
            enable_text: true,
            ..Default::default()
        }
    }

    /// Set the locale for user-facing metadata and tool errors.
    pub fn locale(mut self, locale: &str) -> Self {
        self.locale = normalize_locale(locale);
        self
    }

    /// Enable as_markdown option
    pub fn enable_markdown(mut self, enable: bool) -> Self {
        self.enable_markdown = enable;
        self
    }

    /// Enable as_text option
    pub fn enable_text(mut self, enable: bool) -> Self {
        self.enable_text = enable;
        self
    }

    /// Set custom User-Agent
    pub fn user_agent(mut self, ua: impl Into<String>) -> Self {
        self.user_agent = Some(ua.into());
        self
    }

    /// Add URL prefix to allow list
    pub fn allow_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.allow_prefixes.push(prefix.into());
        self
    }

    /// Add URL prefix to block list
    pub fn block_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.block_prefixes.push(prefix.into());
        self
    }

    /// Set maximum response body size in bytes
    ///
    /// Limits the amount of data read from responses. Protects against
    /// memory exhaustion from large responses and compressed content bombs.
    /// Default: 10 MB if not set.
    pub fn max_body_size(mut self, size: usize) -> Self {
        self.max_body_size = Some(size);
        self
    }

    /// Enable file download (save_to_file parameter).
    /// Disabled by default — opt-in only.
    pub fn enable_save_to_file(mut self, enable: bool) -> Self {
        self.enable_save_to_file = enable;
        self
    }

    /// Enable the rakers rendered-fetch backend.
    ///
    /// This method is only available when built with the `render-rakers` feature.
    /// Requests must still set `render: "rakers"` to use it.
    #[cfg(feature = "render-rakers")]
    pub fn enable_render_rakers(mut self, enable: bool) -> Self {
        self.enable_render_rakers = enable;
        self
    }

    /// Allow outbound requests to a specific port.
    ///
    /// If no ports are configured, any URL port is allowed.
    pub fn allow_port(mut self, port: u16) -> Self {
        if !self.allowed_ports.contains(&port) {
            self.allowed_ports.push(port);
        }
        self
    }

    /// Block an exact hostname before DNS resolution.
    pub fn block_host(mut self, host: impl Into<String>) -> Self {
        self.blocked_hosts.push(host.into());
        self
    }

    /// Block a hostname suffix before DNS resolution.
    ///
    /// Suffixes should usually start with `.` such as `.cluster.local`.
    pub fn block_host_suffix(mut self, suffix: impl Into<String>) -> Self {
        let mut suffix = suffix.into();
        if !suffix.starts_with('.') {
            suffix.insert(0, '.');
        }
        self.blocked_hosts.push(suffix);
        self
    }

    /// Restrict redirects to the original host only.
    pub fn same_host_redirects_only(mut self, enable: bool) -> Self {
        self.same_host_redirects_only = enable;
        self
    }

    /// Restrict redirects to the original host only when the caller set a value.
    pub fn same_host_redirects_only_if_set(mut self, enable: Option<bool>) -> Self {
        if let Some(enable) = enable {
            self.same_host_redirects_only = enable;
        }
        self
    }

    /// Control private/reserved IP range blocking (SSRF prevention)
    ///
    /// Enabled by default. When enabled, Fetchkit resolves hostnames to IP
    /// addresses before connecting and validates that the resolved IP is not
    /// in a private or reserved range. DNS pinning prevents rebinding attacks.
    ///
    /// Pass `false` only for local development or testing against loopback
    /// servers. In production, always leave this enabled.
    pub fn block_private_ips(mut self, block: bool) -> Self {
        self.dns_policy = if block {
            DnsPolicy::block_private_ips()
        } else {
            DnsPolicy::allow_all()
        };
        self
    }

    /// Control whether reqwest inherits proxy configuration from the process environment.
    ///
    /// Disabled by default so shared runtimes do not accidentally route requests
    /// through ambient HTTP(S)_PROXY configuration.
    pub fn respect_proxy_env(mut self, respect: bool) -> Self {
        self.respect_proxy_env = respect;
        self
    }

    /// Alias for [`respect_proxy_env`](Self::respect_proxy_env).
    pub fn use_env_proxy(mut self, enable: bool) -> Self {
        self.respect_proxy_env = enable;
        self
    }

    /// Set Web Bot Authentication config (draft-meunier-web-bot-auth-architecture).
    ///
    /// When configured, all outgoing requests are signed with Ed25519 per RFC 9421.
    /// Origins can verify bot identity via the `Signature` and `Signature-Input` headers.
    #[cfg(feature = "bot-auth")]
    pub fn bot_auth(mut self, config: BotAuthConfig) -> Self {
        self.bot_auth = Some(config);
        self
    }

    /// Set a custom HTTP transport for all tool execution paths.
    ///
    /// A host application can supply its own [`HttpTransport`] to route fetchkit's
    /// outbound HTTP through a dedicated egress boundary while keeping the Tool
    /// surface (description, schemas, llmtxt, `execute`, `execute_with_saver`).
    /// fetchkit still performs URL validation, DNS policy resolution, redirect
    /// following, bot-auth signing, and body/timeout caps; only the socket-level
    /// send is delegated. Default: the built-in `ReqwestTransport`.
    pub fn transport(mut self, transport: Arc<dyn HttpTransport>) -> Self {
        self.transport = Some(transport);
        self
    }

    /// Configure document (PDF, Office) conversion: formats, converter backends,
    /// per-format chain order, size cap, and whether remote converters may run.
    ///
    /// ```
    /// use fetchkit::{DocumentConversion, DocumentFormat, ToolBuilder};
    ///
    /// let tool = ToolBuilder::new()
    ///     .document_conversion(
    ///         DocumentConversion::default()
    ///             .formats([DocumentFormat::Pdf])
    ///             .max_document_bytes(5 * 1024 * 1024),
    ///     )
    ///     .build();
    /// # let _ = tool;
    /// ```
    pub fn document_conversion(mut self, conversion: DocumentConversion) -> Self {
        self.document_conversion = Some(conversion);
        self
    }

    /// Add a custom content processor. Custom processors are consulted before the
    /// built-in document and HTML processors, in registration order.
    pub fn content_processor(mut self, processor: Arc<dyn ContentProcessor>) -> Self {
        self.content_processors.push(processor);
        self
    }

    /// Longest `Retry-After` on a 429/503 that a fetch waits out before asking once more
    /// (default 10 s). `Duration::ZERO` never waits; the response then carries
    /// `retry_after_seconds`.
    pub fn max_retry_wait(mut self, wait: std::time::Duration) -> Self {
        self.max_retry_wait = Some(wait);
        self
    }

    /// How long the built tool reuses an origin's agent-resource probes (`/llms.txt`,
    /// `/.well-known/...`) across fetches (default 10 minutes, up to 256 origins).
    /// `Duration::ZERO` probes on every Markdown fetch.
    pub fn agent_probe_ttl(mut self, ttl: std::time::Duration) -> Self {
        self.agent_probe_ttl = Some(ttl);
        self
    }

    /// Apply a production-oriented hardening profile.
    ///
    /// This preset keeps private IP blocking enabled, ignores ambient proxy
    /// environment variables, restricts outbound traffic to ports 80 and 443,
    /// blocks common internal DNS suffixes, only follows same-host redirects, and
    /// never runs remote document converters.
    pub fn hardened(mut self) -> Self {
        self.deny_remote_conversion = true;
        self = self
            .block_private_ips(true)
            .use_env_proxy(false)
            .allow_port(80)
            .allow_port(443)
            .block_host("localhost")
            .block_host_suffix(".local")
            .block_host_suffix(".internal")
            .block_host_suffix(".svc")
            .block_host_suffix(".cluster.local")
            .same_host_redirects_only(true);
        self
    }

    /// Build the full tool metadata + execution factory.
    pub fn build(&self) -> Tool {
        Tool {
            locale: self.locale.clone(),
            display_name: display_name(&self.locale).to_string(),
            description: description(&self.locale, self.enable_save_to_file),
            version: env!("CARGO_PKG_VERSION").to_string(),
            enable_markdown: self.enable_markdown,
            enable_text: self.enable_text,
            user_agent: self.user_agent.clone(),
            allow_prefixes: self.allow_prefixes.clone(),
            block_prefixes: self.block_prefixes.clone(),
            dns_policy: self.dns_policy.clone(),
            max_body_size: self.max_body_size,
            enable_save_to_file: self.enable_save_to_file,
            respect_proxy_env: self.respect_proxy_env,
            allowed_ports: self.allowed_ports.clone(),
            blocked_hosts: self.blocked_hosts.clone(),
            same_host_redirects_only: self.same_host_redirects_only,
            enable_render_rakers: self.enable_render_rakers,
            #[cfg(feature = "bot-auth")]
            bot_auth: self.bot_auth.clone(),
            transport: self.transport.clone(),
            document_conversion: self.resolved_document_conversion(),
            content_processors: self.content_processors.clone(),
            max_retry_wait: self.max_retry_wait,
            agent_probe_cache: match self
                .agent_probe_ttl
                .unwrap_or(crate::probe_cache::DEFAULT_AGENT_PROBE_TTL)
            {
                ttl if ttl.is_zero() => None,
                ttl => Some(AgentProbeCache::new(
                    ttl,
                    crate::probe_cache::DEFAULT_AGENT_PROBE_CAPACITY,
                )),
            },
        }
    }

    fn resolved_document_conversion(&self) -> Option<DocumentConversion> {
        let conversion = self.document_conversion.clone();
        if self.deny_remote_conversion {
            Some(conversion.unwrap_or_default().allow_remote(false))
        } else {
            conversion
        }
    }

    /// Build a `tower::Service` that accepts JSON args and returns JSON result.
    pub fn build_service(&self) -> ToolService {
        ToolService { tool: self.build() }
    }

    /// Alias for `build_service()` for generic executor-oriented consumers.
    pub fn build_executor(&self) -> ToolService {
        self.build_service()
    }

    /// Build an OpenAI-compatible function tool definition.
    pub fn build_tool_definition(&self) -> Value {
        let tool = self.build();
        json!({
            "type": "function",
            "function": {
                "name": tool.name(),
                "description": tool.description(),
                "parameters": tool.input_schema()
            }
        })
    }

    /// Build the JSON Schema for the tool's input parameters.
    pub fn build_input_schema(&self) -> Value {
        build_input_schema(
            self.enable_markdown,
            self.enable_text,
            self.enable_save_to_file,
            self.enable_render_rakers,
        )
    }

    /// Build the JSON Schema for the tool's output.
    pub fn build_output_schema(&self) -> Value {
        build_output_schema()
    }
}

/// Configured Fetchkit tool
///
/// Created via [`ToolBuilder`]. Provides methods for executing fetch requests,
/// retrieving schemas, and accessing tool metadata.
#[derive(Clone)]
pub struct Tool {
    locale: String,
    display_name: String,
    description: String,
    version: String,
    enable_markdown: bool,
    enable_text: bool,
    user_agent: Option<String>,
    allow_prefixes: Vec<String>,
    block_prefixes: Vec<String>,
    dns_policy: DnsPolicy,
    max_body_size: Option<usize>,
    enable_save_to_file: bool,
    respect_proxy_env: bool,
    allowed_ports: Vec<u16>,
    blocked_hosts: Vec<String>,
    same_host_redirects_only: bool,
    enable_render_rakers: bool,
    #[cfg(feature = "bot-auth")]
    bot_auth: Option<BotAuthConfig>,
    transport: Option<Arc<dyn HttpTransport>>,
    document_conversion: Option<DocumentConversion>,
    content_processors: Vec<Arc<dyn ContentProcessor>>,
    max_retry_wait: Option<std::time::Duration>,
    agent_probe_cache: Option<AgentProbeCache>,
}

// Manual Debug: `transport` is a trait object that does not implement Debug
// (same pattern as FetchOptions).
impl std::fmt::Debug for Tool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut d = f.debug_struct("Tool");
        d.field("locale", &self.locale)
            .field("display_name", &self.display_name)
            .field("description", &self.description)
            .field("version", &self.version)
            .field("enable_markdown", &self.enable_markdown)
            .field("enable_text", &self.enable_text)
            .field("user_agent", &self.user_agent)
            .field("allow_prefixes", &self.allow_prefixes)
            .field("block_prefixes", &self.block_prefixes)
            .field("dns_policy", &self.dns_policy)
            .field("max_body_size", &self.max_body_size)
            .field("enable_save_to_file", &self.enable_save_to_file)
            .field("respect_proxy_env", &self.respect_proxy_env)
            .field("allowed_ports", &self.allowed_ports)
            .field("blocked_hosts", &self.blocked_hosts)
            .field("same_host_redirects_only", &self.same_host_redirects_only)
            .field("enable_render_rakers", &self.enable_render_rakers);
        #[cfg(feature = "bot-auth")]
        d.field("bot_auth", &self.bot_auth);
        d.field(
            "transport",
            &self
                .transport
                .as_ref()
                .map(|_| "<custom>")
                .unwrap_or("None"),
        )
        .field("document_conversion", &self.document_conversion)
        .field(
            "content_processors",
            &self
                .content_processors
                .iter()
                .map(|processor| processor.name())
                .collect::<Vec<_>>(),
        );
        d.finish()
    }
}

impl Default for Tool {
    fn default() -> Self {
        ToolBuilder::new().build()
    }
}

impl Tool {
    /// Create a new tool builder
    pub fn builder() -> ToolBuilder {
        ToolBuilder::new()
    }

    /// Tool name for LLM invocation.
    pub fn name(&self) -> &str {
        TOOL_NAME
    }

    /// Human-readable display name.
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    /// Toolkit version.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Tool description, reflecting enabled features.
    pub fn description(&self) -> &str {
        &self.description
    }

    /// Tool locale.
    pub fn locale(&self) -> &str {
        &self.locale
    }

    /// Get system prompt contribution.
    pub fn system_prompt(&self) -> String {
        system_prompt(
            &self.locale,
            self.enable_save_to_file,
            self.dns_policy.block_private,
        )
    }

    /// Get comprehensive Markdown help.
    pub fn help(&self) -> String {
        build_help(self)
    }

    /// Backward-compatible alias for `help()`.
    pub fn llmtxt(&self) -> String {
        self.help()
    }

    /// Get input schema as JSON.
    pub fn input_schema(&self) -> Value {
        build_input_schema(
            self.enable_markdown,
            self.enable_text,
            self.enable_save_to_file,
            self.enable_render_rakers,
        )
    }

    /// Get output schema as JSON.
    pub fn output_schema(&self) -> Value {
        build_output_schema()
    }

    /// Create a single-use tool execution from JSON arguments.
    pub fn execution(&self, args: Value) -> Result<ToolExecution, ToolError> {
        validate_args(self, &args)?;
        let mut request: FetchRequest = serde_json::from_value(args)
            .map_err(|err| invalid_arguments_error(self.locale(), &err.to_string()))?;
        normalize_request(self, &mut request)?;
        validate_request(self, &request)?;

        Ok(ToolExecution {
            tool: self.clone(),
            request,
        })
    }

    /// Execute the tool with the given typed request.
    pub async fn execute(&self, req: FetchRequest) -> Result<FetchResponse, FetchError> {
        fetch_with_options(req, self.build_options()).await
    }

    /// List a site's URLs with this tool's policy (robots.txt, sitemaps, llms.txt, links).
    pub async fn map(
        &self,
        request: crate::map::MapRequest,
    ) -> Result<crate::map::MapResult, FetchError> {
        crate::map::map_with_options(request, self.build_options()).await
    }

    /// Crawl a site with this tool's policy, handing each page to `on_page` as it is done.
    /// See [`crate::site_crawl`].
    pub async fn crawl_site<F>(
        &self,
        request: crate::site_crawl::SiteCrawlRequest,
        on_page: F,
    ) -> Result<crate::site_crawl::SiteCrawlSummary, FetchError>
    where
        F: FnMut(crate::site_crawl::SitePage) -> Result<(), String> + Send,
    {
        crate::site_crawl::crawl_site(request, self.build_options(), on_page).await
    }

    /// Execute the tool with status updates.
    pub async fn execute_with_status<F>(
        &self,
        mut req: FetchRequest,
        mut status_callback: F,
    ) -> Result<FetchResponse, FetchError>
    where
        F: FnMut(ToolStatus),
    {
        status_callback(ToolStatus::new("validate").with_percent(0.0));

        if req.url.is_empty() {
            return Err(FetchError::MissingUrl);
        }

        req.normalize_url_for_fetch()?;

        status_callback(ToolStatus::new("connect").with_percent(10.0));
        status_callback(ToolStatus::new("fetch").with_percent(20.0));

        let result = fetch_with_options(req, self.build_options()).await;

        status_callback(ToolStatus::new("complete").with_percent(100.0));

        result
    }

    /// Execute fetch with optional file saving.
    ///
    /// When `req.save_to_file` is set, validates the path via the saver,
    /// fetches content (including binary), and saves through the saver.
    /// Returns metadata without inline content.
    ///
    /// When `req.save_to_file` is `None`, behaves identically to [`execute`](Self::execute).
    pub async fn execute_with_saver(
        &self,
        req: FetchRequest,
        saver: Option<&dyn FileSaver>,
    ) -> Result<FetchResponse, FetchError> {
        let mut req = req;
        if req.url.is_empty() {
            return Err(FetchError::MissingUrl);
        }
        req.normalize_url_for_fetch()?;

        if req.save_to_file.is_some() {
            if !self.enable_save_to_file {
                return Err(FetchError::SaverNotAvailable);
            }

            let saver = saver.ok_or(FetchError::SaverNotAvailable)?;

            let options = self.build_options();
            let registry = FetcherRegistry::for_options(&options);
            registry.fetch_to_file(req, options, saver).await
        } else {
            self.execute(req).await
        }
    }

    fn build_options(&self) -> FetchOptions {
        FetchOptions {
            user_agent: self.user_agent.clone(),
            allow_prefixes: self.allow_prefixes.clone(),
            block_prefixes: self.block_prefixes.clone(),
            enable_markdown: self.enable_markdown,
            enable_text: self.enable_text,
            dns_policy: self.dns_policy.clone(),
            max_body_size: self.max_body_size,
            enable_save_to_file: self.enable_save_to_file,
            respect_proxy_env: self.respect_proxy_env,
            allowed_ports: self.allowed_ports.clone(),
            blocked_hosts: self.blocked_hosts.clone(),
            same_host_redirects_only: self.same_host_redirects_only,
            redirect_origin: None,
            enable_render_rakers: self.enable_render_rakers,
            #[cfg(feature = "bot-auth")]
            bot_auth: self.bot_auth.clone(),
            // None => default ReqwestTransport; hosts inject a custom transport via
            // ToolBuilder::transport and every Tool execution path honors it.
            transport: self.transport.clone(),
            document_conversion: self.document_conversion.clone(),
            content_processors: self.content_processors.clone(),
            max_retry_wait: self.max_retry_wait,
            agent_probe_cache: self.agent_probe_cache.clone(),
        }
    }
}

/// Single-use runtime execution for one tool call.
#[derive(Debug, Clone)]
pub struct ToolExecution {
    tool: Tool,
    request: FetchRequest,
}

impl ToolExecution {
    /// Run to completion without adapters.
    pub async fn execute(self) -> Result<ToolOutput, ToolError> {
        self.execute_inner(None).await
    }

    /// Run to completion with an injected file saver adapter.
    pub async fn execute_with<A>(self, saver: &A) -> Result<ToolOutput, ToolError>
    where
        A: FileSaver,
    {
        self.execute_inner(Some(saver)).await
    }

    async fn execute_inner(self, saver: Option<&dyn FileSaver>) -> Result<ToolOutput, ToolError> {
        let ToolExecution { tool, request } = self;
        let started_at = Instant::now();
        let response = tool
            .execute_with_saver(request, saver)
            .await
            .map_err(|err| map_fetch_error(&tool.locale, err))?;

        build_tool_output(response, started_at)
    }
}

/// Generic JSON args → JSON result service.
#[derive(Debug, Clone)]
pub struct ToolService {
    tool: Tool,
}

impl Service<Value> for ToolService {
    type Response = Value;
    type Error = ToolError;
    type Future = BoxFuture<'static, Result<Self::Response, Self::Error>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: Value) -> Self::Future {
        let tool = self.tool.clone();
        Box::pin(async move {
            let output = tool.execution(req)?.execute().await?;
            Ok(output.result)
        })
    }
}

fn build_tool_output(
    response: FetchResponse,
    started_at: Instant,
) -> Result<ToolOutput, ToolError> {
    let result = serde_json::to_value(&response)
        .map_err(|err| ToolError::Internal(format!("failed to serialize tool output: {err}")))?;

    Ok(ToolOutput {
        result,
        images: Vec::new(),
        metadata: ToolOutputMetadata {
            duration: started_at.elapsed(),
            extra: json!({
                "http_status": response.status_code,
                "content_type": response.content_type,
                "content_length": response.size,
                "format": response.format,
                "truncated": response.truncated.unwrap_or(false),
                "saved_path": response.saved_path,
                "bytes_written": response.bytes_written,
            }),
        },
    })
}

fn validate_args(tool: &Tool, args: &Value) -> Result<(), ToolError> {
    let object = args
        .as_object()
        .ok_or_else(|| invalid_arguments_error(tool.locale(), "arguments must be a JSON object"))?;

    for key in object.keys() {
        let allowed = match key.as_str() {
            "url" | "method" => true,
            "as_markdown" => tool.enable_markdown,
            "as_text" => tool.enable_text,
            "save_to_file" => tool.enable_save_to_file,
            "content_focus" | "if_none_match" | "if_modified_since" | "crawl" | "max_pages"
            | "include_selectors" | "exclude_selectors" | "map" | "map_limit" | "map_search"
            | "headers" => true,
            "render" => tool.enable_render_rakers,
            _ => false,
        };

        if !allowed {
            return Err(unknown_parameter_error(tool.locale(), key));
        }
    }

    Ok(())
}

fn validate_request(tool: &Tool, request: &FetchRequest) -> Result<(), ToolError> {
    if request.url.is_empty() {
        return Err(map_fetch_error(tool.locale(), FetchError::MissingUrl));
    }

    if !request.url.starts_with("http://") && !request.url.starts_with("https://") {
        return Err(map_fetch_error(tool.locale(), FetchError::InvalidUrlScheme));
    }

    crate::select::ContentSelection::from_request(request).map_err(|err| {
        map_fetch_error(tool.locale(), FetchError::InvalidSelector(err.to_string()))
    })?;
    if let Some(custom) = &request.headers {
        crate::headers::parse_headers(custom).map_err(|err| map_fetch_error(tool.locale(), err))?;
    }

    Ok(())
}

fn normalize_request(tool: &Tool, request: &mut FetchRequest) -> Result<(), ToolError> {
    if request.url.is_empty() {
        return Err(map_fetch_error(tool.locale(), FetchError::MissingUrl));
    }

    request
        .normalize_url_for_fetch()
        .map_err(|err| map_fetch_error(tool.locale(), err))
}

fn build_input_schema(
    enable_markdown: bool,
    enable_text: bool,
    enable_save_to_file: bool,
    enable_render_rakers: bool,
) -> Value {
    let mut properties = Map::new();
    properties.insert(
        "url".to_string(),
        json!({
            "type": "string",
            "description": "HTTP/HTTPS URL, or a bare domain URL normalized to https://"
        }),
    );
    properties.insert(
        "method".to_string(),
        json!({"type": "string", "enum": ["GET", "HEAD"], "default": "GET"}),
    );

    if enable_markdown {
        properties.insert(
            "as_markdown".to_string(),
            json!({"type": "boolean", "default": false}),
        );
    }

    if enable_text {
        properties.insert(
            "as_text".to_string(),
            json!({"type": "boolean", "default": false}),
        );
    }

    if enable_save_to_file {
        properties.insert(
            "save_to_file".to_string(),
            json!({
                "type": "string",
                "description": "Adapter-defined destination path",
                "minLength": 1,
                "pattern": "\\S"
            }),
        );
    }

    if enable_render_rakers {
        properties.insert(
            "render".to_string(),
            json!({
                "type": "string",
                "enum": ["rakers"],
                "description": "Optional rendered fetch backend. rakers is lightweight partial JS/DOM rendering, not a full browser."
            }),
        );
    }

    for (name, description) in [
        (
            "include_selectors",
            "CSS selectors of the only elements to keep, e.g. [\"article\", \".docs-content\"]. Supports tag, #id, .class, [attr], [attr=v|^=|$=|*=|~=], descendant and > combinators.",
        ),
        (
            "exclude_selectors",
            "CSS selectors of elements to drop, e.g. [\".ads\", \"#comments\", \"nav\"]. Same syntax as include_selectors.",
        ),
    ] {
        properties.insert(
            name.to_string(),
            json!({
                "type": "array",
                "items": { "type": "string" },
                "maxItems": 32,
                "description": description
            }),
        );
    }
    properties.insert(
        "headers".to_string(),
        json!({
            "type": "object",
            "additionalProperties": { "type": "string" },
            "maxProperties": crate::headers::MAX_HEADERS,
            "description": "Extra request headers, e.g. {\"Accept-Language\": \"uk\", \"Authorization\": \"Bearer ...\"}. Sent to the URL's origin only, not across redirects to other sites. Host, Content-Length, hop-by-hop and proxy headers can't be set."
        }),
    );
    properties.insert(
        "content_focus".to_string(),
        json!({
            "type": "string",
            "enum": ["full", "main", "readable", "agent"],
            "default": "full",
            "description": "Extraction focus. Use agent for low-noise AI-agent content."
        }),
    );
    properties.insert(
        "if_none_match".to_string(),
        json!({
            "type": "string",
            "description": "ETag value for conditional requests (If-None-Match header)"
        }),
    );
    properties.insert(
        "if_modified_since".to_string(),
        json!({
            "type": "string",
            "description": "Last-Modified value for conditional requests (If-Modified-Since header)"
        }),
    );
    properties.insert(
        "crawl".to_string(),
        json!({
            "type": "boolean",
            "default": false,
            "description": "Fetch the seed URL, then discover and fetch a bounded set of same-origin pages."
        }),
    );
    properties.insert(
        "max_pages".to_string(),
        json!({
            "type": "integer",
            "minimum": 1,
            "maximum": crate::crawl::MAX_CRAWL_MAX_PAGES,
            "default": crate::crawl::DEFAULT_CRAWL_MAX_PAGES,
            "description": "Maximum pages for crawl discovery, including the seed page."
        }),
    );

    properties.insert(
        "map".to_string(),
        json!({
            "type": "boolean",
            "default": false,
            "description": "List the site's URLs (robots.txt, sitemaps, llms.txt, page links) instead of fetching the page. Cheap way to find the right page before fetching it."
        }),
    );
    properties.insert(
        "map_limit".to_string(),
        json!({
            "type": "integer",
            "minimum": 1,
            "maximum": crate::map::MAX_TOOL_MAP_LIMIT,
            "default": crate::map::DEFAULT_MAP_LIMIT,
            "description": "Maximum URLs returned by map."
        }),
    );
    properties.insert(
        "map_search".to_string(),
        json!({
            "type": "string",
            "description": "With map: keep only URLs or link titles containing this text."
        }),
    );

    json!({
        "type": "object",
        "properties": properties,
        "required": ["url"],
        "additionalProperties": false,
    })
}

fn build_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "url": {"type": "string"},
            "status_code": {"type": "integer", "minimum": 100, "maximum": 599},
            "content_type": {"type": "string"},
            "size": {"type": "integer", "minimum": 0},
            "last_modified": {"type": "string"},
            "etag": {"type": "string"},
            "filename": {"type": "string"},
            "format": {"type": "string", "enum": ["markdown", "text", "raw", "github_repo"]},
            "content": {"type": "string"},
            "truncated": {"type": "boolean"},
            "method": {"type": "string", "enum": ["HEAD"]},
            "error": {"type": "string"},
            "saved_path": {"type": "string"},
            "bytes_written": {"type": "integer", "minimum": 0},
            "word_count": {"type": "integer", "minimum": 0},
            "quality": {"type": "object"},
            "crawl": {"type": "object"},
            "map": {"type": "object"},
            "redirect_chain": {"type": "array", "items": {"type": "string"}},
            "is_paywall": {"type": "boolean"},
            "rendered_by": {"type": "string", "enum": ["rakers"]}
        },
        "required": ["url", "status_code"],
        "additionalProperties": false
    })
}

fn normalize_locale(locale: &str) -> String {
    let locale = locale.trim();
    if locale.is_empty() {
        DEFAULT_LOCALE.to_string()
    } else {
        locale.to_string()
    }
}

fn is_ukrainian(locale: &str) -> bool {
    locale.to_ascii_lowercase().starts_with("uk")
}

fn display_name(locale: &str) -> &'static str {
    if is_ukrainian(locale) {
        "Веб-завантаження"
    } else {
        "Web Fetch"
    }
}

fn description(locale: &str, enable_save_to_file: bool) -> String {
    if is_ukrainian(locale) {
        if enable_save_to_file {
            "Завантажити URL як текст або markdown, включно з текстовими PDF і документами Office; повернути метадані для непідтримуваного бінарного вмісту або зберегти байти через save_to_file.".to_string()
        } else {
            "Завантажити URL як текст або markdown, включно з текстовими PDF і документами Office; повернути метадані для непідтримуваного бінарного вмісту."
                .to_string()
        }
    } else if enable_save_to_file {
        "Fetch URL content as text or markdown, including text-based PDFs and Office documents; return metadata for unsupported binary responses or save bytes with save_to_file.".to_string()
    } else {
        "Fetch URL content as text or markdown, including text-based PDFs and Office documents; return metadata for unsupported binary responses.".to_string()
    }
}

fn system_prompt(locale: &str, enable_save_to_file: bool, block_private_ips: bool) -> String {
    if is_ukrainian(locale) {
        let binary_rule = if enable_save_to_file {
            "Непідтримувані бінарні відповіді повертають метадані; використовуйте save_to_file, щоб зберегти байти."
        } else {
            "Непідтримувані бінарні відповіді повертають лише метадані."
        };
        let network_rule = if block_private_ips {
            "Приватні IP-адреси заблоковані."
        } else {
            "Блокування приватних IP-адрес вимкнене."
        };
        format!(
            "{}: повертає truncated=true для часткових відповідей після таймауту. {} {}",
            TOOL_NAME, binary_rule, network_rule
        )
    } else {
        let binary_rule = if enable_save_to_file {
            "Unsupported binary responses return metadata; use save_to_file to persist bytes."
        } else {
            "Unsupported binary responses return metadata only."
        };
        let network_rule = if block_private_ips {
            "Private IPs are blocked."
        } else {
            "Private IP blocking is disabled."
        };
        format!(
            "{}: returns truncated=true for partial responses after timeout. {} {}",
            TOOL_NAME, binary_rule, network_rule
        )
    }
}

fn build_help(tool: &Tool) -> String {
    let (parameters_heading, examples_heading, adapters_heading, errors_heading, locale_label) =
        if is_ukrainian(tool.locale()) {
            ("Параметри", "Приклади", "Адаптери", "Помилки", "Локаль")
        } else {
            ("Parameters", "Examples", "Adapters", "Errors", "Locale")
        };

    let mut rows = vec![
        table_row(
            "url",
            "string",
            "yes",
            "—",
            parameter_description(tool.locale(), "url"),
        ),
        table_row(
            "method",
            "string",
            "no",
            "\"GET\"",
            parameter_description(tool.locale(), "method"),
        ),
    ];

    if tool.enable_markdown {
        rows.push(table_row(
            "as_markdown",
            "boolean",
            "no",
            "false",
            parameter_description(tool.locale(), "as_markdown"),
        ));
    }

    if tool.enable_text {
        rows.push(table_row(
            "as_text",
            "boolean",
            "no",
            "false",
            parameter_description(tool.locale(), "as_text"),
        ));
    }

    if tool.enable_save_to_file {
        rows.push(table_row(
            "save_to_file",
            "string",
            "no",
            "—",
            parameter_description(tool.locale(), "save_to_file"),
        ));
    }

    rows.push(table_row(
        "content_focus",
        "string",
        "no",
        "\"full\"",
        parameter_description(tool.locale(), "content_focus"),
    ));
    rows.push(table_row(
        "map",
        "boolean",
        "no",
        "false",
        parameter_description(tool.locale(), "map"),
    ));
    rows.push(table_row(
        "map_limit",
        "integer",
        "no",
        "100",
        parameter_description(tool.locale(), "map_limit"),
    ));
    rows.push(table_row(
        "map_search",
        "string",
        "no",
        "—",
        parameter_description(tool.locale(), "map_search"),
    ));
    rows.push(table_row(
        "headers",
        "object",
        "no",
        "—",
        parameter_description(tool.locale(), "headers"),
    ));
    for name in ["include_selectors", "exclude_selectors"] {
        rows.push(table_row(
            name,
            "string[]",
            "no",
            "—",
            parameter_description(tool.locale(), name),
        ));
    }
    rows.push(table_row(
        "crawl",
        "boolean",
        "no",
        "false",
        parameter_description(tool.locale(), "crawl"),
    ));
    rows.push(table_row(
        "max_pages",
        "integer",
        "no",
        "5",
        parameter_description(tool.locale(), "max_pages"),
    ));

    if tool.enable_render_rakers {
        rows.push(table_row(
            "render",
            "string",
            "no",
            "—",
            parameter_description(tool.locale(), "render"),
        ));
    }

    let adapters = if tool.enable_save_to_file {
        if is_ukrainian(tool.locale()) {
            "- `FileSaver` (необов’язковий): потрібен, коли задано `save_to_file`.\n"
        } else {
            "- `FileSaver` (optional): required when `save_to_file` is set.\n"
        }
    } else if is_ukrainian(tool.locale()) {
        "- Збереження файлів вимкнене в цій конфігурації.\n"
    } else {
        "- File saving is disabled in this tool build.\n"
    };

    let errors = if is_ukrainian(tool.locale()) {
        if tool.enable_save_to_file {
            "- `MissingUrl` — параметр `url` обов’язковий\n\
             - `InvalidUrlScheme` — URL має бути `http://`, `https://` або доменним URL\n\
             - `BlockedUrl` — URL заблокований політикою SSRF або allow/block правилами\n\
             - `FirstByteTimeout` — сервер не відповів протягом 1 секунди\n\
             - `SaverNotAvailable` — `save_to_file` потребує адаптер `FileSaver`\n"
        } else {
            "- `MissingUrl` — параметр `url` обов’язковий\n\
             - `InvalidUrlScheme` — URL має бути `http://`, `https://` або доменним URL\n\
             - `BlockedUrl` — URL заблокований політикою SSRF або allow/block правилами\n\
             - `FirstByteTimeout` — сервер не відповів протягом 1 секунди\n"
        }
    } else if tool.enable_save_to_file {
        "- `MissingUrl` — `url` is required\n\
         - `InvalidUrlScheme` — URL must be `http://`, `https://`, or a bare domain URL\n\
         - `BlockedUrl` — URL blocked by SSRF policy or allow/block rules\n\
         - `FirstByteTimeout` — server did not respond within 1 second\n\
         - `SaverNotAvailable` — `save_to_file` requires a `FileSaver` adapter\n"
    } else {
        "- `MissingUrl` — `url` is required\n\
         - `InvalidUrlScheme` — URL must be `http://`, `https://`, or a bare domain URL\n\
         - `BlockedUrl` — URL blocked by SSRF policy or allow/block rules\n\
         - `FirstByteTimeout` — server did not respond within 1 second\n"
    };

    let mut help = String::new();
    help.push_str(&format!("# {}\n\n", tool.display_name()));
    help.push_str(tool.description());
    help.push_str("\n\n");
    help.push_str(&format!("**Version:** {}\n", tool.version()));
    help.push_str(&format!("**Name:** `{}`\n", tool.name()));
    help.push_str(&format!("**{}:** `{}`\n\n", locale_label, tool.locale()));
    help.push_str(&format!("## {}\n\n", parameters_heading));
    help.push_str("| Name | Type | Required | Default | Description |\n");
    help.push_str("|------|------|----------|---------|-------------|\n");
    for row in rows {
        help.push_str(&row);
    }
    help.push('\n');
    help.push_str(&format!("## {}\n\n", examples_heading));
    help.push_str("```json\n");
    help.push_str("{\"url\": \"https://example.com\", \"as_markdown\": true}\n");
    help.push_str("```\n\n");
    help.push_str("```json\n");
    help.push_str("{\"url\": \"https://example.com/file.pdf\", \"method\": \"HEAD\"}\n");
    help.push_str("```\n");
    if tool.enable_save_to_file {
        help.push_str("\n```json\n");
        help.push_str(
            "{\"url\": \"https://example.com/image.png\", \"save_to_file\": \"/tmp/image.png\"}\n",
        );
        help.push_str("```\n");
    }
    help.push('\n');
    help.push_str(&format!("## {}\n\n", adapters_heading));
    help.push_str(adapters);
    help.push('\n');
    help.push_str(&format!("## {}\n\n", errors_heading));
    help.push_str(errors);
    help.push('\n');
    help.push_str("## System Prompt\n\n");
    help.push_str(&tool.system_prompt());
    help.push('\n');
    help
}

fn parameter_description(locale: &str, field: &str) -> &'static str {
    match (is_ukrainian(locale), field) {
        (true, "url") => "HTTP/HTTPS URL або доменний URL, який нормалізується до https://",
        (true, "method") => "`GET` або `HEAD`",
        (true, "as_markdown") => "Перетворити HTML у markdown",
        (true, "as_text") => "Перетворити HTML у plain text",
        (true, "save_to_file") => "Шлях призначення, визначений адаптером",
        (true, "content_focus") => {
            "`agent` (типово для markdown/text), `main`, `readable`, або `full`"
        }
        (true, "crawl") => "Обмежене same-origin виявлення сторінок для агентів",
        (true, "max_pages") => "Максимум сторінок для crawl, включно з початковою",
        (true, "render") => "Необов’язковий backend рендерингу: `rakers`",
        (true, "map") => {
            "Перелік URL сайту (robots.txt, sitemap, llms.txt, посилання) замість сторінки"
        }
        (true, "map_limit") => "Максимум URL для map",
        (true, "map_search") => "Для map: лише URL або назви з цим текстом",
        (true, "include_selectors") => "CSS-селектори елементів, які залишити (лише вони)",
        (true, "exclude_selectors") => "CSS-селектори елементів, які прибрати",
        (true, "headers") => "Додаткові заголовки запиту, лише для джерела URL",
        (false, "url") => "HTTP/HTTPS URL, or a bare domain URL normalized to `https://`",
        (false, "method") => "`GET` or `HEAD`",
        (false, "as_markdown") => "Convert HTML to markdown",
        (false, "as_text") => "Convert HTML to plain text",
        (false, "save_to_file") => "Adapter-defined destination path",
        (false, "content_focus") => {
            "`agent` (default for markdown/text), `main`, `readable`, or `full`"
        }
        (false, "crawl") => "Bounded same-origin page discovery for agents",
        (false, "max_pages") => "Maximum crawl pages, including the seed",
        (false, "render") => "Optional rendered-fetch backend: `rakers`",
        (false, "map") => {
            "List the site's URLs (robots.txt, sitemaps, llms.txt, links) instead of the page"
        }
        (false, "map_limit") => "Maximum URLs returned by map",
        (false, "map_search") => "With map: only URLs or titles containing this text",
        (false, "include_selectors") => "CSS selectors of the only elements to keep",
        (false, "exclude_selectors") => "CSS selectors of elements to drop",
        (false, "headers") => "Extra request headers, sent to the URL's origin only",
        _ => "",
    }
}

fn table_row(name: &str, ty: &str, required: &str, default: &str, description: &str) -> String {
    format!("| `{name}` | {ty} | {required} | {default} | {description} |\n")
}

fn map_fetch_error(locale: &str, err: FetchError) -> ToolError {
    match err {
        FetchError::ClientBuildError(_) => internal_error("failed to create HTTP client"),
        FetchError::MissingUrl => user_error(locale, user_text(locale, "missing_url")),
        FetchError::InvalidUrlScheme => user_error(locale, user_text(locale, "invalid_scheme")),
        FetchError::InvalidMethod => user_error(locale, user_text(locale, "invalid_method")),
        FetchError::BlockedUrl => user_error(locale, user_text(locale, "blocked_url")),
        FetchError::FirstByteTimeout => user_error(locale, user_text(locale, "timeout")),
        FetchError::ConnectError(_) => user_error(locale, user_text(locale, "connect_error")),
        FetchError::RequestError(_) => user_error(locale, user_text(locale, "request_error")),
        FetchError::FetcherError(_) => user_error(locale, user_text(locale, "fetcher_error")),
        FetchError::SaveError(_) => user_error(locale, user_text(locale, "save_error")),
        FetchError::SaverNotAvailable => user_error(locale, user_text(locale, "saver_missing")),
        FetchError::RenderNotAvailable => user_error(locale, user_text(locale, "render_missing")),
        FetchError::InvalidSelector(message) => user_error(locale, message),
        FetchError::InvalidHeader(message) => user_error(locale, message),
    }
}

fn invalid_arguments_error(locale: &str, detail: &str) -> ToolError {
    if is_ukrainian(locale) {
        user_error(locale, format!("Неприпустимі аргументи: {detail}"))
    } else {
        user_error(locale, format!("Invalid arguments: {detail}"))
    }
}

fn unknown_parameter_error(locale: &str, key: &str) -> ToolError {
    if is_ukrainian(locale) {
        user_error(locale, format!("Невідомий параметр: {key}"))
    } else {
        user_error(locale, format!("Unknown parameter: {key}"))
    }
}

fn user_text(locale: &str, key: &str) -> &'static str {
    match (is_ukrainian(locale), key) {
        (true, "missing_url") => "Параметр url обов’язковий.",
        (true, "invalid_scheme") => "URL має бути http://, https:// або доменним URL.",
        (true, "invalid_method") => "Метод має бути GET або HEAD.",
        (true, "blocked_url") => "URL заблокований політикою безпеки.",
        (true, "timeout") => {
            "Сервер не відповів протягом 1 секунди. Спробуйте ще раз або інший URL."
        }
        (true, "connect_error") => {
            "Не вдалося з’єднатися із сервером. Спробуйте ще раз або інший URL."
        }
        (true, "request_error") => "Запит не вдався. Спробуйте ще раз.",
        (true, "fetcher_error") => "Не вдалося обробити відповідь цього URL.",
        (true, "save_error") => "Не вдалося зберегти файл. Перевірте шлях призначення.",
        (true, "saver_missing") => "save_to_file потребує адаптер FileSaver.",
        (true, "render_missing") => "render потребує увімкнений backend рендерингу.",
        (false, "missing_url") => "url is required.",
        (false, "invalid_scheme") => "URL must be http://, https://, or a bare domain URL.",
        (false, "invalid_method") => "Method must be GET or HEAD.",
        (false, "blocked_url") => "URL is blocked by security policy.",
        (false, "timeout") => {
            "Server did not respond within 1 second. Retry or try a different URL."
        }
        (false, "connect_error") => "Could not connect to server. Retry or try a different URL.",
        (false, "request_error") => "Request failed. Retry the tool call.",
        (false, "fetcher_error") => "Could not process the response for this URL.",
        (false, "save_error") => "Could not save the file. Check the destination path.",
        (false, "saver_missing") => "save_to_file requires the FileSaver adapter.",
        (false, "render_missing") => "render requires an enabled rendered-fetch backend.",
        _ => "Tool execution failed.",
    }
}

fn user_error(locale: &str, message: impl Into<String>) -> ToolError {
    let _ = locale;
    ToolError::UserFacing(message.into())
}

fn internal_error(message: impl Into<String>) -> ToolError {
    ToolError::Internal(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tower::Service;

    #[test]
    fn test_agent_probe_cache_on_by_default_and_off_with_zero_ttl() {
        let tool = Tool::builder().build();
        assert!(tool.build_options().agent_probe_cache.is_some());
        let clone = tool.clone();
        assert!(Arc::ptr_eq(
            &tool.build_options().agent_probe_cache.unwrap().shared(),
            &clone.build_options().agent_probe_cache.unwrap().shared()
        ));
        let off = Tool::builder()
            .agent_probe_ttl(std::time::Duration::ZERO)
            .build();
        assert!(off.build_options().agent_probe_cache.is_none());
    }

    #[test]
    fn test_tool_builder() {
        let tool = Tool::builder()
            .locale("uk-UA")
            .enable_markdown(false)
            .enable_text(true)
            .user_agent("TestAgent/1.0")
            .allow_prefix("https://allowed.com")
            .block_prefix("https://blocked.com")
            .max_body_size(1024)
            .respect_proxy_env(true)
            .build();

        assert_eq!(tool.locale(), "uk-UA");
        assert_eq!(tool.name(), "web_fetch");
        assert_eq!(tool.display_name(), "Веб-завантаження");
        assert!(!tool.enable_markdown);
        assert!(tool.enable_text);
        assert_eq!(tool.user_agent, Some("TestAgent/1.0".to_string()));
        assert_eq!(tool.allow_prefixes, vec!["https://allowed.com"]);
        assert_eq!(tool.block_prefixes, vec!["https://blocked.com"]);
        assert!(tool.dns_policy.block_private);
        assert_eq!(tool.max_body_size, Some(1024));
        assert!(!tool.enable_save_to_file);
        assert!(tool.respect_proxy_env);
        assert!(tool.allowed_ports.is_empty());
        assert!(tool.blocked_hosts.is_empty());
        assert!(!tool.same_host_redirects_only);
    }

    #[test]
    fn test_tool_builder_opt_out_private_ip_blocking() {
        let tool = Tool::builder().block_private_ips(false).build();
        assert!(!tool.dns_policy.block_private);
    }

    #[test]
    fn test_tool_builder_security_defaults() {
        let tool = Tool::builder().build();
        assert!(tool.max_body_size.is_none());
        assert!(!tool.enable_save_to_file);
        assert!(!tool.respect_proxy_env);
        assert!(tool.allowed_ports.is_empty());
        assert!(tool.blocked_hosts.is_empty());
        assert!(!tool.same_host_redirects_only);
    }

    #[test]
    fn test_tool_builder_hardened_profile() {
        let tool = Tool::builder().hardened().build();

        assert!(tool.dns_policy.block_private);
        assert!(!tool.respect_proxy_env);
        assert_eq!(tool.allowed_ports, vec![80, 443]);
        assert!(tool.blocked_hosts.contains(&"localhost".to_string()));
        assert!(tool.blocked_hosts.contains(&".cluster.local".to_string()));
        assert!(tool.same_host_redirects_only);
    }

    #[test]
    fn test_tool_builder_preserves_hardened_redirect_policy_when_override_is_unset() {
        let tool = Tool::builder()
            .hardened()
            .same_host_redirects_only_if_set(None)
            .build();

        assert!(tool.same_host_redirects_only);
    }

    #[test]
    fn test_tool_builder_allows_explicit_redirect_policy_override() {
        let tool = Tool::builder()
            .hardened()
            .same_host_redirects_only_if_set(Some(false))
            .build();

        assert!(!tool.same_host_redirects_only);
    }

    #[test]
    fn test_tool_metadata() {
        let tool = Tool::default();
        assert_eq!(tool.name(), "web_fetch");
        assert_eq!(tool.display_name(), "Web Fetch");
        assert!(!tool.description().is_empty());
        assert!(tool.system_prompt().starts_with("web_fetch:"));
        assert!(tool.help().contains("## Parameters"));
        assert_eq!(tool.locale(), "en-US");
    }

    #[test]
    fn test_tool_llmtxt_matches_help() {
        let tool = Tool::builder().enable_save_to_file(true).build();
        assert_eq!(tool.llmtxt(), tool.help());
        assert!(tool.llmtxt().contains("save_to_file"));
    }

    #[test]
    fn test_tool_schemas() {
        let tool = Tool::default();
        let input_schema = tool.input_schema();
        let output_schema = tool.output_schema();

        assert_eq!(input_schema["type"], "object");
        assert!(input_schema["properties"]["url"]["description"]
            .as_str()
            .unwrap()
            .contains("bare domain URL"));
        assert_eq!(input_schema["properties"]["method"]["default"], "GET");
        assert!(input_schema["properties"]["content_focus"].is_object());
        assert_eq!(
            input_schema["properties"]["include_selectors"]["type"],
            "array"
        );
        assert_eq!(
            input_schema["properties"]["exclude_selectors"]["type"],
            "array"
        );
        assert!(input_schema["properties"]["crawl"].is_object());
        assert!(input_schema["properties"]["max_pages"].is_object());
        assert!(input_schema["properties"]["if_none_match"].is_object());
        assert!(input_schema["properties"]["if_modified_since"].is_object());
        assert!(output_schema["properties"]["url"].is_object());
        assert!(output_schema["properties"]["status_code"].is_object());
        assert!(output_schema["properties"]["word_count"].is_object());
        assert!(output_schema["properties"]["quality"].is_object());
        assert!(output_schema["properties"]["crawl"].is_object());
        assert!(output_schema["properties"]["redirect_chain"].is_object());
        assert!(output_schema["properties"]["is_paywall"].is_object());
        assert!(output_schema["properties"]["etag"].is_object());
    }

    #[test]
    fn test_tool_schema_feature_gating() {
        let tool = Tool::builder()
            .enable_markdown(false)
            .enable_text(false)
            .build();

        let schema = tool.input_schema();
        let props = schema
            .get("properties")
            .and_then(|p| p.as_object())
            .unwrap();

        assert!(!props.contains_key("as_markdown"));
        assert!(!props.contains_key("as_text"));
    }

    #[test]
    fn test_tool_definition_uses_contract_metadata() {
        let definition = Tool::builder()
            .enable_save_to_file(true)
            .build_tool_definition();
        assert_eq!(definition["type"], "function");
        assert_eq!(definition["function"]["name"], "web_fetch");
        assert_eq!(definition["function"]["parameters"]["type"], "object");
    }

    #[test]
    fn test_execution_rejects_unknown_parameter() {
        let err = Tool::default().execution(json!({
            "url": "https://example.com",
            "bogus": true
        }));

        assert!(matches!(&err, Err(ToolError::UserFacing(_))));
        assert!(err.unwrap_err().to_string().contains("Unknown parameter"));
    }

    #[test]
    fn test_execution_accepts_conditional_fetch_arguments() {
        let ok = Tool::default().execution(json!({
            "url": "https://example.com",
            "if_none_match": "\"abc\"",
            "if_modified_since": "Wed, 21 Oct 2015 07:28:00 GMT"
        }));
        assert!(ok.is_ok());
    }

    #[test]
    fn test_execution_accepts_agent_crawl_arguments() {
        let ok = Tool::default().execution(json!({
            "url": "https://example.com",
            "content_focus": "agent",
            "crawl": true,
            "max_pages": 3
        }));
        assert!(ok.is_ok());
    }

    #[test]
    fn test_execution_accepts_map_arguments() {
        let ok = Tool::default().execution(json!({
            "url": "https://example.com",
            "map": true,
            "map_limit": 50,
            "map_search": "docs"
        }));
        assert!(ok.is_ok());
        let schema = Tool::default().input_schema();
        assert_eq!(schema["properties"]["map_limit"]["maximum"], 500);
    }

    #[test]
    fn test_execution_validates_selectors() {
        let ok = Tool::default().execution(json!({
            "url": "https://example.com",
            "include_selectors": ["main", "article.post"],
            "exclude_selectors": [".ads, #comments"]
        }));
        assert!(ok.is_ok());
        let err = Tool::default()
            .execution(json!({"url": "https://example.com", "exclude_selectors": ["a + b"]}))
            .unwrap_err();
        assert!(matches!(&err, ToolError::UserFacing(_)));
        assert!(err.to_string().contains("a + b"));
    }

    #[test]
    fn test_execution_rejects_invalid_url_before_running() {
        let err = Tool::default().execution(json!({"url": "ftp://example.com"}));
        assert!(matches!(&err, Err(ToolError::UserFacing(_))));
        assert!(err
            .unwrap_err()
            .to_string()
            .contains("URL must be http://, https://, or a bare domain URL"));
    }

    #[test]
    fn test_tool_status() {
        let status = ToolStatus::new("fetch")
            .with_message("Fetching URL")
            .with_percent(50.0)
            .with_eta(5000);

        assert_eq!(status.phase, "fetch");
        assert_eq!(status.message, Some("Fetching URL".to_string()));
        assert_eq!(status.percent_complete, Some(50.0));
        assert_eq!(status.eta_ms, Some(5000));
    }

    #[tokio::test]
    async fn test_build_service_propagates_validation_errors() {
        let mut service = Tool::builder().build_service();
        let err = service.call(json!(["not-an-object"])).await.unwrap_err();
        assert!(err.is_user_facing());
    }
}
