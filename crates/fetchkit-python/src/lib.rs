//! Python bindings for Fetchkit
//!
//! Exposes the Fetchkit tool contract to Python via PyO3.
//!
//! # Python Usage
//!
//! ```python
//! from fetchkit_py import FetchkitTool, FetchRequest
//!
//! tool = FetchkitTool()
//! response = tool.fetch("https://example.com", as_markdown=True)
//! print(response.content)
//! ```

use fetchkit::{
    DocumentConversionSettings, FetchError, FetchRequest, FetchResponse, HttpMethod, Tool,
    ToolBuilder,
};
use pyo3::exceptions::{PyDeprecationWarning, PyValueError};
use pyo3::prelude::*;

/// Convert FetchError to PyErr
fn to_py_err(e: FetchError) -> PyErr {
    PyValueError::new_err(e.to_string())
}

/// Python wrapper for FetchRequest
#[pyclass(name = "FetchRequest", from_py_object)]
#[derive(Clone)]
pub struct PyFetchRequest {
    inner: FetchRequest,
}

#[pymethods]
impl PyFetchRequest {
    /// Create a new request
    #[new]
    #[pyo3(signature = (url, method=None, as_markdown=None, as_text=None, content_focus=None, crawl=None, max_pages=None, include_selectors=None, exclude_selectors=None, headers=None))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        url: String,
        method: Option<String>,
        as_markdown: Option<bool>,
        as_text: Option<bool>,
        content_focus: Option<String>,
        crawl: Option<bool>,
        max_pages: Option<usize>,
        include_selectors: Option<Vec<String>>,
        exclude_selectors: Option<Vec<String>>,
        headers: Option<std::collections::BTreeMap<String, String>>,
    ) -> PyResult<Self> {
        let mut req = FetchRequest::new(url);

        if let Some(m) = method {
            req.method = Some(m.parse::<HttpMethod>().map_err(PyValueError::new_err)?);
        }

        req.as_markdown = as_markdown;
        req.as_text = as_text;
        req.content_focus = content_focus;
        req.crawl = crawl;
        req.max_pages = max_pages;
        req.include_selectors = include_selectors;
        req.exclude_selectors = exclude_selectors;
        req.headers = headers;

        Ok(Self { inner: req })
    }

    /// Get URL
    #[getter]
    fn url(&self) -> &str {
        &self.inner.url
    }

    /// Get method
    #[getter]
    fn method(&self) -> Option<String> {
        self.inner.method.map(|m| m.to_string())
    }

    /// Get as_markdown flag
    #[getter]
    fn as_markdown(&self) -> Option<bool> {
        self.inner.as_markdown
    }

    /// Get as_text flag
    #[getter]
    fn as_text(&self) -> Option<bool> {
        self.inner.as_text
    }

    /// Get content focus.
    #[getter]
    fn content_focus(&self) -> Option<&str> {
        self.inner.content_focus.as_deref()
    }

    /// Get crawl flag.
    #[getter]
    fn crawl(&self) -> Option<bool> {
        self.inner.crawl
    }

    /// Get max pages.
    #[getter]
    fn max_pages(&self) -> Option<usize> {
        self.inner.max_pages
    }

    /// Convert to JSON string
    fn to_json(&self) -> PyResult<String> {
        serde_json::to_string(&self.inner).map_err(|e| PyValueError::new_err(e.to_string()))
    }

    /// Create from JSON string
    #[staticmethod]
    fn from_json(json: &str) -> PyResult<Self> {
        let inner: FetchRequest =
            serde_json::from_str(json).map_err(|e| PyValueError::new_err(e.to_string()))?;
        Ok(Self { inner })
    }
}

/// Python wrapper for FetchResponse
#[pyclass(name = "FetchResponse", from_py_object)]
#[derive(Clone)]
pub struct PyFetchResponse {
    inner: FetchResponse,
}

#[pymethods]
impl PyFetchResponse {
    #[getter]
    fn url(&self) -> &str {
        &self.inner.url
    }

    #[getter]
    fn status_code(&self) -> u16 {
        self.inner.status_code
    }

    #[getter]
    fn content_type(&self) -> Option<&str> {
        self.inner.content_type.as_deref()
    }

    #[getter]
    fn size(&self) -> Option<u64> {
        self.inner.size
    }

    #[getter]
    fn last_modified(&self) -> Option<&str> {
        self.inner.last_modified.as_deref()
    }

    #[getter]
    fn filename(&self) -> Option<&str> {
        self.inner.filename.as_deref()
    }

    #[getter]
    fn format(&self) -> Option<&str> {
        self.inner.format.as_deref()
    }

    #[getter]
    fn content(&self) -> Option<&str> {
        self.inner.content.as_deref()
    }

