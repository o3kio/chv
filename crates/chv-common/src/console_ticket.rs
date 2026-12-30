//! Shared console/boot-log ticket contract (#1348, #662).
//!
//! Console tickets are short-lived, audience- and node-bound, single-use
//! credentials minted by the control plane/BFF and validated by the owning
//! agent (both the legacy loopback WebSocket listener and the
//! transport-neutral gRPC `ConsoleService`). This module owns the claims
//! shape, signing/verification rules, and the expiry-aware consumed-ticket
//! set so the producer and every consumer cannot drift.
//!
//! Two signing modes exist for compatibility:
//!
//! * **Hardened** — Ed25519 (`EdDSA`) with a control-plane-only private key
//!   and a public verification key on each agent. This is the required mode
//!   for the managed remote relay; no node holds signing capability.
//! * **Legacy HS256** — the fleet-wide shared `[secrets] console_jwt`
//!   symmetric key, retained only for single-host/loopback compatibility
//!   when no hardened key is configured. It is not accepted for the managed
//!   remote relay path.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

/// Inventory capability token advertised by agents that implement the
/// `ConsoleService` gRPC RPCs (#1348) on the existing mTLS/UDS listener.
/// The control-plane BFF gates its remote relay/bootstrap-log path on this
/// token and never falls back to dialing a node's legacy HTTP console port.
pub const CONSOLE_RPC_CAPABILITY: &str = "console.rpc-v1";

/// Short-lived console ticket TTL minted by the BFF.
pub const CONSOLE_TOKEN_TTL_SECS: u64 = 60;
/// Small clock-skew allowance for ticket `exp`/`nbf` validation. Deliberately
/// much smaller than jsonwebtoken's 60-second default so a 60-second ticket
/// cannot be replayed a full extra minute after expiry.
pub const CONSOLE_TOKEN_LEEWAY_SECS: u64 = 5;
/// Hard upper bound on a serialized ticket accepted by any consumer.
pub const CONSOLE_TOKEN_MAX_LEN: usize = 8192;
/// Maximum number of unexpired consumed tickets tracked by an agent. When the
/// set is full after pruning expired entries, new tickets fail closed instead
/// of evicting live replay records.
pub const CONSUMED_CONSOLE_TICKET_CAPACITY: usize = 4096;

/// Claims carried by every console and boot-log ticket.
///
/// `sub` is the owning VM id, `aud` is either [`crate::CONSOLE_AUDIENCE`] or
/// [`crate::CONSOLE_LOG_AUDIENCE`], `jti` is a mandatory unique nonce used for
/// single-use replay tracking, and `node_id` binds the ticket to the owning
/// node so a ticket minted for one node is refused everywhere else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsoleTicketClaims {
    pub sub: String,
    pub username: String,
    pub aud: String,
    pub exp: u64,
    pub jti: String,
    pub node_id: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ConsoleTicketError {
    #[error("invalid console ticket key: {0}")]
    InvalidKey(String),
    #[error("failed to read console ticket key file: {0}")]
    KeyFile(String),
    #[error("failed to encode console ticket: {0}")]
    Encode(String),
    #[error("invalid console ticket: {0}")]
    Invalid(String),
    #[error("console ticket replay rejected")]
    Replay,
    #[error("console ticket replay set is full")]
    ReplaySetFull,
}

/// Result of recording a validated ticket in [`ConsumedTicketSet`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleTicketConsumeError {
    /// The `jti` was already consumed and has not yet expired.
    Replayed,
    /// The consumed set is at capacity with unexpired entries; the request
    /// fails closed rather than evicting a live replay record.
    CapacityExhausted,
}

#[derive(Clone)]
enum SigningMode {
    Ed25519(jsonwebtoken::EncodingKey),
    LegacyHs256(Vec<u8>),
}

/// Mints short-lived console/boot-log tickets.
#[derive(Clone)]
pub struct ConsoleTicketSigner {
    mode: SigningMode,
}

impl std::fmt::Debug for ConsoleTicketSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConsoleTicketSigner")
            .field("mode", &self.mode_name())
            .finish()
    }
}

