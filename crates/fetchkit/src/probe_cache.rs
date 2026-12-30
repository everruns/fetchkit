//! Per-origin cache of agent-resource probe results.
//!
//! DECISION: every Markdown fetch HEAD-probes ten well-known paths (`/llms.txt`,
//! `/.well-known/...`) on the page's origin. Pages of one site share the answer, so a
//! `Tool` keeps it per origin for a while instead of sending ten extra requests per page
//! (the firecrawl-blood saved-docs benchmark: 11 requests per page, half of them to
//! paths the site doesn't have). Concurrent fetches of one origin wait for a single
//! probe. The cache is bounded (TM-DOS-013): at most `capacity` origins, expired entries
//! first, then the oldest. It lives in one `Tool` (and its clones), never across tools,
//! so tools with different network policies don't see each other's results.

use crate::types::AgentResource;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::OnceCell;

/// How long a probe result stays fresh by default.
pub const DEFAULT_AGENT_PROBE_TTL: Duration = Duration::from_secs(600);
/// Origins kept by default.
pub const DEFAULT_AGENT_PROBE_CAPACITY: usize = 256;

type Cell = Arc<OnceCell<Vec<AgentResource>>>;

/// Shared, bounded, per-origin cache of agent-resource probe results.
///
/// Cloning shares the cache. Set on [`FetchOptions::agent_probe_cache`](crate::FetchOptions);
/// [`Tool`](crate::Tool) creates one per built tool (see
/// [`ToolBuilder::agent_probe_ttl`](crate::ToolBuilder::agent_probe_ttl)).
#[derive(Clone)]
pub struct AgentProbeCache {
    inner: Arc<Inner>,
}

struct Inner {
    ttl: Duration,
    capacity: usize,
    entries: Mutex<HashMap<String, (Instant, Cell)>>,
}

impl AgentProbeCache {
    /// Cache results for `ttl`, for at most `capacity` origins (at least 1).
    pub fn new(ttl: Duration, capacity: usize) -> Self {
        Self {
            inner: Arc::new(Inner {
                ttl,
                capacity: capacity.max(1),
                entries: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Return the cached result for `origin`, or run `probe` once and cache it.
    /// Concurrent callers for the same origin share one `probe` run.
    pub(crate) async fn get_or_probe<F, Fut>(&self, origin: &str, probe: F) -> Vec<AgentResource>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Vec<AgentResource>>,
    {
        let cell = self.cell(origin);
        cell.get_or_init(probe).await.clone()
    }

    fn cell(&self, origin: &str) -> Cell {
        let now = Instant::now();
        let ttl = self.inner.ttl;
        let mut entries = self
            .inner
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((at, cell)) = entries.get(origin) {
            if now.duration_since(*at) < ttl {
                return cell.clone();
            }
        }
        if !entries.contains_key(origin) && entries.len() >= self.inner.capacity {
            entries.retain(|_, (at, _)| now.duration_since(*at) < ttl);
            if entries.len() >= self.inner.capacity {
                if let Some(oldest) = entries
                    .iter()
                    .min_by_key(|(_, (at, _))| *at)
                    .map(|(key, _)| key.clone())
                {
                    entries.remove(&oldest);
                }
            }
        }
        let cell: Cell = Arc::new(OnceCell::new());
        entries.insert(origin.to_string(), (now, cell.clone()));
        cell
    }

    #[cfg(test)]
    pub(crate) fn shared(&self) -> Arc<impl Sized> {
        self.inner.clone()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.inner.entries.lock().unwrap().len()
    }
}

impl std::fmt::Debug for AgentProbeCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentProbeCache")
            .field("ttl", &self.inner.ttl)
            .field("capacity", &self.inner.capacity)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn resource(url: &str) -> AgentResource {
        AgentResource {
            url: url.to_string(),
            kind: "llms-txt".to_string(),
            source: "probe".to_string(),
            relation: None,
            media_type: None,
            title: None,
            verified: true,
        }
    }

    #[tokio::test]
    async fn probes_each_origin_once_while_fresh() {
        let cache = AgentProbeCache::new(Duration::from_secs(60), 8);
        let runs = AtomicUsize::new(0);
        for _ in 0..3 {
            let got = cache
                .get_or_probe("https://a.example", || async {
                    runs.fetch_add(1, Ordering::SeqCst);
                    vec![resource("https://a.example/llms.txt")]
                })
                .await;
            assert_eq!(got.len(), 1);
        }
        let other = cache
            .get_or_probe("https://b.example", || async {
                runs.fetch_add(1, Ordering::SeqCst);
                Vec::new()
            })
            .await;
        assert!(other.is_empty());
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn concurrent_callers_share_one_probe() {
        let cache = AgentProbeCache::new(Duration::from_secs(60), 8);
        let runs = Arc::new(AtomicUsize::new(0));
        let tasks = (0..16).map(|_| {
            let cache = cache.clone();
            let runs = runs.clone();
            tokio::spawn(async move {
                cache
                    .get_or_probe("https://a.example", || async move {
                        runs.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        vec![resource("https://a.example/llms.txt")]
                    })
                    .await
            })
        });
        for task in tasks {
            assert_eq!(task.await.unwrap().len(), 1);
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn expired_entries_are_probed_again() {
        let cache = AgentProbeCache::new(Duration::ZERO, 8);
        let runs = AtomicUsize::new(0);
        for _ in 0..2 {
            cache
                .get_or_probe("https://a.example", || async {
                    runs.fetch_add(1, Ordering::SeqCst);
                    Vec::new()
                })
                .await;
        }
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }

    // Security (TM-DOS-013): a crawl over many hosts can't grow the cache unbounded.
    #[tokio::test]
    async fn cache_is_bounded_and_evicts_oldest() {
        let cache = AgentProbeCache::new(Duration::from_secs(60), 4);
        for i in 0..100 {
            cache
                .get_or_probe(&format!("https://h{i}.example"), || async { Vec::new() })
                .await;
        }
        assert_eq!(cache.len(), 4);
        let runs = AtomicUsize::new(0);
        cache
            .get_or_probe("https://h0.example", || async {
                runs.fetch_add(1, Ordering::SeqCst);
                Vec::new()
            })
            .await;
        assert_eq!(runs.load(Ordering::SeqCst), 1, "oldest origin was evicted");
    }
}