    #[getter]
    fn truncated(&self) -> Option<bool> {
        self.inner.truncated
    }

    #[getter]
    fn method(&self) -> Option<&str> {
        self.inner.method.as_deref()
    }

    #[getter]
    fn error(&self) -> Option<&str> {
        self.inner.error.as_deref()
    }

    /// Convert to JSON string
    fn to_json(&self) -> PyResult<String> {
        serde_json::to_string(&self.inner).map_err(|e| PyValueError::new_err(e.to_string()))
    }

    fn __repr__(&self) -> String {
        format!(
            "FetchResponse(url={:?}, status_code={})",
            self.inner.url, self.inner.status_code
        )
    }
}

/// Python wrapper for Fetchkit Tool
#[pyclass(name = "FetchkitTool")]
pub struct PyFetchkitTool {
    inner: Tool,
    runtime: tokio::runtime::Runtime,
}

#[pymethods]
impl PyFetchkitTool {
    /// Create a new tool with default options
    #[new]
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (
        enable_markdown=true,
        enable_text=true,
        user_agent=None,
        allow_prefixes=None,
        block_prefixes=None,
        max_body_size=None,
        block_private_ips=true,
        respect_proxy_env=false,
        allowed_ports=None,
        blocked_hosts=None,
        same_host_redirects_only=None,
        hardened=false,
        document_formats=None,
        converters=None,
        allow_remote_conversion=false,
        max_document_bytes=None,
        cloudflare_account_id=None,
        cloudflare_api_token=None
    ))]
    fn new(
        enable_markdown: bool,
        enable_text: bool,
        user_agent: Option<String>,
        allow_prefixes: Option<Vec<String>>,
        block_prefixes: Option<Vec<String>>,
        max_body_size: Option<usize>,
        block_private_ips: bool,
        respect_proxy_env: bool,
        allowed_ports: Option<Vec<u16>>,
        blocked_hosts: Option<Vec<String>>,
        same_host_redirects_only: Option<bool>,
        hardened: bool,
        document_formats: Option<Vec<String>>,
        converters: Option<Vec<String>>,
        allow_remote_conversion: bool,
        max_document_bytes: Option<usize>,
        cloudflare_account_id: Option<String>,
        cloudflare_api_token: Option<String>,
    ) -> PyResult<Self> {
        let mut builder = ToolBuilder::new()
            .enable_markdown(enable_markdown)
            .enable_text(enable_text)
            .respect_proxy_env(respect_proxy_env);

        if hardened {
            builder = builder.hardened();
        }

        builder = builder
            .block_private_ips(block_private_ips)
            .same_host_redirects_only_if_set(same_host_redirects_only);

        if let Some(ua) = user_agent {
            builder = builder.user_agent(ua);
        }

        if let Some(prefixes) = allow_prefixes {
            for prefix in prefixes {
                builder = builder.allow_prefix(prefix);
            }
        }

        if let Some(prefixes) = block_prefixes {
            for prefix in prefixes {
                builder = builder.block_prefix(prefix);
            }
        }

        if let Some(max_bytes) = max_body_size {
            builder = builder.max_body_size(max_bytes);
        }

        if let Some(ports) = allowed_ports {
            for port in ports {
                builder = builder.allow_port(port);
            }
        }

        if let Some(hosts) = blocked_hosts {
            for host in hosts {
                builder = if host.starts_with('.') {
                    builder.block_host_suffix(host)
                } else {
                    builder.block_host(host)
                };
            }
        }

        let documents = DocumentConversionSettings {
            formats: document_formats,
            converters,
            allow_remote: allow_remote_conversion,
            max_document_bytes,
            cloudflare_account_id,
            cloudflare_api_token,
            respect_proxy_env,
        };
        if !documents.is_default() {
            builder =
                builder.document_conversion(documents.build().map_err(PyValueError::new_err)?);
        }

        let runtime = tokio::runtime::Runtime::new()
            .map_err(|e| PyValueError::new_err(format!("Failed to create runtime: {}", e)))?;

        Ok(Self {
            inner: builder.build(),
            runtime,
        })
    }

    /// Get tool description
    fn description(&self) -> String {
        self.inner.description().to_string()
    }

    /// Get system prompt
    fn system_prompt(&self) -> String {
        self.inner.system_prompt()
    }

    /// Get full documentation (llmtxt)
    fn llmtxt(&self) -> String {
        self.inner.llmtxt()
    }

    /// Get input schema as JSON string
    fn input_schema(&self) -> PyResult<String> {
        serde_json::to_string(&self.inner.input_schema())
            .map_err(|e| PyValueError::new_err(e.to_string()))
    }

    /// Get output schema as JSON string
    fn output_schema(&self) -> PyResult<String> {
        serde_json::to_string(&self.inner.output_schema())
            .map_err(|e| PyValueError::new_err(e.to_string()))
    }

    /// Execute a fetch request
    fn execute(&self, request: PyFetchRequest) -> PyResult<PyFetchResponse> {
        let result = self.runtime.block_on(self.inner.execute(request.inner));
        match result {
            Ok(response) => Ok(PyFetchResponse { inner: response }),
            Err(e) => Err(to_py_err(e)),
        }
    }

    /// Fetch a URL directly (convenience method)
    #[pyo3(signature = (url, method=None, as_markdown=None, as_text=None, content_focus=None, crawl=None, max_pages=None, include_selectors=None, exclude_selectors=None, headers=None))]
    #[allow(clippy::too_many_arguments)]
    fn fetch(
        &self,
        url: String,
        method: Option<String>,
        as_markdown: Option<bool>,
        as_text: Option<bool>,
        content_focus: Option<String>,
        crawl: Option<bool>,
        max_pages: Option<usize>,
        include_selectors: Option<Vec<String>>,
        exclude_selectors: Option<Vec<String>>,
        headers: Option<std::collections::BTreeMap<String, String>>,
    ) -> PyResult<PyFetchResponse> {
        let request = PyFetchRequest::new(
            url,
            method,
            as_markdown,
            as_text,
            content_focus,
            crawl,
            max_pages,
            include_selectors,
            exclude_selectors,
            headers,
        )?;
        self.execute(request)
    }
}

