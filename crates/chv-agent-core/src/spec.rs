use chv_common::hypervisor;
use chv_errors::ChvError;
use serde::{Deserialize, Deserializer};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

fn default_running() -> String {
    "Running".to_string()
}

pub use chv_common::hypervisor::HypervisorOverrides;

/// Distinguish an omitted field (`None`) from a present JSON `null`
/// (`Some(None)`) for tri-state metadata updates.
fn deserialize_present_nullable_string<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

fn deserialize_present_nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct VmSpec {
    pub name: String,
    /// Operator-visible display name (#1202). Additive: absent preserves the
    /// current Core metadata on update and leaves it unset on create.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Operator description. Absent preserves; explicit JSON `null` clears.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_nullable_string"
    )]
    pub description: Option<Option<String>>,
    /// Operator labels. Absent preserves; an explicit map (including `{}`)
    /// replaces the stored label set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<BTreeMap<String, String>>,
    pub cpus: u32,
    pub memory_bytes: u64,
    /// ADR-055 slice 1: optional explicit guest CPU topology. On create an
    /// absent/null field leaves topology unconfigured; on update an omitted
    /// field preserves the current Core definition while an explicit object or
    /// `null` replaces/clears it. `None` (outer) distinguishes omitted from an
    /// explicit value.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_nullable"
    )]
    pub topology: Option<Option<cellhv_core_types::CpuTopology>>,
    /// ADR-055 slice 1: optional explicit `cpus.core_scheduling` policy,
    /// tri-state on update like `topology`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_nullable"
    )]
    pub core_scheduling: Option<Option<cellhv_core_types::CoreScheduling>>,
    /// #1204 B4.1 create-time vCPU reservation ceiling. Absent preserves
    /// historical unreserved behavior and is omitted from serialized bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_vcpus: Option<u32>,
    /// #1204 B4.1 create-time memory reservation ceiling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_memory_bytes: Option<u64>,
    /// #1204 B4.1 memory hotplug method. Supplied values are strictly
    /// validated; `virtio-mem` is recognized but refused as unsupported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_hotplug_method: Option<cellhv_core_types::MemoryHotplugMethod>,
    /// Named performance profile input (ADR-055). Resolved at the boundary
    /// into the explicit slice-1 knobs; explicitly cannot combine with
    /// `topology`/`core_scheduling`. Not stored in the Core definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<cellhv_core_types::PerformanceProfile>,
    pub kernel_path: String,
    #[serde(default)]
    pub firmware_path: Option<String>,
    /// ADR-022 explicit v1 boot mode. Absent preserves the legacy
    /// path-based interpretation (firmware_path present => firmware,
    /// otherwise direct kernel).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_mode: Option<cellhv_core_types::BootMode>,
    /// ADR-022 direct-kernel boot artifact set digest
    /// (`sha256:<64 lowercase hex>`); required for `direct_kernel`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_set_digest: Option<String>,
    /// ADR-022 direct-kernel command line; required for `direct_kernel`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmdline: Option<String>,
    /// ADR-022 v1 firmware artifact identity; required for explicit v1
    /// `firmware` mode. The node-local path is never carried here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware_artifact: Option<cellhv_core_types::BootArtifactRef>,
    #[serde(default)]
    pub disk_seed_path: Option<String>,
    pub disks: Vec<DiskSpec>,
    pub nics: Vec<NicSpec>,
    #[serde(default = "default_running")]
    pub desired_state: String,
    #[serde(default)]
    pub cloud_init_userdata: Option<String>,
    #[serde(default)]
    pub hypervisor_overrides: Option<HypervisorOverrides>,
    /// G5 vsock monitoring-transport opt-in (prompt-06 task 2). Absent —
    /// every pre-G5 spec — or `None` attaches no device; the field is
    /// purely additive (serde-tolerant model, no `deny_unknown_fields`).
    /// The spec carries the OPT-IN only: the CID and host socket path are
    /// node-authority runtime state, deliberately NOT control-plane
    /// fields (see ADR-026 and the vsock contract).
    #[serde(default)]
    pub vsock: Option<VsockSpec>,
    /// #1250: stable CHV-owned SMBIOS platform identity carried from the CP
    /// (UUID + optional OEM strings; the serial is the durable VM id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<cellhv_core_types::PlatformIdentity>,
    /// #1254: optional virtio-balloon configuration. Additive and strictly
    /// opt-in: absent attaches no device and preserves historical spec bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balloon: Option<chv_common::balloon::BalloonConfig>,
    /// #1213: stopped-VM ISO media attachments (read-only raw disks).
    /// Additive: absent/empty preserves pre-change spec bytes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media: Vec<cellhv_core_types::IsoMediaAttachmentRef>,
    /// #1213: firmware boot-order hint (storage/media attachment ids only).
    /// Additive: absent/empty preserves pre-change spec bytes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boot_order: Vec<String>,
}

/// The vsock device opt-in carried in a [`VmSpec`]. Mirrored by the Core
/// authority as `cellhv_core_types::VsockDeviceSpec` (the
/// `legacy_core_adapter` conversion is pinned by a parity test).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct VsockSpec {
    /// Must be `true`: `vsock: None` is the opt-out form, and
    /// `Some({ enabled: false })` is rejected by [`VmSpec::validate`]
    /// as a confusing double negative.
    pub enabled: bool,
}

#[derive(Debug, Clone, serde::Serialize, Deserialize, PartialEq)]
pub struct DiskSpec {
    pub volume_id: String,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    /// Stord backend class for this disk's volume opens (#379 PR 1, the
    /// A6 model field): absent means the historical `"local"` default
    /// ([`DiskSpec::backend_class_or_local`]). The model is
    /// serde-tolerant (no `deny_unknown_fields`), so the field is purely
    /// additive — a pre-#379 spec JSON deserializes identically. No
    /// producer sets it yet (the CP carry is PR 2); the name matches what
    /// the attach handler's spec_json parser already reads
    /// (`backend_class`, B5).
    #[serde(default)]
    pub backend_class: Option<String>,
    /// Declared image format (`raw`/`qcow2`) for EVERY backend class
    /// (#984). Absent keeps the historical path-extension autodetect
    /// byte-for-byte; the CP emits it only for a non-`nfs` volume whose
    /// `volumes.image_type` is `qcow2` (the `nfs` export block already
    /// carries its own `image_type`, and a `raw` row stays absent so an
    /// older agent receives the pre-#984 spec). [`DiskSpec::locator_options`]
    /// forwards it to stord as the same `image_type` locator option the
    /// `nfs` class uses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_type: Option<String>,
    /// Operator-validated export identity for an `nfs`-class volume
    /// (ADR-031, E07.2b). Present exactly when the disk's backend class is
    /// `nfs`; any other class carrying it is refused by
    /// [`DiskSpec::locator_options`] rather than silently ignored.
    #[serde(default)]
    pub nfs: Option<NfsVolumeSpec>,
    /// O_DIRECT (`vm.create` disk `direct`) opt-in for this disk (ADR-031
    /// §3, E07.2d). The control plane sets `true` iff the volume is a
    /// migratable `nfs` volume; `None` means "not specified" (the
    /// historical buffered open, and the explicit opt-out for a
    /// non-migratable volume). Additive: an absent field deserializes and
    /// serializes exactly like a pre-E07.2d spec.
    ///
    /// The agent never infers this from the class or `migratable` — the
    /// control plane decides, the agent executes — it only refuses the
    /// incoherent pair (`direct` + `nfs` qcow2, see
    /// [`DiskSpec::locator_options`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct: Option<bool>,
    /// E09 (contract §4 rule 3): the lease ticket this disk's open is
    /// performed under. Absent, `null`, and `"write"` mean the historical
    /// write lease; `"handoff_prepare"` means a migration destination's
    /// non-writable `E+1` ticket (standby create, no epoch presented to
    /// stord). Any other value is refused by
    /// [`DiskSpec::handoff_prepare`]. `skip_serializing_if` keeps a spec
    /// without the field byte-identical to the pre-E09 shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_purpose: Option<String>,
    /// Additive (ADR-053 O2a): stable Core attachment id projected from the
    /// durable `StorageAttachmentRef` so online-resize evidence can prove the
    /// exact attachment identity. Absent keeps pre-O2a spec bytes identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_id: Option<String>,
    /// #1258: validated per-disk I/O QoS (Cloud Hypervisor token buckets).
    /// Absent/empty keeps pre-#1258 spec bytes identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qos: Option<chv_hypervisor_api::DiskQos>,
}

/// Validate and normalize the agent-side lease purpose carried by a disk
/// spec (E09, contract §4 rule 3).
///
/// Absent/`null`/`"write"` is the ordinary write lease; only
/// `"handoff_prepare"` selects the migration-destination standby path.
/// Anything else is refused here rather than guessed at an open site: a
/// typo must never silently become a write-grant attempt that would fence
/// the still-live source.
pub fn lease_purpose_is_handoff_prepare(purpose: Option<&str>) -> Result<bool, ChvError> {
    match purpose {
        None | Some("write") => Ok(false),
        Some("handoff_prepare") => Ok(true),
        Some(other) => Err(ChvError::InvalidArgument {
            field: "lease_purpose".to_string(),
            reason: format!(
                "NFS_LEASE_INVALID: unknown disk lease_purpose {other:?}; expected \"write\" or \
                 \"handoff_prepare\""
            ),
        }),
    }
}

/// Operator-validated export identity for an `nfs`-class volume (ADR-031).
///
/// Mirrors the `nfs` locator options E07.2a's `NfsLocatorSpec` requires.
/// The fields are strings/bool rather than enums so the spec model stays
/// serde-tolerant and the backend remains the validating boundary.
#[derive(Debug, Clone, serde::Serialize, Deserialize, PartialEq, Eq)]
pub struct NfsVolumeSpec {
    pub mount_path: String,
    pub fsid: String,
    /// `"raw"` or `"qcow2"`; validated by [`NfsVolumeSpec::locator_options`].
    pub image_type: String,
    pub migratable: bool,
}

