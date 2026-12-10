use crate::node_client::{node_identity_revoked, CircuitBreaker, NodeClient};
use crate::node_endpoint::ResolvedNodeEndpoint;
use chv_config::AgentTransportTlsConfig;
use chv_controlplane_store::CertificateRevocationRepository;
use chv_controlplane_types::NodeEndpoint;
use chv_errors::ChvError;
use dashmap::DashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// One cached dispatch channel and the identity it proved at connect time.
///
/// `presented_serial` is the node-server leaf serial captured during the TLS
/// handshake. It is re-checked against the denylist on **every** cache hit, so
/// a channel pooled before a revocation cannot be reused (ADR-029 §3).
#[derive(Clone)]
struct CachedClient {
    client: NodeClient,
    created_at: Instant,
    presented_serial: Option<String>,
}

#[derive(Clone)]
pub struct NodeClientPool {
    /// Keyed by `(node_id, endpoint_generation)` (ADR-029 §5): a channel
    /// learned under an older advertisement is never reused after rotation or
    /// an address change. Only the newest generation for a node is retained;
    /// installing a newer one evicts every older one.
    clients: DashMap<(String, i64), CachedClient>,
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
    /// Certificate denylist consulted for the node-server leaf presented over
    /// TCP: at connect and on every pooled reuse. Required whenever
    /// `dispatch_tls` is installed; its absence fails closed instead of
    /// connecting unchecked.
    revocation: Option<CertificateRevocationRepository>,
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
            revocation: None,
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

    /// Install the certificate denylist used to verify the node-server leaf
    /// the agent presents. Without it, a TCP dispatch refuses to connect
    /// rather than trusting an unchecked identity.
    pub fn with_certificate_revocations(
        mut self,
        revocation: Option<CertificateRevocationRepository>,
    ) -> Self {
        self.revocation = revocation;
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
            .remove_if(&key, |_, entry| entry.created_at.elapsed() >= self.ttl);

        // A cached channel is returned only after its recorded identity is
        // re-checked. This closes the window between a connect-time check and
        // a revocation that lands while the channel is pooled.
        if let Some(hit) = self.clients.get(&key) {
            let client = hit.client.clone();
            let presented_serial = hit.presented_serial.clone();
            drop(hit);

            if let Some(serial) = presented_serial {
                match self.revocation.as_ref() {
                    Some(revocation) => match revocation.get(&serial).await {
                        Ok(None) => {}
                        Ok(Some(revoked)) => {
                            self.evict(node_id);
                            return Err(node_identity_revoked(&revoked.node_id));
                        }
                        Err(e) => {
                            return Err(ChvError::Internal {
                                reason: format!(
                                    "cannot read the certificate denylist while re-checking the \
                                     pooled channel to node {node_id}; refusing reuse: {e}"
                                ),
                            });
                        }
                    },
                    None => {
                        return Err(ChvError::Internal {
                            reason: format!(
                                "node {node_id} has a pooled TCP channel but the pool has no \
                                 certificate denylist repository; refusing to reuse an \
                                 unchecked identity (ADR-029 §3)"
                            ),
                        });
                    }
                }
            }
            return Ok(client);
        }

        let breaker = self
            .breakers
            .entry(node_id.to_string())
            .or_insert_with(|| Arc::new(CircuitBreaker::new()))
            .clone();

        let client = match &resolved.endpoint {
            NodeEndpoint::Unix { path } => {
                // Unix dispatch is local and has no presented peer
                // certificate to denylist-check.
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
                let revocation =
                    self.revocation
                        .as_ref()
                        .ok_or_else(|| ChvError::InvalidArgument {
                            field: "agent_transport.tls".to_string(),
                            reason: format!(
                                "node {node_id} dispatches over tcp but no certificate \
                                 revocation repository is installed; refusing to connect \
                                 without checking the presented node-server leaf (ADR-029 §3)"
                            ),
                        })?;
                NodeClient::connect_tcp(
                    host,
                    *port,
                    server_name,
                    &tls.client_cert_path,
                    &tls.client_key_path,
                    &tls.ca_cert_path,
                    revocation,
                    breaker,
                    self.auth_token.as_deref(),
                )
                .await?
            }
        };

        let presented_serial = client.presented_server_serial().map(str::to_string);
        self.clients.insert(
            key,
            CachedClient {
                client,
                created_at: Instant::now(),
                presented_serial,
            },
        );
        // Only the newest generation for a node stays cached (the breaker is
        // still keyed by node_id). A late stale call must not displace the
        // newer generation it raced with.
        self.retain_newest_generation(node_id);

        self.clients
            .iter()
            .filter(|entry| entry.key().0 == node_id)
            .max_by_key(|entry| entry.key().1)
            .map(|entry| entry.client.clone())
            .ok_or_else(|| ChvError::Internal {
                reason: format!(
                    "node {node_id} connected but no cached channel survived generation \
                     selection; refusing an unpooled dispatch client"
                ),
            })
    }

