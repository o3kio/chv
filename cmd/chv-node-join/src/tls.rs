//! Control-plane HTTPS target parsing and pinned/provisional rustls connectors.
//!
//! The provisional verifier is used only to call the public, secret-free
//! `GetEnrollmentTrust` RPC; its response CA is compared to an out-of-band
//! SHA-256 fingerprint and the connection is then replaced with a standard
//! hostname- and chain-verified channel pinned to that CA. A join token is
//! never sent over the provisional channel.

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, Error as RustlsError, SignatureScheme};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub struct ControlPlaneTarget {
    pub url: String,
    pub authority: String,
    pub host: String,
    pub port: u16,
    pub server_name: ServerName<'static>,
}

impl std::fmt::Debug for ControlPlaneTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlPlaneTarget")
            .field("url", &self.url)
            .field("authority", &self.authority)
            .field("port", &self.port)
            .finish()
    }
}

pub fn parse_control_plane_target(raw: &str) -> Result<ControlPlaneTarget, String> {
    let normalized = crate::validate::validate_https_url(raw)?;
    let parsed =
        url::Url::parse(&normalized).map_err(|_| "invalid control-plane URL".to_string())?;
    let port = parsed.port().unwrap_or(443);
    let host = parsed
        .host()
        .ok_or_else(|| "control-plane URL must include a host".to_string())?;
    let (connect_host, authority_host, server_name) = match host {
        url::Host::Domain(domain) => {
            if domain.trim().is_empty() {
                return Err("control-plane URL host must not be empty".into());
            }
            let server_name = ServerName::try_from(domain.to_string())
                .map_err(|_| "control-plane URL host is not a valid TLS server name".to_string())?;
            (domain.to_string(), domain.to_string(), server_name)
        }
        url::Host::Ipv4(ip) => {
            let addr = IpAddr::V4(ip);
            (
                ip.to_string(),
                ip.to_string(),
                ServerName::IpAddress(addr.into()),
            )
        }
        url::Host::Ipv6(ip) => {
            let addr = IpAddr::V6(ip);
            (
                ip.to_string(),
                format!("[{ip}]"),
                ServerName::IpAddress(addr.into()),
            )
        }
    };
    let authority = format!("{authority_host}:{port}");
    Ok(ControlPlaneTarget {
        url: normalized,
        authority,
        host: connect_host,
        port,
        server_name,
    })
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    Arc::new(provider)
}

pub fn pinned_client_config(ca_ders: &[Vec<u8>]) -> Result<Arc<rustls::ClientConfig>, String> {
    let mut roots = rustls::RootCertStore::empty();
    for der in ca_ders {
        roots
            .add(CertificateDer::from(der.clone()))
            .map_err(|_| "control-plane server CA cannot be trusted as a TLS root".to_string())?;
    }
    if roots.is_empty() {
        return Err("control-plane server CA trust anchor set is empty".into());
    }
    let mut config = rustls::ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|_| "cannot enable default TLS protocol versions".to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec()];
    Ok(Arc::new(config))
}

#[derive(Debug)]
struct AcceptAnyServerCertificate {
    algorithms: rustls::crypto::WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for AcceptAnyServerCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

pub fn provisional_client_config() -> Result<Arc<rustls::ClientConfig>, String> {
    let crypto_provider = provider();
    let verifier = AcceptAnyServerCertificate {
        algorithms: crypto_provider.signature_verification_algorithms,
    };
    let mut config = rustls::ClientConfig::builder_with_provider(crypto_provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| "cannot enable default TLS protocol versions".to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec()];
    Ok(Arc::new(config))
}

pub async fn connect_tonic_channel(
    target: &ControlPlaneTarget,
    config: Arc<rustls::ClientConfig>,
) -> Result<Channel, String> {
    let endpoint = Endpoint::try_from(format!("http://{}", target.authority))
        .map_err(|_| "invalid control-plane gRPC endpoint".to_string())?
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(Duration::from_secs(60));
    let host = target.host.clone();
    let port = target.port;
    let server_name = target.server_name.clone();
    let connector = service_fn(move |_: Uri| {
        let host = host.clone();
        let server_name = server_name.clone();
        let config = config.clone();
        async move {
            let tcp = timeout(CONNECT_TIMEOUT, TcpStream::connect((host.as_str(), port)))
                .await
                .map_err(|_| {
                    std::io::Error::new(std::io::ErrorKind::TimedOut, "tcp connect timed out")
                })?
                .map_err(|e| std::io::Error::new(e.kind(), format!("tcp connect failed: {e}")))?;
            let stream = timeout(
                HANDSHAKE_TIMEOUT,
                TlsConnector::from(config).connect(server_name, tcp),
            )
            .await
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::TimedOut, "TLS handshake timed out")
            })?
            .map_err(|e| std::io::Error::other(format!("TLS handshake failed: {e}")))?;
            Ok::<_, std::io::Error>(hyper_util::rt::tokio::TokioIo::new(stream))
        }
    });
    endpoint
        .connect_with_connector(connector)
        .await
        .map_err(|e| format!("cannot connect to control plane over verified TLS: {e}"))
}

pub async fn verify_control_plane_tls(
    target: &ControlPlaneTarget,
    ca_ders: &[Vec<u8>],
) -> Result<(), String> {
    let config = pinned_client_config(ca_ders)?;
    let tcp = timeout(
        CONNECT_TIMEOUT,
        TcpStream::connect((target.host.as_str(), target.port)),
    )
    .await
    .map_err(|_| "control-plane TLS connection timed out".to_string())?
    .map_err(|e| format!("cannot connect to control plane: {e}"))?;
    timeout(
        HANDSHAKE_TIMEOUT,
        TlsConnector::from(config).connect(target.server_name.clone(), tcp),
    )
    .await
    .map_err(|_| "control-plane TLS handshake timed out".to_string())?
    .map_err(|_| {
        "control-plane TLS identity verification failed (certificate chain, SAN, EKU, or time)"
            .to_string()
    })?;
    Ok(())
}
