//! Unauthenticated build identity probe (#856).
//!
//! This is discovery, not negotiation: it returns the build the control
//! plane is running so a client can warn about (or refuse) build skew. It
//! exposes no tenant data and has no mutation surface; disclosing the
//! version and commit is intentional, because a client that cannot name
//! both builds cannot diagnose skew.

use axum::{Extension, Json};
use chv_common::build_info::BuildInfo;

pub async fn get_version(Extension(info): Extension<BuildInfo>) -> Json<BuildInfo> {
    Json(info)
}
