//! Peer identity extraction and verification for agent-side gRPC handlers.
//!
//! ## Threat model
//!
//! Agent-side handlers (enrollment rotation, telemetry, observed-state, reconcile
//! acknowledgements, bootstrap-result reports) accept a `node_id` field on the wire.
//! Without binding that asserted `node_id` to the peer's mTLS client certificate, a
//! compromised node holding a *valid* node certificate could forge requests claiming
//! to be a different node — overwriting another node's observed state, rotating
//! another node's certificate, or polluting telemetry/inventory. CVSS-wise this is
//! a cross-node trust gap: any one node compromise becomes cluster-wide impersonation.
//!
//! ## Defense
//!
//! This module:
//!
//! 1. Extracts the peer's leaf certificate from `tonic::transport::server::TlsConnectInfo`
//!    (set automatically by tonic when the server is configured with mTLS).
//! 2. Parses the certificate's CN and DNS-type SANs with `x509-parser`.
//! 3. Stores the authorized peer node identity in request extensions as a typed
//!    [`PeerNodeId`] marker via the [`PeerIdentityInterceptor`].
//! 4. Rejects a peer whose leaf certificate serial appears in the durable
//!    revocation denylist (#661), using a startup-loaded, atomically refreshed
//!    [`RevocationSnapshot`]. A certificate with no usable serial is rejected
//!    in secure mode because it cannot be checked against the denylist.
//! 5. Provides [`verify_peer_matches`] for handlers to reject any request whose
//!    asserted `node_id` does not match the peer's certificate-derived identity.
//!
//! ## Enrollment recovery exemption
//!
//! [`PeerIdentityInterceptor::for_enrollment`] keeps steps 1–3 and 5 but skips
//! the denylist (step 4) for the enrollment service. A revoked node must be
//! able to present a fresh, high-entropy, one-time bootstrap token to
//! `EnrollNode`; the token is the authentication factor there, not the old
//! certificate. `RotateNodeCertificate` re-checks the serial at its handler and
//! every other service uses [`PeerIdentityInterceptor::new`], so steady-state
//! RPCs never bypass revocation.
//!
//! ## Insecure-mode passthrough
//!
//! When `CHV_ALLOW_INSECURE=1` is set (dev/test mode, gated behind the `dev`
//! Cargo feature), the interceptor and verification become no-ops — including
//! certificate revocation. Production deployments MUST run with mTLS enabled and
//! without this flag.
//!
//! See ADR-008 (error handling) and ADR-014 (mTLS / certificate trust boundary).

use crate::denial_audit::{DenialAuditSink, DenialEvent, DenialReason};
use crate::error::ControlPlaneServiceError;
use crate::revocation::RevocationSnapshot;
use chv_controlplane_types::domain::NodeId;
use std::sync::Arc;
use tonic::transport::server::TlsConnectInfo;

/// Authoritative node identity derived from the peer's mTLS client certificate.
///
/// Inserted into request extensions by [`PeerIdentityInterceptor`] when running
/// under mTLS. Handlers SHOULD extract this and compare to any wire-asserted
/// `node_id` via [`verify_peer_matches`].
#[derive(Debug, Clone)]
pub struct PeerNodeId(pub NodeId);

impl PeerNodeId {
    pub fn as_node_id(&self) -> &NodeId {
        &self.0
    }
}

/// Certificate serial of the peer's mTLS leaf certificate.
///
/// Inserted into request extensions by [`PeerIdentityInterceptor`] alongside
/// [`PeerNodeId`]. The value is the same textual serial that
/// `CaBackedCertificateIssuer` stores in `nodes.certificate_serial`; rotation
/// handlers use it as proof that the caller actually possesses the currently
/// trusted certificate rather than merely knowing the node id (#661).
///
/// `None` means the certificate carried a serial that could not be represented
/// in the issuer's textual form. The interceptor fails closed in secure mode
/// when this is absent (it cannot be checked against the revocation denylist);
/// handlers that consume the extension directly must do the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerCertificateSerial(pub Option<String>);

/// Organizational-unit markers embedded in CHV-issued node leaf certificates.
///
/// Managed identities (steady-state and rotation) carry the managed marker;
/// short-lived enrollment bootstrap identities carry the bootstrap marker.
/// Legacy certificates issued before marker rollout are unmarked and are
/// accepted only while the explicit legacy compatibility gate is open.
pub const CERT_CLASS_OU_MANAGED: &str = "chv-cert-class=managed";
pub const CERT_CLASS_OU_BOOTSTRAP: &str = "chv-cert-class=bootstrap";

/// Concrete certificate class derived from the presented X.509 leaf (never
/// from wire fields or tokens).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerCertificateClass {
    /// Managed steady-state node identity (marked).
    Managed,
    /// Short-lived enrollment bootstrap identity (marked, clientAuth only).
    Bootstrap,
    /// Certificate issued before class markers existed (unmarked). Acceptance
    /// is governed by the explicit legacy compatibility gate.
    LegacyUnmarked,
}

/// Environment switch for the legacy unmarked-certificate compatibility
/// window. Setting `CHV_STRICT_NODE_CERT_CLASS=1` (or `true`) closes the window
/// and rejects unmarked certificates on every RPC path.
pub const STRICT_CERT_CLASS_ENV: &str = "CHV_STRICT_NODE_CERT_CLASS";

pub fn strict_certificate_classes_from_env() -> bool {
    std::env::var(STRICT_CERT_CLASS_ENV)
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            )
        })
        .unwrap_or(false)
}

/// Marker inserted by the interceptor when the request arrived over an
/// insecure (non-TLS, dev-mode) channel. Handlers MUST treat this as
/// "no peer identity available" and accept any wire-asserted node_id —
/// suitable only for local development where `CHV_ALLOW_INSECURE=1`.
#[derive(Debug, Clone, Copy)]
pub struct InsecurePeer;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RevocationPolicy {
    /// Reject a peer whose serial is denied (steady-state RPCs).
    Enforce,
    /// Extract/bind the peer identity but do not consult the denylist. Used
    /// only by the enrollment service so a node holding a revoked certificate
    /// can present a fresh one-time bootstrap token (see [`PeerIdentityInterceptor::for_enrollment`]).
    Skip,
}

