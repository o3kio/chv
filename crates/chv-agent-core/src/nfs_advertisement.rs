//! NFS class advertisement from a qualified operator-provided mount (E07.1c).
//!
//! The agent advertises the interim `nfs` class only when ADR-031 §1.1
//! qualification passes *and* the node's stord backend is the file backend
//! that will serve the class. Probe facts are reported whenever
//! `[storage.nfs] enabled`, even when the probe failed, so the control plane
//! can show why the class is not offered.
//!
//! This module never mounts anything and never fails an inventory report: a
//! failed, timed-out, or panicking probe is reported as facts with an error
//! status and `advertise_class = false`.

use futures_util::FutureExt;
use std::panic::AssertUnwindSafe;
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::warn;

use chv_config::NfsStorageConfig;
use chv_hypervisor_api::resources::DEFAULT_BACKEND_CLASS;
use control_plane_node_api::control_plane_node_api as proto;

use crate::nfs_mount::{NfsMountConfig, NfsMountError, NfsMountFacts, NfsProber};

/// Probe facts plus the advertisement decision for one inventory cycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NfsInventoryReport {
    pub facts: NfsMountFacts,
    /// True only when the mount qualifies AND the file backend serves it.
    pub advertise_class: bool,
}

/// Decide what to report from already-collected facts. Returns `None` when
/// the feature is disabled (the control plane deletes any persisted row).
///
/// Advertisement requires every ADR-031 §1.1 gate: a successful probe
/// (`error_code.is_none()`), a writable export, preserved holes, and the
/// node's stord backend being the file backend (`local`). `require_sparse`
/// only downgrades the probe's error status; it never makes a
/// non-sparse-capable export advertiseable.
pub fn nfs_inventory_report(
    cfg: &NfsStorageConfig,
    backend_class: &str,
    facts: NfsMountFacts,
) -> Option<NfsInventoryReport> {
    if !cfg.enabled {
        return None;
    }
    let advertise_class = facts.error_code.is_none()
        && facts.writable
        && facts.sparse_capable
        && backend_class == DEFAULT_BACKEND_CLASS;
    Some(NfsInventoryReport {
        facts,
        advertise_class,
    })
}

/// Map probe facts onto the inventory proto message. The status enum maps
/// one-to-one with the store's `NfsMountStatus` spellings (E07.1b).
pub fn to_proto_facts(facts: &NfsMountFacts) -> proto::NfsMountFacts {
    proto::NfsMountFacts {
        mount_path: facts.mount_path.clone(),
        export_source: facts.export_source.clone().unwrap_or_default(),
        fsid: facts.fsid.clone().unwrap_or_default(),
        fstype: facts.fstype.clone().unwrap_or_default(),
        version: facts.version.clone().unwrap_or_default(),
        options: facts.options.clone().unwrap_or_default(),
        writable: facts.writable,
        sparse_capable: facts.sparse_capable,
        uid: facts.uid,
        gid: facts.gid,
        capacity_bytes: facts.capacity_bytes,
        available_bytes: facts.available_bytes,
        validated_unix_ms: facts.validated_unix_ms,
        status: proto_status(facts.error_code).into(),
        detail: facts.detail.clone().unwrap_or_default(),
    }
}

/// One-to-one error-code → proto status mapping. `None` (success) is `OK`.
pub fn proto_status(error_code: Option<NfsMountError>) -> proto::NfsMountStatus {
    match error_code {
        None => proto::NfsMountStatus::Ok,
        Some(NfsMountError::Unmounted) => proto::NfsMountStatus::Unmounted,
        Some(NfsMountError::WrongFstype) => proto::NfsMountStatus::WrongFstype,
        Some(NfsMountError::VersionUnsupported) => proto::NfsMountStatus::VersionUnsupported,
        Some(NfsMountError::SoftMount) => proto::NfsMountStatus::SoftMount,
        Some(NfsMountError::ReadOnly) => proto::NfsMountStatus::ReadOnly,
        Some(NfsMountError::SparseUnsupported) => proto::NfsMountStatus::SparseUnsupported,
        Some(NfsMountError::ProbeHung) => proto::NfsMountStatus::ProbeHung,
        Some(NfsMountError::ProbeIo) => proto::NfsMountStatus::ProbeIo,
    }
}