impl NfsVolumeSpec {
    /// Absolute locator for this export's volume:
    /// `{mount_path}/{volume_id}.img`.
    ///
    /// E07.2a refuses a relative `nfs` locator (it would silently resolve
    /// against stord's local runtime dir, ADR-031 §2). Delegates to the
    /// shared `chv_hypervisor_api::resources::nfs_volume_locator` so the
    /// agent never constructs `/mnt/chv-shared/../../etc/x.img` in the
    /// first place, even though stord's containment check would also
    /// refuse it.
    pub fn volume_locator(&self, volume_id: &str) -> Result<PathBuf, String> {
        chv_hypervisor_api::resources::nfs_volume_locator(&self.mount_path, volume_id)
    }

    /// Locator options for an `nfs` open or destroy: the export identity
    /// the backend's `NfsLocatorSpec` requires.
    ///
    /// Delegates to `chv_hypervisor_api::resources::nfs_locator_options`,
    /// the one producer shared with the Core-managed runtime, so the
    /// create, open, reconcile, destroy, and Core paths cannot drift.
    /// [`DiskSpec`] delegates here for the same reason.
    pub fn locator_options(&self) -> Result<HashMap<String, String>, String> {
        chv_hypervisor_api::resources::nfs_locator_options(
            &self.mount_path,
            &self.fsid,
            &self.image_type,
            self.migratable,
        )
    }
}

impl DiskSpec {
    /// The stord backend class to open this disk's volume with: the
    /// spec's value when set, else the historical `"local"` default.
    ///
    /// #379 PR 1's single default seam for the agent-side open sites —
    /// while no producer sets the field this returns exactly what the
    /// old inline literal sent (zero behavior change).
    pub fn backend_class_or_local(&self) -> &str {
        self.backend_class
            .as_deref()
            .unwrap_or(chv_hypervisor_api::resources::DEFAULT_BACKEND_CLASS)
    }

    /// Whether this disk must be opened with O_DIRECT (`vm.create` disk
    /// `direct`), the single accessor every agent runtime site uses
    /// (E07.2d). `None` — absent, the historical shape — means buffered
    /// I/O.
    pub fn direct_io(&self) -> bool {
        self.direct.unwrap_or(false)
    }

    /// Whether this disk's open uses the migration-destination
    /// `handoff_prepare` ticket instead of a write lease (E09).
    ///
    /// Delegates to [`lease_purpose_is_handoff_prepare`] so the create and
    /// attach open sites cannot drift from the validation.
    pub fn handoff_prepare(&self) -> Result<bool, ChvError> {
        lease_purpose_is_handoff_prepare(self.lease_purpose.as_deref())
    }

    /// Locator options for this disk's stord open. `nfs` requires the export
    /// identity; any other class must not carry it.
    ///
    /// This is the single seam every agent open site uses, so the option
    /// contract cannot drift between VM create, standalone create, and
    /// reconcile. The map is empty for non-`nfs` classes, preserving the
    /// historical `open_volume` request byte-for-byte.
    ///
    /// E07.2d: Cloud Hypervisor's `direct` on a qcow2 image is invalid, so
    /// the incoherent pair (`direct = Some(true)` + an `nfs` block with
    /// `image_type = qcow2`) is refused here — every open path inherits
    /// the refusal. `direct = Some(false)` is the explicit opt-out for a
    /// non-migratable volume and is accepted; `direct` on a non-`nfs`
    /// class is accepted but unused (local disks may legally use O_DIRECT).
    pub fn locator_options(&self) -> Result<HashMap<String, String>, String> {
        let class = self.backend_class_or_local();
        // #984: the top-level carrier declares the format for every class.
        // It is validated even when the `nfs` block also carries a type, so
        // an incoherent pair is refused instead of one silently winning.
        let declared = self
            .image_type
            .as_deref()
            .map(|raw| {
                chv_hypervisor_api::resources::normalize_declared_image_type(raw)
                    .map_err(|reason| format!("image_type {reason}"))
            })
            .transpose()?;
        match (class, &self.nfs) {
            ("nfs", None) => Err(
                "class nfs requires the export identity (nfs.mount_path, nfs.fsid, \
                 nfs.image_type, nfs.migratable)"
                    .to_string(),
            ),
            ("nfs", Some(nfs)) => {
                let nfs_declared =
                    chv_hypervisor_api::resources::normalize_declared_image_type(&nfs.image_type)
                        .map_err(|reason| format!("nfs.image_type {reason}"))?;
                if let Some(declared) = declared {
                    if declared != nfs_declared {
                        return Err(format!(
                            "image_type '{declared}' does not match nfs.image_type \
                             '{nfs_declared}'"
                        ));
                    }
                }
                let effective = declared.unwrap_or(nfs_declared);
                if self.direct == Some(true) && effective == "qcow2" {
                    return Err("direct = true is invalid for nfs.image_type 'qcow2': \
                         a migratable nfs disk must be raw"
                        .to_string());
                }
                let mut options = nfs.locator_options()?;
                if declared.is_some() {
                    options.insert("image_type".to_string(), effective.to_string());
                }
                Ok(options)
            }
            (_, Some(_)) => Err(format!(
                "backend class '{class}' must not carry the nfs export identity"
            )),
            (_, None) => {
                let mut options = HashMap::new();
                if let Some(declared) = declared {
                    options.insert("image_type".to_string(), declared.to_string());
                }
                Ok(options)
            }
        }
    }

    /// The image type Cloud Hypervisor must use for this disk.
    ///
    /// #984: the top-level `image_type` carrier wins when present, for every
    /// class; otherwise an `nfs` export block's declaration is used (#961).
    /// With neither, `None` keeps the historical path-extension autodetect
    /// unchanged. A declared type is validated through the same shared
    /// normaliser stord's locator options use: a qcow2 volume that stord
    /// opened as qcow2 must not be handed to Cloud Hypervisor as `Raw` just
    /// because its locator ends in `.img`.
    pub fn declared_image_type(&self) -> Result<Option<&'static str>, ChvError> {
        if let Some(raw) = self.image_type.as_deref() {
            return chv_hypervisor_api::resources::normalize_declared_image_type(raw)
                .map(Some)
                .map_err(|reason| ChvError::InvalidArgument {
                    field: "image_type".to_string(),
                    reason,
                });
        }
        let Some(nfs) = self.nfs.as_ref() else {
            return Ok(None);
        };
        chv_hypervisor_api::resources::normalize_declared_image_type(&nfs.image_type)
            .map(Some)
            .map_err(|reason| ChvError::InvalidArgument {
                field: "nfs.image_type".to_string(),
                reason,
            })
    }

    /// Absolute locator for an `nfs` disk: `{nfs.mount_path}/{volume_id}.img`.
    ///
    /// E07.2a refuses a relative `nfs` locator (it would silently resolve
    /// against stord's local runtime dir, ADR-031 §2). Every other class
    /// keeps its historical locator shape at the call site.
    ///
    /// The volume id is validated here so the agent never constructs
    /// `/mnt/chv-shared/../../etc/x.img` in the first place, even though
    /// stord's containment check would also refuse it. A non-`nfs` disk
    /// returns `Ok(None)`.
    pub fn nfs_volume_locator(&self) -> Result<Option<PathBuf>, String> {
        match self.nfs.as_ref() {
            Some(nfs) => nfs.volume_locator(&self.volume_id).map(Some),
            None => Ok(None),
        }
    }
}

/// The validated inputs for one stord volume open.
///
/// Produced by [`preflight_disk_opens`] before a create path opens anything,
/// so a bad later disk cannot strand an earlier disk's session and lease.
#[derive(Debug, Clone, PartialEq)]
pub struct DiskOpenPlan {
    pub backend_class: String,
    pub locator: String,
    pub options: HashMap<String, String>,
}

