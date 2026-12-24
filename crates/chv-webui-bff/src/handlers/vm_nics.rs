//! B1 (#1201): stopped-VM network attachment mutation routes.
//!
//! `POST /v1/vms/nics/attach`, `/detach`, and `/replace` are operator/admin
//! only, owner-scoped through the same `vms.owner_id` check as VM mutations,
//! and audited with ticket resource `"vm"` / VM id. Every operation is
//! dispatched through the control plane (never the browser-to-daemon path);
//! the control plane owns the Core-managed stopped-VM admission and returns
//! typed refusals that surface here unchanged (for example `Unsupported` ->
//! HTTP 501 with the exact stopped-VM reason).

use axum::{extract::State, response::Json};
use serde_json::{json, Value};

use crate::audit::AuditTicket;
use crate::mutations::VmNicAttachmentRequest;
use crate::router::AppState;
use crate::BffError;
use chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, Weak};

/// Serialize BFF-side default attachment-ID selection with the control-plane
/// admission that persists the chosen desired-state NIC row. Without this,
/// two concurrent default attaches on the same `(vm_id, network_id)` can both
/// SELECT the same free candidate before either dispatch persists it, yielding
/// a replay or last-writer collision instead of two distinct attachments.
///
/// The lock is scoped to `(vm_id, network_id)` and only taken by the
/// deterministic-allocation path (requests that omit `attachment_id`).
/// Explicit-ID attach and replace never contend with the allocation map.
/// Entries are weak references pruned on every acquisition and removed when
/// the last waiter drops, so the map is bounded by in-flight allocations.
type NetworkAllocationKey = (String, String);
type NetworkAllocationLockMap = Mutex<HashMap<NetworkAllocationKey, Weak<tokio::sync::Mutex<()>>>>;
static NETWORK_ATTACH_ALLOCATION_LOCKS: LazyLock<NetworkAllocationLockMap> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Bounded number of derived-ID dispatch attempts when the control plane
/// rejects a derived attachment id with typed `Conflict` (for example a
/// cross-process allocator race that persisted the same id first).
const MAX_DERIVED_ATTACH_ATTEMPTS: usize = 3;

fn allocation_mutex_for(vm_id: &str, network_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    let key = (vm_id.to_string(), network_id.to_string());
    let mut map = NETWORK_ATTACH_ALLOCATION_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.retain(|_, weak| weak.strong_count() > 0);
    if let Some(existing) = map.get(&key).and_then(Weak::upgrade) {
        return existing;
    }
    let created = Arc::new(tokio::sync::Mutex::new(()));
    map.insert(key, Arc::downgrade(&created));
    created
}

struct NetworkAllocationGuard {
    key: (String, String),
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl Drop for NetworkAllocationGuard {
    fn drop(&mut self) {
        // Drop the owned guard first so the weak entry's strong count reaches
        // zero when no other request is waiting, then remove the dead entry.
        self.guard.take();
        let mut map = NETWORK_ATTACH_ALLOCATION_LOCKS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if map
            .get(&self.key)
            .is_some_and(|weak| weak.strong_count() == 0)
        {
            map.remove(&self.key);
        }
        map.retain(|_, weak| weak.strong_count() > 0);
    }
}

async fn lock_network_attachment_allocation(
    vm_id: &str,
    network_id: &str,
) -> NetworkAllocationGuard {
    let mutex = allocation_mutex_for(vm_id, network_id);
    let guard = mutex.lock_owned().await;
    NetworkAllocationGuard {
        key: (vm_id.to_string(), network_id.to_string()),
        guard: Some(guard),
    }
}

fn required_safe_string(payload: &Value, field: &str) -> Result<String, BffError> {
    let value = match payload.get(field) {
        Some(Value::String(value)) => value.as_str(),
        Some(Value::Null) | None => {
            return Err(BffError::BadRequest(format!("missing {field}")));
        }
        Some(_) => {
            return Err(BffError::BadRequest(format!("{field} must be a string")));
        }
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(BffError::BadRequest(format!("missing {field}")));
    }
    if !chv_common::is_safe_id(trimmed) {
        return Err(BffError::BadRequest(format!(
            "{field} must be a safe ASCII identifier (letters, digits, '.', '_', '-'; max 128 characters; no '.', '..', or ':')"
        )));
    }
    Ok(trimmed.to_string())
}

fn optional_safe_string(payload: &Value, field: &str) -> Result<Option<String>, BffError> {
    match payload.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            if !chv_common::is_safe_id(trimmed) {
                return Err(BffError::BadRequest(format!(
                    "{field} must be a safe ASCII identifier (letters, digits, '.', '_', '-'; max 128 characters; no '.', '..', or ':')"
                )));
            }
            Ok(Some(trimmed.to_string()))
        }
        Some(_) => Err(BffError::BadRequest(format!("{field} must be a string"))),
    }
}

