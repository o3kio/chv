//! Shared ADR-022 v1 boot-identity validation for control-plane admission
//! and dispatch.
//!
//! Migration admission, destination definition construction, and agent spec
//! construction must agree on what a well-formed v1 boot identity is, fail
//! closed on partial/unknown/cross-mode rows, and never substitute a
//! configured default artifact identity. This module is the single source of
//! truth for those checks.

use chv_controlplane_store::StorePool;
use chv_errors::ChvError;

const BOOT_ARTIFACT_SET_MISSING: &str = "BOOT_ARTIFACT_SET_MISSING";
const BOOT_ARTIFACT_UNAVAILABLE: &str = "BOOT_ARTIFACT_UNAVAILABLE";
const MIGRATION_BOOT_IDENTITY_INVALID: &str = "MIGRATION_BOOT_IDENTITY_INVALID";
const MIGRATION_BOOT_ARCHITECTURE_UNRESOLVED: &str = "MIGRATION_BOOT_ARCHITECTURE_UNRESOLVED";

fn invalid(field: &str, reason: impl Into<String>) -> ChvError {
    ChvError::InvalidArgument {
        field: field.to_string(),
        reason: reason.into(),
    }
}

fn precondition(code: &str, reason: impl Into<String>) -> ChvError {
    ChvError::Precondition {
        code: code.to_string(),
        reason: reason.into(),
    }
}

/// Borrowed durable v1 boot-identity columns from `vm_desired_state`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BootContractFields<'a> {
    pub boot_contract_version: Option<i64>,
    pub boot_v1_mode: Option<&'a str>,
    pub boot_ref_digest: Option<&'a str>,
    pub boot_cmdline: Option<&'a str>,
    pub boot_kernel_release: Option<&'a str>,
    pub boot_ref_size_bytes: Option<i64>,
    pub boot_ref_media_type: Option<&'a str>,
    pub boot_ref_architecture: Option<&'a str>,
}

impl BootContractFields<'_> {
    fn has_v1_boot_field(&self) -> bool {
        self.boot_v1_mode.is_some()
            || self.boot_ref_digest.is_some()
            || self.boot_cmdline.is_some()
            || self.boot_kernel_release.is_some()
            || self.boot_ref_size_bytes.is_some()
            || self.boot_ref_media_type.is_some()
            || self.boot_ref_architecture.is_some()
    }
}

/// Validated durable v1 boot identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ValidatedBootContract {
    /// `boot_contract_version IS NULL` and every v1 boot column is NULL.
    Legacy,
    Firmware {
        firmware: cellhv_core_types::BootArtifactRef,
    },
    DirectKernel {
        boot_set: cellhv_core_types::BootArtifactSetRef,
        cmdline: String,
        kernel_release: Option<String>,
    },
}