/// Tonic interceptor that pins the request's peer identity from the mTLS
/// client certificate.
///
/// Behavior:
/// - When `allow_insecure == true`: inserts [`InsecurePeer`] into request
///   extensions and returns. The handler-side verifier becomes a no-op.
/// - When `allow_insecure == false` and the request carries a peer cert: parses
///   the cert and inserts [`PeerNodeId`].
/// - When `allow_insecure == false` and the request has no peer cert (or the cert
///   does not carry a parseable node identifier): rejects with `Unauthenticated`.
///
/// This interceptor is intentionally conservative: a missing/unparseable cert in
/// production-mode (TLS-required) is a hard failure rather than a soft-pass,
/// because any handler that relies on `PeerNodeId` being present would otherwise
/// silently accept the wire-asserted `node_id`.
#[derive(Clone)]
pub struct PeerIdentityInterceptor {
    allow_insecure: bool,
    revocation: RevocationSnapshot,
    revocation_policy: RevocationPolicy,
    /// Fully-qualified gRPC service this interceptor guards. Server-side tonic
    /// does not expose the RPC method (`GrpcMethod` is client-only), so denial
    /// audit rows record the service as their `path`.
    service: &'static str,
    /// When true the interceptor admits a TLS request that presents no client
    /// certificate (used only by the enrollment service so the token-only
    /// `JoinNode` RPC can run before the node owns a certificate). Handlers
    /// that require an mTLS peer still reject the missing identity.
    allow_missing_peer_cert: bool,
    /// When true unmarked (legacy) certificates are rejected. Default comes
    /// from `CHV_STRICT_NODE_CERT_CLASS`; false keeps the documented
    /// compatibility window open.
    strict_certificate_classes: bool,
    /// Optional durable audit sink. `None` in insecure mode and in contexts
    /// that intentionally do not emit denial rows.
    denials: Option<DenialAuditSink>,
}

impl PeerIdentityInterceptor {
    /// Construct the interceptor after validating the requested security mode.
    ///
    /// `revocation` is the startup-loaded denylist snapshot. The container
    /// loads it from `node_certificate_revocations` *before* binding the gRPC
    /// listener and fails closed if that read fails in production mode. It is
    /// refreshed in the background by [`crate::revocation::run_refresh_loop`].
    ///
    /// # Errors
    ///
    /// Returns [`ControlPlaneServiceError::InsecureModeLockedOut`] when
    /// `allow_insecure` is `true` and the crate was **not** compiled with the
    /// `dev` Cargo feature. This is a typed, non-panicking deployment guard:
    /// `CHV_ALLOW_INSECURE=1` disables all mTLS peer-identity enforcement, and
    /// must never be usable in production builds.
    ///
    /// To build for local development:
    /// ```text
    /// cargo build --features dev
    /// ```
    pub fn new(
        allow_insecure: bool,
        revocation: RevocationSnapshot,
    ) -> Result<Self, ControlPlaneServiceError> {
        Self::with_policy(allow_insecure, revocation, RevocationPolicy::Enforce)
    }

    /// Construct an identity-only interceptor for the enrollment service.
    ///
    /// It still requires a parseable mTLS leaf certificate in secure mode and
    /// binds [`PeerNodeId`]/[`PeerCertificateSerial`] exactly like
    /// [`Self::new`], but it deliberately **skips the revocation denylist**.
    /// This is the controlled recovery path (#661): a node whose certificate
    /// was revoked must be able to call `EnrollNode` with a fresh, high-entropy,
    /// one-time bootstrap token. The token — not the old certificate — is the
    /// authentication factor for enrollment.
    ///
    /// This exemption is scoped to the enrollment service:
    /// `RotateNodeCertificate` re-checks the serial at its handler, and every
    /// other node-facing service uses [`Self::new`] (full enforcement).
    pub fn for_enrollment(
        allow_insecure: bool,
        revocation: RevocationSnapshot,
    ) -> Result<Self, ControlPlaneServiceError> {
        Self::with_policy(allow_insecure, revocation, RevocationPolicy::Skip)
    }

    fn with_policy(
        allow_insecure: bool,
        revocation: RevocationSnapshot,
        revocation_policy: RevocationPolicy,
    ) -> Result<Self, ControlPlaneServiceError> {
        validate_security_mode(allow_insecure)?;
        Ok(Self {
            allow_insecure,
            revocation,
            revocation_policy,
            service: "unknown",
            denials: None,
            allow_missing_peer_cert: false,
            strict_certificate_classes: strict_certificate_classes_from_env(),
        })
    }

    /// Label this interceptor with the fully-qualified gRPC service it guards.
    ///
    /// The label becomes the `path` of any durable denial row; tonic does not
    /// expose the RPC method on the server side.
    pub fn with_service(mut self, service: &'static str) -> Self {
        self.service = service;
        self
    }

    /// Admit a missing client certificate at the interceptor layer (the
    /// token-only `JoinNode` RPC). Handlers that require mTLS identity still
    /// reject through `verify_peer_matches`.
    pub fn allow_missing_peer_certificate(mut self) -> Self {
        self.allow_missing_peer_cert = true;
        self
    }

    /// Override the legacy unmarked-certificate compatibility gate.
    pub fn with_strict_certificate_classes(mut self, strict: bool) -> Self {
        self.strict_certificate_classes = strict;
        self
    }

    /// Attach a durable denial-audit sink. Interceptor rejections are then
    /// recorded as anonymous `interceptor_denied` rows (#706).
    pub fn with_denial_audit(mut self, sink: DenialAuditSink) -> Self {
        self.denials = Some(sink);
        self
    }

    /// Best-effort, non-blocking denial emission. Never affects the request
    /// outcome; an absent sink (insecure mode / enrollment admission) is a
    /// no-op.
    fn emit_denial(
        &self,
        reason: DenialReason,
        source_ip: Option<String>,
        certificate_serial: Option<String>,
    ) {
        if let Some(sink) = &self.denials {
            sink.emit(DenialEvent {
                service: self.service,
                reason,
                source_ip,
                certificate_serial,
            });
        }
    }

    /// Check a serial against the denylist using the current snapshot.
    ///
    /// Exposed so RPC handlers that sit behind the identity-only enrollment
    /// interceptor can still enforce revocation (notably
    /// `RotateNodeCertificate`). Steady-state services rely on
    /// [`Self::intercept`] instead.
    pub fn is_revoked(&self, certificate_serial: Option<&str>) -> bool {
        self.revocation.is_revoked(certificate_serial)
    }

