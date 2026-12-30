use crate::api::{
    auth, bootstrap, health, leases, migrations, nodes, operations, storage_exports, stub, version,
};
use crate::convergence_metrics::SharedConvergenceMetrics;
use axum::{
    extract::Request,
    http::{header, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Json, Response},
    routing::{delete, get, post},
    Extension, Router,
};
use chv_webui_bff::AppState;
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use tower_http::services::{ServeDir, ServeFile};

/// Shared CSP directives. The `script-src` directive deliberately carries no
/// `'unsafe-inline'`; the Web UI shell gets per-build SHA-256 hashes appended
/// by [`content_security_policy`] (issue #1345).
const CSP_DEFAULT_SRC: &str = "default-src 'self'";
const CSP_SCRIPT_SRC_SELF: &str = "script-src 'self'";
const CSP_STYLE_SRC: &str = "style-src 'self' 'unsafe-inline'";
const CSP_IMG_SRC: &str = "img-src 'self' data:";
const CSP_CONNECT_SRC: &str = "connect-src 'self'";
const CSP_FRAME_ANCESTORS: &str = "frame-ancestors 'none'";

fn base_csp() -> String {
    [
        CSP_DEFAULT_SRC,
        CSP_SCRIPT_SRC_SELF,
        CSP_STYLE_SRC,
        CSP_IMG_SRC,
        CSP_CONNECT_SRC,
        CSP_FRAME_ANCESTORS,
    ]
    .join("; ")
}

/// Response extension carrying the CSP hashes for the served Web UI shell.
/// Only responses that serve the HTML shell get it, so API and health
/// responses keep the base CSP unchanged.
#[derive(Clone)]
struct WebUiScriptHashes(Vec<String>);

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn sha256_csp_hash(content: &str) -> String {
    let digest = Sha256::digest(content.as_bytes());
    format!("sha256-{}", base64_encode(digest.as_slice()))
}

fn find_ascii_case_insensitive(haystack: &str, from: usize, needle: &str) -> Option<usize> {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() || from >= haystack.len() || haystack.len() - from < needle.len() {
        return None;
    }
    (from..=haystack.len() - needle.len())
        .find(|&index| haystack[index..index + needle.len()].eq_ignore_ascii_case(needle))
}

fn find_comment_end(html: &str, from: usize) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut i = from;
    while i + 1 < bytes.len() {
        if bytes[i] == b'-' && bytes[i + 1] == b'-' {
            if bytes.get(i + 2) == Some(&b'>') {
                return Some(i + 3);
            }
            if bytes.get(i + 2) == Some(&b'!') && bytes.get(i + 3) == Some(&b'>') {
                return Some(i + 4);
            }
        }
        i += 1;
    }
    None
}

/// Parse a start tag from just after its tag name. Returns the index after the
/// closing `>` plus whether a `src` attribute was present. Handles quoted and
/// unquoted attribute values (including `>` inside quotes and quotes inside
/// unquoted values).
fn parse_start_tag(html: &str, name_end: usize) -> Option<(usize, bool)> {
    let bytes = html.as_bytes();
    let mut i = name_end;
    let mut has_src = false;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        match bytes[i] {
            b'>' => return Some((i + 1, has_src)),
            b'/' => {
                i += 1;
                continue;
            }
            _ => {}
        }
        let attr_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
            && bytes[i] != b'>'
        {
            i += 1;
        }
        if i == attr_start {
            // Defensive progress for malformed stray characters.
            i += 1;
            continue;
        }
        if bytes[attr_start..i].eq_ignore_ascii_case(b"src") {
            has_src = true;
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let &first = bytes.get(i)?;
            if first == b'"' || first == b'\'' {
                i += 1;
                while i < bytes.len() && bytes[i] != first {
                    i += 1;
                }
                if i >= bytes.len() {
                    return None;
                }
                i += 1;
            } else {
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
            }
        }
    }
    None
}

/// Find an element's closing tag case-insensitively. Returns the start of the
/// closing tag and the index just after its `>`.
fn find_end_tag(html: &str, from: usize, tag_name: &str) -> Option<(usize, usize)> {
    let needle = format!("</{tag_name}");
    let bytes = html.as_bytes();
    let mut search = from;
    while let Some(close) = find_ascii_case_insensitive(html, search, &needle) {
        let after_name = close + needle.len();
        match bytes.get(after_name) {
            Some(byte) if byte.is_ascii_whitespace() || *byte == b'>' || *byte == b'/' => {
                let end = bytes[close..]
                    .iter()
                    .position(|&byte| byte == b'>')
                    .map(|offset| close + offset + 1)?;
                return Some((close, end));
            }
            Some(_) => search = after_name,
            None => return None,
        }
    }
    None
}

fn is_raw_text_or_rcdata_element(tag_name: &str) -> bool {
    const ELEMENTS: &[&str] = &[
        "style", "xmp", "iframe", "noembed", "noframes", "textarea", "title",
    ];
    ELEMENTS
        .iter()
        .any(|element| tag_name.eq_ignore_ascii_case(element))
}

