use reqwest::Client;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::CertificateDer;
use serde_json::Value;
use std::fmt;
use std::sync::Arc;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

/// The WebSocket stream type used by the interactive serial console.
pub type ConsoleWebSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// The non-empty `x-csrf-token` marker the BFF's CSRF gate requires on
/// multipart requests (#496/#531; sent by [`BffClient::post_multipart`]
/// — see that method's doc comment for why a constant, not a secret).
const MULTIPART_CSRF_MARKER: &str = "chvctl";

#[derive(Debug)]
pub enum CliError {
    Http(String),
    Api {
        status: u16,
        message: String,
    },
    Parse(String),
    Io(String),
    /// A watched task reached a non-successful terminal status or the
    /// watch timed out (#372 DP6) — the API call itself succeeded.
    Task(String),
    /// A client-side usage/contract rejection that never reaches the
    /// server (e.g. the fail-closed live-migration gate, #656).
    Usage(String),
    /// The control plane speaks a different major HTTP API schema than
    /// this chvctl build (#856). Overridable with
    /// `--allow-version-mismatch`.
    VersionMismatch(String),
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CliError::Http(msg) => write!(f, "HTTP error: {msg}"),
            CliError::Api { status, message } => {
                write!(f, "API error (HTTP {status}): {message}")
            }
            CliError::Parse(msg) => write!(f, "Parse error: {msg}"),
            CliError::Io(msg) => write!(f, "I/O error: {msg}"),
            CliError::Task(msg) => write!(f, "Task error: {msg}"),
            CliError::Usage(msg) => write!(f, "Usage error: {msg}"),
            CliError::VersionMismatch(msg) => write!(f, "Version mismatch: {msg}"),
        }
    }
}

impl std::error::Error for CliError {}

pub struct BffClient {
    base_url: String,
    token: Option<String>,
    http: Client,
    /// Rustls configuration for `wss://` console connections when a custom
    /// `--ca-cert` was supplied. `None` uses the compiled-in webpki roots.
    ws_tls_config: Option<Arc<rustls::ClientConfig>>,
}