/// Run one bounded probe for an inventory cycle through the process-wide
/// [`NfsProber`]. `None` when disabled; a panicking probe is converted to
/// `ProbeIo` facts instead of unwinding into the inventory sender. When a
/// previous probe is still stuck in the mount, the prober returns
/// `ProbeHung` facts without spawning another thread.
pub async fn probe_for_inventory(
    cfg: &NfsStorageConfig,
    backend_class: &str,
    prober: &NfsProber,
) -> Option<NfsInventoryReport> {
    if !cfg.enabled {
        return None;
    }

    let facts = match cfg.mount_path.as_ref() {
        Some(mount_path) => {
            let probe_config = NfsMountConfig {
                mount_path: mount_path.clone(),
                probe_timeout_ms: cfg.probe_timeout_ms,
                allow_v3_fallback: cfg.allow_v3_fallback,
                require_sparse: cfg.require_sparse,
            };
            match AssertUnwindSafe(prober.probe(&probe_config))
                .catch_unwind()
                .await
            {
                Ok(facts) => facts,
                Err(_) => {
                    warn!(
                        path = %mount_path.display(),
                        "NFS mount probe panicked; reporting ProbeIo instead of failing inventory"
                    );
                    failure_facts(
                        mount_path.to_string_lossy().into_owned(),
                        NfsMountError::ProbeIo,
                        "NFS probe panicked",
                    )
                }
            }
        }
        None => {
            // Config validation refuses this at startup, but a
            // programmatically constructed config must not panic or silently
            // advertise. Report the misconfiguration as Unmounted facts.
            warn!("storage.nfs.enabled without storage.nfs.mount_path; reporting Unmounted facts");
            failure_facts(
                String::new(),
                NfsMountError::Unmounted,
                "storage.nfs.enabled requires storage.nfs.mount_path",
            )
        }
    };

    nfs_inventory_report(cfg, backend_class, facts)
}