    /// Apply the interceptor to a request, mutating its extensions in-place.
    #[allow(clippy::result_large_err)] // tonic::Status is the required error type for tonic interceptors.
    pub fn intercept<T>(
        &self,
        request: tonic::Request<T>,
    ) -> Result<tonic::Request<T>, tonic::Status> {
        if self.allow_insecure {
            let mut request = request;
            request.extensions_mut().insert(InsecurePeer);
            return Ok(request);
        }

        let source_ip = request.remote_addr().map(|addr| addr.ip().to_string());

        // Parse the leaf certificate once and derive node identity, serial,
        // and certificate class from that single X.509 parse (L2 review
        // finding).
        let extracted = extract_peer_identity_class_from_extensions(request.extensions());
        let (peer_node_id, peer_serial, cert_class) = match extracted {
            Ok(identity) => identity,
            Err(PeerIdentityError::NoClientCertificate) if self.allow_missing_peer_cert => {
                return Ok(request);
            }
            Err(err) => {
                self.emit_denial(DenialReason::MissingCertificate, source_ip, None);
                tracing::warn!(error = %err, "rejecting request: peer identity extraction failed");
                return Err(tonic::Status::unauthenticated(
                    "peer mTLS certificate required",
                ));
            }
        };

        self.authorize_peer(request, peer_node_id, peer_serial, cert_class)
    }

    /// Revocation + extension insertion for an already-extracted peer identity.
    ///
    /// Split out so the security decision is unit-testable without a real TLS
    /// stream (`tonic`'s `TlsConnectInfo` has no public constructor).
    /// Production always reaches it through [`Self::intercept`] after parsing
    /// the actual mTLS leaf certificate.
    #[allow(clippy::result_large_err)]
    fn authorize_peer<T>(
        &self,
        mut request: tonic::Request<T>,
        peer_node_id: NodeId,
        peer_serial: Option<String>,
        cert_class: PeerCertificateClass,
    ) -> Result<tonic::Request<T>, tonic::Status> {
        // Enrollment recovery exemption: `EnrollNode` is authenticated by a
        // one-time bootstrap token, not by the old certificate. Bind the
        // identity/serial/class so downstream checks still work, but do not
        // consult the denylist here. RPC-specific class enforcement happens in
        // `EnrollmentServer` before the service call.
        if self.revocation_policy == RevocationPolicy::Skip {
            if self.revocation.is_revoked(peer_serial.as_deref()) {
                metrics::counter!("chv_enrollment_revoked_peer_admitted_total").increment(1);
                tracing::warn!(
                    peer_node_id = %peer_node_id,
                    certificate_serial = ?peer_serial,
                    "admitting revoked certificate to the enrollment service; \
                     a valid one-time bootstrap token is still required"
                );
            }
            request.extensions_mut().insert(PeerNodeId(peer_node_id));
            request
                .extensions_mut()
                .insert(PeerCertificateSerial(peer_serial));
            request.extensions_mut().insert(cert_class);
            return Ok(request);
        }

        // Steady-state RPCs accept managed identities only. Bootstrap certs are
        // enrollment-only and must never authorize steady-state traffic.
        if cert_class == PeerCertificateClass::Bootstrap {
            self.emit_denial(
                DenialReason::ForbiddenCertificateClass,
                request.remote_addr().map(|addr| addr.ip().to_string()),
                peer_serial.clone(),
            );
            tracing::warn!(
                peer_node_id = %peer_node_id,
                certificate_serial = ?peer_serial,
                "rejecting steady-state request: bootstrap-class certificate presented"
            );
            return Err(tonic::Status::unauthenticated(
                "bootstrap certificate is not valid for steady-state RPCs",
            ));
        }
        if cert_class == PeerCertificateClass::LegacyUnmarked && self.strict_certificate_classes {
            tracing::warn!(
                peer_node_id = %peer_node_id,
                certificate_serial = ?peer_serial,
                "rejecting unmarked legacy certificate under strict certificate-class policy"
            );
            return Err(tonic::Status::unauthenticated(
                "unmarked legacy node certificate is no longer accepted",
            ));
        }

        // Revocation is keyed by serial. A certificate whose serial cannot be
        // represented cannot be checked against the denylist, so it is not a
        // usable production credential: fail closed instead of admitting an
        // unrevokable peer. CHV-issued certificates always carry an 8-char
        // ASCII serial, so this only affects foreign/binary-serial certs.
        let source_ip = request.remote_addr().map(|addr| addr.ip().to_string());
        let serial = match peer_serial.as_deref() {
            Some(serial) if !serial.is_empty() => serial,
            _ => {
                self.emit_denial(DenialReason::UnusableSerial, source_ip, peer_serial.clone());
                tracing::warn!(
                    peer_node_id = %peer_node_id,
                    "rejecting request: peer certificate has no usable serial for revocation check"
                );
                return Err(tonic::Status::unauthenticated(
                    "peer certificate serial unavailable",
                ));
            }
        };

        if self.revocation.is_revoked(Some(serial)) {
            metrics::counter!("chv_revoked_peer_rejected_total").increment(1);
            self.emit_denial(
                DenialReason::RevokedSerial,
                source_ip,
                Some(serial.to_string()),
            );
            tracing::warn!(
                peer_node_id = %peer_node_id,
                certificate_serial = %serial,
                "rejecting request: peer certificate serial is revoked"
            );
            return Err(tonic::Status::unauthenticated(
                "peer certificate is revoked",
            ));
        }

        request.extensions_mut().insert(PeerNodeId(peer_node_id));
        request
            .extensions_mut()
            .insert(PeerCertificateSerial(peer_serial));
        request.extensions_mut().insert(cert_class);
        Ok(request)
    }
}

/// Validate the peer-identity security mode requested at startup.
///
/// A production build must never run with mTLS peer-identity enforcement
/// disabled. `allow_insecure == true` is only valid when this crate was compiled
/// with the `dev` Cargo feature.
///
/// This is a **typed, non-panicking** startup validation (issue #233, ADR-014):
/// bootstrap calls it before constructing listeners/interceptors, and the error
/// propagates as [`ControlPlaneServiceError::InsecureModeLockedOut`] so the
/// process exits with a clean, operator-greppable message instead of a panic.
///
/// The message is part of the operator contract — runbooks/search tooling match
/// on "dev feature" / "CHV_ALLOW_INSECURE".
pub fn validate_security_mode(allow_insecure: bool) -> Result<(), ControlPlaneServiceError> {
    if allow_insecure && !cfg!(feature = "dev") {
        return Err(ControlPlaneServiceError::InsecureModeLockedOut(
            "CHV_ALLOW_INSECURE=1 is set but this build does not have the 'dev' Cargo feature. \
             This env var disables all mTLS peer-identity enforcement and must never be enabled \
             in production. To use it for local development, rebuild with: cargo build --features dev"
                .into(),
        ));
    }
    Ok(())
}

/// Errors returned when extracting a peer's node identity from request extensions.
#[derive(Debug, thiserror::Error)]
pub enum PeerIdentityError {
    #[error("no TLS connect info in request extensions")]
    MissingTlsInfo,