impl ConsoleTicketSigner {
    /// Load a control-plane-only Ed25519 signing key from PKCS#8 PEM.
    pub fn from_ed25519_pem(pem: &[u8]) -> Result<Self, ConsoleTicketError> {
        let key = jsonwebtoken::EncodingKey::from_ed_pem(pem)
            .map_err(|e| ConsoleTicketError::InvalidKey(e.to_string()))?;
        Ok(Self {
            mode: SigningMode::Ed25519(key),
        })
    }

    /// Load a control-plane-only Ed25519 signing key from a PKCS#8 PEM file.
    pub fn from_ed25519_pem_file(path: &Path) -> Result<Self, ConsoleTicketError> {
        let pem = std::fs::read(path)
            .map_err(|e| ConsoleTicketError::KeyFile(format!("{}: {}", path.display(), e)))?;
        Self::from_ed25519_pem(&pem)
    }

    /// Legacy shared-secret HS256 signer for loopback/single-host
    /// compatibility only.
    pub fn legacy_hs256(secret: impl Into<String>) -> Result<Self, ConsoleTicketError> {
        let secret = secret.into();
        if secret.is_empty() {
            return Err(ConsoleTicketError::InvalidKey(
                "empty HS256 secret".to_string(),
            ));
        }
        Ok(Self {
            mode: SigningMode::LegacyHs256(secret.into_bytes()),
        })
    }

    pub fn is_hardened(&self) -> bool {
        matches!(self.mode, SigningMode::Ed25519(_))
    }

    pub fn mode_name(&self) -> &'static str {
        match self.mode {
            SigningMode::Ed25519(_) => "ed25519",
            SigningMode::LegacyHs256(_) => "legacy-hs256",
        }
    }

    /// Derive a verifier for `node_id` from this signer's key material.
    ///
    /// The BFF holds only the signing key on the control plane; deriving the
    /// public verifier here lets it validate self-minted tickets before
    /// forwarding them without shipping a second public-key copy in config.
    /// The derived verifier is the exact same mode as the signer: an Ed25519
    /// signer yields a hardened Ed25519 verifier (never accepting HS256) and
    /// the legacy signer yields a legacy HS256 verifier.
    pub fn verifier(
        &self,
        node_id: impl Into<String>,
    ) -> Result<ConsoleTicketVerifier, ConsoleTicketError> {
        let node_id = node_id.into();
        match &self.mode {
            SigningMode::Ed25519(key) => {
                use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
                let key_pair = Ed25519KeyPair::from_pkcs8(key.as_bytes())
                    .map_err(|e| ConsoleTicketError::InvalidKey(e.to_string()))?;
                let public_key = key_pair.public_key().as_ref();
                Ok(ConsoleTicketVerifier {
                    node_id,
                    mode: VerifyingMode::Ed25519(jsonwebtoken::DecodingKey::from_ed_der(
                        public_key,
                    )),
                })
            }
            SigningMode::LegacyHs256(secret) => {
                let secret = std::str::from_utf8(secret)
                    .map_err(|e| ConsoleTicketError::InvalidKey(e.to_string()))?;
                ConsoleTicketVerifier::legacy_hs256(secret, node_id)
            }
        }
    }

    /// Encode an explicit claim set. Used by [`Self::mint`] and tests.
    pub fn sign_claims(&self, claims: &ConsoleTicketClaims) -> Result<String, ConsoleTicketError> {
        let (alg, encoding_key) = match &self.mode {
            SigningMode::Ed25519(key) => (jsonwebtoken::Algorithm::EdDSA, key.clone()),
            SigningMode::LegacyHs256(secret) => (
                jsonwebtoken::Algorithm::HS256,
                jsonwebtoken::EncodingKey::from_secret(secret)
                    .map_err(|e| ConsoleTicketError::InvalidKey(e.to_string()))?,
            ),
        };
        let header = jsonwebtoken::Header::new(alg);
        jsonwebtoken::encode(&header, claims, &encoding_key)
            .map_err(|e| ConsoleTicketError::Encode(e.to_string()))
    }

    /// Mint a 60-second ticket for `vm_id` on `node_id` with the exact
    /// `chv:console` or `chv:console-log` audience.
    pub fn mint(
        &self,
        vm_id: &str,
        username: &str,
        node_id: &str,
        audience: &str,
    ) -> Result<String, ConsoleTicketError> {
        self.mint_with_claims(vm_id, username, node_id, audience)
            .map(|(token, _claims)| token)
    }

    /// Mint a 60-second ticket and return both the serialized token and the
    /// claims that were signed. Callers that need the non-credential `jti`
    /// for audit metadata use this without re-decoding the token.
    pub fn mint_with_claims(
        &self,
        vm_id: &str,
        username: &str,
        node_id: &str,
        audience: &str,
    ) -> Result<(String, ConsoleTicketClaims), ConsoleTicketError> {
        if audience != crate::CONSOLE_AUDIENCE && audience != crate::CONSOLE_LOG_AUDIENCE {
            return Err(ConsoleTicketError::Invalid(format!(
                "unsupported console ticket audience '{audience}'"
            )));
        }
        if vm_id.is_empty() || node_id.is_empty() || username.is_empty() {
            return Err(ConsoleTicketError::Invalid(
                "vm_id, username, and node_id must be non-empty".to_string(),
            ));
        }
        crate::validate_safe_id(vm_id)
            .map_err(|reason| ConsoleTicketError::Invalid(format!("invalid vm_id: {reason}")))?;
        if node_id.len() > crate::SAFE_ID_MAX_LEN {
            return Err(ConsoleTicketError::Invalid(
                "node_id is too long".to_string(),
            ));
        }
        let exp = crate::now_unix_secs().saturating_add(CONSOLE_TOKEN_TTL_SECS);
        let claims = ConsoleTicketClaims {
            sub: vm_id.to_string(),
            username: username.to_string(),
            aud: audience.to_string(),
            exp,
            jti: crate::gen_resource_id(),
            node_id: node_id.to_string(),
        };
        let token = self.sign_claims(&claims)?;
        Ok((token, claims))
    }
}