fn normalize_architecture(field: &str, raw: &str) -> Result<String, ChvError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(invalid(field, "must not be empty"));
    }
    if trimmed.len() > 64 || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(invalid(
            field,
            "must be a bounded architecture token without whitespace or control characters",
        ));
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Validate one durable v1 boot identity.
///
/// Legacy rows are valid only when every v1 column is NULL. A v1 row must
/// carry a known mode, only its mode-specific columns, and all required
/// content identity fields; errors are typed and never fall back to legacy or
/// configured defaults.
pub(crate) fn validate_boot_contract(
    vm_id: &str,
    fields: BootContractFields<'_>,
) -> Result<ValidatedBootContract, ChvError> {
    match fields.boot_contract_version {
        None if fields.has_v1_boot_field() => Err(invalid(
            "boot_contract_version",
            format!(
                "vm {vm_id} has partial v1 boot identity columns without boot_contract_version; refusing legacy fallback"
            ),
        )),
        None => Ok(ValidatedBootContract::Legacy),
        Some(1) => match fields.boot_v1_mode {
            Some("direct_kernel") => {
                for (field, populated) in [
                    ("boot_ref_size_bytes", fields.boot_ref_size_bytes.is_some()),
                    ("boot_ref_media_type", fields.boot_ref_media_type.is_some()),
                    (
                        "boot_ref_architecture",
                        fields.boot_ref_architecture.is_some(),
                    ),
                ] {
                    if populated {
                        return Err(invalid(
                            field,
                            format!(
                                "vm {vm_id} has forbidden firmware field {field} on a v1 direct_kernel row"
                            ),
                        ));
                    }
                }
                let digest = fields.boot_ref_digest.ok_or_else(|| {
                    precondition(
                        BOOT_ARTIFACT_SET_MISSING,
                        format!(
                            "vm {vm_id} has v1 direct_kernel desired state without a boot_set digest"
                        ),
                    )
                })?;
                let boot_set = cellhv_core_types::BootArtifactSetRef::new(digest)?;
                let cmdline = fields.boot_cmdline.ok_or_else(|| {
                    precondition(
                        BOOT_ARTIFACT_SET_MISSING,
                        format!("vm {vm_id} has v1 direct_kernel desired state without a cmdline"),
                    )
                })?;
                cellhv_core_types::validate_boot_cmdline("cmdline", cmdline)?;
                if let Some(release) = fields.boot_kernel_release {
                    cellhv_core_types::validate_boot_kernel_release(release)?;
                }
                Ok(ValidatedBootContract::DirectKernel {
                    boot_set,
                    cmdline: cmdline.to_string(),
                    kernel_release: fields.boot_kernel_release.map(str::to_string),
                })
            }
            Some("firmware") => {
                for (field, populated) in [
                    ("boot_cmdline", fields.boot_cmdline.is_some()),
                    ("boot_kernel_release", fields.boot_kernel_release.is_some()),
                ] {
                    if populated {
                        return Err(invalid(
                            field,
                            format!(
                                "vm {vm_id} has forbidden direct-kernel field {field} on a v1 firmware row"
                            ),
                        ));
                    }
                }
                let digest = fields.boot_ref_digest.ok_or_else(|| {
                    precondition(
                        BOOT_ARTIFACT_UNAVAILABLE,
                        format!(
                            "vm {vm_id} has v1 firmware desired state without a firmware artifact digest"
                        ),
                    )
                })?;
                let size_bytes = fields
                    .boot_ref_size_bytes
                    .and_then(|size| u64::try_from(size).ok())
                    .ok_or_else(|| {
                        precondition(
                            BOOT_ARTIFACT_UNAVAILABLE,
                            format!(
                                "vm {vm_id} has v1 firmware desired state without a valid firmware size"
                            ),
                        )
                    })?;
                let media_type = fields.boot_ref_media_type.ok_or_else(|| {
                    precondition(
                        BOOT_ARTIFACT_UNAVAILABLE,
                        format!(
                            "vm {vm_id} has v1 firmware desired state without a firmware media type"
                        ),
                    )
                })?;
                let media_type: cellhv_core_types::BootArtifactMediaType = serde_json::from_value(
                    serde_json::Value::String(media_type.to_string()),
                )
                .map_err(|_| {
                    precondition(
                        BOOT_ARTIFACT_UNAVAILABLE,
                        format!("vm {vm_id} has an unsupported firmware artifact media type"),
                    )
                })?;
                let architecture = fields.boot_ref_architecture.ok_or_else(|| {
                    precondition(
                        BOOT_ARTIFACT_UNAVAILABLE,
                        format!(
                            "vm {vm_id} has v1 firmware desired state without a firmware architecture"
                        ),
                    )
                })?;
                let architecture = normalize_architecture("boot.firmware.architecture", architecture)
                    .map_err(|error| {
                        precondition(
                            BOOT_ARTIFACT_UNAVAILABLE,
                            format!(
                                "vm {vm_id} has an invalid v1 firmware artifact identity: {error}"
                            ),
                        )
                    })?;
                let firmware = cellhv_core_types::BootArtifactRef {
                    digest: digest.to_string(),
                    size_bytes,
                    media_type,
                    architecture,
                };
                firmware
                    .validate(
                        "boot.firmware",
                        cellhv_core_types::BootArtifactMediaType::Firmware,
                    )
                    .map_err(|error| {
                        precondition(
                            BOOT_ARTIFACT_UNAVAILABLE,
                            format!(
                                "vm {vm_id} has an invalid v1 firmware artifact identity: {error}"
                            ),
                        )
                    })?;
                Ok(ValidatedBootContract::Firmware { firmware })
            }
            other => Err(invalid(
                "boot_v1_mode",
                format!("missing or unsupported v1 boot mode {other:?}"),
            )),
        },
        Some(version) => Err(invalid(
            "boot_contract_version",
            format!("unsupported boot contract version {version}"),
        )),
    }
}