    #[error("peer presented no client certificate")]
    NoClientCertificate,

    #[error("failed to parse peer certificate: {0}")]
    InvalidCertificate(String),

    #[error("peer certificate carries no node_id-bearing CN or DNS SAN")]
    NoNodeIdInCertificate,

    #[error("peer certificate node_id is malformed: {0}")]
    InvalidNodeId(String),
}

/// Extract the peer's authoritative [`NodeId`] and leaf certificate serial
/// with a **single** X.509 parse.
///
/// Identity is taken from (in order of preference):
/// 1. The first DNS-type SAN entry.
/// 2. The certificate Subject's CommonName.
///
/// This matches how `CaBackedCertificateIssuer` mints node certs (CN = node_id,
/// SAN = DNS:node_id). The serial uses the same textual form stored in
/// `nodes.certificate_serial` (see [`parse_serial_from_der`]).
pub fn extract_peer_identity_from_extensions(
    extensions: &tonic::Extensions,
) -> Result<(NodeId, Option<String>), PeerIdentityError> {
    use tonic::transport::server::TcpConnectInfo;

    let tls_info: &TlsConnectInfo<TcpConnectInfo> = extensions
        .get::<TlsConnectInfo<TcpConnectInfo>>()
        .ok_or(PeerIdentityError::MissingTlsInfo)?;

    let certs: Arc<Vec<_>> = tls_info
        .peer_certs()
        .ok_or(PeerIdentityError::NoClientCertificate)?;

    let leaf = certs
        .first()
        .ok_or(PeerIdentityError::NoClientCertificate)?;

    parse_peer_identity_from_der(leaf.as_ref())
}

/// Extract the peer's authoritative `NodeId` from the leaf certificate found in
/// the request's [`TlsConnectInfo`] extension.
pub fn extract_peer_node_id_from_extensions(
    extensions: &tonic::Extensions,
) -> Result<NodeId, PeerIdentityError> {
    extract_peer_identity_from_extensions(extensions).map(|(node_id, _)| node_id)
}

/// Extract the peer's leaf certificate serial from the request's
/// [`TlsConnectInfo`] extension.
///
/// Exposed for completeness; production code normally consumes the
/// [`PeerCertificateSerial`] extension inserted by [`PeerIdentityInterceptor`].
pub fn extract_peer_certificate_serial_from_extensions(
    extensions: &tonic::Extensions,
) -> Result<Option<String>, PeerIdentityError> {
    extract_peer_identity_from_extensions(extensions).map(|(_, serial)| serial)
}

/// Parse a DER-encoded X.509 certificate **once** and return both the asserted
/// node_id and the textual serial.
///
/// Production interception uses this instead of parsing the leaf twice (node
/// id + serial), which halves the X.509 work on the mTLS hot path.
pub fn parse_peer_identity_from_der(
    der: &[u8],
) -> Result<(NodeId, Option<String>), PeerIdentityError> {
    parse_peer_identity_class_from_der(der).map(|(node_id, serial, _)| (node_id, serial))
}

/// Parse a DER-encoded leaf once and return node identity, canonical serial,
/// and certificate class.
pub fn parse_peer_identity_class_from_der(
    der: &[u8],
) -> Result<(NodeId, Option<String>, PeerCertificateClass), PeerIdentityError> {
    use x509_parser::prelude::*;

    let (_, cert) = X509Certificate::from_der(der)
        .map_err(|e| PeerIdentityError::InvalidCertificate(e.to_string()))?;

    Ok((
        node_id_from_cert(&cert)?,
        serial_from_cert(&cert),
        certificate_class_from_cert(&cert),
    ))
}

/// Parse a DER-encoded X.509 certificate and return its certificate class.
pub fn parse_certificate_class_from_der(
    der: &[u8],
) -> Result<PeerCertificateClass, PeerIdentityError> {
    use x509_parser::prelude::*;
    let (_, cert) = X509Certificate::from_der(der)
        .map_err(|e| PeerIdentityError::InvalidCertificate(e.to_string()))?;
    Ok(certificate_class_from_cert(&cert))
}

fn certificate_class_from_cert(
    cert: &x509_parser::certificate::X509Certificate<'_>,
) -> PeerCertificateClass {
    let mut managed = false;
    let mut bootstrap = false;
    for ou in cert.subject().iter_organizational_unit() {
        if let Ok(value) = ou.as_str() {
            match value.trim() {
                CERT_CLASS_OU_MANAGED => managed = true,
                CERT_CLASS_OU_BOOTSTRAP => bootstrap = true,
                _ => {}
            }
        }
    }
    if bootstrap {
        // A certificate carrying both markers is treated as bootstrap so it
        // can never be accepted as a managed steady-state identity.
        PeerCertificateClass::Bootstrap
    } else if managed {
        PeerCertificateClass::Managed
    } else {
        PeerCertificateClass::LegacyUnmarked
    }
}

fn extract_peer_identity_class_from_extensions(
    extensions: &tonic::Extensions,
) -> Result<(NodeId, Option<String>, PeerCertificateClass), PeerIdentityError> {
    use tonic::transport::server::TcpConnectInfo;

    let tls_info: &TlsConnectInfo<TcpConnectInfo> = extensions
        .get::<TlsConnectInfo<TcpConnectInfo>>()
        .ok_or(PeerIdentityError::MissingTlsInfo)?;

    let certs: Arc<Vec<_>> = tls_info
        .peer_certs()
        .ok_or(PeerIdentityError::NoClientCertificate)?;

    let leaf = certs
        .first()
        .ok_or(PeerIdentityError::NoClientCertificate)?;

    parse_peer_identity_class_from_der(leaf.as_ref())
}

pub(crate) fn serial_from_cert(
    cert: &x509_parser::certificate::X509Certificate<'_>,
) -> Option<String> {
    let raw = cert.raw_serial();
    // Strip exactly one DER sign-padding byte. Any other leading zero was
    // already removed by the issuer's DER encoder before the cert was minted.
    let unsigned = match raw {
        [0x00, rest @ ..] if !rest.is_empty() => rest,
        _ => raw,
    };

    if unsigned.is_empty() || unsigned.iter().all(|b| *b == 0) {
        return None;
    }

    // CHV serials are printable ASCII; decode those exactly so equality with
    // the stored `certificate_serial` is byte-for-byte. Anything else is
    // canonicalized to lowercase hex rather than lossy-decoded.
    Some(match std::str::from_utf8(unsigned) {
        Ok(text) if text.bytes().all(|b| b.is_ascii_graphic()) => text.to_string(),
        _ => unsigned.iter().map(|b| format!("{b:02x}")).collect(),
    })
}