fn optional_mac_address(payload: &Value) -> Result<Option<String>, BffError> {
    match payload.get("mac_address") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if value.is_empty() => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(BffError::BadRequest("mac_address must be a string".into())),
    }
}

fn canonical_request_mac_address(mac: &str) -> Result<String, BffError> {
    cellhv_core_types::canonical_mac_address(mac, "mac_address").map_err(|_| {
        BffError::BadRequest(
            "mac_address must be a colon-separated MAC address such as 02:00:00:00:00:01".into(),
        )
    })
}

fn canonical_synthesized_mac_address(mac: &str) -> Result<String, BffError> {
    cellhv_core_types::canonical_mac_address(mac, "mac_address")
        .map_err(|_| BffError::BadRequest("synthesized MAC address is invalid".into()))
}

fn validate_derived_attachment_id(derived: &str) -> Result<(), BffError> {
    if !chv_common::is_safe_id(derived) {
        return Err(BffError::BadRequest(
            "derived attachment_id from vm_id and network_id is not a safe identifier; \
             supply attachment_id explicitly"
                .into(),
        ));
    }
    Ok(())
}

/// Derive a unique deterministic attachment id for a request that omitted
/// `attachment_id`. The first NIC on a network keeps the legacy
/// `{vm_id}-{network_id}` id; subsequent NICs use `{base}-2`, `{base}-3`, ...
/// so multiple default attaches on one network stay distinct while a retry
/// before creation picks the same candidate.
///
/// Idempotency limitation: an omitted `attachment_id` is a one-shot server
/// allocation. If the HTTP response is lost after the control plane accepted
/// the attach, a plain retry with the same body cannot distinguish "retry"
/// from "intentionally add another NIC" and will allocate the next suffix.
/// Callers that need lost-response retry safety must send an explicit stable
/// `attachment_id` (the WebUI does this via its pending attachment id); a
/// retry with that explicit id converges/replays on the control plane.
async fn derive_attachment_id(
    state: &AppState,
    vm_id: &str,
    network_id: &str,
) -> Result<String, BffError> {
    // Read every persisted attachment id because `nic_id` is a global primary
    // key, and long bases use hashed candidates that a `base-*` GLOB would not
    // match. The per-(vm, network) allocation lock bounds concurrent writers in
    // this process; the control plane remains the cross-process authority.
    let used: std::collections::HashSet<String> =
        sqlx::query_scalar::<_, String>("SELECT nic_id FROM vm_nic_desired_state")
            .fetch_all(&state.pool)
            .await
            .map_err(|e| {
                BffError::Internal(format!("failed to look up network attachment ids: {e}"))
            })?
            .into_iter()
            .collect();
    for suffix in
        std::iter::once(None).chain((2..=chv_common::MAX_DERIVED_ATTACHMENT_SUFFIX).map(Some))
    {
        let candidate = chv_common::derived_attachment_id_candidate(vm_id, network_id, suffix);
        validate_derived_attachment_id(&candidate)?;
        if !used.contains(&candidate) {
            return Ok(candidate);
        }
    }
    Err(BffError::BadRequest(format!(
        "could not derive a unique attachment_id for vm {vm_id} on network {network_id} \
         within {} deterministic candidates; supply attachment_id explicitly",
        chv_common::MAX_DERIVED_ATTACHMENT_SUFFIX + 1
    )))
}

fn default_attach_mac(vm_id: &str, network_id: &str, attachment_id: &str) -> String {
    chv_common::default_attach_mac_address(vm_id, network_id, attachment_id)
}

