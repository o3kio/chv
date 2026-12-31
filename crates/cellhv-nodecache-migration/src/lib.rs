//! Read-only compatibility importer for the version-1 `chv-agent` NodeCache.
//!
//! This crate never writes or removes the source cache and performs no VM,
//! provider, or VMM side effects. Callers must archive the exact source bytes
//! before requesting cutover.

use cellhv_core_operations::{MigrationDisposition, OperationService, OperationServiceError};
use cellhv_core_types::{
    BootArtifactRef, BootArtifactSetRef, BootMode, BootSpec, ComputeSpec, CoreScheduling,
    CpuTopology, HostId, HostIdentity, NetworkAttachmentL2, NetworkAttachmentRef,
    ObservedPowerState, PerformanceProfile, PlatformIdentity, RequestedPowerState, ResourceVersion,
    StorageAttachmentRef, VmDefinition, VmId, VsockDeviceSpec,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

pub const SOURCE_NAME: &str = "chv-agent-node-cache-v1";

pub fn legacy_storage_attachment_id(volume_id: &str) -> String {
    volume_id.to_owned()
}

pub fn legacy_network_attachment_id(vm_id: &str, network_id: &str) -> String {
    format!("{vm_id}-{network_id}")
}

#[derive(Debug, Error)]
pub enum MigrationError {
    #[error("malformed NodeCache: {0}")]
    Malformed(String),
    #[error("NodeCache contains unsupported data at {0}")]
    Unsupported(String),
    #[error(transparent)]
    Operations(#[from] OperationServiceError),
}

pub type Result<T> = std::result::Result<T, MigrationError>;

#[derive(Debug, Clone)]
pub struct ImportPlan {
    checksum: String,
    host: HostIdentity,
    definitions: Vec<VmDefinition>,
}

impl ImportPlan {
    pub fn checksum(&self) -> &str {
        &self.checksum
    }
    pub fn host(&self) -> &HostIdentity {
        &self.host
    }
    pub fn definitions(&self) -> &[VmDefinition] {
        &self.definitions
    }

    pub fn import(&self, service: &mut OperationService) -> Result<MigrationDisposition> {
        Ok(service.import_legacy_snapshot(
            SOURCE_NAME,
            &self.checksum,
            &self.host,
            &self.definitions,
        )?)
    }

    pub fn cutover(&self, service: &mut OperationService) -> Result<MigrationDisposition> {
        Ok(service.cutover_legacy_snapshot(SOURCE_NAME, &self.checksum)?)
    }
}

pub fn plan(source: &[u8]) -> Result<ImportPlan> {
    let cache: NodeCacheV1 = serde_json::from_slice(source)
        .map_err(|error| MigrationError::Malformed(error.to_string()))?;
    if cache.cache_version != 1 {
        return Err(malformed("cache_version must equal 1"));
    }
    validate_core_host_id(&cache.node_id)?;
    nonempty("observed_generation", &cache.observed_generation)?;
    nonempty("node_state", &cache.node_state)?;
    validate_optional_path("certificate_path", cache.certificate_path.as_deref())?;
    validate_optional_path("private_key_path", cache.private_key_path.as_deref())?;
    validate_optional_path("ca_path", cache.ca_path.as_deref())?;
    validate_optional_path(
        "node_credential_path",
        cache.node_credential_path.as_deref(),
    )?;
    if cache
        .last_certificate_rotation_unix_ms
        .is_some_and(|value| value < 0)
    {
        return Err(malformed(
            "last_certificate_rotation_unix_ms must not be negative",
        ));
    }
    let _compatibility_metadata = (
        cache.enrollment_complete,
        cache.last_error.as_deref(),
        cache.server_certificate_path.as_deref(),
        cache.server_private_key_path.as_deref(),
        cache.node_credential_path.as_deref(),
        cache.volume_leases.len(),
    );
    if !cache.volume_handles.is_empty() {
        return Err(unsupported("volume_handles"));
    }
    if !cache.pending_control_plane.is_empty() {
        return Err(unsupported("pending_control_plane"));
    }
    validate_auxiliary_fragments("volume", &cache.volume_fragments, &cache.volume_generations)?;
    validate_auxiliary_fragments(
        "network",
        &cache.network_fragments,
        &cache.network_generations,
    )?;

    let fragment_ids = cache.vm_fragments.keys().cloned().collect::<BTreeSet<_>>();
    let generation_ids = cache
        .vm_generations
        .keys()
        .cloned()
        .collect::<BTreeSet<_>>();
    if fragment_ids != generation_ids {
        return Err(malformed(
            "vm_fragments and vm_generations must contain identical VM IDs",
        ));
    }
    let attachment_ids = cache
        .vm_attachments
        .keys()
        .cloned()
        .collect::<BTreeSet<_>>();
    if !attachment_ids.is_subset(&fragment_ids) {
        return Err(malformed(
            "vm_attachments contains a VM without a VM fragment",
        ));
    }

    let mut definitions = Vec::with_capacity(cache.vm_fragments.len());
    for (map_id, fragment) in &cache.vm_fragments {
        nonempty("vm_fragments key", map_id)?;
        if fragment.id != *map_id || fragment.kind != "vm" {
            return Err(malformed(&format!(
                "fragment {map_id} identity or kind mismatch"
            )));
        }
        validate_fragment_metadata(map_id, fragment)?;
        let Some(generation) = cache.vm_generations.get(map_id) else {
            return Err(malformed(&format!(
                "fragment {map_id} has no matching vm_generations entry"
            )));
        };
        if fragment.generation != *generation {
            return Err(malformed(&format!("fragment {map_id} generation mismatch")));
        }
        let version_num = generation
            .parse::<u64>()
            .map_err(|_| malformed(&format!("VM {map_id} generation is not numeric")))?;
        let version = ResourceVersion::new(version_num)
            .map_err(|error| malformed(&format!("VM {map_id} generation: {error}")))?;
        let spec: LegacyVmSpec = serde_json::from_slice(&fragment.spec_json)
            .map_err(|error| malformed(&format!("VM {map_id} spec_json: {error}")))?;
        definitions.push(convert_vm(
            map_id,
            version,
            spec,
            cache.vm_attachments.get(map_id),
        )?);
    }
    definitions.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(ImportPlan {
        checksum: hex::encode(Sha256::digest(source)),
        host: HostIdentity {
            id: HostId::new(cache.node_id).map_err(|error| malformed(&error.to_string()))?,
            resource_version: ResourceVersion::ONE,
        },
        definitions,
    })
}

fn convert_vm(
    id: &str,
    version: ResourceVersion,
    spec: LegacyVmSpec,
    observed: Option<&LegacyAttachments>,
) -> Result<VmDefinition> {
    // Legacy fields Core does not model are still rejected explicitly —
    // never silently dropped. Cloud-init userdata and the hypervisor
    // override surface ARE modeled now (VmDefinition carries them) and are
    // translated below.
    let hypervisor_tuning = spec
        .hypervisor_overrides
        .map(|value| parse_hypervisor_tuning(id, value))
        .transpose()?;
    // G5 vsock opt-in: carried across the one-time legacy-cache → Core
    // migration verbatim (a VM created with the device before the
    // migration keeps it; the definition validator re-checks the
    // enabled marker).
    let vsock = spec.vsock;
    let placement = if spec.profile.is_some() {
        cellhv_core_types::resolve_cpu_placement(
            spec.cpus,
            spec.profile,
            spec.topology,
            spec.core_scheduling,
        )
        .map_err(|error| match error {
            cellhv_core_types::ChvError::InvalidArgument { field, reason } => {
                malformed(&format!("VM {id} {field}: {reason}"))
            }
            cellhv_core_types::ChvError::Unimplemented { reason } => {
                unsupported(&format!("vm_fragments.{id}.spec_json.profile: {reason}"))
            }
            other => malformed(&format!("VM {id} cpu placement: {other}")),
        })?
    } else {
        cellhv_core_types::ResolvedCpuPlacement {
            topology: spec.topology,
            core_scheduling: spec.core_scheduling,
        }
    };
    let requested_power_state = match spec.desired_state.as_str() {
        "Running" => RequestedPowerState::Running,
        "Stopped" => RequestedPowerState::Stopped,
        "Paused" => RequestedPowerState::Paused,
        other => {
            return Err(malformed(&format!(
                "VM {id} desired_state {other:?} is invalid"
            )))
        }
    };
    // An empty (or whitespace) seed path is semantically absent — the same
    // normalization the adapter applies, keeping the durable definition free
    // of Some("") sentinel values.
    let seed_path = spec
        .disk_seed_path
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .map(str::to_string);
    let mut storage = Vec::new();
    for (index, disk) in spec.disks.into_iter().enumerate() {
        nonempty("disk.volume_id", &disk.volume_id)?;
        // E07: the `nfs` export identity and the O_DIRECT intent ride the
        // imported definition exactly like the live adapter's conversion —
        // the Core executor must shape the same locator/options, never a
        // buffered local path. #984: a non-`nfs` disk may instead declare the
        // generic `image_type` at the top level; it is carried the same way,
        // and an `nfs` disk that also repeats it must agree.
        let (nfs_mount_path, nfs_fsid, image_type, migratable) = match disk.nfs {
            Some(nfs) => {
                if let Some(declared) = disk.image_type.as_deref() {
                    if declared != nfs.image_type {
                        return Err(malformed(&format!(
                            "disk {} image_type '{declared}' does not match the nfs block's \
                             image_type '{}'",
                            disk.volume_id, nfs.image_type
                        )));
                    }
                }
                (
                    Some(nfs.mount_path),
                    Some(nfs.fsid),
                    Some(nfs.image_type),
                    Some(nfs.migratable),
                )
            }
            None => {
                if let Some(declared) = disk.image_type.as_deref() {
                    if declared != "raw" && declared != "qcow2" {
                        return Err(malformed(&format!(
                            "disk {} has unrecognized image_type '{declared}' \
                             (expected raw or qcow2)",
                            disk.volume_id
                        )));
                    }
                }
                (None, None, disk.image_type, None)
            }
        };
        storage.push(StorageAttachmentRef {
            attachment_id: disk
                .attachment_id
                .clone()
                .unwrap_or_else(|| legacy_storage_attachment_id(&disk.volume_id)),
            storage_ref: disk.volume_id,
            read_only: disk.read_only,
            size_bytes: disk.size_bytes,
            // #379 PR 2 (A7): the per-disk stord backend class rides the
            // imported definition so the Core executor's volume opens keep
            // dispatching with the class the legacy spec carried — absent
            // stays absent (the executor's "local" default), never
            // materialized.
            backend_class: disk.backend_class,
            nfs_mount_path,
            nfs_fsid,
            image_type,
            migratable,
            direct: disk.direct,
            // The legacy seed path is per-VM and applies to the boot disk
            // only — a deliberate divergence from the legacy reconcile
            // loop, which would seed every absent disk from the same
            // image; existing (already-provisioned) volumes skip seeding
            // in stord either way.
            seed_from: if index == 0 { seed_path.clone() } else { None },
            locator: None,
            qos: None,
        });
    }
    let mut networks = Vec::new();
    for (index, nic) in spec.nics.into_iter().enumerate() {
        if !nic.tap_name.is_empty() {
            return Err(unsupported(&format!(
                "vm_fragments.{id}.spec_json.nics[{index}].tap_name"
            )));
        }
        nonempty("nic.network_id", &nic.network_id)?;
        nonempty("nic.mac_address", &nic.mac_address)?;
        let addressing =
            if nic.ip_address.is_empty() && nic.cidr.is_empty() && nic.gateway.is_empty() {
                None
            } else {
                Some(cellhv_core_types::NicAddressing {
                    ip_address: nic.ip_address,
                    cidr: nic.cidr,
                    gateway: nic.gateway,
                })
            };
        let attachment_id = nic
            .attachment_id
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| legacy_network_attachment_id(id, &nic.network_id));
        let l2 = NetworkAttachmentL2 {
            vlan_id: nic.vlan_id,
            uplink_iface: nic.uplink_iface,
            l2_segment_id: nic.l2_segment_id,
            mtu: nic.mtu,
            dhcp_mode: nic.dhcp_mode,
            migratable: nic.migratable.unwrap_or(false),
            role: nic.role,
        }
        .normalize();
        networks.push(NetworkAttachmentRef {
            attachment_id,
            network_ref: nic.network_id,
            mac_address: Some(nic.mac_address),
            addressing,
            // Pre-B1 nodecache entries carry no policy snapshot; specs
            // projected by a Core-managed agent preserve the snapshot so a
            // rebuild/re-import round trip is lossless.
            firewall_policy_json: nic
                .firewall_policy_json
                .filter(|value| !value.trim().is_empty()),
            l2,
        });
    }
    validate_attachment_projection(id, &storage, &networks, observed)?;
    let platform = spec.platform;
    let boot = match spec.boot_mode {
        Some(BootMode::Firmware) => {
            if spec.firmware_path.is_some() || !spec.kernel_path.is_empty() {
                return Err(malformed(&format!(
                    "VM {id} v1 firmware boot must not carry firmware_path or kernel_path"
                )));
            }
            if spec.boot_set_digest.is_some() || spec.cmdline.is_some() {
                return Err(malformed(&format!(
                    "VM {id} v1 firmware boot forbids boot_set_digest and cmdline"
                )));
            }
            let firmware = spec.firmware_artifact.ok_or_else(|| {
                malformed(&format!(
                    "VM {id} v1 firmware boot requires firmware_artifact"
                ))
            })?;
            BootSpec::firmware_v1(firmware)
                .map_err(|error| malformed(&format!("VM {id} boot: {error}")))?
        }
        Some(BootMode::DirectKernel) => {
            if spec.firmware_path.is_some() || spec.firmware_artifact.is_some() {
                return Err(malformed(&format!(
                    "VM {id} v1 direct_kernel boot forbids firmware_path and firmware_artifact"
                )));
            }
            if !spec.kernel_path.is_empty() {
                return Err(malformed(&format!(
                    "VM {id} v1 direct_kernel boot must not carry kernel_path"
                )));
            }
            let digest = spec.boot_set_digest.as_deref().ok_or_else(|| {
                malformed(&format!(
                    "VM {id} v1 direct_kernel boot requires boot_set_digest"
                ))
            })?;
            let boot_set = BootArtifactSetRef::new(digest)
                .map_err(|error| malformed(&format!("VM {id} boot_set_digest: {error}")))?;
            let cmdline = spec.cmdline.as_deref().ok_or_else(|| {
                malformed(&format!("VM {id} v1 direct_kernel boot requires cmdline"))
            })?;
            BootSpec::direct_kernel(boot_set, cmdline)
                .map_err(|error| malformed(&format!("VM {id} boot: {error}")))?
        }
        None => {
            if spec.boot_set_digest.is_some()
                || spec.cmdline.is_some()
                || spec.firmware_artifact.is_some()
            {
                return Err(malformed(&format!(
                    "VM {id} boot_set_digest/cmdline/firmware_artifact require explicit v1 boot mode"
                )));
            }
            BootSpec {
                kernel: spec.kernel_path,
                firmware: spec.firmware_path,
                initial_disk: seed_path,
                v1: None,
            }
        }
    };
    let definition = VmDefinition {
        balloon: None,
        id: VmId::new(id.to_owned()).map_err(|error| malformed(&error.to_string()))?,

        display_name: None,
        description: None,
        labels: std::collections::BTreeMap::new(),
        name: spec.name,
        boot,
        compute: ComputeSpec::new_with_reservation(
            spec.cpus,
            spec.memory_bytes,
            placement.topology,
            placement.core_scheduling,
            spec.max_vcpus,
            spec.max_memory_bytes,
            spec.memory_hotplug_method,
        )
        .map_err(|error| match error {
            cellhv_core_types::ChvError::Precondition { ref code, .. }
                if code == cellhv_core_types::COMPUTE_MEMORY_HOTPLUG_METHOD_UNSUPPORTED =>
            {
                unsupported(&format!(
                    "vm_fragments.{id}.spec_json.memory_hotplug_method"
                ))
            }
            other => malformed(&other.to_string()),
        })?,
        storage,
        networks,
        requested_power_state,
        observed_power_state: ObservedPowerState::Unknown,
        resource_version: version,
        cloud_init_userdata: spec.cloud_init_userdata,
        hypervisor_tuning,
        vsock,
        platform,
        media: Vec::new(),
        boot_order: Vec::new(),
    };
    definition
        .validate()
        .map_err(|error| malformed(&error.to_string()))?;
    Ok(definition)
}

/// Parse and semantically validate the legacy hypervisor override surface.
/// The error taxonomy is deliberate: a non-object value or a wrongly-typed
/// field is malformed legacy data; a key outside Core's tuning mirror
/// ([`cellhv_core_types::HypervisorTuning::KNOWN_FIELDS`]) is unsupported —
/// Core does not model it and it must never be silently dropped; a value
/// failing the semantic rules (`rng_src`, `serial_mode`, `console_mode`,
/// `tpm_type`, tpm pairing) is malformed, matching what the legacy spec
/// boundary rejects.
fn parse_hypervisor_tuning(
    id: &str,
    value: serde_json::Value,
) -> Result<cellhv_core_types::HypervisorTuning> {
    let field = format!("vm_fragments.{id}.spec_json.hypervisor_overrides");
    let Some(map) = value.as_object() else {
        return Err(malformed(&format!("{field}: expected an object")));
    };
    for key in map.keys() {
        if !cellhv_core_types::HypervisorTuning::KNOWN_FIELDS.contains(&key.as_str()) {
            return Err(unsupported(&format!("{field}.{key}")));
        }
    }
    let tuning: cellhv_core_types::HypervisorTuning =
        serde_json::from_value(value).map_err(|error| malformed(&format!("{field}: {error}")))?;
    tuning
        .validate()
        .map_err(|error| malformed(&format!("{field}: {error}")))?;
    Ok(tuning)
}

fn validate_attachment_projection(
    id: &str,
    storage: &[StorageAttachmentRef],
    networks: &[NetworkAttachmentRef],
    observed: Option<&LegacyAttachments>,
) -> Result<()> {
    let Some(observed) = observed else {
        return Ok(());
    };
    let expected_volumes = storage
        .iter()
        .map(|item| item.storage_ref.as_str())
        .collect::<BTreeSet<_>>();
    let actual_volumes = observed
        .volume_ids
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    if expected_volumes != actual_volumes {
        return Err(malformed(&format!(
            "VM {id} observed volume attachments disagree with its spec"
        )));
    }
    let expected_nics = networks
        .iter()
        .map(|item| (item.attachment_id.as_str(), item.network_ref.as_str()))
        .collect::<BTreeSet<_>>();
    // #1252a: current projections store the encoded
    // `<attachment_id>::<network_ref>` nwd port id on the observed axis,
    // while pre-#1252a caches store the legacy bare attachment id. Accept
    // either shape when it unambiguously names the projected attachment.
    let actual_nics = observed
        .nics
        .iter()
        .map(|item| {
            let encoded = item
                .nic_id
                .split_once("::")
                .and_then(|(attachment_id, network)| {
                    (!attachment_id.is_empty()
                        && !network.is_empty()
                        && !attachment_id.contains(':')
                        && !network.contains(':')
                        && network == item.network_id)
                        .then_some((attachment_id, item.network_id.as_str()))
                });
            encoded.unwrap_or((item.nic_id.as_str(), item.network_id.as_str()))
        })
        .collect::<BTreeSet<_>>();
    if expected_nics != actual_nics {
        return Err(malformed(&format!(
            "VM {id} observed network attachments disagree with its spec"
        )));
    }
    Ok(())
}

fn nonempty(field: &str, value: &str) -> Result<()> {
    if value.trim().is_empty() {
        Err(malformed(&format!("{field} must not be empty")))
    } else {
        Ok(())
    }
}
fn validate_core_host_id(value: &str) -> Result<()> {
    nonempty("node_id", value)?;
    if matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "unknown" | "unset" | "none" | "null"
    ) {
        return Err(malformed("node_id is a reserved Core identity placeholder"));
    }
    Ok(())
}
fn validate_optional_path(field: &str, value: Option<&str>) -> Result<()> {
    if value.is_some_and(|item| item.trim().is_empty()) {
        Err(malformed(&format!(
            "{field} must not be empty when present"
        )))
    } else {
        Ok(())
    }
}
fn validate_fragment_metadata(id: &str, fragment: &LegacyFragment) -> Result<()> {
    nonempty("fragment.generation", &fragment.generation)?;
    nonempty("fragment.updated_at", &fragment.updated_at)?;
    nonempty("fragment.updated_by", &fragment.updated_by)?;
    // Every real producer writes an EMPTY policy_json for fragments (the
    // control plane's node_client has sent `vec![]` since the first commit,
    // and the M2.2b projection writes `Vec::new()`): empty means "no
    // policy". Requiring it to parse as JSON rejected every real cache —
    // a latent bug surfaced by the projection round-trip test. Non-empty
    // policy must still be valid JSON.
    if !fragment.policy_json.is_empty() {
        serde_json::from_slice::<serde_json::Value>(&fragment.policy_json)
            .map_err(|error| malformed(&format!("fragment {id} policy_json: {error}")))?;
    }
    Ok(())
}
fn validate_auxiliary_fragments(
    kind: &str,
    fragments: &BTreeMap<String, LegacyFragment>,
    generations: &BTreeMap<String, String>,
) -> Result<()> {
    if fragments.keys().collect::<BTreeSet<_>>() != generations.keys().collect::<BTreeSet<_>>() {
        return Err(malformed(&format!(
            "{kind}_fragments and {kind}_generations must contain identical IDs"
        )));
    }
    for (id, fragment) in fragments {
        if fragment.id != *id
            || fragment.kind != kind
            || generations.get(id) != Some(&fragment.generation)
        {
            return Err(malformed(&format!(
                "{kind} fragment {id} identity, kind, or generation mismatch"
            )));
        }
        validate_fragment_metadata(id, fragment)?;
        serde_json::from_slice::<serde_json::Value>(&fragment.spec_json)
            .map_err(|error| malformed(&format!("fragment {id} spec_json: {error}")))?;
    }
    Ok(())
}
fn malformed(reason: &str) -> MigrationError {
    MigrationError::Malformed(reason.to_owned())
}
fn unsupported(path: &str) -> MigrationError {
    MigrationError::Unsupported(path.to_owned())
}

