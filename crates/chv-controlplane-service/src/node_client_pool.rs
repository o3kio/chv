use crate::node_client::{CircuitBreaker, NodeClient};
use crate::node_endpoint::ResolvedNodeEndpoint;
use chv_config::AgentTransportTlsConfig;
use chv_controlplane_types::NodeEndpoint;
use chv_errors::ChvError;
use dashmap::DashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct NodeClientPool {
    /// Keyed by `(node_id, endpoint_generation)` (ADR-029 §5): a channel
    /// learned under an older advertisement is never reused after rotation or
    /// an address change.
    clients: DashMap<(String, i64), (NodeClient, Instant)>,
    /// The breaker is about the node, not the endpoint: its key stays
    /// `node_id` across generations.
    breakers: DashMap<String, Arc<CircuitBreaker>>,
    ttl: Duration,
    /// Per-daemon bearer token attached to every client this pool creates
    /// (#662). `None` keeps direct/test constructions token-less; the
    /// production bootstrap always installs the configured token.
    auth_token: Option<Arc<str>>,
    /// Control-plane client identity for TCP dispatch (`[agent_transport.tls]`).
    /// Absent means a TCP endpoint is an error, never a Unix attempt.
    dispatch_tls: Option<Arc<AgentTransportTlsConfig>>,
}

impl Default for NodeClientPool {
    fn default() -> Self {
        Self::new()
    }
}

impl NodeClientPool {
    pub fn new() -> Self {
        Self {
            clients: DashMap::new(),
            breakers: DashMap::new(),
            ttl: Duration::from_secs(300),
            auth_token: None,
            dispatch_tls: None,
        }
    }

    /// Attach the configured agent bearer token to every client created by
    /// this pool (#662).
    pub fn with_auth_token(mut self, token: impl Into<String>) -> Self {
        let token = token.into();
        let token = token.trim();
        self.auth_token = (!token.is_empty()).then(|| Arc::<str>::from(token));
        self
    }

    /// Install the control-plane client identity used for TCP dispatch
    /// (ADR-029 §3). The bootstrap passes the validated
    /// `[agent_transport.tls]` section; tests may leave it unset.
    pub fn with_dispatch_tls(mut self, tls: Option<Arc<AgentTransportTlsConfig>>) -> Self {
        self.dispatch_tls = tls;
        self
    }

    pub async fn get_or_connect(
        &self,
        node_id: &str,
        resolved: &ResolvedNodeEndpoint,
    ) -> Result<NodeClient, ChvError> {
        let key = (node_id.to_string(), resolved.endpoint_generation);

        // Atomically remove an expired entry using remove_if to avoid TOCTOU
        // race. TTL is per cached channel, independent of the generation key.
        self.clients
            .remove_if(&key, |_, (_, created_at)| created_at.elapsed() >= self.ttl);

        // If a valid (non-expired) entry still exists, return it.
        if let Some(entry) = self.clients.get(&key) {
            return Ok(entry.0.clone());
        }

        let breaker = self
            .breakers
            .entry(node_id.to_string())
            .or_insert_with(|| Arc::new(CircuitBreaker::new()))
            .clone();

        let client = match &resolved.endpoint {
            NodeEndpoint::Unix { path } => {
                NodeClient::connect_with_breaker_and_token(
                    path,
                    breaker,
                    self.auth_token.as_deref(),
                )
                .await?
            }
            NodeEndpoint::Tcp {
                host,
                port,
                server_name,
            } => {
                let tls = self
                    .dispatch_tls
                    .as_ref()
                    .ok_or_else(|| ChvError::InvalidArgument {
                        field: "agent_transport.tls".to_string(),
                        reason: format!(
                            "node {node_id} dispatches over tcp but no [agent_transport.tls] \
                             client identity is configured; refusing to fall back to a Unix \
                             socket (ADR-029 §5)"
                        ),
                    })?;
                NodeClient::connect_tcp(
                    host,
                    *port,
                    server_name,
                    &tls.client_cert_path,
                    &tls.client_key_path,
                    &tls.ca_cert_path,
                    breaker,
                    self.auth_token.as_deref(),
                )
                .await?
            }
        };

        let inserted = self
            .clients
            .entry(key)
            .or_insert_with(|| (client.clone(), Instant::now()));
        Ok(inserted.0.clone())
    }