async fn require_vm_access(
    state: &AppState,
    vm_id: &str,
    user_id: &str,
    is_admin: bool,
) -> Result<(), BffError> {
    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|e| BffError::Internal(format!("db connection: {e}")))?;
    super::vms::require_vm_owner(&mut conn, vm_id, user_id, is_admin).await
}

async fn existing_nic_mac(
    state: &AppState,
    vm_id: &str,
    attachment_id: &str,
) -> Result<Option<String>, BffError> {
    let mac = sqlx::query_scalar::<_, Option<String>>(
        "SELECT mac_address FROM vm_nic_desired_state WHERE vm_id = ? AND nic_id = ?",
    )
    .bind(vm_id)
    .bind(attachment_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to look up vm nic: {e}")))?
    .flatten()
    .map(|mac| mac.trim().to_string())
    .filter(|mac| !mac.is_empty());
    match mac {
        Some(mac) => cellhv_core_types::canonical_mac_address(&mac, "mac_address")
            .map(Some)
            .map_err(|_| {
                BffError::BadRequest(
                    "stored mac_address for this NIC is not a canonical colon-separated MAC address; supply an explicit mac_address".into(),
                )
            }),
        None => Ok(None),
    }
}

/// Resolve the target network's durable CIDR/gateway for deterministic IPAM
/// addressing. Strictly requires both the live physical `networks` row and its
/// `network_desired_state` row (INNER JOIN) with a non-`Deleting` desired
/// status, matching the control plane's live-network loader. Missing networks,
/// missing desired-state rows, and tombstoned networks fail closed with typed
/// `NotFound`; an empty CIDR fails closed rather than fabricating a global
/// fallback address (VM creation keeps its separate lenient path).
async fn network_ipam_addressing(
    state: &AppState,
    vm_id: &str,
    network_id: &str,
    attachment_id: &str,
) -> Result<cellhv_core_types::NicAddressing, BffError> {
    let row = sqlx::query_as::<_, (Option<String>, Option<String>)>(
        r#"
        SELECT nds.cidr, nds.gateway
        FROM networks n
        JOIN network_desired_state nds ON nds.network_id = n.network_id
        WHERE n.network_id = ?
          AND (nds.desired_status IS NULL OR nds.desired_status != 'Deleting')
        "#,
    )
    .bind(network_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to look up network addressing: {e}")))?;
    let Some((cidr, stored_gateway)) = row else {
        let tombstoned = sqlx::query_scalar::<_, i64>(
            "SELECT 1 FROM network_desired_state WHERE network_id = ? AND desired_status = 'Deleting'",
        )
        .bind(network_id)
        .fetch_optional(&state.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to check network status: {e}")))?;
        if tombstoned.is_some() {
            return Err(BffError::NotFound(format!(
                "network {} not found (it is being deleted)",
                network_id
            )));
        }
        return Err(BffError::NotFound(format!(
            "network {} not found",
            network_id
        )));
    };
    let cidr = cidr
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            BffError::BadRequest(format!(
                "network {} has no IPv4 CIDR configured; cannot assign IPAM addressing",
                network_id
            ))
        })?;
    chv_common::Ipv4Cidr::parse(&cidr)
        .and_then(|parsed| parsed.validate_usable_prefix("cidr"))
        .map_err(|reason| {
            BffError::BadRequest(format!(
                "network {} has invalid IPv4 CIDR for IPAM addressing: {reason}",
                network_id
            ))
        })?;
    let gateway = match stored_gateway
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        Some(gateway) => gateway,
        None => chv_common::default_gateway_for_cidr(&cidr).map_err(|reason| {
            BffError::BadRequest(format!(
                "network {} cannot derive a gateway for IPAM addressing: {reason}",
                network_id
            ))
        })?,
    };
    let ip_address =
        chv_common::default_attach_ipv4_address(vm_id, network_id, attachment_id, &cidr).map_err(
            |reason| {
                BffError::BadRequest(format!(
                    "network {} did not yield an IPAM address for this NIC: {reason}",
                    network_id
                ))
            },
        )?;
    chv_common::validate_ipv4_addressing(&ip_address, &cidr, &gateway).map_err(|reason| {
        BffError::BadRequest(format!(
            "network {} has invalid stored CIDR/gateway for IPAM addressing: {reason}",
            network_id
        ))
    })?;
    Ok(cellhv_core_types::NicAddressing {
        ip_address,
        cidr,
        gateway,
    })
}