fn failure_facts(mount_path: String, error_code: NfsMountError, detail: &str) -> NfsMountFacts {
    NfsMountFacts {
        mount_path,
        validated_unix_ms: now_unix_ms(),
        error_code: Some(error_code),
        detail: Some(detail.to_string()),
        ..NfsMountFacts::default()
    }
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn config(enabled: bool) -> NfsStorageConfig {
        NfsStorageConfig {
            enabled,
            mount_path: enabled.then(|| PathBuf::from("/mnt/chv-shared")),
            probe_timeout_ms: 2_000,
            allow_v3_fallback: false,
            require_sparse: true,
        }
    }

    fn facts(error_code: Option<NfsMountError>) -> NfsMountFacts {
        NfsMountFacts {
            mount_path: "/mnt/chv-shared".into(),
            export_source: Some("10.0.0.5:/export/chv".into()),
            fstype: Some("nfs4".into()),
            version: Some("4.1".into()),
            options: Some("rw,vers=4.1,hard,timeo=600".into()),
            fsid: Some("00000000000000ab".into()),
            writable: error_code.is_none(),
            sparse_capable: error_code.is_none(),
            uid: Some(9_001),
            gid: Some(9_002),
            capacity_bytes: 1_099_511_627_776,
            available_bytes: 824_633_720_832,
            validated_unix_ms: 1_700_000_000_000,
            error_code,
            detail: error_code.map(|code| format!("{code:?}")),
        }
    }

    #[test]
    fn disabled_reports_nothing() {
        assert!(nfs_inventory_report(&config(false), "local", facts(None)).is_none());
    }

    #[test]
    fn qualified_local_mount_advertises() {
        let report = nfs_inventory_report(&config(true), "local", facts(None))
            .expect("enabled reports facts");
        assert!(report.advertise_class);
        assert_eq!(report.facts.error_code, None);
    }

    #[test]
    fn every_probe_error_reports_facts_but_never_advertises() {
        for error in [
            NfsMountError::Unmounted,
            NfsMountError::WrongFstype,
            NfsMountError::VersionUnsupported,
            NfsMountError::SoftMount,
            NfsMountError::ReadOnly,
            NfsMountError::SparseUnsupported,
            NfsMountError::ProbeHung,
            NfsMountError::ProbeIo,
        ] {
            let report = nfs_inventory_report(&config(true), "local", facts(Some(error)))
                .expect("enabled always reports facts");
            assert!(!report.advertise_class, "{error:?} must not advertise");
            assert_eq!(report.facts.error_code, Some(error));
            assert_eq!(
                report.facts.detail.as_deref(),
                Some(format!("{error:?}").as_str()),
                "probe detail must be preserved"
            );
        }
    }

    #[test]
    fn sparse_flag_false_never_advertises_even_when_waived() {
        let mut cfg = config(true);
        cfg.require_sparse = false;
        let mut non_sparse = facts(None);
        non_sparse.sparse_capable = false;

        let report =
            nfs_inventory_report(&cfg, "local", non_sparse).expect("enabled reports facts");
        assert!(!report.advertise_class);
        assert_eq!(report.facts.error_code, None);
        assert!(!report.facts.sparse_capable);
    }

    #[test]
    fn non_file_backends_never_advertise() {
        for backend in ["lvm", "ceph", "iscsi", "local-file", ""] {
            let report = nfs_inventory_report(&config(true), backend, facts(None))
                .expect("enabled reports facts");
            assert!(
                !report.advertise_class,
                "backend {backend:?} must not advertise nfs"
            );
        }
    }

    #[test]
    fn non_writable_mount_never_advertises() {
        let mut read_only = facts(None);
        read_only.writable = false;
        let report =
            nfs_inventory_report(&config(true), "local", read_only).expect("enabled reports facts");
        assert!(!report.advertise_class);
    }

    #[test]
    fn to_proto_facts_maps_every_field() {
        let facts = facts(None);
        let proto_facts = to_proto_facts(&facts);

        assert_eq!(proto_facts.mount_path, "/mnt/chv-shared");
        assert_eq!(proto_facts.export_source, "10.0.0.5:/export/chv");
        assert_eq!(proto_facts.fsid, "00000000000000ab");
        assert_eq!(proto_facts.fstype, "nfs4");
        assert_eq!(proto_facts.version, "4.1");
        assert_eq!(proto_facts.options, "rw,vers=4.1,hard,timeo=600");
        assert!(proto_facts.writable);
        assert!(proto_facts.sparse_capable);
        assert_eq!(proto_facts.uid, Some(9_001));
        assert_eq!(proto_facts.gid, Some(9_002));
        assert_eq!(proto_facts.capacity_bytes, 1_099_511_627_776);
        assert_eq!(proto_facts.available_bytes, 824_633_720_832);
        assert_eq!(proto_facts.validated_unix_ms, 1_700_000_000_000);
        assert_eq!(proto_facts.status, proto::NfsMountStatus::Ok as i32);
        assert_eq!(proto_facts.detail, "");
    }

    #[test]
    fn to_proto_facts_maps_every_error_code() {
        let cases = [
            (None, proto::NfsMountStatus::Ok),
            (
                Some(NfsMountError::Unmounted),
                proto::NfsMountStatus::Unmounted,
            ),
            (
                Some(NfsMountError::WrongFstype),
                proto::NfsMountStatus::WrongFstype,
            ),
            (
                Some(NfsMountError::VersionUnsupported),
                proto::NfsMountStatus::VersionUnsupported,
            ),
            (
                Some(NfsMountError::SoftMount),
                proto::NfsMountStatus::SoftMount,
            ),
            (
                Some(NfsMountError::ReadOnly),
                proto::NfsMountStatus::ReadOnly,
            ),
            (
                Some(NfsMountError::SparseUnsupported),
                proto::NfsMountStatus::SparseUnsupported,
            ),
            (
                Some(NfsMountError::ProbeHung),
                proto::NfsMountStatus::ProbeHung,
            ),
            (Some(NfsMountError::ProbeIo), proto::NfsMountStatus::ProbeIo),
        ];

        for (error, expected) in cases {
            assert_eq!(
                to_proto_facts(&facts(error)).status,
                expected as i32,
                "error {error:?}"
            );
        }
    }

    #[test]
    fn to_proto_facts_keeps_absent_uid_gid_none() {
        let mut facts = facts(None);
        facts.uid = None;
        facts.gid = None;
        let proto_facts = to_proto_facts(&facts);
        assert_eq!(proto_facts.uid, None);
        assert_eq!(proto_facts.gid, None);
    }

    #[tokio::test]
    async fn disabled_probe_does_not_probe_or_report() {
        let prober = NfsProber::new();
        assert!(probe_for_inventory(&config(false), "local", &prober)
            .await
            .is_none());
    }
}