/// Outcome of resolving the boot architecture required for migration
/// admission/re-home placement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BootArchitectureRequirement {
    /// A genuine legacy all-NULL row has no architecture constraint.
    NotRequired,
    /// Normalized architecture required by the durable v1 boot identity.
    Required(String),
    /// Malformed/unresolved v1 identity: callers must refuse admission before
    /// journaling or handoff tickets.
    Refused { code: &'static str, message: String },
}

#[derive(Debug, sqlx::FromRow)]
struct VmBootIdentityRow {
    boot_contract_version: Option<i64>,
    boot_v1_mode: Option<String>,
    boot_ref_digest: Option<String>,
    boot_cmdline: Option<String>,
    boot_kernel_release: Option<String>,
    boot_ref_size_bytes: Option<i64>,
    boot_ref_media_type: Option<String>,
    boot_ref_architecture: Option<String>,
    image_ref: Option<String>,
}

/// Resolve image ids that `vm_desired_state.image_ref` unambiguously names.
///
/// BFF create rewrites `image_ref` from an image id/name to the normalized
/// local source path, while other API clients may persist the image id or a
/// raw path. We match exact image ids and exact/normalized local source URLs
/// only; display names are deliberately not matched because they are not
/// unique. No match (including missing/blank/`default` refs) yields an empty
/// candidate set, in which case direct-kernel resolution falls back to a
/// digest-wide uniqueness check.
async fn resolve_image_ref_candidates(
    pool: &StorePool,
    image_ref: Option<&str>,
) -> Result<Vec<String>, ChvError> {
    let Some(raw) = image_ref.map(str::trim) else {
        return Ok(Vec::new());
    };
    if raw.is_empty() || raw == "default" {
        return Ok(Vec::new());
    }
    let mut variants: Vec<String> = vec![raw.to_string()];
    if let Some(path) = raw.strip_prefix("file://") {
        if !path.is_empty() {
            variants.push(path.to_string());
        }
    } else if raw.starts_with('/') {
        variants.push(format!("file://{raw}"));
    }
    variants.sort();
    variants.dedup();
    let mut ids: Vec<String> = Vec::new();
    for variant in variants {
        let mut rows: Vec<(String,)> =
            sqlx::query_as("SELECT image_id FROM images WHERE image_id = ? OR source_url = ?")
                .bind(&variant)
                .bind(&variant)
                .fetch_all(pool)
                .await
                .map_err(|error| ChvError::Internal {
                    reason: format!("failed to resolve image boot identity for image_ref: {error}"),
                })?;
        ids.extend(rows.drain(..).map(|(id,)| id));
    }
    ids.sort();
    ids.dedup();
    Ok(ids)
}