    /// Drop every cached generation for a node (removal, tombstone, or any
    /// operator action that must not reuse a learned channel).
    pub fn evict(&self, node_id: &str) {
        self.clients.retain(|(id, _), _| id != node_id);
    }

    /// Keep only the highest generation for `node_id`: an address change or a
    /// certificate rotation replaces the channel instead of leaking the old
    /// one, and a stale generation that finishes connecting late removes
    /// itself rather than overwriting the newer entry.
    fn retain_newest_generation(&self, node_id: &str) {
        let newest = self
            .clients
            .iter()
            .filter(|entry| entry.key().0 == node_id)
            .map(|entry| entry.key().1)
            .max();
        if let Some(newest) = newest {
            self.clients
                .retain(|(id, generation), _| id != node_id || *generation == newest);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_controlplane_store::{test_util::TestDb, RevokeCertificateInput};
    use chv_controlplane_types::NodeEndpoint;
    use rustls::pki_types::pem::PemObject;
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
    async fn installing_a_newer_generation_leaves_exactly_one_entry_for_the_node() {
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

        assert_eq!(pool.clients.len(), 1, "only the newest generation stays");
        assert!(!pool.clients.contains_key(&("node-1".to_string(), 1)));
        assert!(pool.clients.contains_key(&("node-1".to_string(), 2)));

        // A cached hit for the retained generation must not dial again.
        pool.get_or_connect("node-1", &unix_endpoint(&path, 2))
            .await
            .expect("cached generation 2");
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(accepted.load(Ordering::SeqCst), 2);
        handle.abort();
    }

    #[tokio::test]
    async fn stale_generation_is_discarded_in_favour_of_the_newer_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("agent.sock");
        let listener = UnixListener::bind(&path).expect("bind unix listener");
        let (accepted, handle) = spawn_unix_acceptor(listener);
        let pool = NodeClientPool::new();

        // Newer generation first, then a late stale call: the stale entry is
        // not retained and the newer one is untouched.
        pool.get_or_connect("node-1", &unix_endpoint(&path, 7))
            .await
            .expect("connect generation 7");
        wait_for_accepts(&accepted, 1).await;
        pool.get_or_connect("node-1", &unix_endpoint(&path, 3))
            .await
            .expect("connect stale generation 3");
        wait_for_accepts(&accepted, 2).await;

        assert_eq!(pool.clients.len(), 1, "the stale generation is evicted");
        assert!(pool.clients.contains_key(&("node-1".to_string(), 7)));
        assert!(!pool.clients.contains_key(&("node-1".to_string(), 3)));

        // The stale entry did not displace the newer one: a repeat call for
        // generation 7 is still a cache hit and does not dial.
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
        assert_eq!(pool.clients.len(), 2, "one generation per node");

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

    #[tokio::test]
    async fn tcp_endpoint_without_a_revocation_repository_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pool =
            NodeClientPool::new().with_dispatch_tls(Some(Arc::new(AgentTransportTlsConfig {
                client_cert_path: dir.path().join("client.crt"),
                client_key_path: dir.path().join("client.key"),
                ca_cert_path: dir.path().join("node-ca.crt"),
            })));
        let resolved = ResolvedNodeEndpoint {
            endpoint: NodeEndpoint::tcp("192.168.10.20", 9443, "node-1")
                .expect("valid tcp endpoint"),
            endpoint_generation: 4,
        };

        let err = match pool.get_or_connect("node-1", &resolved).await {
            Ok(_) => panic!("tcp without a denylist must fail closed"),
            Err(err) => err,
        };
        let text = err.to_string();
        assert!(
            matches!(err, ChvError::InvalidArgument { .. }),
            "expected a configuration refusal, got {text}"
        );
        assert!(text.contains("revocation"), "{text}");
        assert!(!text.contains("/run/chv"), "{text}");
        assert!(pool.clients.is_empty());
    }

    // -----------------------------------------------------------------------
    // ADR-029 §3: the presented node-server leaf is denylist-checked at
    // connect and on every pooled reuse.
    // -----------------------------------------------------------------------

    struct TestCa {
        params: rcgen::CertificateParams,
        key: rcgen::KeyPair,
        cert_der: rustls::pki_types::CertificateDer<'static>,
        cert_pem: String,
    }

    impl TestCa {
        fn new(common_name: &str) -> Self {
            let key = rcgen::KeyPair::generate().expect("CA keypair");
            let mut params = rcgen::CertificateParams::default();
            params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
            params.key_usages = vec![
                rcgen::KeyUsagePurpose::KeyCertSign,
                rcgen::KeyUsagePurpose::CrlSign,
                rcgen::KeyUsagePurpose::DigitalSignature,
            ];
            params.distinguished_name = rcgen::DistinguishedName::new();
            params
                .distinguished_name
                .push(rcgen::DnType::CommonName, common_name);
            let cert = params.self_signed(&key).expect("CA certificate");
            let cert_der = rustls::pki_types::CertificateDer::from(cert.der().to_vec());
            let cert_pem = cert.pem();
            Self {
                params,
                key,
                cert_der,
                cert_pem,
            }
        }

        fn issue(&self, common_name: &str, server: bool) -> (String, String) {
            use rcgen::string::Ia5String;

            let key = rcgen::KeyPair::generate().expect("leaf keypair");
            let mut params = rcgen::CertificateParams::default();
            params.distinguished_name = rcgen::DistinguishedName::new();
            params
                .distinguished_name
                .push(rcgen::DnType::CommonName, common_name);
            params.is_ca = rcgen::IsCa::NoCa;
            params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
            params.extended_key_usages = vec![if server {
                rcgen::ExtendedKeyUsagePurpose::ServerAuth
            } else {
                rcgen::ExtendedKeyUsagePurpose::ClientAuth
            }];
            if server {
                params.subject_alt_names.push(rcgen::SanType::DnsName(
                    Ia5String::try_from(common_name).expect("DNS SAN"),
                ));
            }
            let issuer = rcgen::Issuer::from_params(&self.params, &self.key);
            let cert = params.signed_by(&key, &issuer).expect("leaf certificate");
            (cert.pem(), key.serialize_pem())
        }
    }

    struct TestPki {
        node_ca: TestCa,
        client_ca: TestCa,
        server_cert: String,
        server_key: String,
    }

    impl TestPki {
        fn new(node_id: &str) -> Self {
            static INSTALL: std::sync::Once = std::sync::Once::new();
            INSTALL.call_once(|| {
                #[allow(deprecated)]
                let _ = rustls::crypto::ring::default_provider().install_default();
            });
            let node_ca = TestCa::new("agent-node-ca");
            let client_ca = TestCa::new("control-plane-client-ca");
            let (server_cert, server_key) = node_ca.issue(node_id, true);
            Self {
                node_ca,
                client_ca,
                server_cert,
                server_key,
            }
        }

        fn client_identity(&self) -> (String, String) {
            self.client_ca.issue("chv-controlplane-client", false)
        }

        fn server_serial(&self) -> String {
            use rustls::pki_types::pem::PemObject;
            let der =
                rustls::pki_types::CertificateDer::from_pem_slice(self.server_cert.as_bytes())
                    .expect("server cert PEM");
            crate::peer_identity::parse_serial_from_der(der.as_ref())
                .expect("parse server serial")
                .expect("server cert carries a serial")
        }

        fn server_config(&self) -> rustls::ServerConfig {
            #[allow(deprecated)]
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let mut roots = rustls::RootCertStore::empty();
            roots
                .add(self.client_ca.cert_der.clone())
                .expect("trust the client CA");
            let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
                Arc::new(roots),
                provider.clone(),
            )
            .build()
            .expect("client verifier");
            let certs =
                rustls::pki_types::CertificateDer::pem_slice_iter(self.server_cert.as_bytes())
                    .collect::<Result<Vec<_>, _>>()
                    .expect("server cert PEM");
            let key = rustls::pki_types::PrivateKeyDer::from_pem_slice(self.server_key.as_bytes())
                .expect("server key PEM");
            let mut config = rustls::ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("protocol versions")
                .with_client_cert_verifier(verifier)
                .with_single_cert(certs, key)
                .expect("server TLS config");
            config.alpn_protocols.push(b"h2".to_vec());
            config
        }
    }

