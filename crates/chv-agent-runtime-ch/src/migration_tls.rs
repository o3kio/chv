//! Runtime-side hook for ADR-056 migration TLS materialization.
//!
//! The runtime crate intentionally has no certificate-generation dependencies:
//! the agent composition supplies a materializer backed by the committed
//! generation identity. The runtime only resolves the role snapshot before
//! durable intent/standby side effects and cleans it up after the CH worker
//! terminates.

use async_trait::async_trait;
use chv_errors::ChvError;
use std::path::{Path, PathBuf};

/// Materializes and cleans up confined per-migration TLS snapshots.
#[async_trait]
pub trait MigrationTlsMaterializer: Send + Sync {
    /// Validate the agent's current migration identity, ensure it matches the
    /// expected CA fingerprint, and atomically materialize the role snapshot
    /// under `{runtime_dir}/migration-tls/<vm>/<migration>/<role>/`.
    async fn materialize(
        &self,
        vm_id: &str,
        migration_id: &str,
        role: &str,
        expected_ca_sha256: &str,
    ) -> Result<PathBuf, ChvError>;

    /// Best-effort cleanup after a CH worker has terminated and no longer
    /// needs the snapshot. Implementations must remain confined and
    /// non-destructive.
    async fn cleanup(&self, tls_dir: &Path, role: &str);
}