#[derive(Clone)]
enum VerifyingMode {
    Ed25519(jsonwebtoken::DecodingKey),
    LegacyHs256(Vec<u8>),
}

/// Validates console/boot-log tickets for one node.
#[derive(Clone)]
pub struct ConsoleTicketVerifier {
    node_id: String,
    mode: VerifyingMode,
}

impl std::fmt::Debug for ConsoleTicketVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConsoleTicketVerifier")
            .field("node_id", &self.node_id)
            .field("mode", &self.mode_name())
            .finish()
    }
}

impl ConsoleTicketVerifier {
    /// Build a verifier from a control-plane Ed25519 public key (PKCS#8 PEM).
    pub fn from_ed25519_pem(
        pem: &[u8],
        node_id: impl Into<String>,
    ) -> Result<Self, ConsoleTicketError> {
        let key = jsonwebtoken::DecodingKey::from_ed_pem(pem)
            .map_err(|e| ConsoleTicketError::InvalidKey(e.to_string()))?;
        Ok(Self {
            node_id: node_id.into(),
            mode: VerifyingMode::Ed25519(key),
        })
    }

    /// Build a verifier from an Ed25519 public-key PKCS#8 PEM file.
    pub fn from_ed25519_pem_file(
        path: &Path,
        node_id: impl Into<String>,
    ) -> Result<Self, ConsoleTicketError> {
        let pem = std::fs::read(path)
            .map_err(|e| ConsoleTicketError::KeyFile(format!("{}: {}", path.display(), e)))?;
        Self::from_ed25519_pem(&pem, node_id)
    }

    /// Legacy shared-secret HS256 verifier for loopback/single-host
    /// compatibility only.
    pub fn legacy_hs256(
        secret: impl Into<String>,
        node_id: impl Into<String>,
    ) -> Result<Self, ConsoleTicketError> {
        let secret = secret.into();
        if secret.is_empty() {
            return Err(ConsoleTicketError::InvalidKey(
                "empty HS256 secret".to_string(),
            ));
        }
        Ok(Self {
            node_id: node_id.into(),
            mode: VerifyingMode::LegacyHs256(secret.into_bytes()),
        })
    }

    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    pub fn is_hardened(&self) -> bool {
        matches!(self.mode, VerifyingMode::Ed25519(_))
    }

