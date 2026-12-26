//! Truthful read-only operator surface for P7-6 node re-home plans (#871/#1050).
//!
//! `GET /v1/nodes/{node_id}/rehome` reads the durable `node_rehome_plans` and
//! `node_rehome_plan_entries` rows through [`NodeRehomeRepository`]. It never
//! mutates plans/entries/node state and never invents progress: every state,
//! refusal, destination, migration id, operation id, fence, generation, and
//! timestamp is the persisted store value. `Completed` is shown only when the
//! store persisted the fresh node-empty proof; `blocks_maintenance_entry`
//! comes from [`NodeRehomeNodeActivity::blocks_maintenance_entry`].
//!
//! The route is mounted in the viewer read tier alongside `/v1/nodes`,
//! `/v1/nodes/get`, and `/v1/nodes/{node_id}/health`: any authenticated user
//! can read node state, and the route shares the same live-node 404
//! semantics (tombstoned nodes are not found). No plan scheduling/cancel/resume
//! mutation is exposed here.
//!
//! Bounded response guarantees:
//! - plans are capped by the optional `limit` query parameter (default 20,
//!   clamped to 1..=100) in the repository's deterministic newest-first order;
//! - each plan exposes at most [`MAX_ENTRIES_PER_PLAN`] entries in the
//!   repository's deterministic `(created_at, vm_id)` order;
//! - summary counts use fixed aggregate SQL queries, and plan/entry reads use
//!   SQL `LIMIT` plus aggregate counts rather than loading unbounded history;
//! - proof evidence and preflight reports are parsed, size/depth/collection
//!   bounded under a response-wide evidence byte budget, and
//!   sensitive-key-redacted instead of returning raw unbounded JSON bytes.
//!   Truncation is always reported explicitly.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::Json;
use serde_json::{json, Map, Value};

use chv_controlplane_types::domain::NodeId;

use chv_controlplane_store::{
    NodeRehomeNodeSummary, NodeRehomePlanEntryRow, NodeRehomePlanRow, NodeRehomeRepository,
};

use crate::auth::BearerToken;
use crate::router::AppState;
use crate::BffError;

const DEFAULT_PLAN_LIMIT: i64 = 20;
const MAX_PLAN_LIMIT: i64 = 100;
const MAX_ENTRIES_PER_PLAN: usize = 200;

const MAX_EVIDENCE_RAW_BYTES: usize = 8 * 1024;
/// Response-wide budget for projected evidence/preflight fields so the
/// nominal per-plan/per-entry caps cannot add up to an unbounded response.
const MAX_TOTAL_EVIDENCE_BYTES: usize = 1024 * 1024;
const MAX_JSON_DEPTH: usize = 6;
const MAX_JSON_STRING_CHARS: usize = 512;
const MAX_JSON_ARRAY_ITEMS: usize = 64;
const MAX_JSON_OBJECT_ENTRIES: usize = 64;
const REDACTED: &str = "[REDACTED]";

const SENSITIVE_KEY_MARKERS: &[&str] = &[
    "secret",
    "token",
    "password",
    "passwd",
    "passphrase",
    "credential",
    "authorization",
    "apikey",
    "privatekey",
    "accesskey",
    "cookie",
];

