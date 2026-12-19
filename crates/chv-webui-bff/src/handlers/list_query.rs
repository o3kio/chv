//! Shared request normalization for the full-dataset list query contract
//! (#1125 / UX08A).
//!
//! The BFF list endpoints are POSTed JSON objects. Historically they only
//! understood `page`, `page_size`, and a partial `filters` map. This module
//! centralizes the deliberate normalization rules so VM, node, and task
//! list handlers agree on:
//!
//! - safe paging (malformed values fall back to documented defaults rather
//!   than overflowing or panicking);
//! - allowlisted, normalized sort requests (`sort: {field, direction}`);
//! - filter maps whose values are trimmed/normalized and bound into SQL;
//! - cache identities that include the complete normalized query plus the
//!   authenticated caller's ownership/authorization scope.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

use crate::auth::Claims;
use crate::BffError;

/// Default page size used when the request omits it (or sends a malformed
/// value).
pub(crate) const DEFAULT_PAGE_SIZE: u32 = 50;
/// Maximum page size accepted by list endpoints.
pub(crate) const MAX_PAGE_SIZE: u32 = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SortDirection {
    Asc,
    Desc,
}

impl SortDirection {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct SortState {
    /// Canonical allowlisted field name echoed in response metadata and
    /// included in cache identity.
    pub(crate) field: String,
    pub(crate) direction: SortDirection,
    /// Whether the caller explicitly supplied a direction. Handlers use this
    /// to apply the default direction only after canonicalizing aliases.
    pub(crate) direction_explicit: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ListPage {
    pub(crate) page: u32,
    pub(crate) page_size: u32,
    pub(crate) offset: i64,
}

/// Parse paging parameters with deliberate normalization.
///
/// Missing, null, or malformed (non-integer/out-of-range) values normalize to
/// the documented defaults: page 1 and page_size 50. Numeric values are
/// clamped to `[1, u32::MAX]` for page and `[1, 200]` for page_size. The
/// offset is computed in u64 and saturated to i64 so malformed or huge paging
/// can never overflow or panic.
pub(crate) fn parse_page(payload: &Value) -> ListPage {
    let page = match payload.get("page") {
        None | Some(Value::Null) => 1u32,
        Some(value) => value
            .as_u64()
            .map(|p| p.clamp(1, u64::from(u32::MAX)) as u32)
            .unwrap_or(1),
    };
    let page_size = match payload.get("page_size") {
        None | Some(Value::Null) => DEFAULT_PAGE_SIZE,
        Some(value) => value
            .as_u64()
            .map(|p| {
                if p == 0 {
                    DEFAULT_PAGE_SIZE
                } else {
                    p.min(u64::from(MAX_PAGE_SIZE)) as u32
                }
            })
            .unwrap_or(DEFAULT_PAGE_SIZE),
    };
    let offset = (u64::from(page).saturating_sub(1))
        .checked_mul(u64::from(page_size))
        .unwrap_or(i64::MAX as u64)
        .min(i64::MAX as u64) as i64;
    ListPage {
        page,
        page_size,
        offset,
    }
}

fn parse_direction(raw: &str, field: &str) -> Result<SortDirection, BffError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "asc" | "ascending" => Ok(SortDirection::Asc),
        "desc" | "descending" => Ok(SortDirection::Desc),
        _ => Err(BffError::BadRequest(format!(
            "invalid sort direction '{raw}' for field '{field}': expected 'asc' or 'desc'"
        ))),
    }
}

fn split_sort_string(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if let Some((field, direction)) = trimmed.split_once(':') {
        return (field.trim().to_string(), Some(direction.trim().to_string()));
    }
    if let Some((field, direction)) = trimmed.split_once(char::is_whitespace) {
        let rest = direction.trim();
        if !rest.is_empty() {
            return (field.trim().to_string(), Some(rest.to_string()));
        }
    }
    (trimmed.to_string(), None)
}