impl BffClient {
    /// Construct a client using the platform/compiled-in TLS roots.
    pub fn new(base_url: String, token: Option<String>) -> Self {
        #[allow(
            clippy::expect_used,
            reason = "the infallible default client is used by library callers/tests; the CLI uses with_ca_cert and surfaces startup errors"
        )]
        let http = Client::builder()
            .build()
            .expect("failed to build HTTP client");

        Self {
            base_url,
            token,
            http,
            ws_tls_config: None,
        }
    }

    /// Construct a client with an optional additional PEM CA bundle
    /// (`--ca-cert` / `CHVCTL_CA_CERT`). The custom roots supplement the
    /// compiled-in roots; a missing, empty, or malformed bundle is a startup
    /// error instead of a silently ignored flag.
    pub fn with_ca_cert(
        base_url: String,
        token: Option<String>,
        ca_cert: Option<&std::path::Path>,
    ) -> Result<Self, CliError> {
        let mut builder = Client::builder();
        let mut ws_tls_config = None;
        if let Some(path) = ca_cert {
            let pem = std::fs::read(path).map_err(|e| {
                CliError::Io(format!(
                    "failed to read CA certificate {}: {e}",
                    path.display()
                ))
            })?;
            let certs = reqwest::Certificate::from_pem_bundle(&pem).map_err(|e| {
                CliError::Usage(format!("invalid CA certificate {}: {e}", path.display()))
            })?;
            if certs.is_empty() {
                return Err(CliError::Usage(format!(
                    "CA certificate {} contains no PEM certificates",
                    path.display()
                )));
            }
            for cert in certs {
                builder = builder.add_root_certificate(cert);
            }
            ws_tls_config = Some(Arc::new(build_ws_tls_config(&pem, path)?));
        }
        let http = builder
            .build()
            .map_err(|e| CliError::Http(format!("failed to build HTTP client: {e}")))?;
        Ok(Self {
            base_url,
            token,
            http,
            ws_tls_config,
        })
    }

    /// The configured BFF base URL, for resolving relative console URLs.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Resolve the console URL returned by `GET /v1/vms/:id/console-url`
    /// against the configured BFF base URL. Absolute `ws://`/`wss://` URLs
    /// pass through; a relative proxied path is combined with the BFF base
    /// with the HTTP scheme converted to its WebSocket equivalent.
    pub fn resolve_console_url(&self, url: &str) -> Result<String, CliError> {
        resolve_console_url(&self.base_url, url)
    }

    /// Open the agent console WebSocket. The short-lived console ticket is
    /// sent only as the `Sec-WebSocket-Protocol` value (never in the URL), as
    /// required by the agent console server (#660).
    pub async fn connect_console_websocket(
        &self,
        url: &str,
        token: &str,
    ) -> Result<ConsoleWebSocket, CliError> {
        let mut request = url
            .into_client_request()
            .map_err(|e| CliError::Usage(format!("invalid console WebSocket URL {url:?}: {e}")))?;
        let protocol = HeaderValue::from_str(token).map_err(|e| {
            CliError::Usage(format!(
                "console token cannot be a WebSocket subprotocol: {e}"
            ))
        })?;
        request
            .headers_mut()
            .insert("Sec-WebSocket-Protocol", protocol);
        let connector = self.ws_tls_config.clone().map(Connector::Rustls);
        let (stream, response) =
            tokio_tungstenite::connect_async_tls_with_config(request, None, false, connector)
                .await
                .map_err(|e| {
                    CliError::Http(format!(
                        "failed to connect console WebSocket at {url} (is the VM running and the \
                 node agent reachable?): {e}"
                    ))
                })?;
        if let Some(negotiated) = response.headers().get("Sec-WebSocket-Protocol") {
            let negotiated = negotiated.to_str().map_err(|e| {
                CliError::Http(format!(
                    "console WebSocket server returned an invalid subprotocol header: {e}"
                ))
            })?;
            if negotiated
                .split(',')
                .map(str::trim)
                .all(|candidate| candidate != token)
            {
                return Err(CliError::Http(format!(
                    "console WebSocket server negotiated unexpected subprotocol {negotiated:?}"
                )));
            }
        }
        Ok(stream)
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    fn apply_auth(&self, builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(ref token) = self.token {
            builder.header("Authorization", format!("Bearer {token}"))
        } else {
            builder
        }
    }

    async fn handle_response(&self, resp: reqwest::Response) -> Result<Value, CliError> {
        let status = resp.status().as_u16();
        let body = resp
            .text()
            .await
            .map_err(|e| CliError::Http(e.to_string()))?;

        if status >= 400 {
            // BFF errors carry `{ "message": ..., "code": ... }`; older
            // callers/proxies may carry `error`. Surface the human message
            // verbatim while keeping the typed code visible (the contract
            // rows distinguish typed refusals such as VLAN_CONFLICT), falling
            // back to the response body for non-JSON errors.
            let message = match serde_json::from_str::<Value>(&body) {
                Ok(value) => match (
                    value
                        .get("message")
                        .or_else(|| value.get("error"))
                        .and_then(Value::as_str),
                    value.get("code").and_then(Value::as_str),
                ) {
                    (Some(text), Some(code)) if !text.contains(code) => {
                        format!("{text} (code: {code})")
                    }
                    (Some(text), _) => text.to_string(),
                    (None, _) => body,
                },
                Err(_) => body,
            };
            return Err(CliError::Api { status, message });
        }

        if body.is_empty() {
            return Ok(Value::Null);
        }

        serde_json::from_str(&body).map_err(|e| CliError::Parse(e.to_string()))
    }

    pub async fn get(&self, path: &str) -> Result<Value, CliError> {
        let req = self.http.get(self.url(path));
        let req = self.apply_auth(req);
        let resp = req
            .send()
            .await
            .map_err(|e| CliError::Http(e.to_string()))?;
        self.handle_response(resp).await
    }

    /// GET with a per-request timeout, used by the build handshake (#856)
    /// so an unreachable server cannot stall every command.
    pub async fn get_with_timeout(
        &self,
        path: &str,
        timeout: std::time::Duration,
    ) -> Result<Value, CliError> {
        let req = self.http.get(self.url(path)).timeout(timeout);
        let req = self.apply_auth(req);
        let resp = req
            .send()
            .await
            .map_err(|e| CliError::Http(e.to_string()))?;
        self.handle_response(resp).await
    }

    pub async fn post(&self, path: &str, body: &Value) -> Result<Value, CliError> {
        let req = self.http.post(self.url(path)).json(body);
        let req = self.apply_auth(req);
        let resp = req
            .send()
            .await
            .map_err(|e| CliError::Http(e.to_string()))?;
        self.handle_response(resp).await
    }

    pub async fn delete(&self, path: &str) -> Result<Value, CliError> {
        let req = self.http.delete(self.url(path));
        let req = self.apply_auth(req);
        let resp = req
            .send()
            .await
            .map_err(|e| CliError::Http(e.to_string()))?;
        self.handle_response(resp).await
    }

    /// POST a multipart form (`name` text field + `file` binary field)
    /// to the BFF — the `POST /v1/vms/import` contract (#532).
    ///
    /// # The CSRF marker (a discovery, disclosed)
    ///
    /// This is chvctl's FIRST multipart request, and multipart is the
    /// one content type the BFF's CSRF gate does not admit on shape
    /// alone: `application/json` is un-forgeable cross-site (an HTML
    /// form's enctype can never produce it), but multipart IS
    /// form-native, so the gate (#496/#531) requires a non-empty
    /// `x-csrf-token` header on it — 403 `CSRF_REJECTED` without one.
    ///
    /// No CSRF mechanism existed anywhere in chvctl's client before
    /// this method: every existing mutation goes through [`post`],
    /// whose JSON content type is itself the admissible shape, so no
    /// header was ever needed. There is also no token model to mirror:
    /// the tree has no CSRF token issuance or verification (the
    /// `x-csrf-token` name appears only in the BFF's CORS allow-list,
    /// and the UI's `bffFetch` — also always-JSON — sends no such
    /// header either). The gate is presence-based by design: it never
    /// reads the value, so the marker here is a fixed non-empty
    /// constant, not a secret. If a token model is ever introduced,
    /// this is the single send-site to adopt it.
    ///
    /// The marker's soundness leans on one invariant elsewhere: the
    /// CORS layer (`build_cors_layer`) allows the header for exactly
    /// the single configured origin — never a wildcard, never a
    /// reflected one. If the CORS layer ever starts reflecting
    /// origins, this marker and the #496/#531 gate stop meaning
    /// anything (any cross-site fetch could preflight through).
    pub async fn post_multipart(
        &self,
        path: &str,
        name: &str,
        file_name: &str,
        file_bytes: Vec<u8>,
    ) -> Result<Value, CliError> {
        #[allow(
            clippy::expect_used,
            reason = "application/octet-stream is a valid static MIME type"
        )]
        let file_part = reqwest::multipart::Part::bytes(file_bytes)
            .file_name(file_name.to_string())
            .mime_str("application/octet-stream")
            .expect("static mime type");
        let form = reqwest::multipart::Form::new()
            .text("name", name.to_string())
            .part("file", file_part);

        let req = self.http.post(self.url(path));
        let req = self.apply_auth(req);
        let req = req.header("x-csrf-token", MULTIPART_CSRF_MARKER);
        let resp = req
            .multipart(form)
            .send()
            .await
            .map_err(|e| CliError::Http(e.to_string()))?;
        self.handle_response(resp).await
    }
}