    async fn spawn_tcp_tls_acceptor(
        pki: &TestPki,
    ) -> (u16, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        use tokio::io::AsyncReadExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral TCP port");
        let port = listener.local_addr().expect("listener addr").port();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(pki.server_config()));
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = accepted.clone();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                counter.fetch_add(1, Ordering::SeqCst);
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(mut tls) = acceptor.accept(stream).await {
                        // Keep the transport open for the client's lifetime.
                        let mut buf = [0u8; 64];
                        while matches!(tls.read(&mut buf).await, Ok(n) if n > 0) {}
                    }
                });
            }
        });
        (port, accepted, handle)
    }

    fn write_pem(dir: &std::path::Path, name: &str, contents: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, contents).expect("write PEM file");
        path
    }

    struct TcpFixture {
        _db: TestDb,
        _dir: tempfile::TempDir,
        repo: CertificateRevocationRepository,
        tls: Arc<AgentTransportTlsConfig>,
        port: u16,
        accepted: Arc<AtomicUsize>,
        server: tokio::task::JoinHandle<()>,
        server_serial: String,
    }

    async fn tcp_fixture(node_id: &str) -> TcpFixture {
        let pki = TestPki::new(node_id);
        let (port, accepted, server) = spawn_tcp_tls_acceptor(&pki).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (client_cert_pem, client_key_pem) = pki.client_identity();
        let client_cert = write_pem(dir.path(), "client.crt", &client_cert_pem);
        let client_key = write_pem(dir.path(), "client.key", &client_key_pem);
        let ca_cert = write_pem(dir.path(), "node-ca.crt", &pki.node_ca.cert_pem);

        let db = TestDb::new().await;
        let repo = CertificateRevocationRepository::new(db.pool.clone());
        TcpFixture {
            _db: db,
            _dir: dir,
            repo,
            tls: Arc::new(AgentTransportTlsConfig {
                client_cert_path: client_cert,
                client_key_path: client_key,
                ca_cert_path: ca_cert,
            }),
            port,
            accepted,
            server,
            server_serial: pki.server_serial(),
        }
    }

    fn tcp_endpoint(port: u16, node_id: &str) -> ResolvedNodeEndpoint {
        // `NodeEndpoint::tcp` refuses loopback advertisements (production
        // semantics). These tests run the real rustls server on 127.0.0.1, so
        // build the endpoint directly and keep the node id as the TLS name.
        ResolvedNodeEndpoint {
            endpoint: NodeEndpoint::Tcp {
                host: "127.0.0.1".to_string(),
                port,
                server_name: node_id.to_string(),
            },
            endpoint_generation: 1,
        }
    }

    async fn revoke(repo: &CertificateRevocationRepository, serial: &str) {
        repo.revoke(&RevokeCertificateInput {
            certificate_serial: serial,
            node_id: "node-1",
            reason: "test revocation",
            revoked_by: Some("test"),
            revoked_at: None,
            expires_at: None,
        })
        .await
        .expect("revoke serial");
    }

    #[tokio::test]
    async fn a_denylisted_node_server_leaf_is_refused_at_connect() {
        let fx = tcp_fixture("node-1").await;
        revoke(&fx.repo, &fx.server_serial).await;
        let pool = NodeClientPool::new()
            .with_dispatch_tls(Some(fx.tls.clone()))
            .with_certificate_revocations(Some(fx.repo.clone()));

        let err = match pool
            .get_or_connect("node-1", &tcp_endpoint(fx.port, "node-1"))
            .await
        {
            Ok(_) => panic!("a denylisted presented leaf must be refused"),
            Err(err) => err,
        };
        let text = err.to_string();
        assert!(
            matches!(err, ChvError::AccessDenied { .. }),
            "expected the dispatch refusal class, got {text}"
        );
        assert!(text.contains("NODE_IDENTITY_REVOKED:"), "{text}");
        assert!(pool.clients.is_empty(), "nothing may be pooled");
        fx.server.abort();
    }

    #[tokio::test]
    async fn a_live_node_server_leaf_connects_and_pools() {
        let fx = tcp_fixture("node-1").await;
        let pool = NodeClientPool::new()
            .with_dispatch_tls(Some(fx.tls.clone()))
            .with_certificate_revocations(Some(fx.repo.clone()));

        let client = pool
            .get_or_connect("node-1", &tcp_endpoint(fx.port, "node-1"))
            .await
            .expect("mTLS connect with a non-denylisted node-server leaf");
        assert_eq!(
            client.presented_server_serial(),
            Some(fx.server_serial.as_str())
        );
        wait_for_accepts(&fx.accepted, 1).await;
        assert_eq!(pool.clients.len(), 1);

        // A second call is a cache hit: the recorded serial is re-checked and
        // no new connection is dialled.
        pool.get_or_connect("node-1", &tcp_endpoint(fx.port, "node-1"))
            .await
            .expect("reuse the pooled channel");
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(fx.accepted.load(Ordering::SeqCst), 1);
        fx.server.abort();
    }

    #[tokio::test]
    async fn a_pooled_channel_is_evicted_and_refused_after_its_serial_is_denylisted() {
        let fx = tcp_fixture("node-1").await;
        let pool = NodeClientPool::new()
            .with_dispatch_tls(Some(fx.tls.clone()))
            .with_certificate_revocations(Some(fx.repo.clone()));

        pool.get_or_connect("node-1", &tcp_endpoint(fx.port, "node-1"))
            .await
            .expect("initial connect");
        wait_for_accepts(&fx.accepted, 1).await;

        // Revocation lands after the channel is pooled: the next reuse must
        // not return it.
        revoke(&fx.repo, &fx.server_serial).await;
        let err = match pool
            .get_or_connect("node-1", &tcp_endpoint(fx.port, "node-1"))
            .await
        {
            Ok(_) => panic!("a pooled channel must not be reused after revocation"),
            Err(err) => err,
        };
        let text = err.to_string();
        assert!(text.contains("NODE_IDENTITY_REVOKED:"), "{text}");
        assert!(
            pool.clients.is_empty(),
            "the revoked generation must be evicted"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            fx.accepted.load(Ordering::SeqCst),
            1,
            "the revoked channel is refused without dialling again"
        );
        fx.server.abort();
    }

    #[tokio::test]
    async fn an_unreadable_denylist_fails_the_connect_closed() {
        let fx = tcp_fixture("node-1").await;
        // A pool without migrations has no `node_certificate_revocations`
        // table, so every `get` is a store error. The connect must fail, not
        // treat the serial as acceptable.
        let broken_pool = sqlx::SqlitePool::connect("sqlite::memory:")
            .await
            .expect("in-memory pool");
        let broken = CertificateRevocationRepository::new(broken_pool);
        let pool = NodeClientPool::new()
            .with_dispatch_tls(Some(fx.tls.clone()))
            .with_certificate_revocations(Some(broken));

        let err = match pool
            .get_or_connect("node-1", &tcp_endpoint(fx.port, "node-1"))
            .await
        {
            Ok(_) => panic!("an unreadable denylist must refuse the connection"),
            Err(err) => err,
        };
        let text = err.to_string();
        assert!(
            matches!(err, ChvError::Internal { .. }),
            "expected a fail-closed internal error, got {text}"
        );
        assert!(text.contains("denylist"), "{text}");
        assert!(pool.clients.is_empty());
        fx.server.abort();
    }
}