    /// Drop every cached generation for a node (removal, tombstone, or any
    /// operator action that must not reuse a learned channel).
    pub fn evict(&self, node_id: &str) {
        self.clients.retain(|(id, _), _| id != node_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_controlplane_types::NodeEndpoint;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::UnixListener;

    fn unix_endpoint(path: &std::path::Path, generation: i64) -> ResolvedNodeEndpoint {
        ResolvedNodeEndpoint {
            endpoint: NodeEndpoint::unix(path),
            endpoint_generation: generation,
        }
    }

    fn spawn_unix_acceptor(
        listener: UnixListener,
    ) -> (Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        use tokio::io::AsyncReadExt;

        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = accepted.clone();
        let handle = tokio::spawn(async move {
            while let Ok((mut stream, _addr)) = listener.accept().await {
                counter.fetch_add(1, Ordering::SeqCst);
                // Keep the transport open: tonic treats an
                // immediately-closed connection as a transport error.
                tokio::spawn(async move {
                    let mut buf = [0u8; 64];
                    while matches!(stream.read(&mut buf).await, Ok(n) if n > 0) {}
                });
            }
        });
        (accepted, handle)
    }

    async fn wait_for_accepts(accepted: &AtomicUsize, expected: usize) {
        for _ in 0..100 {
            if accepted.load(Ordering::SeqCst) >= expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!(
            "expected {expected} accepted connections, saw {}",
            accepted.load(Ordering::SeqCst)
        );
    }

    #[tokio::test]
    async fn two_generations_create_two_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("agent.sock");
        let listener = UnixListener::bind(&path).expect("bind unix listener");
        let (accepted, handle) = spawn_unix_acceptor(listener);
        let pool = NodeClientPool::new();

        pool.get_or_connect("node-1", &unix_endpoint(&path, 1))
            .await
            .expect("connect generation 1");
        wait_for_accepts(&accepted, 1).await;
        pool.get_or_connect("node-1", &unix_endpoint(&path, 2))
            .await
            .expect("connect generation 2");
        wait_for_accepts(&accepted, 2).await;

        assert_eq!(pool.clients.len(), 2);
        assert!(pool.clients.contains_key(&("node-1".to_string(), 1)));
        assert!(pool.clients.contains_key(&("node-1".to_string(), 2)));

        // A cached hit for either generation must not dial again.
        pool.get_or_connect("node-1", &unix_endpoint(&path, 1))
            .await
            .expect("cached generation 1");
        pool.get_or_connect("node-1", &unix_endpoint(&path, 2))
            .await
            .expect("cached generation 2");
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(accepted.load(Ordering::SeqCst), 2);
        handle.abort();
    }

    #[tokio::test]
    async fn stale_generation_cannot_overwrite_a_newer_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("agent.sock");
        let listener = UnixListener::bind(&path).expect("bind unix listener");
        let (accepted, handle) = spawn_unix_acceptor(listener);
        let pool = NodeClientPool::new();

        // Newer generation first, then a late stale call: both are retained
        // under their own key, and the newer entry is untouched.
        pool.get_or_connect("node-1", &unix_endpoint(&path, 7))
            .await
            .expect("connect generation 7");
        wait_for_accepts(&accepted, 1).await;
        pool.get_or_connect("node-1", &unix_endpoint(&path, 3))
            .await
            .expect("connect stale generation 3");
        wait_for_accepts(&accepted, 2).await;

        assert!(pool.clients.contains_key(&("node-1".to_string(), 7)));
        assert!(pool.clients.contains_key(&("node-1".to_string(), 3)));

        // The stale entry did not displace the newer one: a repeat call for
        // generation 7 is still a cache hit.
        pool.get_or_connect("node-1", &unix_endpoint(&path, 7))
            .await
            .expect("cached generation 7");
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(accepted.load(Ordering::SeqCst), 2);
        handle.abort();
    }

    #[tokio::test]
    async fn evict_clears_every_generation_for_the_node() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("agent.sock");
        let listener = UnixListener::bind(&path).expect("bind unix listener");
        let (accepted, handle) = spawn_unix_acceptor(listener);
        let pool = NodeClientPool::new();

        pool.get_or_connect("node-1", &unix_endpoint(&path, 1))
            .await
            .expect("generation 1");
        pool.get_or_connect("node-1", &unix_endpoint(&path, 2))
            .await
            .expect("generation 2");
        pool.get_or_connect("node-2", &unix_endpoint(&path, 1))
            .await
            .expect("other node");
        wait_for_accepts(&accepted, 3).await;

        pool.evict("node-1");
        assert_eq!(pool.clients.len(), 1);
        assert!(pool.clients.contains_key(&("node-2".to_string(), 1)));
        assert!(!pool.clients.contains_key(&("node-1".to_string(), 1)));
        assert!(!pool.clients.contains_key(&("node-1".to_string(), 2)));

        // The evicted generation dials again.
        pool.get_or_connect("node-1", &unix_endpoint(&path, 1))
            .await
            .expect("reconnect after evict");
        wait_for_accepts(&accepted, 4).await;
        handle.abort();
    }

    #[tokio::test]
    async fn ttl_still_expires_a_cached_channel() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("agent.sock");
        let listener = UnixListener::bind(&path).expect("bind unix listener");
        let (accepted, handle) = spawn_unix_acceptor(listener);
        let mut pool = NodeClientPool::new();
        pool.ttl = Duration::from_millis(40);

        pool.get_or_connect("node-1", &unix_endpoint(&path, 1))
            .await
            .expect("first connect");
        wait_for_accepts(&accepted, 1).await;
        tokio::time::sleep(Duration::from_millis(60)).await;
        pool.get_or_connect("node-1", &unix_endpoint(&path, 1))
            .await
            .expect("connect after ttl");
        wait_for_accepts(&accepted, 2).await;
        assert_eq!(pool.clients.len(), 1);
        handle.abort();
    }

    #[tokio::test]
    async fn tcp_endpoint_without_dispatch_tls_is_refused_not_downgraded() {
        let pool = NodeClientPool::new();
        let resolved = ResolvedNodeEndpoint {
            endpoint: NodeEndpoint::tcp("192.168.10.20", 9443, "node-1")
                .expect("valid tcp endpoint"),
            endpoint_generation: 4,
        };

        let err = match pool.get_or_connect("node-1", &resolved).await {
            Ok(_) => panic!("tcp without dispatch TLS must fail"),
            Err(err) => err,
        };
        let text = err.to_string();
        assert!(text.contains("[agent_transport.tls]"), "{text}");
        assert!(!text.contains("/run/chv"), "{text}");
        assert!(pool.clients.is_empty());
    }
}