    pub fn mode_name(&self) -> &'static str {
        match self.mode {
            VerifyingMode::Ed25519(_) => "ed25519",
            VerifyingMode::LegacyHs256(_) => "legacy-hs256",
        }
    }

    /// Validate signature, expiry (5 s leeway), nbf, exact audience, required
    /// claims, and node binding. Returns the decoded claims on success.
    pub fn validate(
        &self,
        token: &str,
        expected_audience: &str,
    ) -> Result<ConsoleTicketClaims, ConsoleTicketError> {
        if token.is_empty() {
            return Err(ConsoleTicketError::Invalid("empty ticket".to_string()));
        }
        if token.len() > CONSOLE_TOKEN_MAX_LEN {
            return Err(ConsoleTicketError::Invalid("ticket too long".to_string()));
        }
        if expected_audience != crate::CONSOLE_AUDIENCE
            && expected_audience != crate::CONSOLE_LOG_AUDIENCE
        {
            return Err(ConsoleTicketError::Invalid(
                "unsupported expected audience".to_string(),
            ));
        }
        let (algorithm, decoding_key) = match &self.mode {
            VerifyingMode::Ed25519(key) => (jsonwebtoken::Algorithm::EdDSA, key.clone()),
            VerifyingMode::LegacyHs256(secret) => (
                jsonwebtoken::Algorithm::HS256,
                jsonwebtoken::DecodingKey::from_secret(secret)
                    .map_err(|e| ConsoleTicketError::InvalidKey(e.to_string()))?,
            ),
        };
        let mut validation = jsonwebtoken::Validation::new(algorithm);
        validation.leeway = CONSOLE_TOKEN_LEEWAY_SECS;
        validation.validate_nbf = true;
        validation.set_audience(&[expected_audience]);
        validation.set_required_spec_claims(&["exp", "aud", "sub"]);
        let claims = jsonwebtoken::decode::<ConsoleTicketClaims>(token, &decoding_key, &validation)
            .map_err(|e| ConsoleTicketError::Invalid(e.to_string()))?
            .claims;
        if claims.aud != expected_audience {
            return Err(ConsoleTicketError::Invalid("audience mismatch".to_string()));
        }
        if claims.sub.is_empty()
            || claims.jti.is_empty()
            || claims.node_id.is_empty()
            || claims.username.is_empty()
        {
            return Err(ConsoleTicketError::Invalid(
                "ticket claims must be non-empty".to_string(),
            ));
        }
        if claims.node_id != self.node_id {
            return Err(ConsoleTicketError::Invalid(
                "ticket node binding mismatch".to_string(),
            ));
        }
        Ok(claims)
    }
}

/// Expiry-aware, fail-closed consumed-ticket set keyed by `jti`.
///
/// Entries are retained until `exp + leeway`. Expired entries are pruned on
/// every consume; if the set is still at capacity, the caller fails closed
/// instead of evicting an unexpired replay record.
#[derive(Debug, Clone)]
pub struct ConsumedTicketSet {
    entries: HashMap<String, u64>,
    capacity: usize,
}

impl ConsumedTicketSet {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            capacity: capacity.max(1),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Prune entries whose retention deadline (`exp + leeway`) has passed.
    pub fn prune(&mut self, now_unix_secs: u64) {
        self.entries.retain(|_, until| *until > now_unix_secs);
    }

    /// Record `jti` as consumed until `exp + leeway`. Returns
    /// [`ConsoleTicketConsumeError::Replayed`] if the same `jti` is already
    /// live, or [`ConsoleTicketConsumeError::CapacityExhausted`] if the set is
    /// full after pruning.
    pub fn consume(
        &mut self,
        jti: &str,
        exp: u64,
        now_unix_secs: u64,
    ) -> Result<(), ConsoleTicketConsumeError> {
        self.prune(now_unix_secs);
        if self.entries.contains_key(jti) {
            return Err(ConsoleTicketConsumeError::Replayed);
        }
        if self.entries.len() >= self.capacity {
            return Err(ConsoleTicketConsumeError::CapacityExhausted);
        }
        self.entries.insert(
            jti.to_string(),
            exp.saturating_add(CONSOLE_TOKEN_LEEWAY_SECS),
        );
        Ok(())
    }
}