/// Mirror of the agent's `LocalVmTombstone` cache value (#1005). Only parsed,
/// never imported.
#[derive(Deserialize)]
struct LocalVmTombstoneV1 {
    #[serde(default)]
    #[allow(dead_code)]
    reason: String,
    #[serde(default)]
    #[allow(dead_code)]
    recorded_unix_ms: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeCacheV1 {
    cache_version: u32,
    node_id: String,
    observed_generation: String,
    node_state: String,
    #[serde(default)]
    enrollment_complete: bool,
    #[serde(default)]
    certificate_path: Option<String>,
    #[serde(default)]
    private_key_path: Option<String>,
    #[serde(default)]
    ca_path: Option<String>,
    /// Node-server identity paths added with E01.3a. Declared so a cache
    /// written by a post-E01.3a agent still imports (`deny_unknown_fields`);
    /// the importer carries no certificate material into Core.
    #[serde(default)]
    server_certificate_path: Option<String>,
    #[serde(default)]
    server_private_key_path: Option<String>,
    /// #1054: path to the per-node agent credential inside the live identity
    /// generation. The credential is node-local authority material and has no
    /// Core representation, but `deny_unknown_fields` must accept the path a
    /// post-enrollment agent writes or the Core migration cannot start.
    #[serde(default)]
    node_credential_path: Option<String>,
    /// ADR-056 migration TLS identity paths. Node-local identity material has
    /// no Core representation; declared so `deny_unknown_fields` accepts a
    /// post-migration-TLS agent cache. Accepted and ignored.
    #[serde(default)]
    #[allow(dead_code)]
    migration_ca_path: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    migration_client_certificate_path: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    migration_client_private_key_path: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    migration_server_certificate_path: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    migration_server_private_key_path: Option<String>,
    #[serde(default)]
    last_certificate_rotation_unix_ms: Option<i64>,
    vm_generations: BTreeMap<String, String>,
    volume_generations: BTreeMap<String, String>,
    /// #876 review: per-VM raw disks that predate a reconcile create
    /// attempt, mapped to the generation known for each (empty = unknown).
    /// Kept outside `volume_generations` because a raw boot disk has no
    /// volume fragment. The importer derives definitions from the VM spec
    /// and has no use for the agent's attempt marker, but
    /// `deny_unknown_fields` requires the field be declared; it is accepted
    /// and ignored.
    #[serde(default)]
    #[allow(dead_code)]
    pre_existing_volume_generations: BTreeMap<String, BTreeMap<String, String>>,
    /// #1080: node-bound authoritative last-observed volume generations used
    /// by the Core-managed delete equality gate. They describe node-local
    /// observation evidence, not Core desired state and have no migrated
    /// representation. Declared so a post-#1080 cache still imports
    /// (`deny_unknown_fields`); accepted and ignored.
    #[serde(default)]
    #[allow(dead_code)]
    observed_volume_generations: BTreeMap<String, serde_json::Value>,
    /// #1005: node-local VM tombstones proving this agent accepted/refused
    /// the VM. They describe an agent-side idempotency aid, not Core desired
    /// state, so the field is accepted and ignored instead of rejected by
    /// `deny_unknown_fields`. The value shape is the agent's
    /// `{reason, recorded_unix_ms}`; the importer only has to parse it, so a
    /// declared mirror keeps the schema tolerant of extra keys.
    #[serde(default)]
    #[allow(dead_code)]
    local_vm_tombstones: BTreeMap<String, LocalVmTombstoneV1>,
    network_generations: BTreeMap<String, String>,
    vm_fragments: BTreeMap<String, LegacyFragment>,
    volume_fragments: BTreeMap<String, LegacyFragment>,
    network_fragments: BTreeMap<String, LegacyFragment>,
    #[serde(default)]
    vm_attachments: BTreeMap<String, LegacyAttachments>,
    /// #1395: durable per-VM volume associations for current local
    /// membership. They are node-local safety/retirement evidence with no
    /// Core desired-state representation; declared so a post-#1395 cache
    /// still imports (`deny_unknown_fields`), accepted and ignored.
    #[serde(default)]
    #[allow(dead_code)]
    vm_volume_associations: BTreeMap<String, BTreeSet<String>>,
    /// #1395: explicit source-handoff reminders retained after a source
    /// migration projection is forgotten. Node-local safety/retirement
    /// evidence with no Core desired-state representation; declared so a
    /// post-#1395 cache still imports (`deny_unknown_fields`), accepted and
    /// ignored.
    #[serde(default)]
    #[allow(dead_code)]
    source_migration_volume_reminders: BTreeMap<String, BTreeSet<String>>,
    /// B3: node-local desired+observed power-state evidence for the VM axis.
    /// Not Core desired state and has no migrated representation; declared so
    /// a post-B3 cache still imports (`deny_unknown_fields`), accepted and
    /// ignored.
    #[serde(default)]
    #[allow(dead_code)]
    vm_power_states: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    volume_handles: BTreeMap<String, String>,
    /// E07.3: node-local class-`nfs` lease hints. The migration target
    /// (the Core store) has no place for a per-agent epoch hint, so the
    /// field is accepted and ignored instead of rejected by
    /// `deny_unknown_fields`; a live CP lease remains bounded by its
    /// expiry and is re-established on the next open.
    #[serde(default)]
    volume_leases: BTreeMap<String, serde_json::Value>,
    /// E07 round-2: durable per-VM lease fences written by lease-loss
    /// enforcement (`{ volume_id, epoch, action, at_unix_ms }`). The Core
    /// store has no equivalent per-agent fence and the imported VM starts from
    /// the operator's requested power state, so the field is accepted and
    /// ignored instead of rejected by `deny_unknown_fields`.
    #[serde(default)]
    #[allow(dead_code)]
    lease_fenced_vms: BTreeMap<String, serde_json::Value>,
    /// E09 B1: durable source migration intents. They describe an in-flight
    /// agent-side handoff, not Core desired state; the imported VM starts from
    /// the operator's requested power state, so the field is accepted and
    /// ignored instead of rejected by `deny_unknown_fields`.
    #[serde(default)]
    #[allow(dead_code)]
    migration_intents: BTreeMap<String, serde_json::Value>,
    /// #1070: bounded node-local audit records for authority-unknown VM
    /// fragments retired at startup. They are not desired state and have no
    /// Core representation; declare the field so a cache written by a
    /// post-#1070 agent still imports (`deny_unknown_fields`). The records are
    /// round-tripped through `plan` by parsing but are not imported.
    #[serde(default)]
    #[allow(dead_code)]
    retired_vm_fragments: BTreeMap<String, RetiredVmFragmentV1>,
    #[serde(default)]
    pending_control_plane: Vec<serde_json::Value>,
    #[serde(default)]
    last_error: Option<String>,
}

/// Mirror of the agent's `RetiredVmFragment` cache value (#1070). Only parsed,
/// never imported.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetiredVmFragmentV1 {
    #[serde(default)]
    #[allow(dead_code)]
    generation: String,
    #[serde(default)]
    #[allow(dead_code)]
    retired_unix_ms: i64,
    #[serde(default)]
    #[allow(dead_code)]
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyFragment {
    id: String,
    kind: String,
    generation: String,
    spec_json: Vec<u8>,
    policy_json: Vec<u8>,
    updated_at: String,
    updated_by: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyAttachments {
    #[serde(default)]
    volume_ids: Vec<String>,
    /// #876: per-attachment create generations for raw disks. The importer
    /// derives VM/volume definitions from the spec and has no use for the
    /// agent's observed generation, but `deny_unknown_fields` requires the
    /// field be declared.
    #[serde(default, rename = "volume_generations")]
    _volume_generations: BTreeMap<String, String>,
    #[serde(default)]
    nics: Vec<LegacyNicAttachment>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyNicAttachment {
    nic_id: String,
    network_id: String,
    /// #792: post-#792 caches carry the guest MAC on the attachment so a
    /// post-restart delete can release the DHCP reservation. The importer
    /// does not need it (the spec's `nics[].mac_address` is authoritative),
    /// but `deny_unknown_fields` requires the field be declared.
    #[serde(default, rename = "mac_address")]
    _mac_address: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyVmSpec {
    name: String,
    cpus: u32,
    memory_bytes: u64,
    kernel_path: String,
    #[serde(default)]
    firmware_path: Option<String>,
    /// ADR-022 explicit v1 boot mode projected by post-#1253 agents. Declared
    /// because `deny_unknown_fields` must still parse caches carrying v1 boot
    /// identities across the legacy → Core import path.
    #[serde(default)]
    boot_mode: Option<BootMode>,
    #[serde(default)]
    boot_set_digest: Option<String>,
    #[serde(default)]
    cmdline: Option<String>,
    #[serde(default)]
    firmware_artifact: Option<BootArtifactRef>,
    #[serde(default)]
    disk_seed_path: Option<String>,
    disks: Vec<LegacyDisk>,
    nics: Vec<LegacyNic>,
    #[serde(default = "running")]
    desired_state: String,
    #[serde(default)]
    cloud_init_userdata: Option<String>,
    #[serde(default)]
    hypervisor_overrides: Option<serde_json::Value>,
    /// G5: the vsock device opt-in. `deny_unknown_fields` means this
    /// MUST be declared — a cache written by a post-G5 agent (whose VM
    /// fragments carry the key once the CP produces it) would otherwise
    /// be rejected as unsupported data on the core-activation import
    /// path. Carried one-to-one into the Core definition.
    #[serde(default)]
    vsock: Option<VsockDeviceSpec>,
    /// #1250: stable platform identity carried one-to-one into Core. Declared
    /// because `deny_unknown_fields` would otherwise reject post-#1250 caches.
    #[serde(default)]
    platform: Option<PlatformIdentity>,
    /// ADR-055 slice 1: explicit placement projected by a post-change agent.
    /// Declared because `deny_unknown_fields` must parse caches carrying the
    /// new keys on the legacy activation import path.
    #[serde(default)]
    topology: Option<CpuTopology>,
    #[serde(default)]
    core_scheduling: Option<CoreScheduling>,
    /// #1204 B4.1 additive create-time reservation fields. Absent stays
    /// unreserved; supplied values are validated and carried into Core (or
    /// fail the import closed rather than being dropped).
    #[serde(default)]
    max_vcpus: Option<u32>,
    #[serde(default)]
    max_memory_bytes: Option<u64>,
    #[serde(default)]
    memory_hotplug_method: Option<cellhv_core_types::MemoryHotplugMethod>,
    /// Named profile input; resolved to the explicit fields above.
    #[serde(default)]
    profile: Option<PerformanceProfile>,
}
fn running() -> String {
    "Running".to_owned()
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyDisk {
    volume_id: String,
    #[serde(default)]
    read_only: bool,
    #[serde(default)]
    size_bytes: Option<u64>,
    /// #379 PR 2 (A7): the per-disk stord backend class. `deny_unknown_fields`
    /// means this MUST be declared — a cache written by a post-#379 agent
    /// (whose VM fragments carry the key once the CP produces it) would
    /// otherwise be rejected as unsupported data on the core-activation
    /// import path.
    #[serde(default)]
    backend_class: Option<String>,
    /// E07: the validated `nfs` export identity, exactly as the agent's
    /// `DiskSpec` carries it. `deny_unknown_fields` means this MUST be
    /// declared — a cache written by a post-E07 agent would otherwise be
    /// rejected on the core-activation import path.
    #[serde(default)]
    nfs: Option<LegacyNfs>,
    /// E07.2d: the CP's O_DIRECT intent, carried one-to-one.
    #[serde(default)]
    direct: Option<bool>,
    /// #984: the generic declared volume format for a non-`nfs` disk.
    /// `deny_unknown_fields` means this MUST be declared — a cache written by
    /// a post-#984 agent (whose VM fragments carry the key once the CP
    /// declares a qcow2 row) would otherwise be rejected on the
    /// core-activation import path. Carried into
    /// `StorageAttachmentRef::image_type`; an `nfs` disk keeps the export
    /// block's value and must agree with it.
    #[serde(default)]
    image_type: Option<String>,
    /// O2a: additive Core attachment id projected into VM fragments. Declared
    /// here because `deny_unknown_fields` would otherwise reject caches from
    /// post-O2a agents; absent falls back to the legacy volume-id convention.
    #[serde(default)]
    attachment_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyNfs {
    mount_path: String,
    fsid: String,
    image_type: String,
    migratable: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyNic {
    network_id: String,
    /// B1 (#1201): explicit Core attachment id preserved by a Core-managed
    /// agent's projected `VmSpec.nics`. Absent keeps the legacy derived
    /// `{vm_id}-{network_id}` identity.
    #[serde(default)]
    attachment_id: Option<String>,
    mac_address: String,
    ip_address: String,
    #[serde(default)]
    tap_name: String,
    #[serde(default)]
    cidr: String,
    #[serde(default)]
    gateway: String,
    #[serde(default)]
    firewall_policy_json: Option<String>,
    #[serde(default)]
    vlan_id: Option<u32>,
    #[serde(default)]
    uplink_iface: Option<String>,
    #[serde(default)]
    l2_segment_id: Option<String>,
    #[serde(default)]
    mtu: Option<u32>,
    #[serde(default)]
    dhcp_mode: Option<String>,
    #[serde(default)]
    migratable: Option<bool>,
    #[serde(default)]
    role: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn source(generation: &str) -> Vec<u8> {
        let spec = serde_json::to_vec(&json!({
            "name":"legacy-vm", "cpus":2, "memory_bytes":1073741824_u64,
            "kernel_path":"/var/lib/chv/vmlinux", "disks":[], "nics":[],
            "desired_state":"Running"
        }))
        .unwrap();
        serde_json::to_vec(&json!({
            "cache_version":1, "node_id":"node-a", "observed_generation":"7",
            "node_state":"TenantReady", "enrollment_complete":true,
            "vm_generations":{"vm-a":generation}, "volume_generations":{},
            "network_generations":{},
            "vm_fragments":{"vm-a":{"id":"vm-a","kind":"vm","generation":generation,
                "spec_json":spec,"policy_json":b"{}","updated_at":"2026-07-21T00:00:00Z","updated_by":"controller"}},
            "volume_fragments":{}, "network_fragments":{}, "vm_attachments":{},
            "volume_handles":{}, "pending_control_plane":[]
        })).unwrap()
    }

    fn add_vm(value: &mut serde_json::Value, id: &str, generation: &str, cpus: u64) {
        let spec = serde_json::to_vec(&json!({
            "name":id, "cpus":cpus, "memory_bytes":536870912_u64,
            "kernel_path":"/kernel", "disks":[], "nics":[]
        }))
        .unwrap();
        value["vm_generations"][id] = json!(generation);
        value["vm_fragments"][id] = json!({
            "id":id,"kind":"vm","generation":generation,"spec_json":spec,
            "policy_json":b"{}","updated_at":"2026-07-21T00:00:00Z","updated_by":"controller"
        });
    }

    #[test]
    fn stable_identity_and_checksum() {
        let bytes = source("9");
        let first = plan(&bytes).unwrap();
        let second = plan(&bytes).unwrap();
        assert_eq!(first.checksum(), second.checksum());
        assert_eq!(first.host().id.as_str(), "node-a");
        assert_eq!(first.definitions()[0].id.as_str(), "vm-a");
        assert_eq!(first.definitions()[0].resource_version.get(), 9);
    }

    #[test]
    fn node_credential_path_is_accepted_and_ignored_by_the_migration() {
        // #1054: a post-enrollment agent records the path (never the secret)
        // in its cache. The Core importer has no credential representation,
        // but must still accept the cache so core-managed startup can proceed.
        let mut value: serde_json::Value = serde_json::from_slice(&source("3")).unwrap();
        value["node_credential_path"] =
            json!("/var/lib/chv/agent/identity/g1797516357552-a70233471890/node-credential.json");
        let plan = plan(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(plan.definitions()[0].id.as_str(), "vm-a");
        assert_eq!(plan.definitions()[0].resource_version.get(), 3);
    }

    #[test]
    fn e07_lease_hints_are_accepted_and_ignored_by_the_migration() {
        // E07.3: a live agent cache carries `volume_leases`. The migration
        // target has no per-agent epoch hint, so the field must not trip
        // `deny_unknown_fields`; the definitions still migrate unchanged.
        let mut value: serde_json::Value = serde_json::from_slice(&source("3")).unwrap();
        value["volume_leases"] = json!({
            "vol-a": {
                "node_id":"node-a","epoch":4,"operation_id":"op-1",
                "expires_unix_ms":1700000030000_i64,
                "backend_class":"nfs","locator":"/mnt/chv-shared/vol-a.img"
            }
        });
        let plan = plan(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(plan.definitions()[0].id.as_str(), "vm-a");
        assert_eq!(plan.definitions()[0].resource_version.get(), 3);
    }

    #[test]
    fn source_volume_associations_are_accepted_and_ignored_by_the_migration() {
        // #1395: a cache carrying durable source volume associations must not
        // trip `deny_unknown_fields`; the definitions still migrate unchanged.
        let mut value: serde_json::Value = serde_json::from_slice(&source("3")).unwrap();
        value["vm_volume_associations"] = json!({ "vm-a": ["vol-a"] });
        value["source_migration_volume_reminders"] = json!({ "vm-a": ["vol-a"] });
        let plan = plan(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(plan.definitions()[0].id.as_str(), "vm-a");
        assert_eq!(plan.definitions()[0].resource_version.get(), 3);
    }

    #[test]
    fn e07_lease_fences_are_accepted_and_ignored_by_the_migration() {
        // E07 round-2: a fenced agent cache carries `lease_fenced_vms`. The
        // migration target has no per-agent fence, so the field must not trip
        // `deny_unknown_fields`; the definitions still migrate unchanged.
        let mut value: serde_json::Value = serde_json::from_slice(&source("4")).unwrap();
        value["lease_fenced_vms"] = json!({
            "vm-a": {
                "volume_id":"vol-a","epoch":4,
                "action":"paused","at_unix_ms":1700000000000_i64
            }
        });
        let plan = plan(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(plan.definitions()[0].id.as_str(), "vm-a");
        assert_eq!(plan.definitions()[0].resource_version.get(), 4);
    }

    /// #1070: a post-retirement agent cache carries `retired_vm_fragments`.
    /// The field describes node-local audit evidence, not Core desired state,
    /// but `deny_unknown_fields` requires the mirror to declare it.
    #[test]
    fn retired_vm_fragments_are_accepted_by_the_migration() {
        let mut value: serde_json::Value = serde_json::from_slice(&source("5")).unwrap();
        value["retired_vm_fragments"] = json!({
            "vm-stale": {
                "generation": "9",
                "retired_unix_ms": 1700000000000_i64,
                "reason": "authority_unknown"
            }
        });
        let plan = plan(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(plan.definitions().len(), 1);
        assert_eq!(plan.definitions()[0].id.as_str(), "vm-a");
        assert_eq!(plan.definitions()[0].resource_version.get(), 5);
    }

    #[test]
    fn pre_existing_raw_disk_markers_are_accepted_and_ignored_by_the_migration() {
        // #876 review: a failed reconcile create leaves a per-VM marker for
        // raw boot disks that predate the attempt. Those volumes have no
        // `volume_fragments` entry, so the marker must live outside
        // `volume_generations`; `deny_unknown_fields` still requires the
        // migration schema to declare it. The definitions must import
        // unchanged.
        let mut value: serde_json::Value = serde_json::from_slice(&source("3")).unwrap();
        let mut spec: serde_json::Value = serde_json::from_slice(
            &value["vm_fragments"]["vm-a"]["spec_json"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap() as u8)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        spec["disks"] = json!([{ "volume_id": "vol-raw" }]);
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(serde_json::to_vec(&spec).unwrap());
        value["vm_attachments"] = json!({
            "vm-a": {
                "volume_ids": ["vol-raw"],
                "volume_generations": { "vol-raw": "" },
                "nics": []
            }
        });
        value["pre_existing_volume_generations"] = json!({
            "vm-a": { "vol-raw": "" }
        });
        assert!(
            value["volume_fragments"].as_object().unwrap().is_empty(),
            "the raw disk must not have a volume fragment"
        );

        let plan = plan(&serde_json::to_vec(&value).unwrap()).unwrap();
        let definition = &plan.definitions()[0];
        assert_eq!(definition.id.as_str(), "vm-a");
        assert_eq!(definition.storage.len(), 1);
        assert_eq!(definition.storage[0].storage_ref, "vol-raw");
    }

    #[test]
    fn reserved_host_identity_placeholders_fail_before_import() {
        for placeholder in ["unknown", " UNKNOWN ", "Unset", "none", "NULL"] {
            let mut value: serde_json::Value = serde_json::from_slice(&source("1")).unwrap();
            value["node_id"] = json!(placeholder);
            let error = plan(&serde_json::to_vec(&value).unwrap()).unwrap_err();
            assert!(matches!(error, MigrationError::Malformed(_)));
            assert!(error
                .to_string()
                .contains("reserved Core identity placeholder"));
        }

        let mut value: serde_json::Value = serde_json::from_slice(&source("1")).unwrap();
        value["node_id"] = json!("unknown-host");
        assert_eq!(
            plan(&serde_json::to_vec(&value).unwrap())
                .unwrap()
                .host()
                .id
                .as_str(),
            "unknown-host"
        );
    }

    #[test]
    fn malformed_and_unrepresentable_data_fail_explicitly() {
        assert!(matches!(plan(b"{"), Err(MigrationError::Malformed(_))));
        let mut value: serde_json::Value = serde_json::from_slice(&source("1")).unwrap();
        value["vm_fragments"]["vm-a"]["generation"] = json!("2");
        assert!(matches!(
            plan(&serde_json::to_vec(&value).unwrap()),
            Err(MigrationError::Malformed(_))
        ));
        let mut spec: serde_json::Value = serde_json::from_slice(
            &value["vm_fragments"]["vm-a"]["spec_json"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap() as u8)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        value["vm_fragments"]["vm-a"]["generation"] = json!("1");

        // Modeled legacy fields are carried, not dropped: cloud-init
        // userdata now translates into the Core definition.
        spec["cloud_init_userdata"] = json!("do not drop me");
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(serde_json::to_vec(&spec).unwrap());
        let carried = plan(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(
            carried.definitions()[0].cloud_init_userdata.as_deref(),
            Some("do not drop me")
        );

        // Unmodeled legacy fields still fail closed instead of being
        // dropped: tap configuration is runtime-owned.
        spec["nics"] = json!([{
            "network_id":"net-0", "mac_address":"02:00:00:00:00:01",
            "ip_address":"", "tap_name":"tap-leftover",
            "cidr":"", "gateway":""
        }]);
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(serde_json::to_vec(&spec).unwrap());
        assert!(matches!(
            plan(&serde_json::to_vec(&value).unwrap()),
            Err(MigrationError::Unsupported(_))
        ));
    }

    #[test]
    fn paused_desired_state_imports_and_unknown_states_stay_malformed() {
        let mut value: serde_json::Value = serde_json::from_slice(&source("1")).unwrap();
        let mut spec: serde_json::Value = serde_json::from_slice(
            &value["vm_fragments"]["vm-a"]["spec_json"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap() as u8)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        spec["desired_state"] = json!("Paused");
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(serde_json::to_vec(&spec).unwrap());
        let import = plan(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(
            import.definitions()[0].requested_power_state,
            RequestedPowerState::Paused
        );

        spec["desired_state"] = json!("Hibernated");
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(serde_json::to_vec(&spec).unwrap());
        assert!(matches!(
            plan(&serde_json::to_vec(&value).unwrap()),
            Err(MigrationError::Malformed(_))
        ));
    }

    #[test]
    fn modeled_legacy_fields_translate_losslessly() {
        let mut value: serde_json::Value = serde_json::from_slice(&source("1")).unwrap();
        let mut spec: serde_json::Value = serde_json::from_slice(
            &value["vm_fragments"]["vm-a"]["spec_json"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap() as u8)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        spec["disk_seed_path"] = json!("/var/lib/chv/images/ubuntu.img");
        spec["disks"] =
            json!([{"volume_id":"vol-a", "read_only":false, "size_bytes":10_737_418_240_u64}]);
        spec["nics"] = json!([{
            "network_id":"net-0", "mac_address":"02:00:00:00:00:01",
            "ip_address":"10.200.0.47", "tap_name":"",
            "cidr":"10.200.0.0/24", "gateway":"10.200.0.1"
        }]);
        spec["hypervisor_overrides"] = json!({"cpu_nested": true, "rng_src": "/dev/hwrng"});
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(serde_json::to_vec(&spec).unwrap());
        let import = plan(&serde_json::to_vec(&value).unwrap()).unwrap();
        let definition = &import.definitions()[0];

        assert_eq!(
            definition.boot.initial_disk.as_deref(),
            Some("/var/lib/chv/images/ubuntu.img")
        );
        assert_eq!(definition.storage[0].size_bytes, Some(10_737_418_240));
        // A disk with no backend_class key imports as absent (the
        // executor's default), never materialized.
        assert_eq!(definition.storage[0].backend_class, None);
        // The per-VM legacy seed path seeds the boot disk attachment.
        assert_eq!(
            definition.storage[0].seed_from.as_deref(),
            Some("/var/lib/chv/images/ubuntu.img")
        );
        let addressing = definition.networks[0]
            .addressing
            .as_ref()
            .expect("addressing must be carried");
        assert_eq!(addressing.ip_address, "10.200.0.47");
        assert_eq!(addressing.cidr, "10.200.0.0/24");
        assert_eq!(addressing.gateway, "10.200.0.1");
        let tuning = definition
            .hypervisor_tuning
            .as_ref()
            .expect("tuning must be carried");
        assert_eq!(tuning.cpu_nested, Some(true));
        assert_eq!(tuning.rng_src.as_deref(), Some("/dev/hwrng"));

        // An override key the Core mirror does not know is still rejected,
        // never silently dropped.
        spec["hypervisor_overrides"] = json!({"made_up_flag": true});
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(serde_json::to_vec(&spec).unwrap());
        assert!(matches!(
            plan(&serde_json::to_vec(&value).unwrap()),
            Err(MigrationError::Unsupported(_))
        ));
    }

    #[test]
    fn disk_image_type_imports_for_non_nfs_and_must_agree_with_nfs() {
        let mut value: serde_json::Value = serde_json::from_slice(&source("1")).unwrap();
        let spec_json = |value: &serde_json::Value| -> serde_json::Value {
            serde_json::from_slice(
                &value["vm_fragments"]["vm-a"]["spec_json"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_u64().unwrap() as u8)
                    .collect::<Vec<_>>(),
            )
            .unwrap()
        };
        let mut spec = spec_json(&value);

        // #984: a non-nfs disk's generic declaration crosses the import
        // boundary (deny_unknown_fields used to reject it) into the Core
        // definition's storage attachment.
        spec["disks"] = json!([{"volume_id":"vol-a", "size_bytes":4096, "image_type":"qcow2"}]);
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(serde_json::to_vec(&spec).unwrap());
        let import = plan(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(
            import.definitions()[0].storage[0].image_type.as_deref(),
            Some("qcow2")
        );

        // An nfs disk keeps the export block's value; a disagreeing repeat is
        // malformed rather than silently resolved.
        spec["disks"] = json!([{
            "volume_id":"vol-a", "size_bytes":4096, "image_type":"qcow2",
            "nfs":{"mount_path":"/mnt/chv-shared", "fsid":"00000000000000ab",
                   "image_type":"raw", "migratable":true}
        }]);
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(serde_json::to_vec(&spec).unwrap());
        assert!(matches!(
            plan(&serde_json::to_vec(&value).unwrap()),
            Err(MigrationError::Malformed(_))
        ));

        // An unknown token is malformed too, never passed through to stord.
        spec["disks"] = json!([{"volume_id":"vol-a", "size_bytes":4096, "image_type":"vmdk"}]);
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(serde_json::to_vec(&spec).unwrap());
        assert!(matches!(
            plan(&serde_json::to_vec(&value).unwrap()),
            Err(MigrationError::Malformed(_))
        ));
    }

    #[test]
    fn vsock_opt_in_imports_and_pre_g5_caches_stay_deviceless() {
        // G5: the vsock opt-in is declared on LegacyVmSpec — a post-G5
        // cache (whose spec_json carries the key once the CP produces
        // it) imports instead of failing as unsupported data — and is
        // carried one-to-one into the Core definition. A pre-G5 cache
        // (no key) imports deviceless. The enabled:false double
        // negative is rejected by the definition validation the import
        // runs (never silently normalized to the opt-out).
        let mut value: serde_json::Value = serde_json::from_slice(&source("1")).unwrap();
        let mut spec: serde_json::Value = serde_json::from_slice(
            &value["vm_fragments"]["vm-a"]["spec_json"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap() as u8)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        spec["vsock"] = json!({ "enabled": true });
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(serde_json::to_vec(&spec).unwrap());
        let import = plan(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(
            import.definitions()[0].vsock,
            Some(VsockDeviceSpec { enabled: true })
        );

        // Pre-G5 cache: no key, no device.
        let plain = plan(&source("1")).unwrap();
        assert_eq!(plain.definitions()[0].vsock, None);

        // The double negative never crosses the import boundary.
        spec["vsock"] = json!({ "enabled": false });
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(serde_json::to_vec(&spec).unwrap());
        assert!(plan(&serde_json::to_vec(&value).unwrap()).is_err());
    }

    #[test]
    fn platform_identity_imports_and_pre_identity_caches_stay_unidentified() {
        let plain = plan(&source("1")).unwrap();
        assert_eq!(plain.definitions()[0].platform, None);

        let mut value: serde_json::Value = serde_json::from_slice(&source("1")).unwrap();
        let mut spec: serde_json::Value = serde_json::from_slice(
            &value["vm_fragments"]["vm-a"]["spec_json"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap() as u8)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        spec["platform"] = json!({ "uuid": uuid, "oem_strings": ["asset-01"] });
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(serde_json::to_vec(&spec).unwrap());
        let import = plan(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(
            import.definitions()[0].platform,
            Some(PlatformIdentity {
                uuid: uuid.to_string(),
                oem_strings: vec!["asset-01".to_string()],
            })
        );

        spec["platform"] = json!({ "uuid": "not-a-uuid" });
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(serde_json::to_vec(&spec).unwrap());
        assert!(plan(&serde_json::to_vec(&value).unwrap()).is_err());

        spec["platform"] = json!({ "uuid": uuid, "unknown": true });
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(serde_json::to_vec(&spec).unwrap());
        assert!(plan(&serde_json::to_vec(&value).unwrap()).is_err());
    }

    #[test]
    fn hypervisor_override_taxonomy_distinguishes_unsupported_from_malformed() {
        let mut value: serde_json::Value = serde_json::from_slice(&source("1")).unwrap();
        let mut spec: serde_json::Value = serde_json::from_slice(
            &value["vm_fragments"]["vm-a"]["spec_json"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap() as u8)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let repack = |value: &mut serde_json::Value, spec: &serde_json::Value| {
            value["vm_fragments"]["vm-a"]["spec_json"] = json!(serde_json::to_vec(spec).unwrap());
            serde_json::to_vec(value).unwrap()
        };
        // A key outside Core's tuning mirror: unsupported — Core does not
        // model it and it must never be silently dropped.
        spec["hypervisor_overrides"] = json!({"made_up_flag": true});
        let error = plan(&repack(&mut value, &spec)).unwrap_err();
        assert!(matches!(error, MigrationError::Unsupported(_)));
        assert!(error.to_string().contains("made_up_flag"));
        // A wrongly-typed value: malformed legacy data.
        spec["hypervisor_overrides"] = json!({"cpu_nested": "yes"});
        assert!(matches!(
            plan(&repack(&mut value, &spec)).unwrap_err(),
            MigrationError::Malformed(_)
        ));
        // A non-object overrides value: malformed legacy data.
        spec["hypervisor_overrides"] = json!("nope");
        assert!(matches!(
            plan(&repack(&mut value, &spec)).unwrap_err(),
            MigrationError::Malformed(_)
        ));
        // A semantically invalid value: malformed — the same verdict the
        // legacy spec boundary (VmSpec::validate) would have given.
        spec["hypervisor_overrides"] = json!({"serial_mode": "Hero"});
        let error = plan(&repack(&mut value, &spec)).unwrap_err();
        assert!(matches!(error, MigrationError::Malformed(_)));
        assert!(error.to_string().contains("serial_mode"));
    }

    #[test]
    fn disk_backend_class_translates_and_absent_stays_absent() {
        // #379 PR 2 pin (A7 on the import surface): a legacy cache whose
        // VM fragment carries a per-disk backend_class (the shape a
        // post-#379 control plane produces) must import into the Core
        // definition with the class — `LegacyDisk`'s deny_unknown_fields
        // would otherwise reject the whole cache as unsupported data —
        // while a disk without the key keeps the absent default.
        let mut value: serde_json::Value = serde_json::from_slice(&source("1")).unwrap();
        let mut spec: serde_json::Value = serde_json::from_slice(
            &value["vm_fragments"]["vm-a"]["spec_json"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap() as u8)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        spec["disks"] = json!([
            {"volume_id":"vol-cls", "read_only":false, "backend_class":"lvm"},
            {"volume_id":"vol-bare", "read_only":false}
        ]);
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(serde_json::to_vec(&spec).unwrap());
        let import = plan(&serde_json::to_vec(&value).unwrap()).unwrap();
        let definition = &import.definitions()[0];
        assert_eq!(definition.storage.len(), 2);
        assert_eq!(
            definition.storage[0].backend_class.as_deref(),
            Some("lvm"),
            "the class must ride the imported definition"
        );
        assert_eq!(
            definition.storage[1].backend_class, None,
            "an absent class must stay absent, never materialized"
        );
    }

    #[test]
    fn disk_nfs_identity_and_direct_translate_and_absent_stays_absent() {
        // E07: a post-E07 cache carries the `nfs` export identity and the
        // O_DIRECT intent on the disk. `LegacyDisk` denies unknown fields,
        // so it must declare them, and the import must carry them into the
        // Core definition rather than silently degrading to a buffered
        // local path.
        let mut value: serde_json::Value = serde_json::from_slice(&source("1")).unwrap();
        let mut spec: serde_json::Value = serde_json::from_slice(
            &value["vm_fragments"]["vm-a"]["spec_json"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap() as u8)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        spec["disks"] = json!([
            {
                "volume_id":"vol-nfs",
                "read_only":false,
                "backend_class":"nfs",
                "nfs": {
                    "mount_path":"/mnt/chv-shared",
                    "fsid":"0x5f3a1c2b0000000a",
                    "image_type":"raw",
                    "migratable":true
                },
                "direct":true
            },
            {"volume_id":"vol-bare", "read_only":false}
        ]);
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(serde_json::to_vec(&spec).unwrap());
        let import = plan(&serde_json::to_vec(&value).unwrap()).unwrap();
        let definition = &import.definitions()[0];
        assert_eq!(definition.storage.len(), 2);
        let nfs = &definition.storage[0];
        assert_eq!(nfs.backend_class.as_deref(), Some("nfs"));
        assert_eq!(nfs.nfs_mount_path.as_deref(), Some("/mnt/chv-shared"));
        assert_eq!(nfs.nfs_fsid.as_deref(), Some("0x5f3a1c2b0000000a"));
        assert_eq!(nfs.image_type.as_deref(), Some("raw"));
        assert_eq!(nfs.migratable, Some(true));
        assert_eq!(nfs.direct, Some(true));
        let bare = &definition.storage[1];
        assert_eq!(bare.nfs_mount_path, None);
        assert_eq!(bare.nfs_fsid, None);
        assert_eq!(bare.image_type, None);
        assert_eq!(bare.migratable, None);
        assert_eq!(bare.direct, None);
    }

    #[test]
    fn empty_seed_path_is_treated_as_absent() {
        let mut value: serde_json::Value = serde_json::from_slice(&source("1")).unwrap();
        let mut spec: serde_json::Value = serde_json::from_slice(
            &value["vm_fragments"]["vm-a"]["spec_json"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap() as u8)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        spec["disk_seed_path"] = json!("");
        spec["disks"] = json!([{"volume_id":"vol-a", "read_only":false}]);
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(serde_json::to_vec(&spec).unwrap());
        let import = plan(&serde_json::to_vec(&value).unwrap()).unwrap();
        let definition = &import.definitions()[0];
        assert_eq!(definition.boot.initial_disk, None);
        assert_eq!(definition.storage[0].seed_from, None);
    }

    #[test]
    fn empty_policy_json_is_absent_not_malformed() {
        // Every real producer (the control plane's node_client and the M2.2b
        // projection) writes an EMPTY policy_json for fragments; the
        // migration must accept the format producers actually write.
        // Non-empty policy must still parse as JSON.
        let mut value: serde_json::Value = serde_json::from_slice(&source("1")).unwrap();
        value["vm_fragments"]["vm-a"]["policy_json"] = json!(Vec::<u8>::new());
        let bytes = serde_json::to_vec(&value).unwrap();
        assert!(plan(&bytes).is_ok());
        value["vm_fragments"]["vm-a"]["policy_json"] = json!(b"not json".to_vec());
        let bytes = serde_json::to_vec(&value).unwrap();
        assert!(matches!(
            plan(&bytes).unwrap_err(),
            MigrationError::Malformed(_)
        ));
    }

    #[test]
    fn import_replay_and_cutover_are_guarded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("core.db");
        let mut store = OperationService::create_migration_target(&path).unwrap();
        let import = plan(&source("3")).unwrap();
        assert_eq!(
            import.import(&mut store).unwrap(),
            MigrationDisposition::Imported
        );
        assert_eq!(
            import.import(&mut store).unwrap(),
            MigrationDisposition::Replay
        );
        assert_eq!(
            import.cutover(&mut store).unwrap(),
            MigrationDisposition::Cutover
        );
        assert_eq!(
            import.cutover(&mut store).unwrap(),
            MigrationDisposition::Cutover
        );
    }

    #[test]
    fn changed_source_cannot_replay_or_cut_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("core.db");
        let mut store = OperationService::create_migration_target(&path).unwrap();
        let first = plan(&source("3")).unwrap();
        let changed = plan(&source("4")).unwrap();
        first.import(&mut store).unwrap();
        assert!(matches!(
            changed.import(&mut store),
            Err(MigrationError::Operations(OperationServiceError::Store(_)))
        ));
        assert!(matches!(
            changed.cutover(&mut store),
            Err(MigrationError::Operations(OperationServiceError::Store(_)))
        ));
    }

    #[test]
    fn multi_vm_failure_is_preflight_atomic_and_defaults_are_stable() {
        let mut value: serde_json::Value = serde_json::from_slice(&source("1")).unwrap();
        add_vm(&mut value, "vm-b", "2", 0);
        let bytes = serde_json::to_vec(&value).unwrap();
        assert!(matches!(plan(&bytes), Err(MigrationError::Malformed(_))));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("core.db");
        let service = OperationService::create_migration_target(&path).unwrap();
        assert!(service.vms().unwrap().is_empty());

        value["vm_fragments"]["vm-b"]["spec_json"] = json!(serde_json::to_vec(&json!({
            "name":"vm-b", "cpus":1, "memory_bytes":536870912_u64,
            "kernel_path":"/kernel", "disks":[], "nics":[]
        }))
        .unwrap());
        let plan = plan(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(plan.definitions().len(), 2);
        assert!(plan
            .definitions()
            .iter()
            .all(|vm| vm.requested_power_state == RequestedPowerState::Running));
        assert_eq!(legacy_storage_attachment_id("vol-a"), "vol-a");
        assert_eq!(legacy_network_attachment_id("vm-a", "net-a"), "vm-a-net-a");
    }
    #[test]
    fn cpu_placement_is_preserved_across_legacy_cache_import() {
        let mut value: serde_json::Value = serde_json::from_slice(&source("6")).unwrap();
        let spec = serde_json::to_vec(&json!({
            "name":"legacy-vm", "cpus":4, "memory_bytes":1073741824_u64,
            "kernel_path":"/var/lib/chv/vmlinux", "disks":[], "nics":[],
            "desired_state":"Running",
            "topology":{
                "threads_per_core":2,
                "cores_per_die":2,
                "dies_per_package":1,
                "packages":1
            },
            "core_scheduling":"Vcpu"
        }))
        .unwrap();
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(spec);
        let imported = plan(&serde_json::to_vec(&value).unwrap()).unwrap();
        let compute = &imported.definitions()[0].compute;
        assert_eq!(
            compute.topology,
            Some(CpuTopology {
                threads_per_core: 2,
                cores_per_die: 2,
                dies_per_package: 1,
                packages: 1,
            })
        );
        assert_eq!(compute.core_scheduling, Some(CoreScheduling::Vcpu));

        // Unsupported named profiles fail closed as unsupported rather than
        // silently importing an unplaced VM.
        let profile_spec = serde_json::to_vec(&json!({
            "name":"legacy-vm", "cpus":2, "memory_bytes":1073741824_u64,
            "kernel_path":"/var/lib/chv/vmlinux", "disks":[], "nics":[],
            "profile":"dedicated"
        }))
        .unwrap();
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(profile_spec);
        let error = plan(&serde_json::to_vec(&value).unwrap()).expect_err("unsupported profile");
        assert!(
            error.to_string().contains("not implemented in slice 1"),
            "unexpected error: {error}"
        );
    }
    #[test]
    fn compute_reservation_round_trips_and_absent_stays_unreserved_on_import() {
        // Absent historical specs import unreserved.
        let legacy = plan(&source("3")).unwrap();
        let compute = &legacy.definitions()[0].compute;
        assert_eq!(compute.max_vcpus, None);
        assert_eq!(compute.max_memory_bytes, None);
        assert_eq!(compute.memory_hotplug_method, None);
        assert!(!compute.has_reservation());

        let mut value: serde_json::Value = serde_json::from_slice(&source("6")).unwrap();
        let spec = serde_json::to_vec(&json!({
            "name":"legacy-vm", "cpus":2, "memory_bytes":1073741824_u64,
            "kernel_path":"/var/lib/chv/vmlinux", "disks":[], "nics":[],
            "desired_state":"Running",
            "max_vcpus":8,
            "max_memory_bytes":2147483648_u64
        }))
        .unwrap();
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(spec);
        let imported = plan(&serde_json::to_vec(&value).unwrap()).unwrap();
        let compute = &imported.definitions()[0].compute;
        assert_eq!(compute.max_vcpus, Some(8));
        assert_eq!(compute.max_memory_bytes, Some(2_147_483_648));
        assert_eq!(
            compute.memory_hotplug_method,
            Some(cellhv_core_types::MemoryHotplugMethod::Acpi),
            "omitted method with positive headroom canonicalizes to acpi"
        );
        assert!(compute.has_reservation());

        // Unsupported virtio-mem fails closed typed as unsupported data
        // rather than silently importing or dropping the field.
        let virtio_spec = serde_json::to_vec(&json!({
            "name":"legacy-vm", "cpus":2, "memory_bytes":1073741824_u64,
            "kernel_path":"/var/lib/chv/vmlinux", "disks":[], "nics":[],
            "max_memory_bytes":2147483648_u64,
            "memory_hotplug_method":"virtio-mem"
        }))
        .unwrap();
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(virtio_spec);
        let error = plan(&serde_json::to_vec(&value).unwrap()).unwrap_err();
        assert!(
            matches!(error, MigrationError::Unsupported(ref path) if path.contains("memory_hotplug_method")),
            "{error:?}"
        );

        // Unknown reservation keys are rejected by deny_unknown_fields.
        let unknown_spec = serde_json::to_vec(&json!({
            "name":"legacy-vm", "cpus":2, "memory_bytes":1073741824_u64,
            "kernel_path":"/var/lib/chv/vmlinux", "disks":[], "nics":[],
            "memory_hotplug_method":"acpi",
            "hotplug_size":4096
        }))
        .unwrap();
        value["vm_fragments"]["vm-a"]["spec_json"] = json!(unknown_spec);
        let error = plan(&serde_json::to_vec(&value).unwrap()).unwrap_err();
        assert!(matches!(error, MigrationError::Malformed(_)), "{error:?}");
    }
}