/// Extract CSP hashes for every inline `<script>` in an HTML document.
///
/// External scripts (`src` attribute) are skipped; tag attributes (such as
/// `type="module"`) are ignored and only the exact text content is hashed.
/// Comments, declarations, closing tags, raw-text/RCDATA elements (`style`,
/// `textarea`, `title`, …), and quoted start-tag attributes are skipped so
/// markup inside them is not mistaken for a script. Malformed markup fails
/// closed: an unterminated script/comment/attribute stops hash extraction
/// because HTML tokenizers treat the remainder as that construct's content,
/// not as later markup.
fn inline_script_hashes(html: &str) -> Vec<String> {
    let bytes = html.as_bytes();
    let mut hashes = Vec::new();
    let mut pos = 0;

    while pos < bytes.len() {
        let Some(lt) = bytes[pos..]
            .iter()
            .position(|&byte| byte == b'<')
            .map(|offset| pos + offset)
        else {
            break;
        };

        if bytes[lt..].starts_with(b"<!--") {
            let comment_start = lt + 4;
            // HTML5 abrupt comment closings (`<!-->` and `<!--->`).
            if bytes.get(comment_start) == Some(&b'>') {
                pos = comment_start + 1;
                continue;
            }
            if bytes.get(comment_start) == Some(&b'-')
                && bytes.get(comment_start + 1) == Some(&b'>')
            {
                pos = comment_start + 2;
                continue;
            }
            match find_comment_end(html, comment_start) {
                Some(end) => {
                    pos = end;
                    continue;
                }
                None => break,
            }
        }

        // Declarations (<!DOCTYPE …>) and processing instructions.
        if lt + 1 < bytes.len() && matches!(bytes[lt + 1], b'!' | b'?') {
            match bytes[lt + 2..].iter().position(|&byte| byte == b'>') {
                Some(offset) => {
                    pos = lt + 2 + offset + 1;
                    continue;
                }
                None => break,
            }
        }

        // Closing tags are not script elements.
        if bytes.get(lt + 1) == Some(&b'/') {
            match bytes[lt + 2..].iter().position(|&byte| byte == b'>') {
                Some(offset) => {
                    pos = lt + 2 + offset + 1;
                    continue;
                }
                None => break,
            }
        }

        if !bytes.get(lt + 1).is_some_and(u8::is_ascii_alphabetic) {
            pos = lt + 1;
            continue;
        }
        let name_start = lt + 1;
        let mut name_end = name_start;
        while name_end < bytes.len()
            && !bytes[name_end].is_ascii_whitespace()
            && bytes[name_end] != b'/'
            && bytes[name_end] != b'>'
        {
            name_end += 1;
        }
        let tag_name = &html[name_start..name_end];
        let Some((tag_end, has_src)) = parse_start_tag(html, name_end) else {
            break;
        };

        if tag_name.eq_ignore_ascii_case("script") {
            let Some((content_end, close_tag_end)) = find_end_tag(html, tag_end, "script") else {
                break;
            };
            if !has_src && content_end > tag_end {
                // HTML parsing normalizes CRLF/CR line endings to LF before
                // the script text reaches CSP hash checking.
                let content = html[tag_end..content_end]
                    .replace("\r\n", "\n")
                    .replace('\r', "\n");
                let hash = sha256_csp_hash(&content);
                if !hashes.contains(&hash) {
                    hashes.push(hash);
                }
            }
            pos = close_tag_end;
        } else if tag_name.eq_ignore_ascii_case("plaintext") {
            break;
        } else if is_raw_text_or_rcdata_element(tag_name) {
            let Some((_, close_tag_end)) = find_end_tag(html, tag_end, tag_name) else {
                break;
            };
            pos = close_tag_end;
        } else {
            pos = tag_end;
        }
    }

    hashes
}

fn content_security_policy(script_hashes: &[String]) -> String {
    if script_hashes.is_empty() {
        return base_csp();
    }
    let mut script_src = String::from(CSP_SCRIPT_SRC_SELF);
    for hash in script_hashes {
        script_src.push_str(" '");
        script_src.push_str(hash);
        script_src.push('\'');
    }
    [
        CSP_DEFAULT_SRC,
        script_src.as_str(),
        CSP_STYLE_SRC,
        CSP_IMG_SRC,
        CSP_CONNECT_SRC,
        CSP_FRAME_ANCESTORS,
    ]
    .join("; ")
}

async fn not_found_handler() -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({
            "error": {
                "code": "NOT_IMPLEMENTED",
                "message": "This endpoint is not implemented in the current control plane build.",
                "retryable": false,
                "hint": "Use the BFF-backed /v1 routes for supported UI workflows."
            }
        })),
    )
}

/// Marker placed on requests by the TLS-aware router so
/// [`security_headers`] can emit HSTS only when the listener serves HTTPS.
#[derive(Clone, Copy)]
struct TlsEnabled(bool);

