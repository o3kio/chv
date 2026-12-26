//! B1 (#1201): control-plane helpers for explicit, Core-managed stopped-VM
//! network attachment operations.
//!
//! The control plane validates and normalizes the attachment carried on the
//! explicit network RPCs, overlaps the durable network's firewall/L2 identity
//! onto it (the same normalization the VM spec builder applies to `nics`),
//! and persists the complete correlation envelope used by dispatch and by the
//! failure-only optimistic-state revert.

use cellhv_core_types::{
    canonical_mac_address, NetworkAttachmentL2, NetworkAttachmentRef, NicAddressing,
};
use chv_controlplane_store::{
    NetworkAttachmentRevert, StoreError, StorePool, VmNicDesiredStateRow,
};
use control_plane_node_api::control_plane_node_api as proto;
use serde::{Deserialize, Serialize};

use crate::error::ControlPlaneServiceError;

/// Exact operator-facing refusal for a Core-managed network mutation that
/// cannot prove the VM is stopped.
pub(crate) const NETWORK_ATTACHMENT_STOPPED_MESSAGE: &str =
    "stop the VM or wait for live NIC hot-plug";

/// Complete dispatch/correlation envelope stored in `operations.correlation_id`
/// for `AttachNetwork`, `DetachNetwork`, and `ReplaceNetworkAttachment`.
///
/// The store extracts the `revert` object for failure-only optimistic-state
/// rollback; dispatch parses `attachment` / `attachment_id` for the agent RPC.
/// Detach omits `attachment`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NetworkAttachmentCorrelation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment: Option<NetworkAttachmentRef>,
    pub attachment_id: String,
    pub revert: NetworkAttachmentRevert,
    /// ADR-053 O2c: explicit live NIC attach intent. Absent/false preserves
    /// the stopped B1 serialized envelope byte-for-byte; online rows bind
    /// the Core-managed authority and owning dispatch node in addition to the
    /// attachment id and revert VM/nic identity.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub online_authority: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub online_node_id: Option<String>,
}

pub(crate) fn core_validation_error(error: chv_errors::ChvError) -> ControlPlaneServiceError {
    ControlPlaneServiceError::InvalidArgument(error.to_string())
}

pub(crate) fn normalize_optional_string(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let trimmed = value.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    })
}

/// ADR-053 O2c: whether an attachment's durable L2 identity selects the
/// access-mode network topology (tagged uplink or explicit segment/role).
pub(crate) fn network_attachment_is_access_mode(attachment: &NetworkAttachmentRef) -> bool {
    attachment.l2.as_ref().is_some_and(|l2| {
        l2.vlan_id.is_some()
            || l2
                .uplink_iface
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty())
            || l2
                .l2_segment_id
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty())
            || l2.migratable
            || l2
                .role
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty() && value.trim() != "tenant")
    })
}

/// Convert the additive proto attachment carrier into the validated Core
/// network attachment model. Mirrors the agent-side normalization exactly:
/// optional L2 strings trim/normalize blank values to `None`, while MAC
/// handling treats only `None`/empty as absent and otherwise validates the
/// value verbatim via `canonical_mac_address` (no trimming, lowercase
/// normalization).
pub(crate) fn network_attachment_from_proto(
    attachment: proto::NetworkAttachmentSpec,
) -> Result<NetworkAttachmentRef, ControlPlaneServiceError> {
    let addressing = attachment.addressing.map(|addressing| NicAddressing {
        ip_address: addressing.ip_address.trim().to_string(),
        cidr: addressing.cidr.trim().to_string(),
        gateway: addressing.gateway.trim().to_string(),
    });
    let l2 = attachment.l2.and_then(|l2| {
        NetworkAttachmentL2 {
            vlan_id: l2.vlan_id,
            uplink_iface: normalize_optional_string(l2.uplink_iface),
            l2_segment_id: normalize_optional_string(l2.l2_segment_id),
            mtu: l2.mtu,
            dhcp_mode: normalize_optional_string(l2.dhcp_mode),
            migratable: l2.migratable,
            role: normalize_optional_string(l2.role),
        }
        .normalize()
    });
    let converted = NetworkAttachmentRef {
        attachment_id: attachment.attachment_id.trim().to_string(),
        network_ref: attachment.network_ref.trim().to_string(),
        mac_address: match attachment.mac_address {
            // An empty string preserves the historical "absent" carrier; any
            // non-empty value is validated verbatim (no trimming), so
            // controls/whitespace/extra/non-hex octets fail closed here.
            Some(mac) if mac.is_empty() => None,
            Some(mac) => Some(
                canonical_mac_address(&mac, "network.mac_address")
                    .map_err(core_validation_error)?,
            ),
            None => None,
        },
        addressing,
        firewall_policy_json: attachment
            .firewall_policy_json
            .and_then(|policy| (!policy.trim().is_empty()).then_some(policy)),
        l2,
    };
    converted.validate().map_err(core_validation_error)?;
    Ok(converted)
}

