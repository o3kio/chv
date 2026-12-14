//! Shared seed-image inspection helpers.
//!
//! A disk seed is materialised as the volume's raw artifact before any
//! guest boots. The capacity a caller records (`size_bytes`) must never be
//! smaller than what the materialisation will occupy, or the backend would
//! silently create more storage than the control plane recorded. The stord
//! materialisation guard and the agent's legacy-create preflight must apply
//! exactly the same rule, so both call these helpers instead of keeping
//! private copies that can drift.

use chv_errors::ChvError;
use std::path::Path;

/// The four-byte qcow2 container magic (`QFI\xfb`).
///
/// Shared by every image inspection path so a qcow2 container is recognised
/// (and therefore not mistaken for a raw partition table) from one constant.
pub const QCOW2_MAGIC: &[u8; 4] = b"QFI\xfb";

/// Detect a seed image's container kind from its four-byte magic.
///
/// Only the qcow2 magic (`QFI\xfb`) is recognised; everything else
/// (including an unreadable file) is treated as raw, which preserves the
/// historical autodetect behaviour.
pub fn detect_kind(path: &Path) -> String {
    if let Ok(mut f) = std::fs::File::open(path) {
        let mut buf = [0u8; 4];
        if std::io::Read::read_exact(&mut f, &mut buf).is_ok() && &buf == QCOW2_MAGIC {
            return "qcow2".to_string();
        }
    }
    "raw".to_string()
}

/// The length the seed will occupy once materialized as the volume's raw
/// artifact — before any copy or conversion touches the destination.
///
/// A raw seed's length is its on-disk length. A qcow2 seed is converted to
/// raw by the backend's conversion step, whose output length is the image's
/// virtual size, so query that (via `qemu-img`) instead of the much smaller
/// qcow2 container length. Querying it up front lets the backend refuse an
/// undersized request before creating any file, temp artifact, or session,
/// and lets the legacy create accept refuse the same request before it
/// journals a desired state that can never materialize.
///
/// A qcow2 seed therefore needs `qemu-img` (the `qemu-utils` package, already
/// a stord dependency); raw seeds never invoke it. A missing/unreadable
/// qcow2 seed or a failed `qemu-img` query is [`ChvError::BackendUnavailable`]
/// so callers keep their existing retry class rather than treating it as a
/// deterministic caller error.
pub fn seed_materialized_len(seed_path: &Path) -> Result<u64, ChvError> {
    if detect_kind(seed_path) == "qcow2" {
        let output = std::process::Command::new("qemu-img")
            .args(["info", "-f", "qcow2", "--output=json"])
            .arg(seed_path)
            .output();
        return match output {
            Ok(out) if out.status.success() => {
                let info: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|e| {
                    ChvError::BackendUnavailable {
                        backend: "local".to_string(),
                        reason: format!(
                            "failed to parse qemu-img info for seed image {}: {}",
                            seed_path.display(),
                            e
                        ),
                    }
                })?;
                info.get("virtual-size")
                    .and_then(serde_json::Value::as_u64)
                    .ok_or_else(|| ChvError::BackendUnavailable {
                        backend: "local".to_string(),
                        reason: format!(
                            "qemu-img info for seed image {} did not report a virtual-size",
                            seed_path.display()
                        ),
                    })
            }
            Ok(out) => Err(ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!(
                    "qemu-img info failed for seed image {} with {}: {}",
                    seed_path.display(),
                    out.status,
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: "seed image is qcow2 but qemu-img is not installed; install qemu-utils or convert the image to raw".to_string(),
                })
            }
            Err(e) => Err(ChvError::BackendUnavailable {
                backend: "local".to_string(),
                reason: format!(
                    "failed to run qemu-img info for seed image {}: {}",
                    seed_path.display(),
                    e
                ),
            }),
        };
    }

    std::fs::metadata(seed_path)
        .map(|metadata| metadata.len())
        .map_err(|e| ChvError::BackendUnavailable {
            backend: "local".to_string(),
            reason: format!("failed to stat seed image {}: {}", seed_path.display(), e),
        })
}