async fn security_headers(req: Request, next: Next) -> impl IntoResponse {
    let hsts_enabled = req
        .extensions()
        .get::<TlsEnabled>()
        .map(|tls| tls.0)
        .unwrap_or(false);
    let mut response = next.run(req).await;
    let script_hashes = response
        .extensions()
        .get::<WebUiScriptHashes>()
        .map(|hashes| hashes.0.clone())
        .unwrap_or_default();
    let csp = content_security_policy(&script_hashes);
    let headers = response.headers_mut();
    let csp_value = header::HeaderValue::from_str(&csp).unwrap_or_else(|_| {
        header::HeaderValue::from_str(&base_csp())
            .unwrap_or_else(|_| header::HeaderValue::from_static(CSP_DEFAULT_SRC))
    });
    headers.insert(
        header::HeaderName::from_static("content-security-policy"),
        csp_value,
    );
    headers.insert(
        header::HeaderName::from_static("x-content-type-options"),
        header::HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::HeaderName::from_static("x-frame-options"),
        header::HeaderValue::from_static("DENY"),
    );
    headers.insert(
        header::HeaderName::from_static("referrer-policy"),
        header::HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    if hsts_enabled {
        headers.insert(
            header::HeaderName::from_static("strict-transport-security"),
            header::HeaderValue::from_static("max-age=31536000"),
        );
    }
    response
}

// ---------------------------------------------------------------------------
// Static Web UI serving (issue #447 — decision D3 target,
// docs/DEPLOYMENT-ARCHITECTURE.md §8 D3)
// ---------------------------------------------------------------------------

/// `Cache-Control` for `index.html` — mirrors the interim nginx posture
/// (`location = /index.html` in `scripts/install.sh`'s install_nginx and
/// `packaging/nginx/chv-example.conf`): the UI shell must never be
/// cached, or an upgrade serves a stale shell that references deleted
/// hashed assets.
const WEBUI_INDEX_CACHE_CONTROL: &str = "no-cache, no-store, must-revalidate";

/// `Cache-Control` for SvelteKit's content-hashed assets — mirrors the
/// interim `location /_app/immutable/` block: the hash in the filename
/// changes with the content, so the response is permanently cacheable.
const WEBUI_IMMUTABLE_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";

/// Prefix of SvelteKit's immutable (content-hashed) asset tree.
const WEBUI_IMMUTABLE_PREFIX: &str = "/_app/immutable/";

/// Reserved API prefixes that keep the JSON 404 fallback even when the
/// Web UI is served (`[webui] enabled = true`): an unmatched path under
/// one of these is an API miss and must stay machine-readable JSON
/// (the `NOT_IMPLEMENTED` shape API consumers already parse), never the
/// SPA's `index.html`. The list is issue #447's, verbatim: `/v1`,
/// `/api`, `/admin`, `/health*`, `/ready`, `/internal`, `/metrics`.
/// `/health*` is a glob on the first segment (`/health`, `/health/deep`,
/// `/healthz`, …); the others match the whole first segment.
fn is_reserved_path(path: &str) -> bool {
    let first_segment = path.trim_start_matches('/').split('/').next().unwrap_or("");
    first_segment == "v1"
        || first_segment == "api"
        || first_segment == "admin"
        || first_segment == "ready"
        || first_segment == "internal"
        || first_segment == "metrics"
        || first_segment.starts_with("health")
}

fn apply_cache_control(response: &mut Response, value: &'static str) {
    if let Ok(header_value) = value.parse() {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, header_value);
    }
}

fn percent_decode_path(path: &str) -> String {
    fn hex_value(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2])) {
                out.push((high << 4) | low);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn response_is_html(response: &Response) -> bool {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/html"))
        })
}

/// A `304 Not Modified` response intentionally carries no `Content-Type`, so
/// infer whether the conditional request resolved to an HTML document from
/// the decoded request path: a directory index (`/` or a trailing slash) or
/// a `.html`/`.htm` file. Non-HTML asset 304s (scripts, stylesheets, images,
/// etc.) never match and keep the base CSP.
fn not_modified_path_may_be_html(decoded_path: &str) -> bool {
    let path = decoded_path.to_ascii_lowercase();
    path == "/" || path.ends_with('/') || path.ends_with(".html") || path.ends_with(".htm")
}

/// The static-asset fallback state (issue #447). `ServeDir` from disk,
/// deliberately NOT rust-embed: `ui/build/` is gitignored, so embedding
/// would require a build-time artifact the source tree does not carry
/// (the D3 ruling in docs/DEPLOYMENT-ARCHITECTURE.md §8).
///
/// CSP script hashes are snapshotted once from `index.html` when the router
/// is built (no per-request file read or second read racing ServeDir). The
/// installed UI tree is therefore treated as immutable until the control
/// plane restarts; replacing it on disk requires a restart to pick up new
/// asset filenames and inline-script hashes.
#[derive(Clone)]
struct WebUiFallback {
    serve_dir: ServeDir,
    index_file: ServeFile,
    script_hashes: Vec<String>,
}