/// `GET /v1/nodes/{node_id}/rehome` — persisted re-home plan/entry truth for
/// one live node.
pub async fn get_node_rehome(
    BearerToken(_claims): BearerToken,
    State(state): State<AppState>,
    Path(raw_node_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Value>, BffError> {
    let node_id = NodeId::new(raw_node_id.trim().to_string())
        .map_err(|e| BffError::BadRequest(format!("invalid node_id: {e}")))?;
    if node_id.as_str().len() > 256 {
        return Err(BffError::BadRequest(
            "node_id must not exceed 256 bytes".into(),
        ));
    }

    let limit = parse_plan_limit(&params)?;

    if !state.node_repo.node_exists(&node_id).await? {
        return Err(BffError::NotFound(format!(
            "node {} not found",
            node_id.as_str()
        )));
    }

    let repo = NodeRehomeRepository::new(state.pool.clone());
    let summary = repo.inspect_node_summary(node_id.as_str()).await?;
    let total_plan_count_i64 = repo.count_plans_for_node(node_id.as_str()).await?;
    let total_plan_count = usize::try_from(total_plan_count_i64).unwrap_or(usize::MAX);
    let plan_rows = repo
        .list_plans_for_node_limited(node_id.as_str(), limit)
        .await?;
    let returned_plan_count = plan_rows.len();

    let mut evidence_budget = MAX_TOTAL_EVIDENCE_BYTES;
    let mut plans = Vec::with_capacity(plan_rows.len());
    let entry_fetch_limit =
        i64::try_from(MAX_ENTRIES_PER_PLAN.saturating_add(1)).unwrap_or(i64::MAX);
    for plan in plan_rows {
        let total_entries_i64 = repo.count_entries_for_plan(&plan.plan_id).await?;
        let total_entries = usize::try_from(total_entries_i64).unwrap_or(usize::MAX);
        let entries = repo
            .list_entries_for_plan_limited(&plan.plan_id, entry_fetch_limit)
            .await?;
        plans.push(plan_to_json(
            &plan,
            &entries,
            total_entries,
            &mut evidence_budget,
        ));
    }

    Ok(Json(json!({
        "node_id": node_id.as_str(),
        "summary": summary_json(&summary, total_plan_count, returned_plan_count),
        "limit": limit,
        "truncated": total_plan_count > returned_plan_count,
        "plans": plans,
    })))
}

fn parse_plan_limit(params: &HashMap<String, String>) -> Result<i64, BffError> {
    let mut limit = DEFAULT_PLAN_LIMIT;
    for (key, value) in params {
        match key.as_str() {
            "limit" => {
                let parsed: i64 = value.trim().parse().map_err(|_| {
                    BffError::BadRequest(format!(
                        "invalid limit '{value}': expected an integer between 1 and {MAX_PLAN_LIMIT}"
                    ))
                })?;
                limit = parsed.clamp(1, MAX_PLAN_LIMIT);
            }
            _ => {
                return Err(BffError::BadRequest(format!(
                    "unsupported query parameter '{key}': supported parameter is limit"
                )))
            }
        }
    }
    Ok(limit)
}

fn summary_json(
    summary: &NodeRehomeNodeSummary,
    plan_count: usize,
    returned_plan_count: usize,
) -> Value {
    json!({
        "unresolved_plan": summary.unresolved_plan.is_some(),
        "unresolved_plan_id": summary.unresolved_plan.as_ref().map(|plan| plan.plan_id.as_str()),
        "unresolved_plan_state": summary.unresolved_plan.as_ref().map(|plan| plan.state.as_str()),
        "blocks_maintenance_entry": summary.blocks_maintenance_entry(),
        "plan_count": plan_count,
        "returned_plan_count": returned_plan_count,
        "blocked_entry_count": summary.blocked_entry_count,
        "needs_attention_entry_count": summary.needs_attention_entry_count,
        "in_flight_entry_count": summary.in_flight_entry_count,
        "non_terminal_migration_count": summary.non_terminal_migration_count,
    })
}

fn plan_to_json(
    plan: &NodeRehomePlanRow,
    entries: &[NodeRehomePlanEntryRow],
    total_entries: usize,
    evidence_budget: &mut usize,
) -> Value {
    let (evidence, evidence_truncated) = bounded_json_projection(
        plan.node_empty_proof_evidence_json.as_deref(),
        evidence_budget,
    );
    let proof_present = plan.node_empty_proof_observed_at_ms.is_some()
        || plan.node_empty_proof_recorded_at.is_some()
        || plan.node_empty_proof_fresh_until_ms.is_some()
        || plan.node_empty_proof_evidence_json.is_some();

    let entries_truncated = total_entries > MAX_ENTRIES_PER_PLAN;
    let returned_entries: Vec<Value> = entries
        .iter()
        .take(MAX_ENTRIES_PER_PLAN)
        .map(|entry| entry_to_json(entry, evidence_budget))
        .collect();

    json!({
        "plan_id": &plan.plan_id,
        "node_id": &plan.node_id,
        "target_node_id": &plan.target_node_id,
        "state": &plan.state,
        "allow_workload_stop": plan.allow_workload_stop,
        "requested_by": &plan.requested_by,
        "requested_at": &plan.requested_at,
        "reason": &plan.reason,
        "operation_id": &plan.operation_id,
        "refusal_code": &plan.refusal_code,
        "refusal_reason": &plan.refusal_reason,
        "error_message": &plan.error_message,
        "generation": plan.generation,
        "node_empty_proof": {
            "present": proof_present,
            "observed_at_ms": plan.node_empty_proof_observed_at_ms,
            "recorded_at": &plan.node_empty_proof_recorded_at,
            "fresh_until_ms": plan.node_empty_proof_fresh_until_ms,
            "evidence": evidence,
            "evidence_truncated": evidence_truncated,
        },
        "cancel_requested_at": &plan.cancel_requested_at,
        "cancel_requested_by": &plan.cancel_requested_by,
        "cancel_reason": &plan.cancel_reason,
        "cancelled_at": &plan.cancelled_at,
        "cancelled_by": &plan.cancelled_by,
        "resolved_at": &plan.resolved_at,
        "resolved_by": &plan.resolved_by,
        "resolution_reason": &plan.resolution_reason,
        "resumed_at": &plan.resumed_at,
        "resumed_by": &plan.resumed_by,
        "resume_reason": &plan.resume_reason,
        "updated_by": &plan.updated_by,
        "created_at": &plan.created_at,
        "updated_at": &plan.updated_at,
        "completed_at": &plan.completed_at,
        "entry_count": total_entries,
        "returned_entry_count": returned_entries.len(),
        "entries_truncated": entries_truncated,
        "entries": returned_entries,
    })
}

fn entry_to_json(entry: &NodeRehomePlanEntryRow, evidence_budget: &mut usize) -> Value {
    let (report, report_truncated) =
        bounded_json_projection(entry.preflight_report_json.as_deref(), evidence_budget);
    json!({
        "plan_id": &entry.plan_id,
        "vm_id": &entry.vm_id,
        "state": &entry.state,
        "destination_node_id": &entry.destination_node_id,
        "migration_id": &entry.migration_id,
        "operation_id": &entry.operation_id,
        "placement_generation": entry.placement_generation,
        "source_expected_vm_version": entry.source_expected_vm_version,
        "destination_expected_vm_version": entry.destination_expected_vm_version,
        "handoff_epoch": entry.handoff_epoch,
        "preflight_report": {
            "present": entry.preflight_report_json.is_some(),
            "report": report,
            "truncated": report_truncated,
        },
        "refusal_code": &entry.refusal_code,
        "refusal_reason": &entry.refusal_reason,
        "error_message": &entry.error_message,
        "requested_by": &entry.requested_by,
        "updated_by": &entry.updated_by,
        "resolved_at": &entry.resolved_at,
        "resolved_by": &entry.resolved_by,
        "resolution_reason": &entry.resolution_reason,
        "cancelled_at": &entry.cancelled_at,
        "cancelled_by": &entry.cancelled_by,
        "cancel_reason": &entry.cancel_reason,
        "started_at": &entry.started_at,
        "completed_at": &entry.completed_at,
        "created_at": &entry.created_at,
        "updated_at": &entry.updated_at,
        "generation": entry.generation,
    })
}

/// Project persisted evidence/preflight JSON into a bounded, parsed, redacted
/// value. Absent input yields `(None, false)`. Oversized or non-JSON persisted
/// bytes are not echoed; a bounded marker (`available: false`, byte count)
/// tells the operator the evidence was not exposed.
fn bounded_json_projection(
    raw: Option<&str>,
    evidence_budget: &mut usize,
) -> (Option<Value>, bool) {
    let Some(raw) = raw else {
        return (None, false);
    };
    let budget_cost = raw.len().min(MAX_EVIDENCE_RAW_BYTES).saturating_add(256);
    if *evidence_budget < budget_cost {
        return (
            Some(json!({
                "available": false,
                "reason": "response_evidence_budget_exhausted",
                "original_bytes": raw.len(),
            })),
            true,
        );
    }
    *evidence_budget -= budget_cost;
    if raw.len() > MAX_EVIDENCE_RAW_BYTES {
        return (
            Some(json!({
                "available": false,
                "reason": "evidence_exceeds_response_limit",
                "original_bytes": raw.len(),
            })),
            true,
        );
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(value) => {
            let mut truncated = false;
            let safe = sanitize_json_value(value, 0, &mut truncated);
            (Some(safe), truncated)
        }
        Err(_) => (
            Some(json!({
                "available": false,
                "reason": "evidence_not_valid_json",
                "original_bytes": raw.len(),
            })),
            true,
        ),
    }
}

fn sanitize_json_value(value: Value, depth: usize, truncated: &mut bool) -> Value {
    if depth > MAX_JSON_DEPTH {
        *truncated = true;
        return Value::String("[TRUNCATED_DEPTH]".into());
    }
    match value {
        Value::String(text) => {
            if text.chars().count() > MAX_JSON_STRING_CHARS {
                *truncated = true;
                let mut bounded: String = text.chars().take(MAX_JSON_STRING_CHARS).collect();
                bounded.push_str("...[truncated]");
                Value::String(bounded)
            } else {
                Value::String(text)
            }
        }
        Value::Array(items) => {
            if items.len() > MAX_JSON_ARRAY_ITEMS {
                *truncated = true;
            }
            Value::Array(
                items
                    .into_iter()
                    .take(MAX_JSON_ARRAY_ITEMS)
                    .map(|item| sanitize_json_value(item, depth + 1, truncated))
                    .collect(),
            )
        }
        Value::Object(map) => {
            let mut bounded = Map::new();
            for (index, (key, item)) in map.into_iter().enumerate() {
                if index >= MAX_JSON_OBJECT_ENTRIES {
                    *truncated = true;
                    break;
                }
                let value = if is_sensitive_key(&key) {
                    Value::String(REDACTED.into())
                } else {
                    sanitize_json_value(item, depth + 1, truncated)
                };
                bounded.insert(key, value);
            }
            Value::Object(bounded)
        }
        other => other,
    }
}

fn is_sensitive_key(key: &str) -> bool {
    // Normalize case and separators so snake_case, camelCase, and kebab-case
    // aliases such as `api_key`, `apiKey`, and `api-key` share one redaction
    // predicate.
    let normalized: String = key
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_lowercase())
        .collect();
    SENSITIVE_KEY_MARKERS
        .iter()
        .any(|marker| normalized.contains(marker))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_key_aliases_are_redacted() {
        for key in [
            "api_key",
            "apiKey",
            "apikey",
            "api-key",
            "private_key",
            "privateKey",
            "private-key",
            "passphrase",
            "accessKey",
            "authorization",
            "api_token",
        ] {
            assert!(is_sensitive_key(key), "{key} must be sensitive");
        }
        for key in ["destination_node_id", "eligible", "remaining"] {
            assert!(!is_sensitive_key(key), "{key} must remain visible");
        }
    }

    #[test]
    fn projection_redacts_aliases_and_bounds_values() {
        let budget = MAX_TOTAL_EVIDENCE_BYTES;
        let mut budget = budget;
        let (value, truncated) = bounded_json_projection(
            Some(
                r#"{"apiKey":"camel","api-key":"kebab","privateKey":"private","passphrase":"phrase","ok":{"items":[1,2,3],"text":"abcdef"}}"#,
            ),
            &mut budget,
        );
        assert!(!truncated);
        let value = value.expect("projected value");
        assert_eq!(value["apiKey"], "[REDACTED]");
        assert_eq!(value["api-key"], "[REDACTED]");
        assert_eq!(value["privateKey"], "[REDACTED]");
        assert_eq!(value["passphrase"], "[REDACTED]");
        assert_eq!(value["ok"]["items"], serde_json::json!([1, 2, 3]));
        assert_eq!(value["ok"]["text"], "abcdef");

        let mut budget = MAX_TOTAL_EVIDENCE_BYTES;
        let (invalid, invalid_truncated) = bounded_json_projection(Some("not-json"), &mut budget);
        assert!(invalid_truncated);
        assert_eq!(invalid.unwrap()["reason"], "evidence_not_valid_json");

        let mut budget = MAX_TOTAL_EVIDENCE_BYTES;
        let deep = format!(
            "{}1{}",
            "[".repeat(MAX_JSON_DEPTH + 3),
            "]".repeat(MAX_JSON_DEPTH + 3)
        );
        let (deep_value, deep_truncated) = bounded_json_projection(Some(&deep), &mut budget);
        assert!(deep_truncated);
        assert!(deep_value
            .unwrap()
            .to_string()
            .contains("[TRUNCATED_DEPTH]"));

        let mut budget = MAX_TOTAL_EVIDENCE_BYTES;
        let array = serde_json::json!((0..MAX_JSON_ARRAY_ITEMS + 2)
            .map(|index| index.to_string())
            .collect::<Vec<_>>())
        .to_string();
        let (array_value, array_truncated) = bounded_json_projection(Some(&array), &mut budget);
        assert!(array_truncated);
        assert_eq!(
            array_value.unwrap().as_array().unwrap().len(),
            MAX_JSON_ARRAY_ITEMS
        );

        let mut budget = MAX_TOTAL_EVIDENCE_BYTES;
        let long_string =
            serde_json::json!({"text": "x".repeat(MAX_JSON_STRING_CHARS + 5)}).to_string();
        let (string_value, string_truncated) =
            bounded_json_projection(Some(&long_string), &mut budget);
        assert!(string_truncated);
        assert!(string_value.unwrap()["text"]
            .as_str()
            .unwrap()
            .ends_with("...[truncated]"));

        let mut object = Map::new();
        for index in 0..MAX_JSON_OBJECT_ENTRIES + 2 {
            object.insert(format!("k{index}"), Value::Bool(true));
        }
        let mut budget = MAX_TOTAL_EVIDENCE_BYTES;
        let (object_value, object_truncated) =
            bounded_json_projection(Some(&Value::Object(object).to_string()), &mut budget);
        assert!(object_truncated);
        assert_eq!(
            object_value.unwrap().as_object().unwrap().len(),
            MAX_JSON_OBJECT_ENTRIES
        );

        let mut budget = 0;
        let (exhausted, exhausted_truncated) =
            bounded_json_projection(Some(r#"{"ok":true}"#), &mut budget);
        assert!(exhausted_truncated);
        assert_eq!(
            exhausted.unwrap()["reason"],
            "response_evidence_budget_exhausted"
        );
    }
}