/// Subject `CN` of a parsed leaf, **byte-exact** (no trimming).
///
/// ADR-029 I3 makes the CN authoritative for the CP→agent hop: a peer answers
/// for a node only when the certificate's subject CN equals that node id. A
/// padded or decorated CN is a different identity, so this deliberately does
/// not normalize the value the way [`node_id_from_cert`] does for the dual-use
/// node-id/SAN derivation.
pub(crate) fn common_name_from_cert(
    cert: &x509_parser::certificate::X509Certificate<'_>,
) -> Option<String> {
    cert.subject()
        .iter_common_name()
        .next()
        .and_then(|cn| cn.as_str().ok())
        .map(str::to_string)
}

fn node_id_from_cert(
    cert: &x509_parser::certificate::X509Certificate<'_>,
) -> Result<NodeId, PeerIdentityError> {
    use x509_parser::prelude::*;

    // Prefer DNS SAN — that's what `CaBackedCertificateIssuer` populates.
    if let Ok(Some(ext)) = cert.subject_alternative_name() {
        for name in &ext.value.general_names {
            if let GeneralName::DNSName(dns) = name {
                let dns = dns.trim();
                if !dns.is_empty() {
                    return NodeId::new(dns.to_string())
                        .map_err(|e| PeerIdentityError::InvalidNodeId(e.to_string()));
                }
            }
        }
    }

    // Fall back to CN.
    if let Some(cn) = cert
        .subject()
        .iter_common_name()
        .next()
        .and_then(|cn| cn.as_str().ok())
    {
        let cn = cn.trim();
        if !cn.is_empty() {
            return NodeId::new(cn.to_string())
                .map_err(|e| PeerIdentityError::InvalidNodeId(e.to_string()));
        }
    }

    Err(PeerIdentityError::NoNodeIdInCertificate)
}

/// Parse a DER-encoded X.509 certificate and return its serial in the same
/// textual form `CaBackedCertificateIssuer` records in
/// `nodes.certificate_serial`.
///
/// `CaBackedCertificateIssuer` stores `chv_common::gen_short_id()` (an
/// 8-character lowercase-ASCII hex string) as the DER INTEGER's big-endian
/// bytes. `x509_parser`'s `cert.raw_serial()` returns those DER content
/// octets, not a decimal/hex display string, so for CHV-issued certs it is
/// byte-for-byte the original ASCII serial.
///
/// Two DER normalization rules must be undone explicitly:
/// - A positive INTEGER whose high bit is set is encoded with one `0x00` sign
///   byte. That padding is not part of the serial and is stripped here.
/// - `yasna` (via `rcgen`) strips leading `0x00` bytes before encoding, so an
///   original serial with leading zero bytes cannot be recovered — for CHV
///   ASCII serials this is irrelevant because ASCII `'0'` is `0x30`, not
///   `0x00`. A serial of only zero bytes therefore yields [`None`].
///
/// A certificate carrying a non-ASCII/binary serial cannot be compared to the
/// stored textual serial; it is rendered as lowercase hex so handlers still
/// see a deterministic value and fail closed on the mismatch.
pub fn parse_serial_from_der(der: &[u8]) -> Result<Option<String>, PeerIdentityError> {
    use x509_parser::prelude::*;

    let (_, cert) = X509Certificate::from_der(der)
        .map_err(|e| PeerIdentityError::InvalidCertificate(e.to_string()))?;

    Ok(serial_from_cert(&cert))
}

/// Parse a DER-encoded X.509 certificate and return its asserted node_id.
///
/// Exposed for unit tests. Production code goes through
/// [`extract_peer_node_id_from_extensions`].
pub fn parse_node_id_from_der(der: &[u8]) -> Result<NodeId, PeerIdentityError> {
    use x509_parser::prelude::*;

    let (_, cert) = X509Certificate::from_der(der)
        .map_err(|e| PeerIdentityError::InvalidCertificate(e.to_string()))?;

    node_id_from_cert(&cert)
}