/// Prefix-guarded static fallback for non-reserved paths (issue #447).
///
/// Mirrors the interim nginx posture (`try_files $uri $uri/ /index.html`
/// plus the two `Cache-Control` locations):
///
/// - `ServeDir` serves the file at `$uri`, and the directory index
///   (`$uri/` → `index.html`) for directory paths;
/// - a 404 falls back to `index.html` (the SPA leg) — the served file
///   is `index.html`, so it gets `index.html`'s no-cache header (nginx
///   re-matches `location = /index.html` on the try_files internal
///   redirect, same outcome);
/// - reserved prefixes keep the JSON 404.
///
/// Middleware posture: this handler sits on the router-level fallback,
/// OUTSIDE the BFF's and the admin routes' auth layers (the UI shell
/// must load before login) and outside the CSRF middleware — which is
/// a non-GET content-type gate on the matched API routes only, so GET
/// asset requests are unaffected either way. The router-level
/// `security_headers` layer wraps the fallback, so every served asset
/// carries the CSP/nosniff/DENY/referrer-policy set (pinned by test).
async fn webui_fallback(Extension(webui): Extension<WebUiFallback>, req: Request) -> Response {
    let path = req.uri().path().to_owned();
    if is_reserved_path(&path) {
        return not_found_handler().await.into_response();
    }
    let decoded_path = percent_decode_path(&path);
    let if_none_match = req.headers().get(header::IF_NONE_MATCH).cloned();
    let if_modified_since = req.headers().get(header::IF_MODIFIED_SINCE).cloned();

    // ServeDir handles `try_files $uri $uri/` (file, then directory
    // index); its error type is Infallible. Non-GET/HEAD methods get a
    // 405 from ServeDir itself (nginx parity: static files reject POST).
    let mut response = match webui.serve_dir.clone().oneshot(req).await {
        Ok(response) => response.into_response(),
        Err(never) => match never {},
    };

    let from_spa_fallback = response.status() == StatusCode::NOT_FOUND;
    if from_spa_fallback {
        // SPA fallback — the `/index.html` leg of try_files. Forward both
        // conditional request headers so a cached shell can still answer 304
        // and `ServeFile` keeps RFC precedence (`If-None-Match` before
        // `If-Modified-Since`).
        let mut index_builder = Request::builder().method(Method::GET).uri("/index.html");
        if let Some(value) = if_none_match {
            index_builder = index_builder.header(header::IF_NONE_MATCH, value);
        }
        if let Some(value) = if_modified_since {
            index_builder = index_builder.header(header::IF_MODIFIED_SINCE, value);
        }
        let index_request = match index_builder.body(axum::body::Body::empty()) {
            Ok(request) => request,
            Err(_) => return not_found_handler().await.into_response(),
        };
        response = match webui.index_file.clone().oneshot(index_request).await {
            Ok(response) => response.into_response(),
            Err(never) => match never {},
        };
    }

    let is_successful_html = response.status().is_success() && response_is_html(&response);
    let is_not_modified_html = response.status() == StatusCode::NOT_MODIFIED
        && (from_spa_fallback || not_modified_path_may_be_html(&decoded_path));
    let serves_html_shell = is_successful_html || is_not_modified_html;
    // nginx parity: only the shell (`/` directory index, a direct
    // `/index.html`, percent-encoded equivalents, nested directory indexes,
    // and any HTML shell served through the fallback) and the immutable asset
    // tree carry Cache-Control; every other asset gets none (the edge may add
    // its own). Conditional 304 shell responses keep the same posture.
    let serves_shell = from_spa_fallback
        || decoded_path == "/"
        || decoded_path == "/index.html"
        || serves_html_shell;
    if serves_shell {
        apply_cache_control(&mut response, WEBUI_INDEX_CACHE_CONTROL);
    } else if path.starts_with(WEBUI_IMMUTABLE_PREFIX) {
        apply_cache_control(&mut response, WEBUI_IMMUTABLE_CACHE_CONTROL);
    }

    // Key the CSP hashes off the actual served response, not raw URI
    // matching: this covers `/`, `/index.html`, percent-encoded index paths
    // (for example `/index%2Ehtml`), nested directory-index resolution, the
    // SPA fallback, and conditional 304 responses for HTML routes. The
    // SvelteKit build has a single HTML entry shell.
    if serves_html_shell {
        response
            .extensions_mut()
            .insert(WebUiScriptHashes(webui.script_hashes.clone()));
    }
    response
}

pub fn admin_router(
    bff_state: AppState,
    convergence_metrics: SharedConvergenceMetrics,
    webui: chv_config::WebUiConfig,
) -> Router {
    admin_router_with_guest_agents(
        bff_state,
        convergence_metrics,
        webui,
        None,
        None,
        chv_common::build_info::BuildInfo::unknown(),
    )
}