/// Convert a validated Core attachment into the additive proto carrier.
pub(crate) fn attachment_to_proto(
    attachment: &NetworkAttachmentRef,
) -> proto::NetworkAttachmentSpec {
    proto::NetworkAttachmentSpec {
        attachment_id: attachment.attachment_id.clone(),
        network_ref: attachment.network_ref.clone(),
        mac_address: attachment.mac_address.clone(),
        addressing: attachment
            .addressing
            .as_ref()
            .map(|addressing| proto::NicAddressingSpec {
                ip_address: addressing.ip_address.clone(),
                cidr: addressing.cidr.clone(),
                gateway: addressing.gateway.clone(),
            }),
        firewall_policy_json: attachment.firewall_policy_json.clone(),
        l2: attachment
            .l2
            .as_ref()
            .map(|l2| proto::NetworkAttachmentL2Spec {
                vlan_id: l2.vlan_id,
                uplink_iface: l2.uplink_iface.clone(),
                l2_segment_id: l2.l2_segment_id.clone(),
                mtu: l2.mtu,
                dhcp_mode: l2.dhcp_mode.clone(),
                migratable: l2.migratable,
                role: l2.role.clone(),
            }),
    }
}

/// Durable live network fields needed to materialize and validate a NIC
/// attachment. Mirrors the orchestrator VM-spec builder's `NetworkNicConfig`.
#[derive(Debug, Clone, Default)]
pub(crate) struct DurableNetworkAttachmentFields {
    pub network_id: String,
    pub cidr: String,
    pub gateway: String,
    pub firewall_policy_json: Option<String>,
    pub l2: Option<NetworkAttachmentL2>,
}

#[derive(sqlx::FromRow)]
struct DurableNetworkRow {
    network_id: String,
    cidr: Option<String>,
    gateway: Option<String>,
    firewall_rules_json: Option<String>,
    vlan_id: Option<i64>,
    uplink_iface: Option<String>,
    l2_segment_id: Option<String>,
    mtu: Option<i64>,
    dhcp_mode: Option<String>,
    migratable: Option<i64>,
    role: Option<String>,
    overlay_type: Option<String>,
}

fn non_blank(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let trimmed = value.trim();
        (!trimmed.is_empty()).then_some(value)
    })
}