/// ADR-053 O2c: parse the additive `online` marker strictly. Absent defaults
/// to false and keeps stopped B1 ingress byte-for-byte; any non-boolean value
/// fails closed before any journal or host side effect.
fn parse_nic_online_flag(payload: &Value, action: &str) -> Result<bool, BffError> {
    match payload.get("online") {
        None => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(BffError::BadRequest(format!(
            "online must be a boolean for network {action}"
        ))),
    }
}

struct ExplicitOnlineNicAttachment {
    attachment_id: String,
    mac_address: String,
    addressing: cellhv_core_types::NicAddressing,
}

/// ADR-053 O2c strict ingress for an explicit online NIC attach.
///
/// Online intent never derives/synthesizes an attachment id, default MAC, or
/// IPAM addressing: all three must be supplied explicitly as valid canonical
/// values and the attachment id must not be derived from the VM/network
/// identity. Unknown or malformed fields fail closed before the mutation
/// service, journal, or audit side effects.
fn parse_explicit_online_nic_attachment(
    payload: &Value,
    vm_id: &str,
    network_id: &str,
) -> Result<ExplicitOnlineNicAttachment, BffError> {
    let object = payload.as_object().ok_or_else(|| {
        BffError::BadRequest("network attach payload must be a JSON object".into())
    })?;
    const ALLOWED: &[&str] = &[
        "vm_id",
        "network_id",
        "attachment_id",
        "mac_address",
        "addressing",
        "online",
    ];
    for key in object.keys() {
        if !ALLOWED.contains(&key.as_str()) {
            return Err(BffError::BadRequest(format!(
                "unknown field '{key}' for online network attach"
            )));
        }
    }
    let attachment_id = required_safe_string(payload, "attachment_id")?;
    let legacy_id = format!("{vm_id}-{network_id}");
    if attachment_id == vm_id || attachment_id == network_id || attachment_id == legacy_id {
        return Err(BffError::BadRequest(
            "online NIC attach requires an explicit attachment_id not derived from vm/network \
             identity"
                .into(),
        ));
    }
    let mac_address = match payload.get("mac_address") {
        Some(Value::String(value)) if !value.is_empty() => value.clone(),
        None | Some(Value::Null) => {
            return Err(BffError::BadRequest(
                "online NIC attach requires an explicit canonical mac_address".into(),
            ))
        }
        Some(Value::String(_)) => {
            return Err(BffError::BadRequest(
                "online NIC attach requires a non-empty canonical mac_address".into(),
            ))
        }
        Some(_) => {
            return Err(BffError::BadRequest(
                "mac_address must be a string for online NIC attach".into(),
            ))
        }
    };
    cellhv_core_types::require_canonical_mac_address(&mac_address, "mac_address")
        .map_err(|error| BffError::BadRequest(error.to_string()))?;
    let addressing = match payload.get("addressing") {
        Some(Value::Object(addressing)) => addressing,
        None | Some(Value::Null) => {
            return Err(BffError::BadRequest(
                "online NIC attach requires explicit addressing".into(),
            ))
        }
        Some(_) => {
            return Err(BffError::BadRequest(
                "addressing must be an object for online NIC attach".into(),
            ))
        }
    };
    for key in addressing.keys() {
        if !matches!(key.as_str(), "ip_address" | "cidr" | "gateway") {
            return Err(BffError::BadRequest(format!(
                "unknown field '{key}' in addressing for online NIC attach"
            )));
        }
    }
    let explicit_field = |field: &str| -> Result<String, BffError> {
        match addressing.get(field) {
            Some(Value::String(value)) => {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    Err(BffError::BadRequest(format!(
                        "online NIC attach requires non-empty addressing.{field}"
                    )))
                } else {
                    Ok(trimmed.to_string())
                }
            }
            None | Some(Value::Null) => Err(BffError::BadRequest(format!(
                "online NIC attach requires explicit addressing.{field}"
            ))),
            Some(_) => Err(BffError::BadRequest(format!(
                "addressing.{field} must be a string for online NIC attach"
            ))),
        }
    };
    let ip_address = explicit_field("ip_address")?;
    let cidr = explicit_field("cidr")?;
    let gateway = explicit_field("gateway")?;
    chv_common::validate_ipv4_addressing(&ip_address, &cidr, &gateway).map_err(|reason| {
        BffError::BadRequest(format!(
            "addressing is invalid for online NIC attach: {reason}"
        ))
    })?;
    Ok(ExplicitOnlineNicAttachment {
        attachment_id,
        mac_address,
        addressing: cellhv_core_types::NicAddressing {
            ip_address,
            cidr,
            gateway,
        },
    })
}