/// Validate every disk's identity, class, locator and export options before
/// the first open.
///
/// Create paths call this once, then open from the returned plans. A failure
/// therefore happens while nothing is open, instead of after an earlier disk
/// already acquired a lease (the #886 review's preflight split). `volume_group`
/// shapes the LVM locator; `local_locator` preserves each path's historical
/// locator for every other non-`nfs` class.
pub fn preflight_disk_opens<F>(
    disks: &[DiskSpec],
    volume_group: &str,
    mut local_locator: F,
) -> Result<Vec<DiskOpenPlan>, ChvError>
where
    F: FnMut(&str) -> String,
{
    disks
        .iter()
        .map(|disk| {
            // The volume id becomes a path component of the stord locator
            // (`{volume_id}.img` under the vm dir): a crafted id (`../..`) is
            // a write traversal. Reject anything that is not a single safe
            // component at the node boundary — the control plane is a
            // trusted-but-buggy peer, and the stord path allowlist is empty
            // by default.
            if !chv_common::is_safe_id(&disk.volume_id) {
                return Err(ChvError::InvalidArgument {
                    field: "volume_id".to_string(),
                    reason: format!(
                        "'{}' is not a safe volume id (must be a single path component)",
                        disk.volume_id
                    ),
                });
            }
            let backend_class = disk.backend_class_or_local().to_string();
            // #984: validate a top-level declaration first so an invalid
            // token surfaces with its own `image_type` field instead of the
            // locator-options seam's historical `nfs` field. The `nfs` block
            // keeps its existing preflight error shape.
            if disk.image_type.is_some() {
                disk.declared_image_type()?;
            }
            if let Some(qos) = disk.qos {
                qos.validate().map_err(|reason| ChvError::InvalidArgument {
                    field: "qos".to_string(),
                    reason,
                })?;
            }
            let options = disk
                .locator_options()
                .map_err(|reason| ChvError::InvalidArgument {
                    field: "nfs".to_string(),
                    reason,
                })?;
            // Class-dependent locator shaping — an LVM-class disk opens
            // against a /dev/mapper/{vg}-{vid} dm-path token the standard
            // device_allowlist admits; an `nfs` disk opens an absolute path
            // under its validated mount (E07.2a refuses a relative nfs
            // locator); every other class keeps the call site's historical
            // locator.
            let locator = if backend_class == "lvm" {
                chv_hypervisor_api::resources::lvm_locator(volume_group, &disk.volume_id)
            } else if backend_class == "nfs" {
                disk.nfs_volume_locator()
                    .map_err(|reason| ChvError::InvalidArgument {
                        field: "nfs".to_string(),
                        reason,
                    })?
                    .ok_or_else(|| ChvError::InvalidArgument {
                        field: "nfs".to_string(),
                        reason: "class nfs requires the export identity".to_string(),
                    })?
                    .to_string_lossy()
                    .into_owned()
            } else {
                local_locator(&disk.volume_id)
            };
            Ok(DiskOpenPlan {
                backend_class,
                locator,
                options,
            })
        })
        .collect()
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct NicSpec {
    pub network_id: String,
    /// Stable Core attachment id when the control plane supplies one. Absent
    /// keeps the legacy derived `{vm_id}-{network_id}` convention, preserving
    /// the pre-B1 wire shape for create specs.
    #[serde(default)]
    pub attachment_id: Option<String>,
    pub mac_address: String,
    pub ip_address: String,
    #[serde(default)]
    pub tap_name: String,
    #[serde(default)]
    pub cidr: String,
    #[serde(default)]
    pub gateway: String,
    /// Operator-configured firewall policy for the network (the CP's
    /// `firewall_rules_json` snapshot). Applied by the Core executor at
    /// attach time (#355); an absent or empty snapshot resolves to the
    /// shared DP4 baseline (DHCP/DNS/conntrack + default-deny) at the
    /// attach path — there is no unfiltered "bare-table" outcome
    /// anymore.
    #[serde(default)]
    pub firewall_policy_json: Option<String>,
    /// E03 access-mode L2 identity (ADR-032), echoed from the network row on
    /// every NIC. All-absent keeps the historical tenant topology.
    #[serde(default)]
    pub vlan_id: Option<u32>,
    #[serde(default)]
    pub uplink_iface: Option<String>,
    #[serde(default)]
    pub l2_segment_id: Option<String>,
    #[serde(default)]
    pub mtu: Option<u32>,
    #[serde(default)]
    pub dhcp_mode: Option<String>,
    #[serde(default)]
    pub migratable: Option<bool>,
    #[serde(default)]
    pub role: Option<String>,
}

/// Runtime-only resolved boot fields for one legacy-path `VmConfig`.
///
/// The durable identity fields on [`VmSpec`] are resolved to node-local
/// managed paths here; the resolved paths never leave the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedVmBootConfig {
    pub kernel_path: PathBuf,
    pub firmware_path: Option<PathBuf>,
    pub boot_mode: Option<cellhv_core_types::BootMode>,
    pub initramfs_path: Option<PathBuf>,
    pub cmdline: Option<String>,
    pub boot_identity: Option<cellhv_core_types::VmBootSpecV1>,
}

impl VmSpec {
    pub fn from_json(raw: &str) -> Result<VmSpec, ChvError> {
        serde_json::from_str(raw).map_err(|e| ChvError::InvalidArgument {
            field: "vm_spec_json".to_string(),
            reason: e.to_string(),
        })
    }

    /// Resolve the spec's boot identity into runtime-only local paths.
    ///
    /// Legacy path-based specs keep their historical shape. Explicit v1
    /// firmware/direct-kernel specs resolve and verify the exact referenced
    /// artifacts from the node-local managed store; failures are typed and
    /// never fall back to the other boot mode.
    pub fn resolve_boot_config(
        &self,
        runtime_dir: &std::path::Path,
    ) -> Result<ResolvedVmBootConfig, ChvError> {
        match self.boot_mode {
            Some(cellhv_core_types::BootMode::Firmware) => {
                if self.firmware_path.is_some() || !self.kernel_path.is_empty() {
                    return Err(ChvError::InvalidArgument {
                        field: "boot_mode".to_string(),
                        reason: "v1 firmware boot selects artifacts by digest, not host paths"
                            .to_string(),
                    });
                }
                if self.boot_set_digest.is_some() || self.cmdline.is_some() {
                    return Err(ChvError::InvalidArgument {
                        field: "boot_mode".to_string(),
                        reason: "firmware boot forbids boot_set_digest and cmdline".to_string(),
                    });
                }
                let firmware =
                    self.firmware_artifact
                        .as_ref()
                        .ok_or_else(|| ChvError::InvalidArgument {
                            field: "firmware_artifact".to_string(),
                            reason: "v1 firmware boot requires firmware_artifact".to_string(),
                        })?;
                let store =
                    chv_agent_runtime_ch::boot_artifacts::boot_artifact_store_for_runtime_dir(
                        runtime_dir,
                    );
                let path = store.resolve_firmware(firmware)?;
                Ok(ResolvedVmBootConfig {
                    kernel_path: PathBuf::new(),
                    firmware_path: Some(path),
                    boot_mode: Some(cellhv_core_types::BootMode::Firmware),
                    initramfs_path: None,
                    cmdline: None,
                    boot_identity: Some(cellhv_core_types::VmBootSpecV1::Firmware {
                        firmware: firmware.clone(),
                    }),
                })
            }
            Some(cellhv_core_types::BootMode::DirectKernel) => {
                if self.firmware_path.is_some() || self.firmware_artifact.is_some() {
                    return Err(ChvError::InvalidArgument {
                        field: "firmware_artifact".to_string(),
                        reason: "direct_kernel boot forbids firmware_path and firmware_artifact"
                            .to_string(),
                    });
                }
                if !self.kernel_path.is_empty() {
                    return Err(ChvError::InvalidArgument {
                        field: "kernel_path".to_string(),
                        reason: "direct_kernel boot selects artifacts by digest, not kernel_path"
                            .to_string(),
                    });
                }
                let digest =
                    self.boot_set_digest
                        .as_deref()
                        .ok_or_else(|| ChvError::InvalidArgument {
                            field: "boot_set_digest".to_string(),
                            reason: "direct_kernel boot requires boot_set_digest".to_string(),
                        })?;
                let boot_set = cellhv_core_types::BootArtifactSetRef::new(digest)?;
                let cmdline = self
                    .cmdline
                    .as_deref()
                    .ok_or_else(|| ChvError::InvalidArgument {
                        field: "cmdline".to_string(),
                        reason: "direct_kernel boot requires cmdline".to_string(),
                    })?;
                cellhv_core_types::validate_boot_cmdline("cmdline", cmdline)?;
                let store =
                    chv_agent_runtime_ch::boot_artifacts::boot_artifact_store_for_runtime_dir(
                        runtime_dir,
                    );
                let resolved = store.resolve_boot_set(&boot_set)?;
                Ok(ResolvedVmBootConfig {
                    kernel_path: resolved.kernel_path,
                    firmware_path: None,
                    boot_mode: Some(cellhv_core_types::BootMode::DirectKernel),
                    initramfs_path: resolved.initramfs_path,
                    cmdline: Some(cmdline.to_string()),
                    boot_identity: Some(cellhv_core_types::VmBootSpecV1::DirectKernel {
                        boot_set,
                        cmdline: cmdline.to_string(),
                    }),
                })
            }
            None => {
                if self.boot_set_digest.is_some()
                    || self.cmdline.is_some()
                    || self.firmware_artifact.is_some()
                {
                    return Err(ChvError::InvalidArgument {
                        field: "boot_mode".to_string(),
                        reason: "boot_set_digest/cmdline/firmware_artifact require explicit v1 boot mode"
                            .to_string(),
                    });
                }
                Ok(ResolvedVmBootConfig {
                    kernel_path: PathBuf::from(&self.kernel_path),
                    firmware_path: self.firmware_path.as_ref().map(PathBuf::from),
                    boot_mode: None,
                    initramfs_path: None,
                    cmdline: None,
                    boot_identity: None,
                })
            }
        }
    }