/// Verify that the asserted `requested` node_id matches the peer's
/// certificate-derived identity carried in the request extensions.
///
/// Returns:
/// - `Ok(())` if the peer is [`InsecurePeer`] (dev-mode passthrough) or if
///   `peer_node_id == requested`.
/// - `Err(ControlPlaneServiceError::PermissionDenied)` if the asserted node_id
///   does not match the peer cert. Increments
///   `chv_peer_node_id_mismatch_total{method}`.
/// - `Err(ControlPlaneServiceError::Unauthorized)` if no peer identity is
///   present in extensions (cert missing in TLS-required mode — should already
///   have been rejected by the interceptor, but defense-in-depth here).
pub fn verify_peer_matches(
    extensions: &tonic::Extensions,
    requested: &NodeId,
    method: &'static str,
) -> Result<(), ControlPlaneServiceError> {
    if extensions.get::<InsecurePeer>().is_some() {
        return Ok(());
    }

    let peer = extensions.get::<PeerNodeId>().ok_or_else(|| {
        tracing::warn!(
            requested_node_id = %requested,
            method,
            "rejecting request: peer identity extension missing (mTLS not enforced upstream?)"
        );
        ControlPlaneServiceError::PermissionDenied(
            "peer mTLS identity required for this RPC".into(),
        )
    })?;

    if peer.as_node_id() == requested {
        return Ok(());
    }

    metrics::counter!(
        "chv_peer_node_id_mismatch_total",
        "method" => method,
    )
    .increment(1);

    tracing::warn!(
        peer_node_id = %peer.as_node_id(),
        requested_node_id = %requested,
        method,
        "peer node_id mismatch: rejecting impersonation attempt"
    );

    Err(ControlPlaneServiceError::PermissionDenied(format!(
        "peer node_id {} does not match request node_id {}",
        peer.as_node_id(),
        requested,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a self-signed leaf certificate whose CN and DNS SAN both equal
    /// `node_id`. Returns the DER bytes.
    fn fake_leaf_der(node_id: &str) -> Vec<u8> {
        fake_leaf_der_with_serial(node_id, None)
    }

    /// Build a self-signed leaf certificate with an explicit DER serial.
    /// `None` leaves rcgen's default (a random u64 serial).
    fn fake_leaf_der_with_serial(node_id: &str, serial: Option<Vec<u8>>) -> Vec<u8> {
        use rcgen::string::Ia5String;
        use rcgen::{CertificateParams, DistinguishedName, DnType, IsCa, KeyPair, SanType};

        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, node_id);
        let dns = Ia5String::try_from(node_id.to_string()).unwrap();
        params.subject_alt_names.push(SanType::DnsName(dns));
        params.is_ca = IsCa::NoCa;
        if let Some(serial) = serial {
            params.serial_number = Some(rcgen::SerialNumber::from(serial));
        }

        let key = KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        cert.der().to_vec()
    }

    #[test]
    fn parses_node_id_from_san() {
        let der = fake_leaf_der("node-alpha");
        let got = parse_node_id_from_der(&der).expect("parse");
        assert_eq!(got.as_str(), "node-alpha");
    }

    #[test]
    fn parses_ascii_serial_issued_form() {
        // This is the shape CaBackedCertificateIssuer mints: an 8-char
        // lowercase hex string stored as the DER INTEGER's ASCII bytes.
        let serial = "0a3f7b2c";
        let der = fake_leaf_der_with_serial("node-alpha", Some(serial.as_bytes().to_vec()));
        let got = parse_serial_from_der(&der).expect("parse");
        assert_eq!(
            got.as_deref(),
            Some(serial),
            "ASCII serial must round-trip byte-for-byte, including a leading '0'"
        );
    }

    #[test]
    fn serial_sign_padding_is_not_part_of_the_value() {
        // DER encodes a positive INTEGER whose high bit is set with a 0x00
        // sign-padding byte. It must not become a leading NUL in the parsed
        // serial (which would make every such serial look foreign).
        let der = fake_leaf_der_with_serial("node-alpha", Some(vec![0x80, 0x01]));
        let got = parse_serial_from_der(&der).expect("parse");
        assert_eq!(got.as_deref(), Some("8001"));
    }

    #[test]
    fn serial_leading_zero_bytes_are_normalized_by_der() {
        // yasna strips leading 0x00 bytes before encoding, so the serial is
        // the remaining bytes. ASCII '0' (0x30) is unaffected; this test
        // documents the one lossy case for binary serials.
        let der = fake_leaf_der_with_serial("node-alpha", Some(vec![0x00, 0x41]));
        let got = parse_serial_from_der(&der).expect("parse");
        assert_eq!(got.as_deref(), Some("A"));
    }

    #[test]
    fn rejects_garbage_der_when_parsing_serial() {
        let err = parse_serial_from_der(b"not a certificate").unwrap_err();
        assert!(matches!(err, PeerIdentityError::InvalidCertificate(_)));
    }

    #[test]
    fn parses_node_id_from_cn_when_no_san() {
        // rcgen always populates SAN if asked; for CN-only we hand-build.
        use rcgen::{CertificateParams, DistinguishedName, DnType, IsCa, KeyPair};
        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, "node-cn-only");
        params.is_ca = IsCa::NoCa;
        let key = KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        let got = parse_node_id_from_der(cert.der()).expect("parse");
        assert_eq!(got.as_str(), "node-cn-only");
    }

    #[test]
    fn rejects_garbage_der() {
        let err = parse_node_id_from_der(b"not a certificate").unwrap_err();
        assert!(matches!(err, PeerIdentityError::InvalidCertificate(_)));
    }

    /// x509-parser 0.18 behavior lock: a malformed SAN GeneralName (here a
    /// DNSName entry carrying non-UTF-8 bytes, which decodes as
    /// `GeneralName::Invalid`) must not prevent node_id derivation from the
    /// valid DNS entry in the same extension.
    #[test]
    fn malformed_san_entry_does_not_hide_valid_dns_name() {
        use rcgen::{CertificateParams, CustomExtension, DistinguishedName, DnType, IsCa, KeyPair};

        // DER: SEQUENCE OF GeneralName {
        //   [2] "\xFF\xFE"        <- DNSName with invalid UTF-8 (malformed)
        //   [2] "node-dns-san"    <- valid DNSName
        // }
        let mut san = vec![0x30, 0x12, 0x82, 0x02, 0xFF, 0xFE, 0x82, 0x0C];
        san.extend_from_slice(b"node-dns-san");
        assert_eq!(san[1] as usize, san.len() - 2, "DER length header");

        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, "node-cn-fallback");
        params
            .custom_extensions
            .push(CustomExtension::from_oid_content(&[2, 5, 29, 17], san));
        params.is_ca = IsCa::NoCa;
        let key = KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        let got = parse_node_id_from_der(cert.der()).expect("parse");
        assert_eq!(got.as_str(), "node-dns-san");
    }

    /// Documents the compile-time invariant: production builds (no `dev` feature)
    /// must never have the `dev` feature enabled.
    #[test]
    #[allow(clippy::assertions_on_constants)]
    fn allow_insecure_is_gated_by_feature() {
        #[cfg(not(feature = "dev"))]
        assert!(
            !cfg!(feature = "dev"),
            "production builds must not have 'dev' feature enabled"
        );
    }

    #[test]
    fn validate_security_mode_allows_secure_mode() {
        // Never gated: production mTLS mode is always permitted.
        assert!(validate_security_mode(false).is_ok());
    }

    #[test]
    fn intercept_rejects_requests_without_a_peer_certificate() {
        // The R2 C-MAJOR fix routes the lifecycle service through this
        // interceptor like its four siblings: a request with no TLS peer
        // certificate (no TlsConnectInfo extension — e.g. a plain TCP or
        // in-process call) must be rejected with UNAUTHENTICATED, never
        // passed through to the handler.
        let interceptor = PeerIdentityInterceptor::new(false, RevocationSnapshot::empty()).unwrap();
        let status = interceptor
            .intercept(tonic::Request::new(()))
            .expect_err("cert-less request must be rejected");
        assert_eq!(status.code(), tonic::Code::Unauthenticated);
        assert_eq!(status.message(), "peer mTLS certificate required");
    }

    #[test]
    fn interceptor_rejects_revoked_peer_serial() {
        let interceptor = PeerIdentityInterceptor::new(
            false,
            RevocationSnapshot::from_serials(["revoked-serial"]),
        )
        .unwrap();

        let status = interceptor
            .authorize_peer(
                tonic::Request::new(()),
                NodeId::new("node-a").unwrap(),
                Some("revoked-serial".into()),
                PeerCertificateClass::Managed,
            )
            .expect_err("revoked peer must be rejected");
        assert_eq!(status.code(), tonic::Code::Unauthenticated);
        assert_eq!(status.message(), "peer certificate is revoked");
    }

    #[test]
    fn interceptor_accepts_non_revoked_peer_serial() {
        let interceptor = PeerIdentityInterceptor::new(
            false,
            RevocationSnapshot::from_serials(["revoked-serial"]),
        )
        .unwrap();

        let request = interceptor
            .authorize_peer(
                tonic::Request::new(()),
                NodeId::new("node-a").unwrap(),
                Some("good-serial".into()),
                PeerCertificateClass::Managed,
            )
            .expect("non-revoked peer must pass");

        assert_eq!(
            request
                .extensions()
                .get::<PeerNodeId>()
                .map(|id| id.as_node_id().to_string()),
            Some("node-a".into())
        );
        assert_eq!(
            request.extensions().get::<PeerCertificateSerial>(),
            Some(&PeerCertificateSerial(Some("good-serial".into())))
        );
    }

    /// HIGH review finding: a node that rotated several times still holds
    /// older, unexpired client leaves. Steady-state auth accepts a
    /// non-denylisted leaf, so the default compromise revocation must deny the
    /// whole issuance history, not only the current/predecessor pair.
    #[tokio::test]
    async fn superseded_client_leaf_is_accepted_before_default_revocation_and_denied_after() {
        use chv_controlplane_store::{
            test_util::TestDb, CertificateRevocationRepository, NodeRepository, NodeUpsertInput,
        };

        let db = TestDb::new().await;
        let node_repo = NodeRepository::new(db.pool.clone());
        let node_id = NodeId::new("node-rotated-client").unwrap();
        node_repo
            .upsert_node(&NodeUpsertInput {
                node_id: node_id.clone(),
                hostname: "host".into(),
                display_name: "node-rotated-client".into(),
                certificate_serial: Some("old-client".into()),
                server_certificate_serial: Some("old-server".into()),
                agent_version: None,
                control_plane_version: None,
                agent_transport: None,
                agent_grpc_address: None,
                agent_grpc_port: None,
                agent_advertise_addr: None,
                enrolled_unix_ms: 1_000,
                last_seen_unix_ms: 1_000,
            })
            .await
            .unwrap();
        // Two rotations move "old-client" out of both the current and the
        // single predecessor column; only the issuance history still names it.
        for (expected, new_client, new_server) in [
            ("old-client", "gen2-client", "gen2-server"),
            ("gen2-client", "gen3-client", "gen3-server"),
        ] {
            assert!(node_repo
                .rotate_certificate_serials(&node_id, expected, new_client, Some(new_server), None)
                .await
                .unwrap());
        }
        let stored = node_repo.get_certificate_serials(&node_id).await.unwrap();
        assert_eq!(stored.certificate_serial.as_deref(), Some("gen3-client"));
        assert_eq!(
            stored.previous_certificate_serial.as_deref(),
            Some("gen2-client")
        );
        assert_ne!(stored.certificate_serial.as_deref(), Some("old-client"));
        assert_ne!(
            stored.previous_certificate_serial.as_deref(),
            Some("old-client")
        );

        let revocation_repo = CertificateRevocationRepository::new(db.pool.clone());
        let before = RevocationSnapshot::load(&revocation_repo).await.unwrap();
        let before_interceptor = PeerIdentityInterceptor::new(false, before).unwrap();
        let accepted = before_interceptor
            .authorize_peer(
                tonic::Request::new(()),
                node_id.clone(),
                Some("old-client".into()),
                PeerCertificateClass::Managed,
            )
            .expect("an older, never-denylisted client leaf is accepted before containment");
        assert_eq!(
            accepted.extensions().get::<PeerCertificateSerial>(),
            Some(&PeerCertificateSerial(Some("old-client".into())))
        );

        let revoked = revocation_repo
            .revoke_node_identities(
                node_id.as_str(),
                "host compromise",
                Some("admin"),
                None,
                None,
            )
            .await
            .expect("default containment");
        assert!(
            revoked.targeted_serials.contains(&"old-client".into()),
            "the superseded serial must be targeted: {:?}",
            revoked.targeted_serials
        );

        let after = RevocationSnapshot::load(&revocation_repo).await.unwrap();
        let after_interceptor = PeerIdentityInterceptor::new(false, after).unwrap();
        let status = after_interceptor
            .authorize_peer(
                tonic::Request::new(()),
                node_id,
                Some("old-client".into()),
                PeerCertificateClass::Managed,
            )
            .expect_err("the same superseded client leaf must be denied after containment");
        assert_eq!(status.code(), tonic::Code::Unauthenticated);
        assert_eq!(status.message(), "peer certificate is revoked");
    }

    #[test]
    fn enrollment_interceptor_admits_revoked_serial_but_binds_identity() {
        // B1 (#661): a revoked node must be able to reach `EnrollNode` with a
        // fresh one-time bootstrap token. The enrollment interceptor skips the
        // denylist but still binds the certificate-derived identity so
        // downstream handler checks keep working.
        let interceptor = PeerIdentityInterceptor::for_enrollment(
            false,
            RevocationSnapshot::from_serials(["revoked-serial"]),
        )
        .unwrap();

        let request = interceptor
            .authorize_peer(
                tonic::Request::new(()),
                NodeId::new("node-a").unwrap(),
                Some("revoked-serial".into()),
                PeerCertificateClass::Managed,
            )
            .expect("enrollment recovery path must accept the revoked certificate");

        assert_eq!(
            request
                .extensions()
                .get::<PeerNodeId>()
                .map(|id| id.as_node_id().to_string()),
            Some("node-a".into())
        );
        assert_eq!(
            request.extensions().get::<PeerCertificateSerial>(),
            Some(&PeerCertificateSerial(Some("revoked-serial".into())))
        );
        // The same serial is still denied by the steady-state interceptor.
        let steady = PeerIdentityInterceptor::new(
            false,
            RevocationSnapshot::from_serials(["revoked-serial"]),
        )
        .unwrap();
        assert!(steady.is_revoked(Some("revoked-serial")));
    }

    #[test]
    fn enrollment_interceptor_admits_missing_serial_identity_only() {
        // Enrollment does not need the serial for authentication; the token
        // is the factor. A foreign cert without a representable serial must
        // still enroll rather than be locked out by the revocation check.
        let interceptor =
            PeerIdentityInterceptor::for_enrollment(false, RevocationSnapshot::empty()).unwrap();

        let request = interceptor
            .authorize_peer(
                tonic::Request::new(()),
                NodeId::new("node-a").unwrap(),
                None,
                PeerCertificateClass::Managed,
            )
            .expect("identity-only enrollment must not require a serial");

        assert_eq!(
            request.extensions().get::<PeerCertificateSerial>(),
            Some(&PeerCertificateSerial(None))
        );
    }

    #[test]
    fn interceptor_rejects_peer_without_usable_serial() {
        let interceptor =
            PeerIdentityInterceptor::new(false, RevocationSnapshot::from_serials(["anything"]))
                .unwrap();

        for serial in [None, Some(String::new())] {
            let status = interceptor
                .authorize_peer(
                    tonic::Request::new(()),
                    NodeId::new("node-a").unwrap(),
                    serial,
                    PeerCertificateClass::Managed,
                )
                .expect_err("a peer that cannot be checked against the denylist must be rejected");
            assert_eq!(status.code(), tonic::Code::Unauthenticated);
            assert_eq!(status.message(), "peer certificate serial unavailable");
        }
    }

    #[cfg(feature = "dev")]
    #[test]
    fn interceptor_insecure_mode_bypasses_revocation() {
        // Explicit dev-mode behavior: CHV_ALLOW_INSECURE=1 disables peer
        // identity AND revocation. Production builds cannot reach this path
        // (validate_security_mode rejects the flag without the `dev` feature).
        let interceptor = PeerIdentityInterceptor::new(
            true,
            RevocationSnapshot::from_serials(["revoked-serial"]),
        )
        .unwrap();

        let mut request = tonic::Request::new(());
        request
            .extensions_mut()
            .insert(PeerCertificateSerial(Some("revoked-serial".into())));
        let out = interceptor
            .intercept(request)
            .expect("insecure mode intentionally bypasses revocation");
        assert!(out.extensions().get::<InsecurePeer>().is_some());
    }

    #[test]
    fn validate_security_mode_rejects_insecure_without_dev_feature() {
        // In a non-dev build (the default test compilation), requesting
        // insecure mode must fail with a TYPED error — never a panic.
        #[cfg(not(feature = "dev"))]
        match validate_security_mode(true) {
            Err(ControlPlaneServiceError::InsecureModeLockedOut(msg)) => {
                assert!(
                    msg.contains("CHV_ALLOW_INSECURE") && msg.contains("Cargo feature"),
                    "operator-greppable message expected, got: {msg}"
                );
            }
            other => panic!("expected InsecureModeLockedOut, got {other:?}"),
        }
    }

    #[cfg(feature = "dev")]
    #[test]
    fn validate_security_mode_allows_insecure_with_dev_feature() {
        // Only valid when the crate is compiled with the `dev` feature.
        assert!(validate_security_mode(true).is_ok());
    }

    // ----- #706: interceptor denial audit ---------------------------------

    fn interceptor_with_sink(
        interceptor: PeerIdentityInterceptor,
        service: &'static str,
    ) -> (
        PeerIdentityInterceptor,
        tokio::sync::mpsc::Receiver<DenialEvent>,
    ) {
        let (sink, rx) = DenialAuditSink::channel();
        (
            interceptor.with_service(service).with_denial_audit(sink),
            rx,
        )
    }

    #[test]
    fn revoked_serial_emits_revoked_denial_event() {
        let (interceptor, mut rx) = interceptor_with_sink(
            PeerIdentityInterceptor::new(
                false,
                RevocationSnapshot::from_serials(["revoked-serial"]),
            )
            .unwrap(),
            "chv.controlplane.node.v1.LifecycleService",
        );

        interceptor
            .authorize_peer(
                tonic::Request::new(()),
                NodeId::new("node-a").unwrap(),
                Some("revoked-serial".into()),
                PeerCertificateClass::Managed,
            )
            .expect_err("revoked peer must be rejected");

        let event = rx.try_recv().expect("one denial event is queued");
        assert_eq!(event.service, "chv.controlplane.node.v1.LifecycleService");
        assert_eq!(event.reason, DenialReason::RevokedSerial);
        assert_eq!(event.certificate_serial.as_deref(), Some("revoked-serial"));
        assert!(
            rx.try_recv().is_err(),
            "a single rejection emits exactly one event"
        );
    }

    #[test]
    fn unusable_serial_emits_unusable_denial_event() {
        let (interceptor, mut rx) = interceptor_with_sink(
            PeerIdentityInterceptor::new(false, RevocationSnapshot::from_serials(["anything"]))
                .unwrap(),
            "chv.controlplane.node.v1.ReconcileService",
        );

        interceptor
            .authorize_peer(
                tonic::Request::new(()),
                NodeId::new("node-a").unwrap(),
                None,
                PeerCertificateClass::Managed,
            )
            .expect_err("peer without a usable serial must be rejected");

        let event = rx.try_recv().expect("one denial event is queued");
        assert_eq!(event.service, "chv.controlplane.node.v1.ReconcileService");
        assert_eq!(event.reason, DenialReason::UnusableSerial);
        assert_eq!(event.certificate_serial, None);
    }

    #[test]
    fn missing_certificate_through_intercept_emits_denial_event() {
        let (interceptor, mut rx) = interceptor_with_sink(
            PeerIdentityInterceptor::new(false, RevocationSnapshot::empty()).unwrap(),
            "chv.controlplane.node.v1.InventoryService",
        );

        interceptor
            .intercept(tonic::Request::new(()))
            .expect_err("cert-less request must be rejected");

        let event = rx.try_recv().expect("one denial event is queued");
        assert_eq!(event.service, "chv.controlplane.node.v1.InventoryService");
        assert_eq!(event.reason, DenialReason::MissingCertificate);
        assert_eq!(event.certificate_serial, None);
    }

    #[cfg(feature = "dev")]
    #[test]
    fn insecure_mode_emits_no_denial_event() {
        let (interceptor, mut rx) = interceptor_with_sink(
            PeerIdentityInterceptor::new(
                true,
                RevocationSnapshot::from_serials(["revoked-serial"]),
            )
            .unwrap(),
            "chv.controlplane.node.v1.LifecycleService",
        );

        interceptor
            .intercept(tonic::Request::new(()))
            .expect("insecure mode passes through");
        assert!(
            rx.try_recv().is_err(),
            "insecure passthrough must never emit denial rows"
        );
    }

    #[test]
    fn enrollment_recovery_admission_emits_no_denial_event() {
        let (interceptor, mut rx) = interceptor_with_sink(
            PeerIdentityInterceptor::for_enrollment(
                false,
                RevocationSnapshot::from_serials(["revoked-serial"]),
            )
            .unwrap(),
            "chv.controlplane.node.v1.EnrollmentService",
        );

        interceptor
            .authorize_peer(
                tonic::Request::new(()),
                NodeId::new("node-a").unwrap(),
                Some("revoked-serial".into()),
                PeerCertificateClass::Managed,
            )
            .expect("enrollment recovery path admits revoked certificate");
        assert!(
            rx.try_recv().is_err(),
            "enrollment admission is not a denial and must not emit"
        );
    }
}