/// The full admin router, optionally including the guest monitoring
/// agent surfaces (ADR-026, G3):
/// - `agent_browser`: the browser-authenticated pair (viewer-tier
///   inventory + operator-tier lifecycle actions), role-gated with the
///   same middlewares as their BFF siblings and CSRF-protected like
///   every other JSON-mutating browser route;
/// - `agent_ingest`: the certificate-authenticated guest transport
///   (NO session auth — mounted only when the listener serves TLS;
///   its identity is the TLS client credential plus the registry
///   binding).
pub fn admin_router_with_guest_agents(
    bff_state: AppState,
    convergence_metrics: SharedConvergenceMetrics,
    webui: chv_config::WebUiConfig,
    agent_browser: Option<(Router<AppState>, Router<AppState>)>,
    agent_ingest: Option<Router<AppState>>,
    build_info: chv_common::build_info::BuildInfo,
) -> Router {
    admin_router_with_guest_agents_and_tls(
        bff_state,
        convergence_metrics,
        webui,
        agent_browser,
        agent_ingest,
        build_info,
        false,
    )
}

/// TLS-aware variant of [`admin_router_with_guest_agents`]. When
/// `tls_enabled` is true (the listener is serving HTTPS via `[http_tls]`)
/// every response also carries `Strict-Transport-Security`. The
/// plaintext/default router emits no HSTS header.
pub fn admin_router_with_guest_agents_and_tls(
    bff_state: AppState,
    convergence_metrics: SharedConvergenceMetrics,
    webui: chv_config::WebUiConfig,
    agent_browser: Option<(Router<AppState>, Router<AppState>)>,
    agent_ingest: Option<Router<AppState>>,
    build_info: chv_common::build_info::BuildInfo,
    tls_enabled: bool,
) -> Router {
    admin_router_with_invitations_and_tls(
        bff_state,
        convergence_metrics,
        webui,
        agent_browser,
        agent_ingest,
        None,
        build_info,
        tls_enabled,
    )
}