    pub fn validate(&self) -> Result<(), ChvError> {
        if let Some(display_name) = &self.display_name {
            cellhv_core_types::validate_vm_display_name(display_name)?;
        }
        if let Some(Some(description)) = &self.description {
            cellhv_core_types::validate_vm_description(description)?;
        }
        if let Some(labels) = &self.labels {
            cellhv_core_types::validate_vm_labels(labels)?;
        }
        if self.cpus == 0 {
            return Err(ChvError::InvalidArgument {
                field: "cpus".to_string(),
                reason: "cpus must be > 0".to_string(),
            });
        }
        cellhv_core_types::validate_vcpu_count(self.cpus).map_err(|_| {
            ChvError::InvalidArgument {
                field: "cpus".to_string(),
                reason: format!(
                    "cpus must not exceed {} on this target",
                    cellhv_core_types::MAX_SUPPORTED_VCPUS
                ),
            }
        })?;
        if self.profile.is_some() && (self.topology.is_some() || self.core_scheduling.is_some()) {
            return Err(ChvError::InvalidArgument {
                field: "profile".to_string(),
                reason: "profile cannot be combined with explicit topology or core_scheduling"
                    .to_string(),
            });
        }
        if self.profile.is_some() {
            let placement =
                cellhv_core_types::resolve_cpu_placement(self.cpus, self.profile, None, None)?;
            cellhv_core_types::ComputeSpec::new_with_reservation(
                self.cpus,
                self.memory_bytes,
                placement.topology,
                placement.core_scheduling,
                self.max_vcpus,
                self.max_memory_bytes,
                self.memory_hotplug_method,
            )?;
        } else {
            cellhv_core_types::ComputeSpec::new_with_reservation(
                self.cpus,
                self.memory_bytes,
                self.topology.flatten(),
                self.core_scheduling.flatten(),
                self.max_vcpus,
                self.max_memory_bytes,
                self.memory_hotplug_method,
            )?;
        }
        match self.boot_mode {
            Some(cellhv_core_types::BootMode::DirectKernel) => {
                if self.firmware_path.is_some() {
                    return Err(ChvError::InvalidArgument {
                        field: "firmware_path".to_string(),
                        reason: "direct_kernel boot forbids firmware_path".to_string(),
                    });
                }
                if self.firmware_artifact.is_some() {
                    return Err(ChvError::InvalidArgument {
                        field: "firmware_artifact".to_string(),
                        reason: "direct_kernel boot forbids firmware_artifact".to_string(),
                    });
                }
                if !self.kernel_path.is_empty() {
                    return Err(ChvError::InvalidArgument {
                        field: "kernel_path".to_string(),
                        reason: "direct_kernel boot selects artifacts by digest, not kernel_path"
                            .to_string(),
                    });
                }
                let digest =
                    self.boot_set_digest
                        .as_deref()
                        .ok_or_else(|| ChvError::InvalidArgument {
                            field: "boot_set_digest".to_string(),
                            reason: "direct_kernel boot requires boot_set_digest".to_string(),
                        })?;
                cellhv_core_types::BootArtifactSetRef::new(digest)?;
                let cmdline = self
                    .cmdline
                    .as_deref()
                    .ok_or_else(|| ChvError::InvalidArgument {
                        field: "cmdline".to_string(),
                        reason: "direct_kernel boot requires cmdline".to_string(),
                    })?;
                cellhv_core_types::validate_boot_cmdline("cmdline", cmdline)?;
            }
            Some(cellhv_core_types::BootMode::Firmware) => {
                if self.boot_set_digest.is_some() || self.cmdline.is_some() {
                    return Err(ChvError::InvalidArgument {
                        field: "boot_mode".to_string(),
                        reason: "firmware boot forbids boot_set_digest and cmdline".to_string(),
                    });
                }
                if self.firmware_path.is_some() || !self.kernel_path.is_empty() {
                    return Err(ChvError::InvalidArgument {
                        field: "boot_mode".to_string(),
                        reason: "v1 firmware boot selects artifacts by digest, not host paths"
                            .to_string(),
                    });
                }
                let firmware =
                    self.firmware_artifact
                        .as_ref()
                        .ok_or_else(|| ChvError::InvalidArgument {
                            field: "firmware_artifact".to_string(),
                            reason: "v1 firmware boot requires firmware_artifact".to_string(),
                        })?;
                firmware.validate(
                    "firmware_artifact",
                    cellhv_core_types::BootArtifactMediaType::Firmware,
                )?;
            }
            None => {
                if self.boot_set_digest.is_some()
                    || self.cmdline.is_some()
                    || self.firmware_artifact.is_some()
                {
                    return Err(ChvError::InvalidArgument {
                        field: "boot_mode".to_string(),
                        reason: "boot_set_digest/cmdline/firmware_artifact require explicit v1 boot mode"
                            .to_string(),
                    });
                }
                if self.kernel_path.is_empty() {
                    return Err(ChvError::InvalidArgument {
                        field: "kernel_path".to_string(),
                        reason: "kernel_path is required".to_string(),
                    });
                }
            }
        }
        for nic in &self.nics {
            if nic.mac_address.is_empty() {
                return Err(ChvError::InvalidArgument {
                    field: "mac_address".to_string(),
                    reason: "mac_address is required".to_string(),
                });
            }
            if let Some(attachment_id) = &nic.attachment_id {
                if !chv_common::is_safe_id(attachment_id) {
                    return Err(ChvError::InvalidArgument {
                        field: "attachment_id".to_string(),
                        reason: format!(
                            "'{attachment_id}' is not a safe network attachment id (must be a single path component without ':')"
                        ),
                    });
                }
            }
            if nic.mtu.is_some() {
                chv_hypervisor_api::normalize_net_mtu(nic.mtu).map_err(|error| {
                    ChvError::InvalidArgument {
                        field: "network.mtu".to_string(),
                        reason: format!("nic network '{}': {error}", nic.network_id),
                    }
                })?;
            }
        }
        // Volume ids become path components of stord locators
        // (`{volume_id}.img`): reject anything that is not a single safe
        // component (a crafted id is a write traversal). The control plane
        // is a trusted-but-buggy peer; this is the node-side boundary.
        for disk in &self.disks {
            if !chv_common::is_safe_id(&disk.volume_id) {
                return Err(ChvError::InvalidArgument {
                    field: "volume_id".to_string(),
                    reason: format!(
                        "'{}' is not a safe volume id (must be a single path component)",
                        disk.volume_id
                    ),
                });
            }
            if let Some(qos) = disk.qos {
                qos.validate().map_err(|reason| ChvError::InvalidArgument {
                    field: "qos".to_string(),
                    reason,
                })?;
            }
        }
        if let Some(ref hv) = self.hypervisor_overrides {
            if let Some(ref src) = hv.rng_src {
                hypervisor::validate_rng_src(src).map_err(|e| ChvError::InvalidArgument {
                    field: "rng_src".to_string(),
                    reason: e,
                })?;
            }
            if let Some(ref mode) = hv.serial_mode {
                hypervisor::validate_serial_mode(mode).map_err(|e| ChvError::InvalidArgument {
                    field: "serial_mode".to_string(),
                    reason: e,
                })?;
            }
            if let Some(ref mode) = hv.console_mode {
                hypervisor::validate_console_mode(mode).map_err(|e| ChvError::InvalidArgument {
                    field: "console_mode".to_string(),
                    reason: e,
                })?;
            }
            if let Some(ref tpm) = hv.tpm_type {
                hypervisor::validate_tpm_type(tpm).map_err(|e| ChvError::InvalidArgument {
                    field: "tpm_type".to_string(),
                    reason: e,
                })?;
            }
            if hv.tpm_type.is_none() && hv.tpm_socket_path.is_some() {
                return Err(ChvError::InvalidArgument {
                    field: "tpm_socket_path".to_string(),
                    reason: "tpm_socket_path cannot be set without tpm_type".to_string(),
                });
            }
            hypervisor::validate_hugepage_policy(
                hv.memory_hugepages,
                hv.memory_hugepage_size_bytes,
                Some(self.memory_bytes),
            )
            .map_err(|reason| ChvError::InvalidArgument {
                field: "memory_hugepage_size_bytes".to_string(),
                reason,
            })?;
        }
        if let Some(ref vsock) = self.vsock {
            if !vsock.enabled {
                return Err(ChvError::InvalidArgument {
                    field: "vsock.enabled".to_string(),
                    reason: "vsock.enabled cannot be false — omit vsock entirely to \
                             opt out (the device is strictly opt-in)"
                        .to_string(),
                });
            }
        }
        if let Some(ref balloon) = self.balloon {
            balloon
                .validate_for_memory(self.memory_bytes)
                .map_err(|reason| ChvError::InvalidArgument {
                    field: "balloon".to_string(),
                    reason,
                })?;
        }
        if let Some(ref platform) = self.platform {
            platform
                .validate()
                .map_err(|reason| ChvError::InvalidArgument {
                    field: "platform".to_string(),
                    reason,
                })?;
        }
        // #1213: additive media/boot-order validation. Domain syntax here;
        // the node runtime authoritatively validates the media-root allowlist,
        // symlink containment, regular file, and ISO signature under lock.
        let mut seen_ids = std::collections::HashSet::new();
        for disk in &self.disks {
            seen_ids.insert(cellhv_nodecache_migration::legacy_storage_attachment_id(
                &disk.volume_id,
            ));
        }
        for nic in &self.nics {
            if let Some(id) = &nic.attachment_id {
                seen_ids.insert(id.clone());
            } else {
                seen_ids.insert(format!("{}-{}", self.name, nic.network_id));
            }
        }
        for media in &self.media {
            media.validate()?;
            if !seen_ids.insert(media.attachment_id.clone()) {
                return Err(ChvError::InvalidArgument {
                    field: "media.attachment_id".to_string(),
                    reason: format!(
                        "attachment_id '{}' is duplicated across storage/network/media attachments",
                        media.attachment_id
                    ),
                });
            }
        }
        let mut boot_seen = std::collections::HashSet::new();
        for id in &self.boot_order {
            cellhv_core_types::require_safe_id(id, "boot_order.attachment_id")?;
            if !boot_seen.insert(id.as_str()) {
                return Err(ChvError::InvalidArgument {
                    field: "boot_order".to_string(),
                    reason: format!("duplicate boot_order attachment_id '{id}'"),
                });
            }
            if !seen_ids.contains(id) {
                return Err(ChvError::InvalidArgument {
                    field: "boot_order".to_string(),
                    reason: format!(
                        "boot_order attachment_id '{id}' does not reference a storage or media attachment"
                    ),
                });
            }
        }
        if !self.boot_order.is_empty() {
            let firmware_boot = match self.boot_mode {
                Some(cellhv_core_types::BootMode::Firmware) => true,
                Some(cellhv_core_types::BootMode::DirectKernel) => false,
                None => self.firmware_path.is_some(),
            };
            if !firmware_boot {
                return Err(ChvError::InvalidArgument {
                    field: "boot_order".to_string(),
                    reason: "non-empty boot_order requires firmware boot".to_string(),
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_valid_vm_spec() {
        let json = r#"{
            "name": "test-vm",
            "cpus": 2,
            "memory_bytes": 1073741824,
            "kernel_path": "/var/lib/chv/vmlinux",
            "disks": [
                {
                    "volume_id": "vol-1",
                    "read_only": true,
                    "size_bytes": 10737418240
                }
            ],
            "nics": [
                {
                    "network_id": "net-1",
                    "mac_address": "aa:bb:cc:dd:ee:ff",
                    "ip_address": "10.0.0.2"
                }
            ]
        }"#;
        let spec = VmSpec::from_json(json).unwrap();
        assert_eq!(spec.name, "test-vm");
        assert_eq!(spec.cpus, 2);
        assert_eq!(spec.memory_bytes, 1073741824);
        assert_eq!(spec.kernel_path, "/var/lib/chv/vmlinux");
        assert_eq!(spec.disk_seed_path, None);
        assert_eq!(spec.disks.len(), 1);
        assert!(spec.disks[0].read_only);
        assert_eq!(spec.disks[0].size_bytes, Some(10737418240));
        assert_eq!(spec.nics.len(), 1);
        assert_eq!(spec.nics[0].mac_address, "aa:bb:cc:dd:ee:ff");
        assert!(spec.validate().is_ok());
    }

    #[test]
    fn vm_spec_vsock_is_additive_and_parse_stable() {
        // G5 back-compat pin: the vsock field is purely additive — a
        // pre-G5 spec JSON (no vsock key) deserializes with vsock: None
        // and its meaning is EXACTLY unchanged (no device, no silent
        // attach); a spec carrying the field parses to the opt-in form.
        let pre_g5 = r#"{
            "name": "test-vm",
            "cpus": 1,
            "memory_bytes": 1073741824,
            "kernel_path": "/var/lib/chv/vmlinux",
            "disks": [],
            "nics": []
        }"#;
        let parsed = VmSpec::from_json(pre_g5).unwrap();
        assert_eq!(parsed.vsock, None);
        assert!(parsed.validate().is_ok());

        let with_vsock = r#"{
            "name": "test-vm",
            "cpus": 1,
            "memory_bytes": 1073741824,
            "kernel_path": "/var/lib/chv/vmlinux",
            "disks": [],
            "nics": [],
            "vsock": { "enabled": true }
        }"#;
        let parsed = VmSpec::from_json(with_vsock).unwrap();
        assert_eq!(parsed.vsock, Some(VsockSpec { enabled: true }));
        assert!(parsed.validate().is_ok());

        // The confusing double negative is rejected at the boundary.
        let disabled = r#"{
            "name": "test-vm",
            "cpus": 1,
            "memory_bytes": 1073741824,
            "kernel_path": "/var/lib/chv/vmlinux",
            "disks": [],
            "nics": [],
            "vsock": { "enabled": false }
        }"#;
        let parsed = VmSpec::from_json(disabled).unwrap();
        let err = parsed.validate().unwrap_err();
        assert!(
            matches!(&err, ChvError::InvalidArgument { field, .. } if field == "vsock.enabled"),
            "got {err:?}"
        );
    }

    #[test]
    fn parse_vm_spec_nic_firewall_policy_snapshot() {
        // #355: the CP attaches the network's firewall_rules_json to the
        // nic spec; it must deserialize (absent → None for pre-#355
        // specs).
        let with_policy = r#"{
            "name": "test-vm",
            "cpus": 1,
            "memory_bytes": 512,
            "kernel_path": "/var/lib/chv/vmlinux",
            "disks": [],
            "nics": [
                {
                    "network_id": "net-1",
                    "mac_address": "aa:bb:cc:dd:ee:ff",
                    "ip_address": "10.0.0.2",
                    "firewall_policy_json": "[{\"direction\":\"inbound\",\"action\":\"accept\",\"protocol\":\"icmp\"}]"
                }
            ]
        }"#;
        let spec = VmSpec::from_json(with_policy).unwrap();
        assert_eq!(
            spec.nics[0].firewall_policy_json.as_deref(),
            Some("[{\"direction\":\"inbound\",\"action\":\"accept\",\"protocol\":\"icmp\"}]")
        );
        assert!(spec.validate().is_ok());

        let without_policy = with_policy.replace(
            ",\n                    \"firewall_policy_json\": \"[{\\\"direction\\\":\\\"inbound\\\",\\\"action\\\":\\\"accept\\\",\\\"protocol\\\":\\\"icmp\\\"}]\"",
            "",
        );
        let spec = VmSpec::from_json(&without_policy).unwrap();
        assert_eq!(spec.nics[0].firewall_policy_json, None);
    }