/// Resolve the architecture required by a VM's durable boot identity.
///
/// Legacy all-NULL rows impose no architecture. Malformed/partial/unsupported
/// or incomplete v1 identities return `Refused` with
/// `MIGRATION_BOOT_IDENTITY_INVALID`. Direct-kernel rows are scoped to any
/// image ids resolved from `vm_desired_state.image_ref`; if `image_ref` cannot
/// be resolved to image rows, resolution falls back to digest-wide rows. In
/// both cases a missing row, conflicting architectures, or an invalid/blank
/// architecture returns `Refused` with
/// `MIGRATION_BOOT_ARCHITECTURE_UNRESOLVED`, so admission and re-home
/// preflight fail closed before journaling/tickets. Only database/storage
/// failures return `Err`.
pub(crate) async fn load_required_boot_architecture(
    pool: &StorePool,
    vm_id: &str,
) -> Result<BootArchitectureRequirement, ChvError> {
    let row = sqlx::query_as::<_, VmBootIdentityRow>(
        r#"
    SELECT
        boot_contract_version,
        boot_v1_mode,
        boot_ref_digest,
        boot_cmdline,
        boot_kernel_release,
        boot_ref_size_bytes,
        boot_ref_media_type,
        boot_ref_architecture,
        image_ref
    FROM vm_desired_state
    WHERE vm_id = ?
    "#,
    )
    .bind(vm_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| ChvError::Internal {
        reason: format!("failed to read boot identity for vm {vm_id}: {error}"),
    })?;
    let Some(row) = row else {
        return Ok(BootArchitectureRequirement::NotRequired);
    };
    let validated = match validate_boot_contract(
        vm_id,
        BootContractFields {
            boot_contract_version: row.boot_contract_version,
            boot_v1_mode: row.boot_v1_mode.as_deref(),
            boot_ref_digest: row.boot_ref_digest.as_deref(),
            boot_cmdline: row.boot_cmdline.as_deref(),
            boot_kernel_release: row.boot_kernel_release.as_deref(),
            boot_ref_size_bytes: row.boot_ref_size_bytes,
            boot_ref_media_type: row.boot_ref_media_type.as_deref(),
            boot_ref_architecture: row.boot_ref_architecture.as_deref(),
        },
    ) {
        Ok(validated) => validated,
        Err(error) => {
            return Ok(BootArchitectureRequirement::Refused {
                code: MIGRATION_BOOT_IDENTITY_INVALID,
                message: format!("vm {vm_id} has an invalid v1 boot identity: {error}"),
            });
        }
    };

    match validated {
        ValidatedBootContract::Legacy => Ok(BootArchitectureRequirement::NotRequired),
        ValidatedBootContract::Firmware { firmware } => {
            Ok(BootArchitectureRequirement::Required(firmware.architecture))
        }
        ValidatedBootContract::DirectKernel { boot_set, .. } => {
            let image_candidates =
                resolve_image_ref_candidates(pool, row.image_ref.as_deref()).await?;
            let rows: Vec<(String, String)> = sqlx::query_as(
                "SELECT image_id, architecture FROM image_boot_sets WHERE boot_set_digest = ?",
            )
            .bind(&boot_set.digest)
            .fetch_all(pool)
            .await
            .map_err(|error| ChvError::Internal {
                reason: format!("failed to resolve boot set architecture for vm {vm_id}: {error}"),
            })?;
            let scoped: Vec<(String, String)> = if image_candidates.is_empty() {
                rows
            } else {
                rows.into_iter()
                    .filter(|(image_id, _)| image_candidates.iter().any(|id| id == image_id))
                    .collect()
            };
            if scoped.is_empty() {
                return Ok(BootArchitectureRequirement::Refused {
                    code: MIGRATION_BOOT_ARCHITECTURE_UNRESOLVED,
                    message: if image_candidates.is_empty() {
                        format!(
                            "vm {vm_id} references direct_kernel boot set {} with no recorded image_boot_sets row",
                            boot_set.digest
                        )
                    } else {
                        format!(
                            "vm {vm_id} references direct_kernel boot set {} but none of the image_ref-resolved image(s) {image_candidates:?} record that boot set",
                            boot_set.digest
                        )
                    },
                });
            }
            let mut required: Option<String> = None;
            for (_, raw) in scoped {
                let normalized = match normalize_architecture("image_boot_sets.architecture", &raw)
                {
                    Ok(architecture) => architecture,
                    Err(error) => {
                        return Ok(BootArchitectureRequirement::Refused {
                            code: MIGRATION_BOOT_ARCHITECTURE_UNRESOLVED,
                            message: format!(
                                "vm {vm_id} references direct_kernel boot set {} with an invalid recorded architecture: {error}",
                                boot_set.digest
                            ),
                        });
                    }
                };
                match required.as_deref() {
                    Some(existing) if existing != normalized => {
                        return Ok(BootArchitectureRequirement::Refused {
                            code: MIGRATION_BOOT_ARCHITECTURE_UNRESOLVED,
                            message: format!(
                                "vm {vm_id} references direct_kernel boot set {} with conflicting recorded architectures {existing:?} and {normalized:?}",
                                boot_set.digest
                            ),
                        });
                    }
                    Some(_) => {}
                    None => required = Some(normalized),
                }
            }
            Ok(BootArchitectureRequirement::Required(
                required.unwrap_or_default(),
            ))
        }
    }
}