/// Parse the sort request.
///
/// Accepted canonical shape is `sort: {"field": "...", "direction": "asc"|"desc"}`.
/// For compatibility with simple clients, `sort` may also be `"field:direction"`
/// or `"field"`, and top-level `sort_field`/`sort_by` plus
/// `sort_direction`/`sort_dir` are accepted when `sort` is absent. Anything
/// else (wrong type, unknown keys, empty field, invalid direction) is rejected
/// with 400; unknown field names are rejected by the per-handler resolver.
pub(crate) fn parse_sort(
    payload: &Value,
    default_field: &str,
    default_direction: SortDirection,
) -> Result<SortState, BffError> {
    if let Some(raw) = payload.get("sort") {
        match raw {
            Value::Null => {
                return Ok(SortState {
                    field: default_field.to_string(),
                    direction: default_direction,
                    direction_explicit: false,
                })
            }
            Value::String(s) => {
                if s.trim().is_empty() {
                    return Ok(SortState {
                        field: default_field.to_string(),
                        direction: default_direction,
                        direction_explicit: false,
                    });
                }
                let (field, direction) = split_sort_string(s);
                if field.is_empty() {
                    return Err(BffError::BadRequest("sort field must not be empty".into()));
                }
                let (direction, direction_explicit) = match direction.as_deref() {
                    Some(d) if !d.is_empty() => (parse_direction(d, &field)?, true),
                    _ => {
                        let fallback = if field.eq_ignore_ascii_case(default_field) {
                            default_direction
                        } else {
                            SortDirection::Asc
                        };
                        (fallback, false)
                    }
                };
                return Ok(SortState {
                    field,
                    direction,
                    direction_explicit,
                });
            }
            Value::Object(map) => {
                for key in map.keys() {
                    if key != "field" && key != "direction" {
                        return Err(BffError::BadRequest(format!(
                            "unsupported sort key '{key}': expected only 'field' and 'direction'"
                        )));
                    }
                }
                let field = match map.get("field") {
                    None | Some(Value::Null) => default_field.to_string(),
                    Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
                    Some(Value::String(_)) => {
                        return Err(BffError::BadRequest("sort field must not be empty".into()))
                    }
                    Some(_) => {
                        return Err(BffError::BadRequest("sort field must be a string".into()))
                    }
                };
                let (direction, direction_explicit) = match map.get("direction") {
                    None | Some(Value::Null) => {
                        let fallback = if field.eq_ignore_ascii_case(default_field) {
                            default_direction
                        } else {
                            SortDirection::Asc
                        };
                        (fallback, false)
                    }
                    Some(Value::String(s)) => (parse_direction(s, &field)?, true),
                    Some(_) => {
                        return Err(BffError::BadRequest(
                            "sort direction must be a string".into(),
                        ))
                    }
                };
                return Ok(SortState {
                    field,
                    direction,
                    direction_explicit,
                });
            }
            _ => {
                return Err(BffError::BadRequest(
                    "sort must be an object {field, direction} or a 'field:direction' string"
                        .into(),
                ))
            }
        }
    }

    // Optional convenience aliases when the canonical `sort` object is absent.
    let raw_field = payload.get("sort_field").or_else(|| payload.get("sort_by"));
    let raw_direction = payload
        .get("sort_direction")
        .or_else(|| payload.get("sort_dir"));
    if raw_field.is_none() && raw_direction.is_none() {
        return Ok(SortState {
            field: default_field.to_string(),
            direction: default_direction,
            direction_explicit: false,
        });
    }
    let field = match raw_field {
        None | Some(Value::Null) => default_field.to_string(),
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        Some(Value::String(_)) => {
            return Err(BffError::BadRequest("sort_field must not be empty".into()))
        }
        Some(_) => return Err(BffError::BadRequest("sort_field must be a string".into())),
    };
    let (direction, direction_explicit) = match raw_direction {
        None | Some(Value::Null) => {
            let fallback = if field.eq_ignore_ascii_case(default_field) {
                default_direction
            } else {
                SortDirection::Asc
            };
            (fallback, false)
        }
        Some(Value::String(s)) => (parse_direction(s, &field)?, true),
        Some(_) => {
            return Err(BffError::BadRequest(
                "sort_direction must be a string".into(),
            ))
        }
    };
    Ok(SortState {
        field,
        direction,
        direction_explicit,
    })
}

/// Parse the `filters` map, rejecting non-object/non-string shapes. Empty
/// values are retained here so each handler can apply its canonical
/// "empty/all means cleared" normalization with field-specific rules.
pub(crate) fn parse_filters(payload: &Value) -> Result<BTreeMap<String, String>, BffError> {
    match payload.get("filters") {
        None | Some(Value::Null) => Ok(BTreeMap::new()),
        Some(Value::Object(map)) => {
            let mut out = BTreeMap::new();
            for (key, value) in map {
                let value = value.as_str().ok_or_else(|| {
                    BffError::BadRequest(format!("filter '{key}' must be a string value"))
                })?;
                if key.trim().is_empty() {
                    return Err(BffError::BadRequest("filter keys must not be empty".into()));
                }
                out.insert(key.trim().to_string(), value.to_string());
            }
            Ok(out)
        }
        Some(_) => Err(BffError::BadRequest(
            "filters must be an object of string values".into(),
        )),
    }
}