    #[test]
    fn disk_spec_backend_class_is_additive_and_parse_stable() {
        // #379 PR 1 back-compat pin (A6): the field is purely additive —
        // a pre-#379 DiskSpec JSON (no backend_class key) deserializes
        // identically (None), and a JSON carrying the field parses to the
        // same value a hand-built struct holds (the shape PR 2's
        // producers will emit). DiskSpec has no Serialize impl — this
        // pins the deserialization contract, not a serialize round-trip.
        let without = r#"{"volume_id":"vol-1","read_only":true,"size_bytes":1024}"#;
        let parsed: DiskSpec = serde_json::from_str(without).unwrap();
        assert_eq!(
            parsed,
            DiskSpec {
                volume_id: "vol-1".to_string(),
                read_only: true,
                size_bytes: Some(1024),
                backend_class: None,
                image_type: None,
                nfs: None,
                direct: None,
                lease_purpose: None,
                attachment_id: None,
                qos: None,
            }
        );

        let with = r#"{"volume_id":"vol-1","backend_class":"lvm"}"#;
        let parsed: DiskSpec = serde_json::from_str(with).unwrap();
        assert_eq!(
            parsed,
            DiskSpec {
                volume_id: "vol-1".to_string(),
                read_only: false,
                size_bytes: None,
                backend_class: Some("lvm".to_string()),
                image_type: None,
                nfs: None,
                direct: None,
                lease_purpose: None,
                attachment_id: None,
                qos: None,
            }
        );
        // Re-parsing the same JSON is deterministic (same value back).
        let reparsed: DiskSpec = serde_json::from_str(with).unwrap();
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn disk_spec_qos_is_additive_and_vm_validation_refuses_invalid() {
        // Absent QoS keeps the pre-#1258 serialized disk shape.
        let without = r#"{"volume_id":"vol-1","read_only":false}"#;
        let parsed: DiskSpec = serde_json::from_str(without).unwrap();
        assert_eq!(parsed.qos, None);
        assert!(!serde_json::to_string(&parsed).unwrap().contains("qos"));

        // Configured QoS parses, validates, and round-trips additively.
        let spec_json = r#"{
            "name": "vm-qos",
            "cpus": 1,
            "memory_bytes": 1073741824,
            "kernel_path": "/var/lib/chv/vmlinux",
            "disks": [{
                "volume_id": "vol-qos",
                "qos": {
                    "max_bytes_per_sec": 1048576,
                    "max_iops": 500,
                    "max_bytes_burst": 2097152,
                    "max_iops_burst": 100
                }
            }],
            "nics": []
        }"#;
        let spec = VmSpec::from_json(spec_json).unwrap();
        assert_eq!(
            spec.disks[0].qos,
            Some(chv_hypervisor_api::DiskQos {
                max_bytes_per_sec: Some(1_048_576),
                max_iops: Some(500),
                max_bytes_burst: Some(2_097_152),
                max_iops_burst: Some(100),
            })
        );
        spec.validate().unwrap();
        let serialized = serde_json::to_string(&spec.disks[0]).unwrap();
        assert_eq!(
            serde_json::from_str::<DiskSpec>(&serialized).unwrap().qos,
            spec.disks[0].qos
        );

        // Incoherent QoS fails at VmSpec::validate before runtime dispatch.
        let invalid = spec_json.replace(r#""max_bytes_per_sec": 1048576,"#, "");
        let invalid_spec = VmSpec::from_json(&invalid).unwrap();
        let error = invalid_spec.validate().unwrap_err();
        assert!(
            matches!(&error, ChvError::InvalidArgument { field, reason }
                if field == "qos" && reason.contains("max_bytes_burst requires max_bytes_per_sec")),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn disk_spec_backend_class_or_local_is_the_default_seam() {
        // #379 PR 1 pin (B5 default): absent field resolves to exactly
        // "local" — the historical literal — and a set field passes
        // through verbatim.
        let absent: DiskSpec = serde_json::from_str(r#"{"volume_id":"v"}"#).unwrap();
        assert_eq!(absent.backend_class_or_local(), "local");
        let set: DiskSpec =
            serde_json::from_str(r#"{"volume_id":"v","backend_class":"lvm"}"#).unwrap();
        assert_eq!(set.backend_class_or_local(), "lvm");
    }

    /// E09: the `lease_purpose` field is purely additive on the wire. A spec
    /// that does not carry it deserializes to `None` and serializes back to
    /// the exact pre-E09 byte shape (no `lease_purpose` key at all, not a
    /// `null`), so no existing produce/parse path changes.
    #[test]
    fn disk_spec_lease_purpose_absent_is_byte_identical() {
        let without = r#"{"volume_id":"vol-1","read_only":true,"size_bytes":1024}"#;
        let parsed: DiskSpec = serde_json::from_str(without).unwrap();
        assert_eq!(
            parsed.lease_purpose, None,
            "an absent field is the write lease, not a prepared one"
        );
        assert!(!parsed.handoff_prepare().unwrap());

        // The pre-E09 serialization of the same struct, pinned exactly: the
        // additive field must not appear at all.
        let serialized = serde_json::to_string(&parsed).unwrap();
        assert_eq!(
            serialized,
            r#"{"volume_id":"vol-1","read_only":true,"size_bytes":1024,"backend_class":null,"nfs":null}"#
        );
        assert!(!serialized.contains("lease_purpose"));

        // `null` and the explicit `"write"` spelling are the same write
        // lease, and only `"handoff_prepare"` selects the prepared path.
        let null: DiskSpec =
            serde_json::from_str(r#"{"volume_id":"v","lease_purpose":null}"#).unwrap();
        assert!(!null.handoff_prepare().unwrap());
        let write: DiskSpec =
            serde_json::from_str(r#"{"volume_id":"v","lease_purpose":"write"}"#).unwrap();
        assert!(!write.handoff_prepare().unwrap());
        let prepared: DiskSpec =
            serde_json::from_str(r#"{"volume_id":"v","lease_purpose":"handoff_prepare"}"#).unwrap();
        assert!(prepared.handoff_prepare().unwrap());
    }

    /// E09: an unrecognized `lease_purpose` is refused at the one validation
    /// seam instead of being guessed at an open site (a typo must never
    /// become a write-grant attempt that fences the live source).
    #[test]
    fn disk_spec_refuses_unknown_lease_purpose() {
        let disk: DiskSpec =
            serde_json::from_str(r#"{"volume_id":"v","lease_purpose":"handoff"}"#).unwrap();
        let error = disk.handoff_prepare().unwrap_err();
        match error {
            ChvError::InvalidArgument { field, reason } => {
                assert_eq!(field, "lease_purpose");
                assert!(
                    reason.starts_with("NFS_LEASE_INVALID:"),
                    "the stable marker must survive: {reason}"
                );
                assert!(reason.contains("handoff"), "{reason}");
            }
            other => panic!("expected InvalidArgument, got {other:?}"),
        }
    }

    fn nfs_spec(mount: &str, fsid: &str, image_type: &str, migratable: bool) -> NfsVolumeSpec {
        NfsVolumeSpec {
            mount_path: mount.to_string(),
            fsid: fsid.to_string(),
            image_type: image_type.to_string(),
            migratable,
        }
    }

    fn nfs_disk(class: Option<&str>, nfs: Option<NfsVolumeSpec>) -> DiskSpec {
        DiskSpec {
            volume_id: "vol-nfs".to_string(),
            read_only: false,
            size_bytes: None,
            backend_class: class.map(str::to_string),
            image_type: None,
            nfs,
            direct: None,
            lease_purpose: None,
            attachment_id: None,
            qos: None,
        }
    }

    #[test]
    fn nfs_disk_spec_emits_the_exact_four_locator_options() {
        for migratable in [true, false] {
            let disk = nfs_disk(
                Some("nfs"),
                Some(nfs_spec(
                    "/mnt/chv-shared",
                    "00000000000000ab",
                    "raw",
                    migratable,
                )),
            );
            let options = disk.locator_options().unwrap();
            assert_eq!(options.len(), 4, "exactly four nfs keys");
            assert_eq!(
                options.get("nfs_mount_path").map(String::as_str),
                Some("/mnt/chv-shared")
            );
            assert_eq!(
                options.get("nfs_fsid").map(String::as_str),
                Some("00000000000000ab")
            );
            assert_eq!(options.get("image_type").map(String::as_str), Some("raw"));
            assert_eq!(
                options.get("migratable").map(String::as_str),
                Some(if migratable { "true" } else { "false" })
            );
        }
    }

    #[test]
    fn nfs_class_without_the_export_identity_is_refused() {
        let error = nfs_disk(Some("nfs"), None).locator_options().unwrap_err();
        assert!(
            error.contains("class nfs requires the export identity"),
            "{error}"
        );
        assert!(error.contains("nfs.mount_path"), "{error}");
        assert!(error.contains("nfs.fsid"), "{error}");
        assert!(error.contains("nfs.image_type"), "{error}");
        assert!(error.contains("nfs.migratable"), "{error}");
    }

    #[test]
    fn nfs_identity_with_empty_fields_names_the_field() {
        let empty_mount = nfs_disk(
            Some("nfs"),
            Some(nfs_spec("  ", "00000000000000ab", "raw", false)),
        );
        let error = empty_mount.locator_options().unwrap_err();
        assert!(error.contains("nfs.mount_path"), "{error}");

        let empty_fsid = nfs_disk(
            Some("nfs"),
            Some(nfs_spec("/mnt/chv-shared", "", "raw", false)),
        );
        let error = empty_fsid.locator_options().unwrap_err();
        assert!(error.contains("nfs.fsid"), "{error}");
    }

    #[test]
    fn nfs_identity_rejects_unknown_image_type() {
        let disk = nfs_disk(
            Some("nfs"),
            Some(nfs_spec(
                "/mnt/chv-shared",
                "00000000000000ab",
                "vmdk",
                false,
            )),
        );
        let error = disk.locator_options().unwrap_err();
        assert!(error.contains("nfs.image_type"), "{error}");
        assert!(error.contains("vmdk"), "{error}");
    }

    #[test]
    fn non_nfs_classes_emit_no_options() {
        for class in [None, Some("local"), Some("lvm"), Some("local-file")] {
            let options = nfs_disk(class, None).locator_options().unwrap();
            assert!(options.is_empty(), "class {class:?} must emit no options");
        }
    }

    #[test]
    fn non_nfs_class_carrying_an_export_identity_is_refused() {
        let disk = nfs_disk(
            Some("local"),
            Some(nfs_spec(
                "/mnt/chv-shared",
                "00000000000000ab",
                "raw",
                false,
            )),
        );
        let error = disk.locator_options().unwrap_err();
        assert!(
            error.contains("must not carry the nfs export identity"),
            "{error}"
        );
        assert!(error.contains("local"), "{error}");
    }

    #[test]
    fn nfs_locator_path_is_absolute_under_the_mount() {
        let disk = nfs_disk(
            Some("nfs"),
            Some(nfs_spec("/mnt/chv-shared", "00000000000000ab", "raw", true)),
        );
        assert_eq!(
            disk.nfs_volume_locator(),
            Ok(Some(PathBuf::from("/mnt/chv-shared/vol-nfs.img")))
        );
        assert_eq!(nfs_disk(Some("local"), None).nfs_volume_locator(), Ok(None));
    }

    #[test]
    fn nfs_volume_locator_refuses_unsafe_volume_ids() {
        for volume_id in ["../vol", "a/b", "/abs.img", "", "..", "vol/../x"] {
            let mut disk = nfs_disk(
                Some("nfs"),
                Some(nfs_spec("/mnt/chv-shared", "00000000000000ab", "raw", true)),
            );
            disk.volume_id = volume_id.to_string();
            let error = disk.nfs_volume_locator().unwrap_err();
            assert!(
                error.contains("not a safe id"),
                "volume_id {volume_id:?} must be refused: {error}"
            );
        }
    }

    #[test]
    fn declared_image_type_reads_the_top_level_carrier_then_the_nfs_block() {
        // #984: with neither carrier the historical path-extension
        // autodetect must stay in force for local/lvm disks.
        assert_eq!(nfs_disk(None, None).declared_image_type().unwrap(), None);
        assert_eq!(
            nfs_disk(Some("local"), None).declared_image_type().unwrap(),
            None
        );

        // #984: the top-level carrier declares the type for every class.
        for declared in ["raw", "qcow2"] {
            let mut disk = nfs_disk(Some("local"), None);
            disk.image_type = Some(declared.to_string());
            assert_eq!(disk.declared_image_type().unwrap(), Some(declared));
        }

        // #961 compatibility: the nfs export block still supplies the type
        // when the top-level carrier is absent.
        for declared in ["raw", "qcow2"] {
            let disk = nfs_disk(
                Some("nfs"),
                Some(nfs_spec(
                    "/mnt/chv-shared",
                    "00000000000000ab",
                    declared,
                    false,
                )),
            );
            assert_eq!(disk.declared_image_type().unwrap(), Some(declared));
        }

        // The explicit top-level carrier wins over the block; the producer
        // emits both only when they agree (the locator seam refuses a
        // mismatch).
        let mut disk = nfs_disk(
            Some("nfs"),
            Some(nfs_spec(
                "/mnt/chv-shared",
                "00000000000000ab",
                "raw",
                false,
            )),
        );
        disk.image_type = Some("qcow2".to_string());
        assert_eq!(disk.declared_image_type().unwrap(), Some("qcow2"));

        for declared in ["vmdk", "QCOW2", "Raw", ""] {
            let mut disk = nfs_disk(Some("local"), None);
            disk.image_type = Some(declared.to_string());
            let error = disk.declared_image_type().unwrap_err();
            assert!(
                matches!(&error, ChvError::InvalidArgument { field, .. } if field == "image_type"),
                "top-level type {declared:?} must be refused on image_type, got {error:?}"
            );
        }

        // An invalid nfs block still reports the historical field name.
        for declared in ["vmdk", "QCOW2", "Raw", ""] {
            let disk = nfs_disk(
                Some("nfs"),
                Some(nfs_spec(
                    "/mnt/chv-shared",
                    "00000000000000ab",
                    declared,
                    false,
                )),
            );
            let error = disk.declared_image_type().unwrap_err();
            assert!(
                matches!(&error, ChvError::InvalidArgument { field, .. } if field == "nfs.image_type"),
                "declared type {declared:?} must be refused on nfs.image_type, got {error:?}"
            );
        }
    }

    /// #984: the top-level carrier reaches stord as the same
    /// `image_type` locator option the `nfs` class uses, while an absent
    /// (or `raw`) non-nfs declaration keeps the historical empty option
    /// map.
    #[test]
    fn non_nfs_declared_image_type_becomes_a_locator_option() {
        let mut qcow2 = nfs_disk(Some("local"), None);
        qcow2.image_type = Some("qcow2".to_string());
        assert_eq!(
            qcow2
                .locator_options()
                .unwrap()
                .get("image_type")
                .map(String::as_str),
            Some("qcow2")
        );

        let mut raw = nfs_disk(Some("local"), None);
        raw.image_type = Some("raw".to_string());
        assert_eq!(
            raw.locator_options()
                .unwrap()
                .get("image_type")
                .map(String::as_str),
            Some("raw")
        );

        assert!(nfs_disk(Some("local"), None)
            .locator_options()
            .unwrap()
            .is_empty());
    }

    /// #984: a top-level declaration that disagrees with the nfs block is
    /// refused rather than letting one silently override the other.
    #[test]
    fn top_level_image_type_must_match_the_nfs_block() {
        let mut disk = nfs_disk(
            Some("nfs"),
            Some(nfs_spec(
                "/mnt/chv-shared",
                "00000000000000ab",
                "raw",
                false,
            )),
        );
        disk.image_type = Some("qcow2".to_string());
        let error = disk.locator_options().unwrap_err();
        assert!(error.contains("image_type"), "{error}");
        assert!(error.contains("does not match"), "{error}");
    }

    #[test]
    fn nfs_spec_json_is_additive_and_parse_stable() {
        let absent: DiskSpec = serde_json::from_str(r#"{"volume_id":"v"}"#).unwrap();
        assert_eq!(absent.nfs, None);

        let with = r#"{"volume_id":"v","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#;
        let parsed: DiskSpec = serde_json::from_str(with).unwrap();
        assert_eq!(
            parsed.nfs,
            Some(nfs_spec("/mnt/chv-shared", "00000000000000ab", "raw", true))
        );
        assert_eq!(parsed.backend_class_or_local(), "nfs");
    }

    /// E07.2d (ADR-031 §3): the agent reads the CP's `direct` flag from the
    /// exact wire bytes — present (`true`) for a migratable nfs disk,
    /// absent for a non-migratable one and for every pre-E07.2d spec. The
    /// agent never infers it from the class or `migratable`.
    #[test]
    fn direct_io_reads_the_cp_wire_shape_exactly() {
        let migratable = r#"{"volume_id":"v","read_only":false,"size_bytes":1024,"backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true},"direct":true}"#;
        let parsed: DiskSpec = serde_json::from_str(migratable).unwrap();
        assert_eq!(parsed.direct, Some(true));
        assert!(parsed.direct_io());

        let static_disk = r#"{"volume_id":"v","read_only":false,"size_bytes":1024,"backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"qcow2","migratable":false}}"#;
        let parsed: DiskSpec = serde_json::from_str(static_disk).unwrap();
        assert_eq!(parsed.direct, None, "absence is the buffered default");
        assert!(!parsed.direct_io());

        // A pre-E07.2d spec deserializes exactly as before.
        let parsed: DiskSpec = serde_json::from_str(r#"{"volume_id":"v"}"#).unwrap();
        assert_eq!(parsed.direct, None);
        assert!(!parsed.direct_io());
    }

    /// E07.2d: `direct = true` + an `nfs` qcow2 block is the incoherent
    /// pair Cloud Hypervisor rejects — refused at the single open seam so
    /// every path inherits the refusal, naming both fields.
    #[test]
    fn direct_with_qcow2_nfs_is_refused_at_the_open_seam() {
        let mut disk = nfs_disk(
            Some("nfs"),
            Some(nfs_spec(
                "/mnt/chv-shared",
                "00000000000000ab",
                "qcow2",
                false,
            )),
        );
        disk.direct = Some(true);
        let error = disk.locator_options().unwrap_err();
        assert!(error.contains("direct"), "{error}");
        assert!(error.contains("nfs.image_type"), "{error}");
        assert!(error.contains("qcow2"), "{error}");
    }

    /// E07.2d: an explicit opt-out (`direct = Some(false)`) is accepted for
    /// any class, and `direct` on a non-`nfs` class is accepted but unused
    /// (local disks may legally use O_DIRECT; this slice never sets it).
    #[test]
    fn direct_false_and_non_nfs_direct_are_accepted() {
        let mut static_disk = nfs_disk(
            Some("nfs"),
            Some(nfs_spec(
                "/mnt/chv-shared",
                "00000000000000ab",
                "qcow2",
                false,
            )),
        );
        static_disk.direct = Some(false);
        let options = static_disk.locator_options().unwrap();
        assert_eq!(options.len(), 4, "direct is not a locator option");

        let mut local = nfs_disk(Some("local"), None);
        local.direct = Some(true);
        assert!(
            local.locator_options().unwrap().is_empty(),
            "direct on a non-nfs class must not fail and emits no options"
        );
    }

    #[test]
    fn reject_zero_cpus() {
        let spec = VmSpec {
            name: "test".to_string(),
            display_name: None,
            description: None,
            labels: None,
            cpus: 0,
            memory_bytes: 512,
            topology: None,
            core_scheduling: None,
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            profile: None,
            kernel_path: "/kernel".to_string(),
            firmware_path: None,
            boot_mode: None,
            boot_set_digest: None,
            cmdline: None,
            firmware_artifact: None,
            disk_seed_path: None,
            disks: vec![],
            nics: vec![],
            media: vec![],
            boot_order: vec![],
            desired_state: "Running".to_string(),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform: None,
            balloon: None,
        };
        let err = spec.validate().unwrap_err();
        match err {
            ChvError::InvalidArgument { field, .. } => assert_eq!(field, "cpus"),
            _ => panic!("expected InvalidArgument error"),
        }
    }

    #[test]
    fn reject_missing_kernel() {
        let spec = VmSpec {
            name: "test".to_string(),
            display_name: None,
            description: None,
            labels: None,
            cpus: 1,
            memory_bytes: 512,
            topology: None,
            core_scheduling: None,
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            profile: None,
            kernel_path: "".to_string(),
            firmware_path: None,
            boot_mode: None,
            boot_set_digest: None,
            cmdline: None,
            firmware_artifact: None,
            disk_seed_path: None,
            disks: vec![],
            nics: vec![],
            media: vec![],
            boot_order: vec![],
            desired_state: "Running".to_string(),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform: None,
            balloon: None,
        };
        let err = spec.validate().unwrap_err();
        match err {
            ChvError::InvalidArgument { field, .. } => assert_eq!(field, "kernel_path"),
            _ => panic!("expected InvalidArgument error"),
        }
    }

    #[test]
    fn reject_empty_mac() {
        let spec = VmSpec {
            name: "test".to_string(),
            display_name: None,
            description: None,
            labels: None,
            cpus: 1,
            memory_bytes: 512,
            topology: None,
            core_scheduling: None,
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            profile: None,
            kernel_path: "/kernel".to_string(),
            firmware_path: None,
            boot_mode: None,
            boot_set_digest: None,
            cmdline: None,
            firmware_artifact: None,
            disk_seed_path: None,
            disks: vec![],
            nics: vec![NicSpec {
                network_id: "net-1".to_string(),
                attachment_id: None,
                mac_address: "".to_string(),
                ip_address: "10.0.0.2".to_string(),
                tap_name: "tap0".to_string(),
                cidr: "".to_string(),
                gateway: "".to_string(),
                firewall_policy_json: None,
                vlan_id: None,
                uplink_iface: None,
                l2_segment_id: None,
                mtu: None,
                dhcp_mode: None,
                migratable: None,
                role: None,
            }],
            media: vec![],
            boot_order: vec![],
            desired_state: "Running".to_string(),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform: None,
            balloon: None,
        };
        let err = spec.validate().unwrap_err();
        match err {
            ChvError::InvalidArgument { field, .. } => assert_eq!(field, "mac_address"),
            _ => panic!("expected InvalidArgument error"),
        }
    }

    fn boot_spec_json(extra: serde_json::Value) -> VmSpec {
        let mut base = serde_json::json!({
            "name": "boot-vm",
            "cpus": 1,
            "memory_bytes": 512,
            "kernel_path": "",
            "disks": [],
            "nics": []
        });
        for (key, value) in extra.as_object().unwrap() {
            base[key] = value.clone();
        }
        let spec: VmSpec = serde_json::from_value(base).expect("spec parse");
        spec.validate().expect("spec valid");
        spec
    }

    fn register_test_boot_set(
        runtime_dir: &std::path::Path,
        with_initramfs: bool,
    ) -> (cellhv_core_types::BootArtifactSetRef, Option<Vec<u8>>) {
        use cellhv_core_types::{
            BootArtifactMediaType, BootArtifactRef, BootArtifactSetManifest, BootArtifactSetRef,
        };
        let store =
            chv_agent_runtime_ch::boot_artifacts::boot_artifact_store_for_runtime_dir(runtime_dir);
        let arch = chv_agent_runtime_ch::boot_artifacts::current_boot_architecture().to_string();
        let kernel_bytes = b"test-kernel-bytes".to_vec();
        let kernel = BootArtifactRef {
            digest: format!("sha256:{}", chv_common::sha256_hex_bytes(&kernel_bytes)),
            size_bytes: kernel_bytes.len() as u64,
            media_type: BootArtifactMediaType::Kernel,
            architecture: arch.clone(),
        };
        store
            .register_artifact_bytes(&kernel, &kernel_bytes)
            .expect("register kernel");
        let initramfs = if with_initramfs {
            let bytes = b"test-initramfs-bytes".to_vec();
            let artifact = BootArtifactRef {
                digest: format!("sha256:{}", chv_common::sha256_hex_bytes(&bytes)),
                size_bytes: bytes.len() as u64,
                media_type: BootArtifactMediaType::Initramfs,
                architecture: arch.clone(),
            };
            store
                .register_artifact_bytes(&artifact, &bytes)
                .expect("register initramfs");
            Some((artifact, bytes))
        } else {
            None
        };
        let manifest = BootArtifactSetManifest {
            version: 1,
            architecture: arch,
            kernel_release: "6.8.0-test-generic".to_string(),
            source_image_digest: format!("sha256:{}", "a".repeat(64)),
            kernel,
            initramfs: initramfs.as_ref().map(|(artifact, _)| artifact.clone()),
        };
        let set_ref = store
            .register_manifest(&manifest)
            .expect("register manifest");
        let _ = BootArtifactSetRef::new(&set_ref.digest).expect("set ref");
        (set_ref, initramfs.map(|(_, bytes)| bytes))
    }

    fn register_test_firmware(runtime_dir: &std::path::Path) -> cellhv_core_types::BootArtifactRef {
        use cellhv_core_types::{BootArtifactMediaType, BootArtifactRef};
        let bytes = b"test-firmware-bytes";
        let store =
            chv_agent_runtime_ch::boot_artifacts::boot_artifact_store_for_runtime_dir(runtime_dir);
        let artifact = BootArtifactRef {
            digest: format!("sha256:{}", chv_common::sha256_hex_bytes(bytes)),
            size_bytes: bytes.len() as u64,
            media_type: BootArtifactMediaType::Firmware,
            architecture: chv_agent_runtime_ch::boot_artifacts::current_boot_architecture()
                .to_string(),
        };
        store
            .register_artifact_bytes(&artifact, bytes)
            .expect("register firmware");
        artifact
    }

    #[test]
    fn resolve_boot_config_direct_kernel_resolves_verified_boot_set() {
        let dir = tempfile::tempdir().unwrap();
        let runtime_dir = dir.path().join("vms/vm-boot");
        let (set_ref, _) = register_test_boot_set(&runtime_dir, true);
        let spec = boot_spec_json(serde_json::json!({
            "boot_mode": "direct_kernel",
            "boot_set_digest": set_ref.digest,
            "cmdline": "console=hvc0 root=/dev/vda1 rw"
        }));
        let resolved = spec.resolve_boot_config(&runtime_dir).expect("resolve");
        assert_eq!(resolved.boot_mode, Some(chv_common::BootMode::DirectKernel));
        assert!(resolved.kernel_path.is_file());
        assert!(resolved.initramfs_path.as_ref().unwrap().is_file());
        assert_eq!(
            resolved.cmdline.as_deref(),
            Some("console=hvc0 root=/dev/vda1 rw")
        );
        assert!(resolved.firmware_path.is_none());
    }

    #[test]
    fn resolve_boot_config_firmware_resolves_verified_artifact() {
        let dir = tempfile::tempdir().unwrap();
        let runtime_dir = dir.path().join("vms/vm-boot");
        let firmware = register_test_firmware(&runtime_dir);
        let spec = boot_spec_json(serde_json::json!({
            "boot_mode": "firmware",
            "firmware_artifact": firmware
        }));
        let resolved = spec.resolve_boot_config(&runtime_dir).expect("resolve");
        assert_eq!(resolved.boot_mode, Some(chv_common::BootMode::Firmware));
        assert!(resolved.firmware_path.as_ref().unwrap().is_file());
        assert!(resolved.kernel_path.as_os_str().is_empty());
        assert!(resolved.initramfs_path.is_none());
        assert!(resolved.cmdline.is_none());
    }

    #[test]
    fn resolve_boot_config_failures_are_typed_and_never_fall_back() {
        let dir = tempfile::tempdir().unwrap();
        let runtime_dir = dir.path().join("vms/vm-boot");
        let missing = format!("sha256:{}", "9".repeat(64));
        let spec = boot_spec_json(serde_json::json!({
            "boot_mode": "direct_kernel",
            "boot_set_digest": missing,
            "cmdline": "root=/dev/vda1"
        }));
        assert!(matches!(
            spec.resolve_boot_config(&runtime_dir),
            Err(ChvError::Precondition { ref code, .. }) if code == "BOOT_ARTIFACT_SET_MISSING"
        ));

        // Corrupt an existing artifact: resolution must fail typed, not
        // silently use a different local kernel or firmware.
        let (set_ref, _) = register_test_boot_set(&runtime_dir, true);
        let real_spec = boot_spec_json(serde_json::json!({
            "boot_mode": "direct_kernel",
            "boot_set_digest": set_ref.digest,
            "cmdline": "root=/dev/vda1"
        }));
        let kernel_path = real_spec
            .resolve_boot_config(&runtime_dir)
            .expect("baseline resolve")
            .kernel_path;
        std::fs::write(&kernel_path, b"corrupted").unwrap();
        assert!(matches!(
            real_spec.resolve_boot_config(&runtime_dir),
            Err(ChvError::Precondition { ref code, .. }) if code == "BOOT_ARTIFACT_DIGEST_MISMATCH"
        ));

        // Firmware artifact absent from the managed store: typed refusal, no
        // fallback to any configured default firmware path.
        let firmware = cellhv_core_types::BootArtifactRef {
            digest: format!("sha256:{}", "8".repeat(64)),
            size_bytes: 10,
            media_type: cellhv_core_types::BootArtifactMediaType::Firmware,
            architecture: chv_agent_runtime_ch::boot_artifacts::current_boot_architecture()
                .to_string(),
        };
        let firmware_spec = boot_spec_json(serde_json::json!({
            "boot_mode": "firmware",
            "firmware_artifact": firmware
        }));
        assert!(matches!(
            firmware_spec.resolve_boot_config(&runtime_dir),
            Err(ChvError::Precondition { ref code, .. }) if code == "BOOT_ARTIFACT_UNAVAILABLE"
        ));
    }

    #[test]
    fn explicit_v1_boot_rejects_host_path_injection() {
        let dir = tempfile::tempdir().unwrap();
        let runtime_dir = dir.path().join("vms/vm-boot");
        let (set_ref, _) = register_test_boot_set(&runtime_dir, false);
        let mut kernel_injected =
            boot_spec_json(serde_json::json!({ "kernel_path": "/var/lib/chv/kernel" }));
        kernel_injected.boot_mode = Some(cellhv_core_types::BootMode::DirectKernel);
        kernel_injected.kernel_path = "/host/injected/vmlinuz".to_string();
        kernel_injected.boot_set_digest = Some(set_ref.digest);
        kernel_injected.cmdline = Some("root=/dev/vda1".to_string());
        assert!(matches!(
            kernel_injected.validate(),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "kernel_path"
        ));
        assert!(matches!(
            kernel_injected.resolve_boot_config(&runtime_dir),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "kernel_path"
        ));
        let mut firmware_injected =
            boot_spec_json(serde_json::json!({ "kernel_path": "/var/lib/chv/kernel" }));
        firmware_injected.boot_mode = Some(cellhv_core_types::BootMode::Firmware);
        firmware_injected.firmware_path = Some("/host/injected/fw.fd".to_string());
        assert!(matches!(
            firmware_injected.validate(),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "boot_mode"
        ));
        assert!(matches!(
            firmware_injected.resolve_boot_config(&runtime_dir),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "boot_mode"
        ));
    }

    #[test]
    fn balloon_validation_and_absent_bytes_contract() {
        let bare: VmSpec = serde_json::from_value(serde_json::json!({
            "name": "guest",
            "cpus": 1,
            "memory_bytes": 512,
            "kernel_path": "/kernel",
            "disks": [],
            "nics": []
        }))
        .unwrap();
        assert_eq!(bare.balloon, None);

        let mut valid = bare.clone();
        valid.balloon = Some(chv_common::balloon::BalloonConfig::default());
        valid.validate().expect("default balloon valid with RAM");

        let mut too_large = bare.clone();
        too_large.balloon = Some(chv_common::balloon::BalloonConfig {
            size_bytes: 512,
            ..Default::default()
        });
        assert!(matches!(
            too_large.validate(),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "balloon"
        ));

        let mut disabled = bare;
        disabled.balloon = Some(chv_common::balloon::BalloonConfig {
            enabled: false,
            ..Default::default()
        });
        assert!(matches!(
            disabled.validate(),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "balloon"
        ));
    }
    #[test]
    fn compute_reservation_spec_absent_legacy_is_tolerant_and_supplied_values_are_strict() {
        let legacy = r#"{
            "name": "legacy",
            "cpus": 2,
            "memory_bytes": 1024,
            "kernel_path": "/kernel",
            "disks": [],
            "nics": []
        }"#;
        let bare = VmSpec::from_json(legacy).unwrap();
        assert_eq!(bare.max_vcpus, None);
        assert_eq!(bare.max_memory_bytes, None);
        assert_eq!(bare.memory_hotplug_method, None);
        bare.validate().unwrap();

        let reserved = r#"{
            "name": "reserved",
            "cpus": 2,
            "memory_bytes": 1024,
            "kernel_path": "/kernel",
            "disks": [],
            "nics": [],
            "max_vcpus": 8,
            "max_memory_bytes": 4096
        }"#;
        let parsed = VmSpec::from_json(reserved).unwrap();
        assert_eq!(parsed.max_vcpus, Some(8));
        assert_eq!(parsed.max_memory_bytes, Some(4096));
        assert_eq!(parsed.memory_hotplug_method, None);
        parsed
            .validate()
            .expect("omitted method canonicalizes for validation");

        // Malformed/boundary/reservation-coherence failures are refused at
        // the spec boundary.
        for (label, patch) in [
            ("zero headroom vcpu", serde_json::json!({"max_vcpus": 2})),
            (
                "zero headroom memory",
                serde_json::json!({"max_memory_bytes": 1024}),
            ),
            (
                "method without headroom",
                serde_json::json!({"memory_hotplug_method": "acpi"}),
            ),
            (
                "unknown method",
                serde_json::json!({"memory_hotplug_method": "bogus"}),
            ),
            ("negative max vcpus", serde_json::json!({"max_vcpus": -1})),
            (
                "overflow max memory",
                serde_json::json!({"max_memory_bytes": u64::MAX}),
            ),
        ] {
            let mut value: serde_json::Value = serde_json::from_str(legacy).unwrap();
            for (key, item) in patch.as_object().unwrap() {
                value[key] = item.clone();
            }
            let result = serde_json::from_value::<VmSpec>(value)
                .map_err(|error| error.to_string())
                .and_then(|spec| spec.validate().map_err(|error| error.to_string()));
            assert!(result.is_err(), "{label} must be rejected: {result:?}");
        }

        let mut virtio = VmSpec::from_json(reserved).unwrap();
        virtio.memory_hotplug_method = Some(cellhv_core_types::MemoryHotplugMethod::VirtioMem);
        let error = virtio.validate().unwrap_err();
        assert!(
            matches!(
                error,
                ChvError::Precondition { ref code, .. }
                    if code == cellhv_core_types::COMPUTE_MEMORY_HOTPLUG_METHOD_UNSUPPORTED
            ),
            "{error:?}"
        );
    }
}