/// Build the rustls client configuration for console WebSockets. The custom
/// CA bundle supplements the compiled-in webpki roots (the same trust model
/// as the HTTP client's `--ca-cert` handling).
fn build_ws_tls_config(
    pem: &[u8],
    path: &std::path::Path,
) -> Result<rustls::ClientConfig, CliError> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let mut custom_count = 0usize;
    for cert in CertificateDer::pem_slice_iter(pem) {
        let cert = cert.map_err(|e| {
            CliError::Usage(format!("invalid CA certificate {}: {e}", path.display()))
        })?;
        roots.add(cert).map_err(|e| {
            CliError::Usage(format!("invalid CA certificate {}: {e}", path.display()))
        })?;
        custom_count += 1;
    }
    if custom_count == 0 {
        return Err(CliError::Usage(format!(
            "CA certificate {} contains no PEM certificates",
            path.display()
        )));
    }
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| {
            CliError::Usage(format!(
                "failed to configure TLS protocol versions for console WebSocket: {e}"
            ))
        })
        .map(|builder| builder.with_root_certificates(roots).with_no_client_auth())
}

/// Resolve a console URL against the BFF base URL. The ticket never enters
/// the URL; this only handles the route path.
pub(crate) fn resolve_console_url(base_url: &str, url: &str) -> Result<String, CliError> {
    if url.starts_with("ws://") || url.starts_with("wss://") {
        return Ok(url.to_string());
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        let (scheme, rest) = url
            .split_once("://")
            .ok_or_else(|| CliError::Usage(format!("invalid console URL {url:?}")))?;
        let ws_scheme = match scheme.to_ascii_lowercase().as_str() {
            "http" => "ws",
            "https" => "wss",
            _ => {
                return Err(CliError::Usage(format!(
                    "invalid console URL scheme in {url:?}"
                )))
            }
        };
        return Ok(format!("{ws_scheme}://{rest}"));
    }
    let path = url.strip_prefix('/').ok_or_else(|| {
        CliError::Usage(format!(
            "console URL {url:?} is not an absolute ws(s):// URL or a root-relative path"
        ))
    })?;
    let base = base_url.trim_end_matches('/');
    let (scheme, rest) = base.split_once("://").ok_or_else(|| {
        CliError::Usage(format!(
            "configured server URL {base_url:?} is not an absolute URL"
        ))
    })?;
    let ws_scheme = match scheme.to_ascii_lowercase().as_str() {
        "http" | "ws" => "ws",
        "https" | "wss" => "wss",
        other => {
            return Err(CliError::Usage(format!(
                "configured server URL {base_url:?} has unsupported scheme {other:?}"
            )))
        }
    };
    Ok(format!("{ws_scheme}://{rest}/{path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Self-signed test certificate generated solely for parser/TLS-builder
    // tests; it is never used to trust a real server.
    const TEST_CERT_PEM: &str = r#"-----BEGIN CERTIFICATE-----
MIIDEzCCAfugAwIBAgIUC4BUhlY08Efvgz5oIurlGNbx1ncwDQYJKoZIhvcNAQEL
BQAwGTEXMBUGA1UEAwwOY2h2Y3RsLXRlc3QtY2EwHhcNMjYxMjIyMjAwNjAyWhcN
MzYxMjE5MjAwNjAyWjAZMRcwFQYDVQQDDA5jaHZjdGwtdGVzdC1jYTCCASIwDQYJ
KoZIhvcNAQEBBQADggEPADCCAQoCggEBALeq/uJcbivhHAtuNr2fNy65y+2EyMBb
GylSstd5JcSsRfHv77ZX+JSFAmFlcBdXIgeGZj604Ibn/5YXEk05ljAs/fkKDdKP
mV/AVwHZD4XoNVk1pV64PHeiG71xkNyGTfqyAazal9i40bPgyAuHPn3qRy4bNwfg
CfPwoZzPR45HkZeH1P2oAoMR9fnVkgPwxHkIsZkk4an+6a4S7pTIqPvqd9DM8doe
auBPiOVlenw6tRVLT99vTAoaOMWYIU0z8ddLxNsC08ZpKNOYIEjlDbRVDQuNJpRT
S31+19KKX8E21AqTXR4hdKcoxzcicwwFIEjMwkxkAWPki2J3kamzRi8CAwEAAaNT
MFEwHQYDVR0OBBYEFELf8eEykif/PncKyD0Kd02YVpwlMB8GA1UdIwQYMBaAFELf
8eEykif/PncKyD0Kd02YVpwlMA8GA1UdEwEB/wQFMAMBAf8wDQYJKoZIhvcNAQEL
BQADggEBAJz6oqY6m1N3MhzsW0VjC5B9xCaGBOBIOivNHXrE1wLxsb2TM0v6yQiG
P9pukOftHgooRJEOUQ55CelDQtMXwcW8QQE2ot8VO8LJlFIqIBxumHwp6R4zrfbh
mjDvSRJyrFJ6Z0KVPZFmXZ7emBRKpAoL4zukvtOWAfn4g7ndNl66DRnyafZgxlDo
COA00AY+bNR32xLFOUqTFiHSMaihkZWce0pWr9TC6bK4tIDN6WGKKi5P2PLTzmIY
GISnB3kW8d+ZPQUSOHvN8kHFDLSZst+tRuLYiatQSIxkmAj4frYp78f0TthPDmor
vDaQcZNSSQsg+/fPzIUgEfulgzV6qMI=
-----END CERTIFICATE-----
"#;

    #[test]
    fn no_ca_cert_uses_default_client() {
        BffClient::with_ca_cert("http://127.0.0.1:1".into(), None, None)
            .expect("default client builds");
    }

    #[test]
    fn missing_ca_cert_is_a_loud_io_error() {
        let path = std::path::Path::new("/nonexistent/chvctl/ca.pem");
        let err = BffClient::with_ca_cert("https://example.invalid".into(), None, Some(path))
            .err()
            .expect("missing CA file fails");
        assert!(err.to_string().contains("failed to read CA certificate"));
        assert!(err.to_string().contains("/nonexistent/chvctl/ca.pem"));
    }

    #[test]
    fn malformed_ca_bundle_is_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("ca.pem");
        std::fs::write(
            &path,
            b"-----BEGIN CERTIFICATE-----\nnot-valid-base64\n-----END CERTIFICATE-----\n",
        )
        .expect("write");
        let err = BffClient::with_ca_cert("https://example.invalid".into(), None, Some(&path))
            .err()
            .expect("malformed CA file fails");
        assert!(err.to_string().contains("invalid CA certificate"), "{err}");
    }

    #[test]
    fn empty_ca_bundle_is_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("empty.pem");
        std::fs::write(&path, b"").expect("write");
        let err = BffClient::with_ca_cert("https://example.invalid".into(), None, Some(&path))
            .err()
            .expect("empty CA file fails");
        assert!(
            err.to_string().contains("contains no PEM certificates"),
            "{err}"
        );
    }

    #[test]
    fn valid_pem_ca_bundle_is_accepted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("ca.pem");
        std::fs::write(&path, TEST_CERT_PEM).expect("write");
        BffClient::with_ca_cert("https://example.invalid".into(), None, Some(&path))
            .expect("valid PEM CA bundle builds a client");
    }

    /// End-to-end loopback TLS handshake: a leaf certificate signed by a
    /// throwaway CA is rejected by the default client but accepted once the
    /// CA PEM is supplied through `with_ca_cert` (the `--ca-cert` /
    /// `CHVCTL_CA_CERT` path).
    #[tokio::test]
    async fn custom_ca_loopback_tls_handshake_succeeds() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_rustls::rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
        use tokio_rustls::rustls::ServerConfig;
        use tokio_rustls::TlsAcceptor;

        #[allow(deprecated)]
        let _ = tokio_rustls::rustls::crypto::ring::default_provider().install_default();

        let ca_key = rcgen::KeyPair::generate().expect("CA key");
        let mut ca_params = rcgen::CertificateParams::default();
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![
            rcgen::KeyUsagePurpose::KeyCertSign,
            rcgen::KeyUsagePurpose::CrlSign,
        ];
        ca_params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "chvctl-loopback-ca");
        let ca_cert = ca_params.self_signed(&ca_key).expect("self-signed CA");

        let leaf_key = rcgen::KeyPair::generate().expect("leaf key");
        let mut leaf_params = rcgen::CertificateParams::default();
        leaf_params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "127.0.0.1");
        leaf_params.is_ca = rcgen::IsCa::NoCa;
        leaf_params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
        leaf_params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        leaf_params
            .subject_alt_names
            .push(rcgen::SanType::IpAddress(
                std::net::Ipv4Addr::LOCALHOST.into(),
            ));
        let issuer = rcgen::Issuer::from_params(&ca_params, &ca_key);
        let leaf_cert = leaf_params
            .signed_by(&leaf_key, &issuer)
            .expect("signed leaf cert");

        let cert_der: CertificateDer<'static> = leaf_cert.der().clone();
        let key_der = PrivatePkcs8KeyDer::from(leaf_key.serialize_der());
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("protocol versions")
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der.into())
            .expect("server TLS config");
        let acceptor = TlsAcceptor::from(std::sync::Arc::new(server));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback listener");
        let addr = listener.local_addr().expect("loopback addr");
        let handle = tokio::spawn(async move {
            for _ in 0..2 {
                let (stream, _) = listener.accept().await.expect("accept connection");
                let mut tls = match acceptor.accept(stream).await {
                    Ok(tls) => tls,
                    // The untrusted default client aborts the handshake with
                    // an alert; nothing more to serve for that connection.
                    Err(_) => continue,
                };
                let mut buf = [0u8; 2048];
                let n = tls.read(&mut buf).await.expect("read request");
                let request = String::from_utf8_lossy(&buf[..n]);
                assert!(request.starts_with("GET /probe "), "{request}");
                let body = "{\"status\":\"ok\"}";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                tls.write_all(response.as_bytes())
                    .await
                    .expect("write response");
                tls.shutdown().await.expect("close TLS stream");
            }
        });

        let dir = tempfile::tempdir().expect("tempdir");
        let ca_path = dir.path().join("ca.pem");
        std::fs::write(&ca_path, ca_cert.pem()).expect("write CA PEM");
        let url = format!("https://127.0.0.1:{}", addr.port());

        let trusted = BffClient::with_ca_cert(url.clone(), None, Some(&ca_path))
            .expect("client with custom CA");
        let value = trusted
            .get("/probe")
            .await
            .expect("custom CA must verify the loopback server");
        assert_eq!(value, serde_json::json!({"status": "ok"}));

        let untrusted = BffClient::new(url, None);
        let error = untrusted
            .get("/probe")
            .await
            .expect_err("self-signed CA must not be trusted by default");
        assert!(matches!(error, CliError::Http(_)), "{error:?}");
        handle.await.expect("loopback server task");
    }
}