/// Load a live (non-tombstoned) network's durable attachment fields. Both the
/// physical `networks` row and its `network_desired_state` row must exist and
/// the desired status must not be `Deleting`.
pub(crate) async fn load_live_network_attachment_fields(
    pool: &StorePool,
    network_id: &str,
) -> Result<DurableNetworkAttachmentFields, ControlPlaneServiceError> {
    let row = sqlx::query_as::<_, DurableNetworkRow>(
        r#"
        SELECT nds.network_id, nds.cidr, nds.gateway, nds.firewall_rules_json,
               n.vlan_id, n.uplink_iface, n.l2_segment_id, n.mtu, n.dhcp_mode,
               n.migratable, n.role, n.overlay_type
        FROM networks n
        JOIN network_desired_state nds ON nds.network_id = n.network_id
        WHERE n.network_id = ?
          AND (nds.desired_status IS NULL OR nds.desired_status != 'Deleting')
        "#,
    )
    .bind(network_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| {
        ControlPlaneServiceError::Internal(format!(
            "failed to load durable network {network_id}: {error}"
        ))
    })?;
    let Some(row) = row else {
        return Err(ControlPlaneServiceError::NotFound(format!(
            "network {} not found",
            network_id
        )));
    };

    // E03: the proto/agent default for DHCP depends on whether an L2 identity
    // is present (`external` for access mode, `chv` for the historical bridge
    // topology). Keep this identical to the VM spec builder.
    let access_mode = row.vlan_id.is_some()
        || row
            .uplink_iface
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
        || row
            .l2_segment_id
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
        || row.migratable.unwrap_or(0) != 0
        || row
            .role
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty() && value.trim() != "tenant");
    let effective_mtu = crate::fabric_planner::resolve_projected_network_mtu(
        pool,
        &row.network_id,
        row.overlay_type.as_deref(),
        row.mtu,
    )
    .await?;
    let l2 = NetworkAttachmentL2 {
        vlan_id: row.vlan_id.map(|value| value as u32),
        uplink_iface: non_blank(row.uplink_iface).map(|value| value.trim().to_string()),
        l2_segment_id: non_blank(row.l2_segment_id).map(|value| value.trim().to_string()),
        mtu: effective_mtu,
        dhcp_mode: if access_mode {
            non_blank(row.dhcp_mode)
        } else {
            non_blank(row.dhcp_mode.filter(|value| value != "chv"))
        },
        migratable: row.migratable.unwrap_or(0) != 0,
        role: non_blank(row.role.filter(|value| value != "tenant")),
    }
    .normalize();

    Ok(DurableNetworkAttachmentFields {
        network_id: row.network_id,
        cidr: row.cidr.unwrap_or_default().trim().to_string(),
        gateway: row.gateway.unwrap_or_default().trim().to_string(),
        firewall_policy_json: row
            .firewall_rules_json
            .and_then(|policy| (!policy.trim().is_empty()).then_some(policy)),
        l2,
    })
}

/// Overlay the durable network's authoritative firewall/L2 identity onto the
/// attachment and re-validate the combined definition.
pub(crate) fn apply_durable_network_attachment_fields(
    attachment: &mut NetworkAttachmentRef,
    fields: &DurableNetworkAttachmentFields,
) -> Result<(), ControlPlaneServiceError> {
    attachment.network_ref = fields.network_id.clone();
    attachment.firewall_policy_json = fields.firewall_policy_json.clone();
    attachment.l2 = fields.l2.clone();
    attachment.validate().map_err(core_validation_error)
}

/// Fill deterministic IPAM MAC/addressing when a direct proto caller omitted
/// them, using the same shared `chv-common` helpers as BFF VM creation and
/// network attachment synthesis. Explicit caller values are preserved.
pub(crate) fn fill_missing_network_attachment_addressing(
    attachment: &mut NetworkAttachmentRef,
    fields: &DurableNetworkAttachmentFields,
    vm_id: &str,
) -> Result<(), ControlPlaneServiceError> {
    let network_cidr = fields.cidr.trim();
    let network_gateway = fields.gateway.trim();
    if network_cidr.is_empty() {
        return Err(ControlPlaneServiceError::InvalidArgument(format!(
            "network '{}' has no IPv4 CIDR configured",
            fields.network_id
        )));
    }
    chv_common::Ipv4Cidr::parse(network_cidr)
        .and_then(|cidr| cidr.validate_usable_prefix("cidr"))
        .map_err(|reason| {
            ControlPlaneServiceError::InvalidArgument(format!(
                "network '{}' has invalid IPv4 CIDR: {reason}",
                fields.network_id
            ))
        })?;
    if !network_gateway.is_empty() {
        chv_common::validate_ipv4_network_cidr_gateway(network_cidr, network_gateway).map_err(
            |reason| {
                ControlPlaneServiceError::InvalidArgument(format!(
                    "network '{}' has invalid gateway/CIDR addressing: {reason}",
                    fields.network_id
                ))
            },
        )?;
    }
    if attachment.mac_address.is_none() {
        attachment.mac_address = Some(chv_common::default_attach_mac_address(
            vm_id,
            &attachment.network_ref,
            &attachment.attachment_id,
        ));
    }
    if let Some(addressing) = attachment.addressing.as_mut() {
        if addressing.cidr.trim().is_empty() {
            addressing.cidr = network_cidr.to_string();
        }
        if addressing.gateway.trim().is_empty() {
            addressing.gateway = if network_gateway.is_empty() {
                chv_common::default_gateway_for_cidr(addressing.cidr.trim()).map_err(|reason| {
                    ControlPlaneServiceError::InvalidArgument(format!(
                        "network '{}' cannot derive a default gateway: {reason}",
                        fields.network_id
                    ))
                })?
            } else {
                network_gateway.to_string()
            };
        }
        addressing.ip_address = addressing.ip_address.trim().to_string();
        addressing.cidr = addressing.cidr.trim().to_string();
        addressing.gateway = addressing.gateway.trim().to_string();
    } else {
        let ip_address = chv_common::default_attach_ipv4_address(
            vm_id,
            &attachment.network_ref,
            &attachment.attachment_id,
            network_cidr,
        )
        .map_err(|reason| {
            ControlPlaneServiceError::InvalidArgument(format!(
                "network '{}' cannot allocate an IPAM address: {reason}",
                fields.network_id
            ))
        })?;
        let gateway = if network_gateway.is_empty() {
            chv_common::default_gateway_for_cidr(network_cidr).map_err(|reason| {
                ControlPlaneServiceError::InvalidArgument(format!(
                    "network '{}' cannot derive a default gateway: {reason}",
                    fields.network_id
                ))
            })?
        } else {
            network_gateway.to_string()
        };
        attachment.addressing = Some(NicAddressing {
            ip_address,
            cidr: network_cidr.to_string(),
            gateway,
        });
    }
    attachment.validate().map_err(core_validation_error)
}

