//! Control-plane client identity enforcement for the agent's TCP listener.
//!
//! The agent's TCP listener is mTLS-only and trusts **only** the control-plane
//! client CA. A valid client certificate from that CA is still not enough: the
//! certificate's CN must equal the configured control-plane client identity
//! (`[agent.grpc].allowed_client_identity`, default
//! `chv-controlplane-client`). This binds the TCP hop to a control-plane
//! workload identity rather than "any certificate the CA ever issued"
//! (ADR-029 §3).
//!
//! The interceptor fails closed — `Unauthenticated` — when the request has no
//! [`TlsConnectInfo`], no peer certificate, an unparseable certificate, a
//! missing CN, or a CN mismatch. Certificate bytes are never logged.

use std::sync::Arc;
use tonic::transport::server::{TcpConnectInfo, TlsConnectInfo};
use tonic::{Request, Status};
use tracing::warn;

/// Fixed client-visible rejection. Keep it free of peer-controlled detail.
const REJECTED: &str = "control-plane client identity not accepted";

/// Internal reason a peer identity could not be accepted. Used for tests and
/// for a bounded, non-secret log line; never returned to the peer verbatim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdentityRejection {
    MissingTlsInfo,
    MissingClientCertificate,
    InvalidCertificate,
    MissingCommonName,
    IdentityMismatch,
}

impl std::fmt::Display for IdentityRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::MissingTlsInfo => "request has no TLS connection info",
            Self::MissingClientCertificate => "request has no peer certificate",
            Self::InvalidCertificate => "peer certificate is not valid DER",
            Self::MissingCommonName => "peer certificate has no common name",
            Self::IdentityMismatch => "peer certificate common name does not match",
        })
    }
}

/// Tonic interceptor that requires the mTLS peer leaf certificate's CN to be
/// the configured control-plane client identity.
#[derive(Clone)]
pub struct ControlPlaneIdentity {
    allowed_client_identity: Arc<str>,
}

impl ControlPlaneIdentity {
    /// Build the interceptor. Config validation rejects an empty identity
    /// before startup; this constructor still stores exactly what it is given
    /// and compares by exact byte equality.
    pub fn new(allowed_client_identity: impl Into<String>) -> Self {
        Self {
            allowed_client_identity: Arc::from(allowed_client_identity.into()),
        }
    }
}

impl tonic::service::Interceptor for ControlPlaneIdentity {
    #[allow(clippy::result_large_err)] // tonic::Status is the required interceptor error type.
    fn call(&mut self, req: Request<()>) -> Result<Request<()>, Status> {
        match verify_peer_identity(req.extensions(), &self.allowed_client_identity) {
            Ok(()) => Ok(req),
            Err(reason) => {
                warn!(
                    reason = %reason,
                    "agent rejected a TCP peer that is not the allowed control-plane client"
                );
                Err(Status::unauthenticated(REJECTED))
            }
        }
    }
}

/// Extract the peer leaf certificate from [`TlsConnectInfo`] and require its
/// CN to equal `allowed_client_identity`.
pub(crate) fn verify_peer_identity(
    extensions: &tonic::Extensions,
    allowed_client_identity: &str,
) -> Result<(), IdentityRejection> {
    let tls_info = extensions
        .get::<TlsConnectInfo<TcpConnectInfo>>()
        .ok_or(IdentityRejection::MissingTlsInfo)?;
    let certs = tls_info
        .peer_certs()
        .ok_or(IdentityRejection::MissingClientCertificate)?;
    let leaf = certs
        .first()
        .ok_or(IdentityRejection::MissingClientCertificate)?;
    verify_client_der(leaf.as_ref(), allowed_client_identity)
}

/// Parse a DER certificate once and compare its subject CN to the allowed
/// control-plane identity. Split out so the decision is testable without a
/// real TLS stream (`TlsConnectInfo` has no public constructor).
pub(crate) fn verify_client_der(
    der: &[u8],
    allowed_client_identity: &str,
) -> Result<(), IdentityRejection> {
    use x509_parser::prelude::*;

    let (_, cert) =
        X509Certificate::from_der(der).map_err(|_| IdentityRejection::InvalidCertificate)?;
    let common_name = cert
        .subject()
        .iter_common_name()
        .next()
        .and_then(|cn| cn.as_str().ok())
        .filter(|cn| !cn.is_empty())
        .ok_or(IdentityRejection::MissingCommonName)?;

    if common_name == allowed_client_identity {
        Ok(())
    } else {
        Err(IdentityRejection::IdentityMismatch)
    }
}

// NOTE: an empty subject CN and a certificate whose CN is not printable UTF-8
// both collapse to `MissingCommonName`; either way the peer is refused.

#[cfg(test)]
mod tests {
    use super::*;
    use tonic::service::Interceptor as _;

    fn leaf_der(common_name: Option<&str>) -> Vec<u8> {
        let key = rcgen::KeyPair::generate().expect("keypair");
        let mut params = rcgen::CertificateParams::default();
        params.distinguished_name = rcgen::DistinguishedName::new();
        if let Some(cn) = common_name {
            params
                .distinguished_name
                .push(rcgen::DnType::CommonName, cn);
        }
        params.is_ca = rcgen::IsCa::NoCa;
        let cert = params.self_signed(&key).expect("self-signed cert");
        cert.der().to_vec()
    }

    #[test]
    fn accepts_the_allowed_control_plane_identity() {
        let der = leaf_der(Some("chv-controlplane-client"));
        assert_eq!(verify_client_der(&der, "chv-controlplane-client"), Ok(()));
    }

    #[test]
    fn rejects_a_mismatched_identity() {
        let der = leaf_der(Some("chv-node"));
        assert_eq!(
            verify_client_der(&der, "chv-controlplane-client"),
            Err(IdentityRejection::IdentityMismatch)
        );
    }

    #[test]
    fn rejects_a_padded_common_name() {
        // The contract is byte-exact CN equality. Trimming would accept a
        // padded CN that control-plane startup and dispatch never issue.
        let der = leaf_der(Some(" chv-controlplane-client "));
        assert_eq!(
            verify_client_der(&der, "chv-controlplane-client"),
            Err(IdentityRejection::IdentityMismatch)
        );
    }

    #[test]
    fn rejects_a_certificate_without_a_common_name() {
        let der = leaf_der(None);
        assert_eq!(
            verify_client_der(&der, "chv-controlplane-client"),
            Err(IdentityRejection::MissingCommonName)
        );
    }

    #[test]
    fn rejects_garbage_der() {
        assert_eq!(
            verify_client_der(b"not a certificate", "chv-controlplane-client"),
            Err(IdentityRejection::InvalidCertificate)
        );
    }

    #[test]
    fn interceptor_fails_closed_without_tls_info() {
        let mut interceptor = ControlPlaneIdentity::new("chv-controlplane-client");
        let err = interceptor
            .call(Request::new(()))
            .expect_err("no TLS info must be rejected");
        assert_eq!(err.code(), tonic::Code::Unauthenticated);
    }
}
