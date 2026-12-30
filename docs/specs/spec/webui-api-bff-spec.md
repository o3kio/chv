# WebUI API / BFF Spec

> **Status:** Executive summary. The canonical source for this material is [ADR-044](../adr/044-webui-architecture-boundary.md). Update there first; this file is a quick orientation pointer only.

## Purpose
Provide browser-safe, session-aware, view-model-oriented APIs for the WebUI.

## Rules
- browser never calls internal node services directly
- browser never calls Cloud Hypervisor
- the backend-for-frontend (BFF) can aggregate control-plane data into UI-optimized responses
- mutations map to task-creating backend operations

## Endpoint groups
- session/auth
- overview dashboard
- nodes
- virtual machines
- volumes
- networks
- tasks
- events
- maintenance
- settings/access
- audit log (admin-only query/export; see [`component/audit-log.md`](../component/audit-log.md))

## Response style
- stable resource IDs
- explicit pagination metadata
- explicit filter metadata
- task references after every mutation
- human-readable state labels plus machine state fields

## Mutation response rule
Every mutation response must include:
- accepted/rejected state
- task id
- target resource id
- operator-visible summary
- next recommended refresh/stream path

## Streaming / live updates
MVP-1 options:
- polling first
- server-sent events later
- WebSocket optional later

Recommendation:
- polling first for simplicity
- SSE later for tasks/events if needed

## Online node enrollment BFF routes (#1350)

The add-host invitation and CLI join-token surfaces are HTTP-JSON BFF routes in
the control plane's Axum router. They are intentionally not added as unserved
RPCs to `proto/webui/webui-bff.proto`. All routes use the existing bearer
session, role middleware, CSRF protection for non-safe requests, and typed
`{code, message}` errors. Every response (success and error) carries
`Cache-Control: no-store, max-age=0`, `Pragma: no-cache`, and
`X-Content-Type-Options: nosniff`.

| Route | Role floor | Contract |
|---|---|---|
| `GET /v1/nodes/enrollment-capabilities` | viewer | `{schema_version, capabilities}`; capability reports availability/reason, topology, invitation/join-token TTL bounds, `max_uses`, public `control_plane_url`, and `ca_fingerprint_sha256`. No secrets. |
| `GET /v1/nodes/enrollment-invitations` | viewer | `{schema_version, invitations, capabilities}`; non-secret invitation metadata only. |
| `GET /v1/nodes/enrollment-invitations/:invitation_id` | viewer | `{schema_version, invitation}`; `404 NODE_ENROLLMENT_INVITATION_NOT_FOUND` when missing. |
| `POST /v1/nodes/enrollment-invitations` | admin | `{schema_version, invitation, bundle_filename, join_bundle}` (201). The one-time bundle is returned only in this response. Admin mutations also require `must_change_password=false`. |
| `POST /v1/nodes/enrollment-invitations/cancel` | admin | `{schema_version, invitation, changed}`; synchronous token revocation and bootstrap-serial retirement, `409 NODE_ENROLLMENT_ALREADY_CONSUMED` after consumption. |
| `POST /v1/nodes/join-tokens` | admin | `{schema_version, token, token_id, expires_at, max_uses, control_plane_url, ca_fingerprint_sha256, one_liner, join_token}` (201). `token` is shown once and never persisted in plaintext. |
| `GET /v1/nodes/join-tokens` | admin | `{schema_version, join_tokens}`; metadata only. |
| `POST /v1/nodes/join-tokens/revoke` | admin | `{schema_version, changed, join_token}`; future joins only. |

Role handling: non-admins receive `403 FORBIDDEN`; `must_change_password`
receives `403 PASSWORD_CHANGE_REQUIRED`; non-JSON POST receives
`415 CSRF_REJECTED`; admin mutations are limited to 30/minute per actor
(`429 NODE_ENROLLMENT_RATE_LIMITED`). Public one-liner installer assets are
served unauthenticated at `GET /install-node.sh` and
`GET /install-node.sh.sha256`; the one-liner verifies the CP TLS fingerprint
and artifact checksum before making host changes.

One-time secret rules: `join_bundle` contains the bootstrap private key and
one-time token plus public trust anchors, never `jwt.secret`, CA keys,
credential encryption keys, or token hashes. The WebUI downloads it directly
as a Blob, revokes the object URL immediately, warns that browser downloads
persist on disk, and clears bundle state on close/unmount/navigation/session
reset. It is never written to logs, audit rows, localStorage, sessionStorage,
toasts, or URLs. Invitation/status and token-list payloads never include the
secret. The one-liner prompts for the token and never embeds it in the command
line, URL, or logs.

Audit actions: `node.enrollment_invitation_create`,
`node.enrollment_invitation_cancel`, `node.join_token_create`, and
`node.join_token_revoke` (resources `node_enrollment_invitation` and
`node_join_token`). Adopted mutations write the audit outbox row in the same
transaction; denied/failed requests are audited without request bodies,
tokens, or key material. Invitation consumption is audited on the enrollment
commit path.