/// Reject duplicate MAC addresses across a VM's network attachments and
/// duplicate IP addresses on the same network. The attachment being attached
/// or replaced is compared against its siblings only, so same-attachment
/// replay and replace preserving the same MAC/IP remain valid.
pub(crate) fn ensure_network_attachment_addressing_unique(
    attachment: &NetworkAttachmentRef,
    rows: &[VmNicDesiredStateRow],
) -> Result<(), ControlPlaneServiceError> {
    if let Some(mac) = attachment.mac_address.as_deref() {
        if let Some(row) = rows.iter().find(|row| {
            row.nic_id != attachment.attachment_id
                && row
                    .mac_address
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|other| other.eq_ignore_ascii_case(mac.trim()))
        }) {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "MAC address {} is already used by network attachment '{}' on vm {}",
                mac.trim(),
                row.nic_id,
                row.vm_id
            )));
        }
    }
    if let Some(addressing) = attachment.addressing.as_ref() {
        let ip = addressing.ip_address.trim();
        if !ip.is_empty() {
            if let Some(row) = rows.iter().find(|row| {
                row.nic_id != attachment.attachment_id
                    && row.network_id == attachment.network_ref
                    && row
                        .ip_address
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|other| other == ip)
            }) {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "IP address {} on network {} is already used by network attachment '{}' on vm {}",
                    ip, attachment.network_ref, row.nic_id, row.vm_id
                )));
            }
        }
    }
    Ok(())
}

/// Derive the optimistic desired-state NIC row for an attachment.
pub(crate) fn nic_row_from_attachment(
    vm_id: &str,
    attachment: &NetworkAttachmentRef,
) -> VmNicDesiredStateRow {
    VmNicDesiredStateRow {
        nic_id: attachment.attachment_id.clone(),
        vm_id: vm_id.to_string(),
        network_id: attachment.network_ref.clone(),
        mac_address: attachment.mac_address.clone(),
        ip_address: attachment
            .addressing
            .as_ref()
            .map(|addressing| addressing.ip_address.clone()),
        nic_model: "virtio".to_string(),
    }
}

/// Serialize the correlation envelope stored on the operation row.
pub(crate) fn encode_correlation(
    correlation: &NetworkAttachmentCorrelation,
) -> Result<String, ControlPlaneServiceError> {
    serde_json::to_string(correlation).map_err(|error| {
        ControlPlaneServiceError::Internal(format!(
            "failed to encode network attachment correlation: {error}"
        ))
    })
}

/// Parse the correlation envelope written by the lifecycle accept path.
pub(crate) fn decode_correlation(
    raw: Option<&str>,
) -> Result<NetworkAttachmentCorrelation, StoreError> {
    let Some(raw) = raw else {
        return Err(StoreError::InvalidConfiguration {
            reason: "network attachment operation has no correlation payload".to_string(),
        });
    };
    let correlation: NetworkAttachmentCorrelation =
        serde_json::from_str(raw).map_err(|error| StoreError::InvalidConfiguration {
            reason: format!(
                "network attachment operation correlation payload is malformed: {error}"
            ),
        })?;
    validate_correlation(&correlation)?;
    Ok(correlation)
}