/// Normalize a free-text search filter (trim only; empty clears).
pub(crate) fn normalize_query_filter(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Normalize an enumerated/token filter: trim, lowercase, and treat empty or
/// `all` as "cleared" (None).
pub(crate) fn normalize_token_filter(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
        None
    } else {
        Some(trimmed.to_ascii_lowercase())
    }
}

/// Build a literal contains-LIKE pattern with `!` as the escape character.
/// Filter values are later bound into SQL, never interpolated.
pub(crate) fn contains_like_pattern(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('%');
    for ch in raw.chars() {
        if matches!(ch, '!' | '%' | '_') {
            out.push('!');
        }
        out.push(ch);
    }
    out.push('%');
    out
}

/// Build a bound, case-insensitive contains clause over `columns` (fixed SQL
/// expressions) and append the bind values to `bindings`.
pub(crate) fn push_contains_filter(
    columns: &[&str],
    value: &str,
    bindings: &mut Vec<String>,
) -> String {
    let pattern = contains_like_pattern(&value.to_ascii_lowercase());
    let mut parts = Vec::with_capacity(columns.len());
    for column in columns {
        bindings.push(pattern.clone());
        parts.push(format!("LOWER(COALESCE({column}, '')) LIKE ? ESCAPE '!'"));
    }
    format!("({})", parts.join(" OR "))
}

/// Build a deterministic ORDER BY clause: nullable sort keys sort last in
/// both directions, and the primary key tie-breaker is always appended.
pub(crate) fn order_by_clause(
    expression: &str,
    direction: SortDirection,
    nullable: bool,
    tie_breaker: &str,
) -> String {
    let mut sql = String::new();
    if nullable {
        sql.push_str(&format!(
            "CASE WHEN {expression} IS NULL THEN 1 ELSE 0 END ASC, "
        ));
    }
    sql.push_str(&format!("{expression} {}", direction.as_str()));
    sql.push_str(&format!(", {tie_breaker} ASC"));
    sql
}

/// The caller's ownership/authorization cache scope.
///
/// VM/node/task list visibility is fleet-wide for every authenticated viewer
/// today (mutations remain owner-gated), so the data scope is not narrowed by
/// row owner. The cache identity still includes the full authenticated
/// identity and role so one user's cached page can never be reused for
/// another user or authorization tier, and so a future owner-scoping change
/// cannot accidentally reuse old entries.
pub(crate) fn caller_ownership_scope(claims: &Claims) -> String {
    format!("role={};sub={}", claims.role, claims.sub)
}

/// Build the complete list cache key: endpoint prefix, caller ownership scope,
/// paging, canonical sort, and all normalized applied filters.
pub(crate) fn list_cache_key(
    prefix: &str,
    claims: &Claims,
    page: &ListPage,
    sort: &SortState,
    filters: &BTreeMap<String, String>,
) -> String {
    #[derive(Serialize)]
    struct CacheIdentity<'a> {
        scope: String,
        page: u32,
        page_size: u32,
        sort_field: &'a str,
        sort_direction: &'a str,
        filters: &'a BTreeMap<String, String>,
    }
    let identity = CacheIdentity {
        scope: caller_ownership_scope(claims),
        page: page.page,
        page_size: page.page_size,
        sort_field: &sort.field,
        sort_direction: sort.direction.as_str(),
        filters,
    };
    match serde_json::to_string(&identity) {
        Ok(encoded) => format!("{prefix}{encoded}"),
        Err(error) => {
            // Serialization of strings/maps cannot fail in practice; keep the
            // key deterministic and still caller/query specific if it ever
            // does.
            tracing::warn!(%error, "failed to serialize list cache identity");
            format!(
                "{prefix}scope={};page={};page_size={};sort={}:{};filters={:?}",
                caller_ownership_scope(claims),
                page.page,
                page.page_size,
                sort.field,
                sort.direction.as_str(),
                filters
            )
        }
    }
}