#[deprecated(note = "Use PyFetchkitTool / Python FetchkitTool; FetchKitTool is deprecated.")]
pub type PyFetchKitTool = PyFetchkitTool;

/// Deprecated constructor shim for the old Python class spelling.
#[pyfunction(name = "FetchKitTool")]
#[allow(clippy::too_many_arguments)]
#[pyo3(signature = (
    enable_markdown=true,
    enable_text=true,
    user_agent=None,
    allow_prefixes=None,
    block_prefixes=None,
    max_body_size=None,
    block_private_ips=true,
    respect_proxy_env=false,
    allowed_ports=None,
    blocked_hosts=None,
    same_host_redirects_only=None,
    hardened=false
))]
fn deprecated_fetch_kit_tool(
    py: Python<'_>,
    enable_markdown: bool,
    enable_text: bool,
    user_agent: Option<String>,
    allow_prefixes: Option<Vec<String>>,
    block_prefixes: Option<Vec<String>>,
    max_body_size: Option<usize>,
    block_private_ips: bool,
    respect_proxy_env: bool,
    allowed_ports: Option<Vec<u16>>,
    blocked_hosts: Option<Vec<String>>,
    same_host_redirects_only: Option<bool>,
    hardened: bool,
) -> PyResult<PyFetchkitTool> {
    let warning = py.get_type::<PyDeprecationWarning>();
    PyErr::warn(
        py,
        &warning,
        c"FetchKitTool is deprecated; use FetchkitTool instead.",
        1,
    )?;

    PyFetchkitTool::new(
        enable_markdown,
        enable_text,
        user_agent,
        allow_prefixes,
        block_prefixes,
        max_body_size,
        block_private_ips,
        respect_proxy_env,
        allowed_ports,
        blocked_hosts,
        same_host_redirects_only,
        hardened,
        None,
        None,
        false,
        None,
        None,
        None,
    )
}

/// Fetch a URL using default options (convenience function)
#[pyfunction]
#[pyo3(signature = (url, method=None, as_markdown=None, as_text=None, content_focus=None, crawl=None, max_pages=None, include_selectors=None, exclude_selectors=None, headers=None))]
#[allow(clippy::too_many_arguments)]
fn fetch(
    url: String,
    method: Option<String>,
    as_markdown: Option<bool>,
    as_text: Option<bool>,
    content_focus: Option<String>,
    crawl: Option<bool>,
    max_pages: Option<usize>,
    include_selectors: Option<Vec<String>>,
    exclude_selectors: Option<Vec<String>>,
    headers: Option<std::collections::BTreeMap<String, String>>,
) -> PyResult<PyFetchResponse> {
    let tool = PyFetchkitTool::new(
        true, true, None, None, None, None, true, false, None, None, None, false, None, None,
        false, None, None, None,
    )?;
    tool.fetch(
        url,
        method,
        as_markdown,
        as_text,
        content_focus,
        crawl,
        max_pages,
        include_selectors,
        exclude_selectors,
        headers,
    )
}

/// Python module definition
#[pymodule]
fn fetchkit_py(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyFetchRequest>()?;
    m.add_class::<PyFetchResponse>()?;
    m.add_class::<PyFetchkitTool>()?;
    m.add_function(wrap_pyfunction!(deprecated_fetch_kit_tool, m)?)?;
    m.add_function(wrap_pyfunction!(fetch, m)?)?;
    Ok(())
}
