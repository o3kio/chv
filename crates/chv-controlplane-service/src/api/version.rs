//! Unauthenticated build identity probe (#856).
//!
//! This is discovery, not negotiation: it returns the build the control
//! plane is running so a client can warn about (or refuse) build skew. It
//! exposes no tenant data and has no mutation surface; disclosing the
//! version and commit is intentional, because a client that cannot name
//! both builds cannot diagnose skew.

use axum::{http::header, response::IntoResponse, Extension, Json};
use chv_common::build_info::BuildInfo;

pub async fn get_version(Extension(info): Extension<BuildInfo>) -> impl IntoResponse {
    // Never let an intermediary serve a stale identity: a proxy cache must
    // not hide an in-place upgrade from the skew check.
    ([(header::CACHE_CONTROL, "no-store")], Json(info))
}