/// ADR-053 O2c: fail closed on partial/stale online correlation markers and
/// on online rows that do not bind the exact Core-managed authority, owning
/// node, attachment identity, and VM/network binding. Offline rows must not
/// carry online-only fields and keep their historical shape untouched.
fn validate_correlation(correlation: &NetworkAttachmentCorrelation) -> Result<(), StoreError> {
    if !correlation.online {
        if correlation.online_authority.is_some() || correlation.online_node_id.is_some() {
            return Err(StoreError::InvalidConfiguration {
                reason: "offline network attachment correlation carries online-only markers"
                    .to_string(),
            });
        }
        return Ok(());
    }
    if correlation.online_authority.as_deref()
        != Some(chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED)
    {
        return Err(StoreError::InvalidConfiguration {
            reason: format!(
                "online network attachment correlation requires '{}' authority, found {:?}",
                chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED,
                correlation.online_authority
            ),
        });
    }
    let node_id = correlation
        .online_node_id
        .as_deref()
        .filter(|node| !node.trim().is_empty())
        .ok_or_else(|| StoreError::InvalidConfiguration {
            reason: "online network attachment correlation has no owning node id".to_string(),
        })?;
    if chv_controlplane_types::domain::NodeId::new(node_id.to_string()).is_err() {
        return Err(StoreError::InvalidConfiguration {
            reason: format!(
                "online network attachment correlation has an invalid owning node id '{node_id}'"
            ),
        });
    }
    let attachment =
        correlation
            .attachment
            .as_ref()
            .ok_or_else(|| StoreError::InvalidConfiguration {
                reason: "online network attachment correlation is missing the attachment payload"
                    .to_string(),
            })?;
    attachment
        .validate()
        .map_err(|error| StoreError::InvalidConfiguration {
            reason: format!(
                "online network attachment correlation has an invalid attachment: {error}"
            ),
        })?;
    if attachment.attachment_id != correlation.attachment_id
        || correlation.revert.nic_id != correlation.attachment_id
    {
        return Err(StoreError::InvalidConfiguration {
            reason: "online network attachment correlation attachment identity is inconsistent"
                .to_string(),
        });
    }
    if correlation.revert.vm_id.trim().is_empty()
        || !chv_common::is_safe_id(&correlation.revert.vm_id)
    {
        return Err(StoreError::InvalidConfiguration {
            reason: "online network attachment correlation has no safe VM binding".to_string(),
        });
    }
    let legacy_id = format!("{}-{}", correlation.revert.vm_id, attachment.network_ref);
    if attachment.attachment_id == attachment.network_ref
        || attachment.attachment_id == legacy_id
        || attachment.attachment_id == correlation.revert.vm_id
    {
        return Err(StoreError::InvalidConfiguration {
            reason: "online network attachment correlation uses a derived legacy attachment id"
                .to_string(),
        });
    }
    let complete_addressing = attachment.addressing.as_ref().is_some_and(|addressing| {
        !addressing.cidr.trim().is_empty() && !addressing.gateway.trim().is_empty()
    });
    if attachment.mac_address.is_none() || !complete_addressing {
        return Err(StoreError::InvalidConfiguration {
            reason: "online network attachment correlation requires explicit MAC and complete \
                     addressing"
                .to_string(),
        });
    }
    if !network_attachment_is_access_mode(attachment) {
        return Err(StoreError::InvalidConfiguration {
            reason: "online network attachment correlation only qualifies access-mode networks"
                .to_string(),
        });
    }
    let expected_row =
        correlation
            .revert
            .expected
            .as_ref()
            .ok_or_else(|| StoreError::InvalidConfiguration {
                reason: "online network attachment correlation has no expected desired-state row"
                    .to_string(),
            })?;
    if *expected_row != nic_row_from_attachment(&correlation.revert.vm_id, attachment) {
        return Err(StoreError::InvalidConfiguration {
            reason: "online network attachment correlation expected row does not match attachment"
                .to_string(),
        });
    }
    Ok(())
}