impl Default for ConsumedTicketSet {
    fn default() -> Self {
        Self::new(CONSUMED_CONSOLE_TICKET_CAPACITY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_NODE: &str = "node-a";

    fn legacy_signer() -> ConsoleTicketSigner {
        ConsoleTicketSigner::legacy_hs256("console-secret-0123456789abcdef0123456789")
            .expect("non-empty secret")
    }

    fn legacy_verifier() -> ConsoleTicketVerifier {
        ConsoleTicketVerifier::legacy_hs256("console-secret-0123456789abcdef0123456789", TEST_NODE)
            .expect("non-empty secret")
    }

    #[test]
    fn legacy_ticket_mint_validate_and_node_binding() {
        let signer = legacy_signer();
        let verifier = legacy_verifier();
        let token = signer
            .mint("vm-1", "admin", TEST_NODE, crate::CONSOLE_AUDIENCE)
            .expect("mint");
        let claims = verifier
            .validate(&token, crate::CONSOLE_AUDIENCE)
            .expect("validate");
        assert_eq!(claims.sub, "vm-1");
        assert_eq!(claims.node_id, TEST_NODE);
        assert_eq!(claims.aud, crate::CONSOLE_AUDIENCE);
        assert!(!claims.jti.is_empty());

        let other_node = ConsoleTicketVerifier::legacy_hs256(
            "console-secret-0123456789abcdef0123456789",
            "node-b",
        )
        .unwrap();
        assert!(other_node
            .validate(&token, crate::CONSOLE_AUDIENCE)
            .is_err());
        assert!(verifier
            .validate(&token, crate::CONSOLE_LOG_AUDIENCE)
            .is_err());
    }

    #[test]
    fn different_instances_produce_unique_jti_and_tokens() {
        let signer = legacy_signer();
        let a = signer
            .mint("vm-1", "admin", TEST_NODE, crate::CONSOLE_AUDIENCE)
            .unwrap();
        let b = signer
            .mint("vm-1", "admin", TEST_NODE, crate::CONSOLE_AUDIENCE)
            .unwrap();
        assert_ne!(a, b);
        let va = legacy_verifier()
            .validate(&a, crate::CONSOLE_AUDIENCE)
            .unwrap();
        let vb = legacy_verifier()
            .validate(&b, crate::CONSOLE_AUDIENCE)
            .unwrap();
        assert_ne!(va.jti, vb.jti);
    }

    #[test]
    fn expired_ticket_is_rejected_beyond_leeway() {
        let signer = legacy_signer();
        let verifier = legacy_verifier();
        let exp = crate::now_unix_secs().saturating_sub(30);
        let claims = ConsoleTicketClaims {
            sub: "vm-1".into(),
            username: "admin".into(),
            aud: crate::CONSOLE_AUDIENCE.into(),
            exp,
            jti: "jti-expired".into(),
            node_id: TEST_NODE.into(),
        };
        let token = signer.sign_claims(&claims).unwrap();
        assert!(verifier.validate(&token, crate::CONSOLE_AUDIENCE).is_err());
    }

    #[test]
    fn ticket_within_leeway_is_accepted() {
        let signer = legacy_signer();
        let verifier = legacy_verifier();
        let exp = crate::now_unix_secs().saturating_sub(1);
        let claims = ConsoleTicketClaims {
            sub: "vm-1".into(),
            username: "admin".into(),
            aud: crate::CONSOLE_AUDIENCE.into(),
            exp,
            jti: "jti-leeway".into(),
            node_id: TEST_NODE.into(),
        };
        let token = signer.sign_claims(&claims).unwrap();
        assert!(verifier.validate(&token, crate::CONSOLE_AUDIENCE).is_ok());
    }

    #[test]
    fn missing_jti_or_node_id_is_rejected() {
        let secret = b"console-secret-0123456789abcdef0123456789";
        for claims in [
            serde_json::json!({
                "sub": "vm-1", "username": "admin", "aud": crate::CONSOLE_AUDIENCE,
                "exp": crate::now_unix_secs() + 60, "node_id": TEST_NODE,
            }),
            serde_json::json!({
                "sub": "vm-1", "username": "admin", "aud": crate::CONSOLE_AUDIENCE,
                "exp": crate::now_unix_secs() + 60, "jti": "jti-1",
            }),
        ] {
            let token = jsonwebtoken::encode(
                &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
                &claims,
                &jsonwebtoken::EncodingKey::from_secret(secret).unwrap(),
            )
            .unwrap();
            assert!(legacy_verifier()
                .validate(&token, crate::CONSOLE_AUDIENCE)
                .is_err());
        }
    }

    #[test]
    fn unsupported_audience_is_rejected_by_mint_and_validate() {
        let signer = legacy_signer();
        assert!(signer
            .mint("vm-1", "admin", TEST_NODE, "chv:session")
            .is_err());
        assert!(legacy_verifier()
            .validate("not-a-token", "chv:session")
            .is_err());
    }

    #[test]
    fn consumed_set_replay_and_fail_closed_capacity() {
        let mut set = ConsumedTicketSet::new(2);
        let now = 1_000;
        assert!(set.consume("jti-1", now + 60, now).is_ok());
        assert_eq!(
            set.consume("jti-1", now + 60, now),
            Err(ConsoleTicketConsumeError::Replayed)
        );
        assert!(set.consume("jti-2", now + 60, now).is_ok());
        // Full with unexpired entries: must fail closed, not evict.
        assert_eq!(
            set.consume("jti-3", now + 60, now),
            Err(ConsoleTicketConsumeError::CapacityExhausted)
        );
        // Once the first entries expire (+ leeway), capacity frees up.
        let later = now + 60 + CONSOLE_TOKEN_LEEWAY_SECS + 1;
        assert!(set.consume("jti-3", later + 60, later).is_ok());
    }

    const TEST_ED_PRIVATE_PEM: &[u8] = b"-----BEGIN PRIVATE KEY-----\n\
MC4CAQAwBQYDK2VwBCIEIDjqRHI5R6Itt2l90bJz3pcTRtmRoMCjoYgrJJ01eXz+\n\
-----END PRIVATE KEY-----\n";
    const TEST_ED_PUBLIC_PEM: &[u8] = b"-----BEGIN PUBLIC KEY-----\n\
MCowBQYDK2VwAyEAYV/ZeZtDQigC13EoxHxNXnXBsKz8atJjxuWy1Vz2e6U=\n\
-----END PUBLIC KEY-----\n";
    const TEST_OTHER_ED_PRIVATE_PEM: &[u8] = b"-----BEGIN PRIVATE KEY-----\n\
MC4CAQAwBQYDK2VwBCIEIGXK1W0ww1H4cW/CAnTSHQl2teQGO4FDikpa5GtxTkrg\n\
-----END PRIVATE KEY-----\n";

    #[test]
    fn ed25519_ticket_mints_and_verifies_with_public_key_only() {
        let signer = ConsoleTicketSigner::from_ed25519_pem(TEST_ED_PRIVATE_PEM).unwrap();
        assert!(signer.is_hardened());
        let verifier =
            ConsoleTicketVerifier::from_ed25519_pem(TEST_ED_PUBLIC_PEM, TEST_NODE).unwrap();
        assert!(verifier.is_hardened());
        let token = signer
            .mint("vm-1", "admin", TEST_NODE, crate::CONSOLE_AUDIENCE)
            .unwrap();
        let header = jsonwebtoken::decode_header(&token).unwrap();
        assert_eq!(header.alg, jsonwebtoken::Algorithm::EdDSA);
        let claims = verifier.validate(&token, crate::CONSOLE_AUDIENCE).unwrap();
        assert_eq!(claims.sub, "vm-1");
        assert_eq!(claims.node_id, TEST_NODE);
        assert!(verifier
            .validate(&token, crate::CONSOLE_LOG_AUDIENCE)
            .is_err());
    }

    #[test]
    fn hardened_verifier_rejects_legacy_hs256_and_other_signing_key() {
        let hardened =
            ConsoleTicketVerifier::from_ed25519_pem(TEST_ED_PUBLIC_PEM, TEST_NODE).unwrap();
        let legacy_token = legacy_signer()
            .mint("vm-1", "admin", TEST_NODE, crate::CONSOLE_AUDIENCE)
            .unwrap();
        assert!(hardened
            .validate(&legacy_token, crate::CONSOLE_AUDIENCE)
            .is_err());

        let other_signer =
            ConsoleTicketSigner::from_ed25519_pem(TEST_OTHER_ED_PRIVATE_PEM).unwrap();
        let other_token = other_signer
            .mint("vm-1", "admin", TEST_NODE, crate::CONSOLE_AUDIENCE)
            .unwrap();
        assert!(hardened
            .validate(&other_token, crate::CONSOLE_AUDIENCE)
            .is_err());

        let hardened_signer = ConsoleTicketSigner::from_ed25519_pem(TEST_ED_PRIVATE_PEM).unwrap();
        let hardened_token = hardened_signer
            .mint("vm-1", "admin", TEST_NODE, crate::CONSOLE_AUDIENCE)
            .unwrap();
        assert!(legacy_verifier()
            .validate(&hardened_token, crate::CONSOLE_AUDIENCE)
            .is_err());
    }

    #[test]
    fn signer_derived_verifier_accepts_own_ticket_and_rejects_forgery() {
        let signer = ConsoleTicketSigner::from_ed25519_pem(TEST_ED_PRIVATE_PEM).unwrap();
        let verifier = signer.verifier(TEST_NODE).unwrap();
        assert!(verifier.is_hardened());
        assert_eq!(verifier.node_id(), TEST_NODE);

        let token = signer
            .mint("vm-1", "admin", TEST_NODE, crate::CONSOLE_AUDIENCE)
            .unwrap();
        let claims = verifier.validate(&token, crate::CONSOLE_AUDIENCE).unwrap();
        assert_eq!(claims.sub, "vm-1");
        assert_eq!(claims.node_id, TEST_NODE);

        // Wrong node binding, wrong audience, expired, and legacy tickets are
        // all refused by the derived hard verifier.
        let other_node = signer.verifier("node-b").unwrap();
        assert!(other_node
            .validate(&token, crate::CONSOLE_AUDIENCE)
            .is_err());
        assert!(verifier
            .validate(&token, crate::CONSOLE_LOG_AUDIENCE)
            .is_err());
        let expired = ConsoleTicketClaims {
            sub: "vm-1".into(),
            username: "admin".into(),
            aud: crate::CONSOLE_AUDIENCE.into(),
            exp: crate::now_unix_secs().saturating_sub(30),
            jti: "jti-expired-derived".into(),
            node_id: TEST_NODE.into(),
        };
        let expired_token = signer.sign_claims(&expired).unwrap();
        assert!(verifier
            .validate(&expired_token, crate::CONSOLE_AUDIENCE)
            .is_err());
        let legacy_token = legacy_signer()
            .mint("vm-1", "admin", TEST_NODE, crate::CONSOLE_AUDIENCE)
            .unwrap();
        assert!(verifier
            .validate(&legacy_token, crate::CONSOLE_AUDIENCE)
            .is_err());

        let other_signer =
            ConsoleTicketSigner::from_ed25519_pem(TEST_OTHER_ED_PRIVATE_PEM).unwrap();
        let forged = other_signer
            .mint("vm-1", "admin", TEST_NODE, crate::CONSOLE_AUDIENCE)
            .unwrap();
        assert!(verifier.validate(&forged, crate::CONSOLE_AUDIENCE).is_err());
    }

    #[test]
    fn legacy_signer_derived_verifier_is_legacy_only() {
        let signer = legacy_signer();
        let verifier = signer.verifier(TEST_NODE).unwrap();
        assert!(!verifier.is_hardened());
        let token = signer
            .mint("vm-1", "admin", TEST_NODE, crate::CONSOLE_AUDIENCE)
            .unwrap();
        assert!(verifier.validate(&token, crate::CONSOLE_AUDIENCE).is_ok());
        let hardened = ConsoleTicketSigner::from_ed25519_pem(TEST_ED_PRIVATE_PEM).unwrap();
        let hardened_token = hardened
            .mint("vm-1", "admin", TEST_NODE, crate::CONSOLE_AUDIENCE)
            .unwrap();
        assert!(verifier
            .validate(&hardened_token, crate::CONSOLE_AUDIENCE)
            .is_err());
    }

    #[test]
    fn invalid_key_material_fails_closed() {
        assert!(ConsoleTicketSigner::from_ed25519_pem(b"not-a-key").is_err());
        assert!(ConsoleTicketVerifier::from_ed25519_pem(b"not-a-key", TEST_NODE).is_err());
        // A private key is not a public verification key.
        assert!(ConsoleTicketVerifier::from_ed25519_pem(TEST_ED_PRIVATE_PEM, TEST_NODE).is_err());
    }

    #[test]
    fn configured_key_paths_load_sign_with_public_key_only_and_fail_closed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let signing_path = dir.path().join("console-ticket-signing.pem");
        let verify_path = dir.path().join("console-ticket-verify.pem");
        std::fs::write(&signing_path, TEST_ED_PRIVATE_PEM).expect("write signing key");
        std::fs::write(&verify_path, TEST_ED_PUBLIC_PEM).expect("write verify key");

        let signer = ConsoleTicketSigner::from_ed25519_pem_file(&signing_path)
            .expect("configured signing key path loads");
        assert!(signer.is_hardened());
        let verifier = ConsoleTicketVerifier::from_ed25519_pem_file(&verify_path, TEST_NODE)
            .expect("configured verify key path loads");
        assert!(verifier.is_hardened());

        let token = signer
            .mint("vm-1", "admin", TEST_NODE, crate::CONSOLE_AUDIENCE)
            .expect("sign with file-loaded key");
        let claims = verifier
            .validate(&token, crate::CONSOLE_AUDIENCE)
            .expect("verify with file-loaded public key");
        assert_eq!(claims.sub, "vm-1");
        assert_eq!(claims.node_id, TEST_NODE);

        // A node with a different identity refuses the same ticket.
        let other_node = ConsoleTicketVerifier::from_ed25519_pem_file(&verify_path, "node-other")
            .expect("verify key loads for other node");
        assert!(other_node
            .validate(&token, crate::CONSOLE_AUDIENCE)
            .is_err());

        // Missing paths, swapped key roles, and malformed files fail closed.
        assert!(
            ConsoleTicketSigner::from_ed25519_pem_file(&dir.path().join("missing.pem")).is_err()
        );
        assert!(ConsoleTicketVerifier::from_ed25519_pem_file(
            &dir.path().join("missing.pem"),
            TEST_NODE
        )
        .is_err());
        assert!(
            ConsoleTicketSigner::from_ed25519_pem_file(&verify_path).is_err(),
            "public verification key must not load as a private signer"
        );
        assert!(
            ConsoleTicketVerifier::from_ed25519_pem_file(&signing_path, TEST_NODE).is_err(),
            "private signing key must not load as a public verifier"
        );
    }

    #[test]
    fn consumed_set_retains_until_exp_plus_leeway() {
        let mut set = ConsumedTicketSet::new(8);
        let now = 1_000;
        let exp = now + 60;
        assert!(set.consume("jti-1", exp, now).is_ok());
        // Still retained at exp + leeway - 1.
        assert_eq!(
            set.consume("jti-1", exp, exp + CONSOLE_TOKEN_LEEWAY_SECS - 1),
            Err(ConsoleTicketConsumeError::Replayed)
        );
        // Pruned once now >= exp + leeway.
        assert!(set
            .consume("jti-1", exp, exp + CONSOLE_TOKEN_LEEWAY_SECS)
            .is_ok());
    }
}