/// Full admin router variant that also mounts the online node-enrollment
/// browser routes (`#1350`): a viewer-tier pair (capabilities/status) and an
/// admin-tier pair (create/cancel invitation). Both carry the same CSRF,
/// role-floor, and `no-store` layers as the BFF surface.
#[allow(clippy::too_many_arguments)] // one argument per mountable surface; callers are assembly points
pub fn admin_router_with_invitations_and_tls(
    bff_state: AppState,
    convergence_metrics: SharedConvergenceMetrics,
    webui: chv_config::WebUiConfig,
    agent_browser: Option<(Router<AppState>, Router<AppState>)>,
    agent_ingest: Option<Router<AppState>>,
    node_enrollment_browser: Option<(Router<AppState>, Router<AppState>)>,
    build_info: chv_common::build_info::BuildInfo,
    tls_enabled: bool,
) -> Router {
    // The BFF's /v1 surface WITHOUT its own audit/metrics/correlation
    // wrappers: this router applies them at the very end so they wrap
    // every route below AND the fallback — the extra privileged
    // surfaces (admin, legacy /api/v1, /internal, guest-agent browser
    // routes) and unmatched non-safe paths included — exactly once
    // (#658 review H1/H2).
    let bff_router = chv_webui_bff::bff_router_unaudited(bff_state.clone());

    // Legacy cookie-authenticated backup routes. Mounted on the outer
    // router (not the BFF's /v1 surface) for the stage-1 UI, they accept
    // the `chv_session` session cookie as a credential — so they get the
    // same CSRF middleware the BFF surface runs: non-GET requests must
    // carry an un-forgeable request shape — `Content-Type:
    // application/json`, or (multipart routes, #496) a non-empty
    // `x-csrf-token` header — neither of which cross-site HTML forms
    // can produce (review finding: these routes previously had no CSRF
    // protection at all).
    // Backup/restore is HARD-FENCED (#654): every legacy route answers 501
    // (`NOT_IMPLEMENTED`) instead of queuing work no engine can execute.
    // Authentication runs first (401), then CSRF (415 for a form-native POST),
    // then the fence (501).
    let legacy_backup_routes = Router::new()
        .route(
            "/api/v1/backup-jobs",
            get(chv_webui_bff::handlers::backups::backup_fence)
                .post(chv_webui_bff::handlers::backups::backup_fence),
        )
        .route(
            "/api/v1/backup-jobs/:job_id",
            delete(chv_webui_bff::handlers::backups::backup_fence),
        )
        .route(
            "/api/v1/backup-jobs/:job_id/run",
            post(chv_webui_bff::handlers::backups::backup_fence),
        )
        .route(
            "/api/v1/backup-jobs/:job_id/toggle",
            post(chv_webui_bff::handlers::backups::backup_fence),
        )
        .route(
            "/api/v1/backup-history",
            get(chv_webui_bff::handlers::backups::backup_fence),
        )
        .route(
            "/api/v1/vms/:vm_id/backups",
            get(chv_webui_bff::handlers::backups::backup_fence),
        )
        .layer(middleware::from_fn(
            chv_webui_bff::csrf_middleware::csrf_protection,
        ))
        // Authentication must run before the fence: the fence replaced
        // handlers that each extracted `BearerToken`, and returning 501 to an
        // anonymous caller would both leak the surface and regress the
        // pre-fence 401 contract. `viewer` is the pre-fence floor (any
        // authenticated session).
        .layer(middleware::from_fn_with_state(
            bff_state.clone(),
            chv_webui_bff::auth::viewer_middleware,
        ));

    let admin_routes = Router::new()
        .route("/admin/nodes", get(nodes::list_nodes))
        // `:id`, not `{id}`: axum 0.7's matchit (0.7.3) has no brace
        // path-param syntax — a `{id}` spelling registers a LITERAL
        // segment, so the route can never match any request and every
        // real id falls through to the CP's NOT_IMPLEMENTED fallback
        // (a 404 indistinguishable from a missing id). Found while
        // repointing `chvctl migrate cancel` (#372 DP4, review round);
        // the sibling `/admin/nodes/{id}` and `/admin/operations/{id}`
        // carried the identical latent bug and are fixed the same way.
        // Path contracts, admin tier, and handlers are unchanged —
        // this only makes the routes resolvable.
        .route("/admin/nodes/:id", get(nodes::get_node))
        .route("/admin/operations", get(operations::list_operations))
        .route("/admin/operations/:id", get(operations::get_operation))
        // E07 operator reconciliation: the ONLY way to clear a
        // suspect/fenced lease row. Admin-only, explicit confirmation,
        // holder+epoch precondition, durable evidence.
        .route(
            "/admin/volumes/:id/lease/force-release",
            post(leases::force_release_volume_lease),
        )
        .route(
            // Same `{id}` → `:id` fix as the siblings above (see the
            // comment there); verified by the #372 PR 4 contract row.
            "/admin/migrations/:id/cancel",
            post(migrations::cancel_migration),
        )
        // E07: portable NFS export registry. Admin-owned stable identity;
        // per-node mount paths remain inventory observations.
        .route(
            "/admin/storage/exports",
            get(storage_exports::list_exports).post(storage_exports::create_export),
        )
        .route(
            "/admin/storage/exports/:export_id",
            get(storage_exports::get_export)
                .put(storage_exports::replace_export)
                .patch(storage_exports::replace_export)
                .delete(storage_exports::delete_export),
        )
        .route("/metrics", get(health::metrics_handler))
        .route("/api/v1/install/status", get(stub::get_install_status_stub))
        .route(
            "/api/v1/install/bootstrap",
            post(stub::bootstrap_install_stub),
        )
        .route("/api/v1/install/repair", post(stub::repair_install_stub))
        .layer(middleware::from_fn_with_state(
            bff_state.clone(),
            chv_webui_bff::auth::admin_middleware,
        ));

    // Unauthenticated build identity probe (#856). The route lives on the
    // legacy `/api/v1` mount used by chvctl's bearer-token auth, NOT under
    // the authenticated `/v1` BFF surface: a client must be able to learn
    // the server build before it holds a credential.
    let version_routes = Router::new()
        .route("/api/v1/version", get(version::get_version))
        .layer(Extension(build_info));

    let router = Router::new()
        .merge(bff_router)
        // Health (unauthenticated — needed for load balancer probes)
        .route("/health", get(health::health_handler))
        .route("/health/deep", get(health::deep_health_handler))
        .route("/health/convergence", get(health::convergence_handler))
        .route("/ready", get(health::ready_handler))
        // Internal management (unauthenticated — protected by localhost-only check in handler)
        .route(
            "/internal/bootstrap-token",
            post(bootstrap::seed_bootstrap_token),
        )
        // Compute-node one-liner installer artifacts (public, read-only; the
        // script and its checksum contain no cluster state or secrets).
        .route(
            "/install-node.sh",
            get(crate::api::node_enrollment::install_node_script),
        )
        .route(
            "/install-node.sh.sha256",
            get(crate::api::node_enrollment::install_node_checksum),
        )
        // Admin-protected routes
        .merge(admin_routes)
        // Auth routes
        .route("/api/v1/auth/login", post(auth::login_handler))
        .route("/api/v1/auth/me", get(auth::me_handler))
        .route("/api/v1/auth/logout", post(auth::logout_handler))
        // Build identity discovery, unauthenticated by design (#856).
        .merge(version_routes)
        // Resource list stubs (return empty arrays so the UI renders empty states)
        .route("/api/v1/nodes", get(stub::list_nodes_stub))
        .route("/api/v1/vms", get(stub::list_vms_stub))
        .route("/api/v1/networks", get(stub::list_networks_stub))
        .route("/api/v1/operations", get(stub::list_operations_stub))
        .route("/api/v1/events", get(stub::list_events_stub))
        .route("/api/v1/images", get(stub::list_images_stub))
        .route("/api/v1/vm-templates", get(stub::list_vm_templates_stub))
        .route(
            "/api/v1/cloud-init-templates",
            get(stub::list_cloud_init_templates_stub),
        )
        .merge(legacy_backup_routes)
        .route("/api/v1/quotas", get(stub::list_quotas_stub))
        .route("/api/v1/usage", get(stub::get_usage_stub));

    // Guest monitoring agent surfaces (G3). The browser-tier routes
    // carry the same role + CSRF middlewares as their BFF siblings;
    // the agent-authenticated transport deliberately carries none
    // (TLS client credential + registry binding is its only
    // identity).
    let router = match agent_browser {
        Some((viewer, operator)) => router
            .merge(
                viewer
                    .layer(middleware::from_fn(
                        chv_webui_bff::csrf_middleware::csrf_protection,
                    ))
                    .layer(middleware::from_fn_with_state(
                        bff_state.clone(),
                        chv_webui_bff::auth::viewer_middleware,
                    )),
            )
            .merge(
                operator
                    .layer(middleware::from_fn(
                        chv_webui_bff::csrf_middleware::csrf_protection,
                    ))
                    .layer(middleware::from_fn_with_state(
                        bff_state.clone(),
                        chv_webui_bff::auth::operator_middleware,
                    )),
            ),
        None => router,
    };
    let router = match node_enrollment_browser {
        Some((viewer, admin)) => router
            .merge(
                viewer
                    .layer(middleware::from_fn(
                        chv_webui_bff::csrf_middleware::csrf_protection,
                    ))
                    .layer(middleware::from_fn_with_state(
                        bff_state.clone(),
                        chv_webui_bff::auth::viewer_middleware,
                    ))
                    .layer(middleware::from_fn(
                        crate::api::node_enrollment::no_store_headers,
                    )),
            )
            .merge(
                admin
                    .layer(middleware::from_fn(
                        chv_webui_bff::csrf_middleware::csrf_protection,
                    ))
                    .layer(middleware::from_fn_with_state(
                        bff_state.clone(),
                        chv_webui_bff::auth::admin_middleware,
                    ))
                    .layer(middleware::from_fn(
                        crate::api::node_enrollment::no_store_headers,
                    )),
            ),
        None => router,
    };
    let router = match agent_ingest {
        Some(ingest) => router.merge(ingest),
        None => router,
    };

    // Fallback (issue #447): with `[webui] enabled = true` the JSON 404
    // is replaced — for NON-reserved prefixes only — by the static UI
    // fallback (ServeDir + SPA index.html + cache headers, see
    // `webui_fallback`). Disabled (the fail-closed default) the router
    // is byte-identical to the pre-#447 fallback. The fallback is
    // registered BEFORE the layers below so `security_headers` (and the
    // Extension layers) wrap the served assets too.
    let router = if webui.enabled {
        tracing::info!(
            dir = %webui.dir.display(),
            "serving Web UI static assets ([webui] enabled)"
        );
        if !webui.dir.is_dir() {
            tracing::warn!(
                dir = %webui.dir.display(),
                "[webui] is enabled but the directory does not exist; \
                 every UI route will 404 until it is present \
                 (check the [webui] dir setting and the UI build/install)"
            );
        }
        let index_path = webui.dir.join("index.html");
        // Snapshot the shell's inline-script hashes once at router
        // construction (matching docs/DEPLOYMENT.md). Requests never re-read
        // `index.html`; a replaced UI tree requires a control-plane restart.
        let script_hashes = match std::fs::read_to_string(&index_path) {
            Ok(html) => {
                let hashes = inline_script_hashes(&html);
                if hashes.is_empty() {
                    tracing::warn!(
                        path = %index_path.display(),
                        "[webui] index.html contains no inline scripts; serving the base CSP"
                    );
                }
                hashes
            }
            Err(error) => {
                if webui.dir.is_dir() {
                    tracing::warn!(
                        path = %index_path.display(),
                        error = %error,
                        "[webui] failed to read index.html for CSP script hashes; \
                         serving the base CSP"
                    );
                }
                Vec::new()
            }
        };
        router
            .fallback(webui_fallback)
            .layer(Extension(WebUiFallback {
                serve_dir: ServeDir::new(&webui.dir),
                index_file: ServeFile::new(&index_path),
                script_hashes,
            }))
    } else {
        router.fallback(not_found_handler)
    };

    router
        .layer(Extension(convergence_metrics))
        // Audit wraps EVERY route and the fallback (registered above):
        // the BFF's /v1 surface, the guest-agent browser routes, the
        // CP admin routes, the legacy /api/v1 backup surface,
        // /internal, and unmatched non-safe paths all pass through the
        // same audit middleware, so no privileged mutation can bypass
        // the trail (#658 review H1/H2). bff_router_unaudited supplies
        // the /v1 routes without their own wrapper, so nothing is
        // audited twice.
        .layer(middleware::from_fn_with_state(
            bff_state.clone(),
            chv_webui_bff::audit::record_privileged_mutation,
        ))
        // Metrics sits outside the audit layer so the status it counts
        // is the final one on the wire — including the 500
        // AUDIT_LOG_WRITE_FAILED replacement (#658 review M3). It only
        // records API-shaped paths (see is_recorded_path), so the
        // static tree and health probes stay out of the label set.
        .layer(middleware::from_fn(
            chv_webui_bff::metrics_middleware::track_metrics,
        ))
        .layer(middleware::from_fn(security_headers))
        .layer(Extension(TlsEnabled(tls_enabled)))
        // Correlation outermost: the id is in request extensions by the
        // time the audit row is built, and every response (including
        // audit's 500 replacement) carries x-correlation-id.
        .layer(middleware::from_fn(
            chv_webui_bff::correlation_middleware::extract_correlation_id,
        ))
        .with_state(bff_state)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hashes(html: &str) -> Vec<String> {
        inline_script_hashes(html)
    }

    #[test]
    fn content_security_policy_uses_shared_directives() {
        assert_eq!(
            content_security_policy(&[]),
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'"
        );
        assert_eq!(
            content_security_policy(&["sha256-one".into(), "sha256-two".into()]),
            "default-src 'self'; script-src 'self' 'sha256-one' 'sha256-two'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'"
        );
    }

    #[test]
    fn inline_script_hashes_handles_multiple_scripts_and_duplicates() {
        let html =
            "<script>first</script><SCRIPT>second</SCRIPT><script>first</script><script></script>";
        assert_eq!(
            hashes(html),
            vec![sha256_csp_hash("first"), sha256_csp_hash("second")]
        );
    }

    #[test]
    fn inline_script_hashes_matches_realistic_sveltekit_bootstrap() {
        let script = "\n  {\n    __sveltekit_fixture = {\n      base: new URL(\".\", location).pathname.slice(0, -1),\n      env: {}\n    };\n    const element = document.currentScript.parentElement;\n    Promise.all([\n      import(\"/_app/immutable/entry/start.HASH1234.js\"),\n      import(\"/_app/immutable/entry/app.HASH1234.js\")\n    ]).then(([start, app]) => {\n      start.start({ app });\n    });\n  }\n";
        let html = format!(
            "<!doctype html>\n<html lang=\"en\">\n<head>\n<script>{script}</script>\n\
             <script type=\"module\" src=\"/_app/immutable/entry/start.HASH1234.js\"></script>\n\
             </head>\n<body>shell</body>\n</html>\n"
        );
        assert_eq!(hashes(&html), vec![sha256_csp_hash(script)]);
    }

    #[test]
    fn inline_script_hashes_normalizes_crlf_and_cr_line_endings() {
        let expected = vec![sha256_csp_hash("one\ntwo\nthree")];
        assert_eq!(hashes("<script>one\ntwo\nthree</script>"), expected);
        assert_eq!(hashes("<script>one\r\ntwo\r\nthree</script>"), expected);
        assert_eq!(hashes("<script>one\rtwo\rthree</script>"), expected);
        assert_eq!(
            hashes("<script>one\r\ntwo</script><script>one\ntwo</script>"),
            vec![sha256_csp_hash("one\ntwo")]
        );
    }

    #[test]
    fn inline_script_hashes_skips_comments_including_html5_closings() {
        for comment in [
            "<!-- <script>ignored</script> -->",
            "<!-- <script>ignored</script> --!>",
            "<!-->",
            "<!--->",
        ] {
            let html = format!("<script>first</script>{comment}<script>second</script>");
            assert_eq!(
                hashes(&html),
                vec![sha256_csp_hash("first"), sha256_csp_hash("second")],
                "comment form {comment:?}"
            );
        }
    }

    #[test]
    fn inline_script_hashes_ignores_markup_in_raw_text_and_attributes() {
        let html = "<script data-note=\"<!-- <script>attr-comment</script> -->\">first</script>\
                    <style>/* <script>style</script> */</style>\
                    <textarea><script>textarea</script></textarea>\
                    <title><script>title</script></title>\
                    <iframe><script>iframe</script></iframe>\
                    <script>second</script>";
        assert_eq!(
            hashes(html),
            vec![sha256_csp_hash("first"), sha256_csp_hash("second")]
        );
    }

    #[test]
    fn inline_script_hashes_handles_attributes_and_skips_external_src() {
        let html = "<SCRIPT TYPE='MODULE' DATA-NOTE=\"a>b\">upper</SCRIPT>\
                    <script src='/single.js'>not inline</script>\
                    <script type=\"module\" src=/unquoted.js>not inline either</script>\
                    <script type=module data-x=foo'bar>unquoted quote</script>";
        assert_eq!(
            hashes(html),
            vec![sha256_csp_hash("upper"), sha256_csp_hash("unquoted quote")]
        );
        assert!(hashes(
            "<script src=\"/a.js\">external</script><script src=/b.js>external2</script>"
        )
        .is_empty());
    }

    #[test]
    fn inline_script_hashes_fails_closed_on_unterminated_constructs() {
        // HTML tokenizers treat the remainder as script content / comment /
        // unterminated start-tag content, not as later markup.
        assert_eq!(
            hashes("<script>ok</script><script>unterminated"),
            vec![sha256_csp_hash("ok")]
        );
        assert_eq!(
            hashes("<script>ok</script><!-- unterminated <script>ignored</script>"),
            vec![sha256_csp_hash("ok")]
        );
        assert_eq!(
            hashes("<script>ok</script><script data-x=\"unterminated><script>ignored</script>"),
            vec![sha256_csp_hash("ok")]
        );
        assert_eq!(
            hashes("<script>ok</script><style><script>ignored</script>"),
            vec![sha256_csp_hash("ok")]
        );
    }
}