fn nic_response(
    attachment_id: &str,
    network_id: Option<&str>,
    response: MutateVmResponse,
) -> Value {
    let next_refresh_path = if response.task_id.trim().is_empty() {
        Value::Null
    } else {
        json!(format!("/v1/tasks/{}", response.task_id))
    };
    json!({
        "accepted": response.accepted,
        "task_id": response.task_id,
        "vm_id": response.vm_id,
        "attachment_id": attachment_id,
        "nic_id": attachment_id,
        "network_id": network_id,
        "summary": response.summary,
        "next_refresh_path": next_refresh_path,
    })
}

pub async fn attach_vm_nic(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let vm_id = required_safe_string(&payload, "vm_id")?;
    ticket.set_resource(Some("vm"), Some(&vm_id));
    let online = parse_nic_online_flag(&payload, "attach")?;
    let network_id = required_safe_string(&payload, "network_id")?;

    if online {
        let explicit = parse_explicit_online_nic_attachment(&payload, &vm_id, &network_id)?;
        require_vm_access(&state, &vm_id, &claims.sub, claims.role == "admin").await?;
        crate::audit::log_mutation(&claims.sub, "attach_vm_nic", "vm", &vm_id);
        let response = state
            .mutations
            .attach_vm_nic(
                VmNicAttachmentRequest {
                    vm_id: vm_id.clone(),
                    attachment_id: explicit.attachment_id.clone(),
                    network_id: Some(network_id.clone()),
                    mac_address: Some(explicit.mac_address),
                    addressing: Some(explicit.addressing),
                    online: true,
                },
                claims.sub.clone(),
                ticket.as_ref(),
            )
            .await?;
        state.cache.invalidate("vms:").await;
        state.cache.invalidate("overview").await;
        return Ok(Json(nic_response(
            &explicit.attachment_id,
            Some(&network_id),
            response,
        )));
    }

    require_vm_access(&state, &vm_id, &claims.sub, claims.role == "admin").await?;
    let requested_attachment_id = optional_safe_string(&payload, "attachment_id")?;
    let derived = requested_attachment_id.is_none();
    // Serialize only deterministic-ID allocation. Explicit-ID attach and
    // replace skip the lock and dispatch immediately.
    let _allocation_guard = match requested_attachment_id.as_ref() {
        None => Some(lock_network_attachment_allocation(&vm_id, &network_id).await),
        Some(_) => None,
    };
    let supplied_mac = optional_mac_address(&payload)?
        .map(|mac| canonical_request_mac_address(&mac))
        .transpose()?;
    let max_attempts = if derived {
        MAX_DERIVED_ATTACH_ATTEMPTS
    } else {
        1
    };
    let mut last_conflict: Option<BffError> = None;
    for attempt in 0..max_attempts {
        let attachment_id = match requested_attachment_id.as_ref() {
            Some(attachment_id) => attachment_id.clone(),
            None => derive_attachment_id(&state, &vm_id, &network_id).await?,
        };
        let mac_address = match supplied_mac.as_ref() {
            Some(mac) => mac.clone(),
            None => {
                let mac = default_attach_mac(&vm_id, &network_id, &attachment_id);
                canonical_synthesized_mac_address(&mac)?
            }
        };
        let addressing =
            Some(network_ipam_addressing(&state, &vm_id, &network_id, &attachment_id).await?);
        if attempt == 0 {
            crate::audit::log_mutation(&claims.sub, "attach_vm_nic", "vm", &vm_id);
        }
        match state
            .mutations
            .attach_vm_nic(
                VmNicAttachmentRequest {
                    vm_id: vm_id.clone(),
                    attachment_id: attachment_id.clone(),
                    network_id: Some(network_id.clone()),
                    mac_address: Some(mac_address),
                    addressing,
                    online: false,
                },
                claims.sub.clone(),
                ticket.as_ref(),
            )
            .await
        {
            Ok(response) => {
                state.cache.invalidate("vms:").await;
                state.cache.invalidate("overview").await;
                return Ok(Json(nic_response(
                    &attachment_id,
                    Some(&network_id),
                    response,
                )));
            }
            Err(BffError::Conflict(message)) if derived && attempt + 1 < max_attempts => {
                // A cross-process allocator may have persisted the derived id
                // first. Re-scan and pick the next free candidate on the next
                // bounded attempt; preserve the final typed Conflict if the
                // rejection persists.
                last_conflict = Some(BffError::Conflict(message));
                tokio::task::yield_now().await;
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_conflict.unwrap_or_else(|| {
        BffError::Conflict(format!(
            "could not allocate a unique attachment_id for vm {vm_id} on network {network_id}"
        ))
    }))
}

pub async fn detach_vm_nic(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let vm_id = required_safe_string(&payload, "vm_id")?;
    ticket.set_resource(Some("vm"), Some(&vm_id));
    if parse_nic_online_flag(&payload, "detach")? {
        return Err(BffError::BadRequest(
            "online NIC detach is not supported; detach remains stopped-only".into(),
        ));
    }
    let attachment_id = required_safe_string(&payload, "attachment_id")?;

    require_vm_access(&state, &vm_id, &claims.sub, claims.role == "admin").await?;
    crate::audit::log_mutation(&claims.sub, "detach_vm_nic", "vm", &vm_id);
    let response = state
        .mutations
        .detach_vm_nic(
            VmNicAttachmentRequest {
                vm_id: vm_id.clone(),
                attachment_id: attachment_id.clone(),
                network_id: None,
                mac_address: None,
                addressing: None,
                online: false,
            },
            claims.sub.clone(),
            ticket.as_ref(),
        )
        .await?;
    state.cache.invalidate("vms:").await;
    state.cache.invalidate("overview").await;
    Ok(Json(nic_response(&attachment_id, None, response)))
}

pub async fn replace_vm_nic(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let vm_id = required_safe_string(&payload, "vm_id")?;
    ticket.set_resource(Some("vm"), Some(&vm_id));
    if parse_nic_online_flag(&payload, "replace")? {
        return Err(BffError::BadRequest(
            "online NIC replace is not supported; replace remains stopped-only".into(),
        ));
    }
    let attachment_id = required_safe_string(&payload, "attachment_id")?;
    let network_id = required_safe_string(&payload, "network_id")?;

    require_vm_access(&state, &vm_id, &claims.sub, claims.role == "admin").await?;
    let mac_address = match optional_mac_address(&payload)? {
        Some(mac) => canonical_request_mac_address(&mac)?,
        None => match existing_nic_mac(&state, &vm_id, &attachment_id).await? {
            Some(mac) => mac,
            None => {
                let mac = default_attach_mac(&vm_id, &network_id, &attachment_id);
                canonical_synthesized_mac_address(&mac)?
            }
        },
    };
    let mac_address = Some(mac_address);
    let addressing =
        Some(network_ipam_addressing(&state, &vm_id, &network_id, &attachment_id).await?);
    crate::audit::log_mutation(&claims.sub, "replace_vm_nic", "vm", &vm_id);
    let response = state
        .mutations
        .replace_vm_nic(
            VmNicAttachmentRequest {
                vm_id: vm_id.clone(),
                attachment_id: attachment_id.clone(),
                network_id: Some(network_id.clone()),
                mac_address,
                addressing,
                online: false,
            },
            claims.sub.clone(),
            ticket.as_ref(),
        )
        .await?;
    state.cache.invalidate("vms:").await;
    state.cache.invalidate("overview").await;
    Ok(Json(nic_response(
        &attachment_id,
        Some(&network_id),
        response,
    )))
}
