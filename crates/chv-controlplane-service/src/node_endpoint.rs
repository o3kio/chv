//! The single agent-endpoint resolver (ADR-029 §5).
//!
//! Dispatch learns where a node's agent is only through
//! [`resolve_node_endpoint`]. It reads the persisted advertisement, applies the
//! operator's `[agent_transport]` posture, and returns exactly one
//! [`NodeEndpoint`] plus the generation that endpoint was learned under. No
//! call site may construct a Unix socket path: a `tcp` row with an incomplete
//! advertisement is refused, never silently downgraded to a local socket.

use chv_config::{AgentTransportConfig, AgentTransportMode};
use chv_controlplane_store::{NodeRepository, StoreError};
use chv_controlplane_types::{NodeEndpoint, NodeId, NodeTransport};
use chv_errors::ChvError;
use std::path::PathBuf;

/// A resolved dial target and the generation it was learned under. The
/// generation is the client-pool key component (ADR-029 §5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedNodeEndpoint {
    pub endpoint: NodeEndpoint,
    pub endpoint_generation: i64,
}

/// Resolve the endpoint dispatch must dial for `node_id` (ADR-029 §5).
///
/// The transport comes from the persisted node row, never from the node id, a
/// hostname convention, or a template. The generation always comes from that
/// same row so the client pool can fence a stale channel.
pub async fn resolve_node_endpoint(
    repo: &NodeRepository,
    transport: &AgentTransportConfig,
    node_id: &str,
) -> Result<ResolvedNodeEndpoint, ChvError> {
    let id = NodeId::new(node_id).map_err(|e| ChvError::InvalidArgument {
        field: "node_id".to_string(),
        reason: e.to_string(),
    })?;
    let record = repo
        .get_node_transport(&id)
        .await
        .map_err(map_store_error)?;
    let endpoint_generation = record.agent_endpoint_generation;

    // A contained node whose **current** identity is denylisted must never be
    // dialled, even if the TLS handshake would be refused later anyway. The
    // denylist is the authoritative state; refusing here makes the failure
    // operator-actionable and keeps placement/dispatch from treating a
    // revoked node as healthy.
    let identity = repo
        .get_identity_revocation_state(&id)
        .await
        .map_err(map_store_error)?;
    if identity.identity_revoked {
        return Err(ChvError::AccessDenied {
            resource: "node".to_string(),
            reason: format!(
                "NODE_IDENTITY_REVOKED: node {node_id} has a revoked current certificate \
                 identity; re-enrollment with a fresh bootstrap token is required (ADR-029 §3)"
            ),
        });
    }

    // An unknown persisted value fails closed: treating it as Unix would
    // dispatch a remote node to a local socket (ADR-029 §5, I4).
    let persisted = record
        .resolved_transport()
        .map_err(|e| ChvError::InvalidArgument {
            field: "agent_transport".to_string(),
            reason: format!("node {node_id}: {e}"),
        })?;

    // A multi-host control plane can only reach a node over TCP. This holds
    // regardless of `[agent_transport].mode`: `auto` follows the persisted
    // advertisement, but a persisted Unix row is a single-host node (or a
    // relabelled row) the fleet can never dial. Fail before constructing any
    // local socket path.
    if transport.require_tcp && persisted != NodeTransport::Tcp {
        return Err(ChvError::InvalidArgument {
            field: "NODE_ENDPOINT_INVALID".to_string(),
            reason: format!(
                "NODE_ENDPOINT_INVALID: node {node_id} has persisted agent_transport = \
                 {persisted}, which a multi-host control plane cannot dial; re-enroll it with \
                 a unicast TCP agent endpoint (ADR-029 §5)"
            ),
        });
    }

    let endpoint = match persisted {
        NodeTransport::Unix => {
            if transport.mode == AgentTransportMode::Tcp {
                return Err(ChvError::InvalidArgument {
                    field: "agent_transport.mode".to_string(),
                    reason: format!(
                        "node {node_id} declares agent_transport = unix but \
                         [agent_transport].mode = tcp refuses a local socket \
                         (ADR-029 §5)"
                    ),
                });
            }
            // The pattern substitution and its traversal guard live here, in
            // the one resolver; no caller builds a socket path.
            NodeEndpoint::unix(resolve_unix_socket_path(
                transport.resolved_socket_pattern(),
                node_id,
            )?)
        }
        NodeTransport::Tcp => {
            if transport.mode == AgentTransportMode::Unix {
                return Err(ChvError::InvalidArgument {
                    field: "agent_transport.mode".to_string(),
                    reason: format!(
                        "node {node_id} declares agent_transport = tcp but \
                         [agent_transport].mode = unix must not dial the network \
                         (ADR-029 §5)"
                    ),
                });
            }
            let (host, port) = record
                .tcp_endpoint()
                .ok_or_else(|| ChvError::InvalidArgument {
                    field: "NODE_ENDPOINT_INVALID".to_string(),
                    reason: format!(
                        "NODE_ENDPOINT_INVALID: node {node_id} declares agent_transport = tcp but \
                     its agent_grpc_address/agent_grpc_port advertisement is incomplete or \
                     malformed; refusing to fall back to a Unix socket (ADR-029 §5)"
                    ),
                })?;
            NodeEndpoint::tcp(host, port, node_id).map_err(|e| ChvError::InvalidArgument {
                field: "NODE_ENDPOINT_INVALID".to_string(),
                reason: format!("NODE_ENDPOINT_INVALID: node {node_id}: {e}"),
            })?
        }
    };

    Ok(ResolvedNodeEndpoint {
        endpoint,
        endpoint_generation,
    })
}

fn map_store_error(error: StoreError) -> ChvError {
    match error {
        StoreError::NotFound { entity, id } => ChvError::NotFound {
            resource: entity.to_string(),
            id,
        },
        StoreError::InvalidConfiguration { reason } => ChvError::InvalidArgument {
            field: "agent_transport".to_string(),
            reason,
        },
        other => ChvError::Internal {
            reason: format!("failed to read node agent endpoint: {other}"),
        },
    }
}

/// Substitute `{node_id}` into the configured Unix socket pattern.
///
/// When the pattern substitutes `{node_id}`, the id must be a single safe path
/// component: node ids reach this join from request parsing, the nodes table,
/// and migration state, and a traversal-shaped id (`../../x`) would steer the
/// control plane at an arbitrary local socket. Patterns without `{node_id}`
/// never substitute and are unaffected.
pub(crate) fn resolve_unix_socket_path(pattern: &str, node_id: &str) -> Result<PathBuf, ChvError> {
    if !pattern.contains("{node_id}") {
        return Ok(PathBuf::from(pattern));
    }
    if !chv_common::is_safe_path_component(node_id) {
        return Err(ChvError::InvalidArgument {
            field: "node_id".to_string(),
            reason: format!("node id {node_id:?} is not a safe path component"),
        });
    }
    Ok(PathBuf::from(pattern.replace("{node_id}", node_id)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_controlplane_store::{NodeRepository, NodeTransportRecord, NodeUpsertInput};

    fn tls_config() -> AgentTransportConfig {
        AgentTransportConfig {
            mode: AgentTransportMode::Auto,
            socket_pattern: Some("/run/chv/agents/{node_id}.sock".to_string()),
            tls: None,
            require_tcp: false,
        }
    }

    async fn seed_node(
        repo: &NodeRepository,
        node_id: &str,
        transport: Option<NodeTransport>,
        address: Option<&str>,
        port: Option<u16>,
    ) {
        repo.upsert_node(&NodeUpsertInput {
            node_id: NodeId::new(node_id).expect("node id"),
            hostname: "host".to_string(),
            display_name: node_id.to_string(),
            certificate_serial: None,
            server_certificate_serial: None,
            agent_version: None,
            control_plane_version: None,
            agent_transport: transport,
            agent_grpc_address: address.map(str::to_string),
            agent_grpc_port: port,
            agent_advertise_addr: address.map(str::to_string),
            enrolled_unix_ms: 1000,
            last_seen_unix_ms: 1000,
        })
        .await
        .expect("seed node");
    }

    async fn db() -> NodeRepository {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        NodeRepository::new(test_db.pool.clone())
    }

    #[tokio::test]
    async fn unix_row_substitutes_the_pattern_and_carries_the_generation() {
        let repo = db().await;
        seed_node(&repo, "node-1", Some(NodeTransport::Unix), None, None).await;

        let resolved = resolve_node_endpoint(&repo, &tls_config(), "node-1")
            .await
            .expect("resolve unix");
        assert_eq!(
            resolved.endpoint,
            NodeEndpoint::unix("/run/chv/agents/node-1.sock")
        );
        assert_eq!(resolved.endpoint_generation, 1);
    }

    #[tokio::test]
    async fn tcp_row_returns_the_learned_endpoint_and_generation() {
        let repo = db().await;
        seed_node(
            &repo,
            "node-1",
            Some(NodeTransport::Tcp),
            Some("192.168.10.20"),
            Some(9443),
        )
        .await;
        // Second advertisement with the same address does not bump the
        // generation; re-seed on a fresh node to keep the assertion about the
        // row's persisted generation explicit.
        let record = repo
            .get_node_transport(&NodeId::new("node-1").unwrap())
            .await
            .unwrap();
        assert_eq!(record.agent_endpoint_generation, 1);

        let resolved = resolve_node_endpoint(&repo, &tls_config(), "node-1")
            .await
            .expect("resolve tcp");
        assert_eq!(
            resolved.endpoint,
            NodeEndpoint::tcp("192.168.10.20", 9443, "node-1").unwrap()
        );
        assert_eq!(
            resolved.endpoint_generation,
            record.agent_endpoint_generation
        );
        assert_eq!(resolved.endpoint.server_name(), Some("node-1"));
    }

    #[tokio::test]
    async fn rotation_changes_the_pool_key_the_next_dispatch_resolves() {
        let repo = db().await;
        let node_id = NodeId::new("node-rot-pool").expect("node id");
        repo.upsert_node(&NodeUpsertInput {
            node_id: node_id.clone(),
            hostname: "host".to_string(),
            display_name: "node-rot-pool".to_string(),
            certificate_serial: Some("client-old".to_string()),
            server_certificate_serial: Some("server-old".to_string()),
            agent_version: None,
            control_plane_version: None,
            agent_transport: Some(NodeTransport::Tcp),
            agent_grpc_address: Some("192.168.10.20".to_string()),
            agent_grpc_port: Some(9443),
            agent_advertise_addr: Some("192.168.10.20".to_string()),
            enrolled_unix_ms: 1000,
            last_seen_unix_ms: 1000,
        })
        .await
        .expect("seed node");

        let before = resolve_node_endpoint(&repo, &tls_config(), "node-rot-pool")
            .await
            .expect("resolve before rotation")
            .endpoint_generation;
        assert!(repo
            .rotate_certificate_serials(
                &node_id,
                "client-old",
                "client-new",
                Some("server-new"),
                None,
            )
            .await
            .expect("rotation applies"));

        let after = resolve_node_endpoint(&repo, &tls_config(), "node-rot-pool")
            .await
            .expect("resolve after rotation");
        assert_eq!(
            after.endpoint_generation,
            before + 1,
            "the next dispatch must resolve the post-rotation pool key"
        );
        assert_eq!(
            after.endpoint,
            NodeEndpoint::tcp("192.168.10.20", 9443, "node-rot-pool").expect("endpoint")
        );
    }

    #[tokio::test]
    async fn unknown_transport_is_refused_never_treated_as_unix() {
        let repo = db().await;
        seed_node(&repo, "node-1", Some(NodeTransport::Unix), None, None).await;
        // Simulate a corrupted/forward-compatible persisted value.
        sqlx::query("UPDATE nodes SET agent_transport = 'quic' WHERE node_id = 'node-1'")
            .execute(repo.pool())
            .await
            .unwrap();

        let err = resolve_node_endpoint(&repo, &tls_config(), "node-1")
            .await
            .expect_err("unknown transport must be refused");
        let text = err.to_string();
        assert!(text.contains("unknown agent_transport"), "{text}");
        assert!(!text.contains("/run/chv"), "{text}");
    }

    #[tokio::test]
    async fn tcp_row_without_a_complete_endpoint_is_refused_without_a_unix_path() {
        for update in [
            "UPDATE nodes SET agent_grpc_address = NULL WHERE node_id = 'node-1'",
            "UPDATE nodes SET agent_grpc_port = NULL WHERE node_id = 'node-1'",
            "UPDATE nodes SET agent_grpc_port = 70000 WHERE node_id = 'node-1'",
        ] {
            let repo = db().await;
            seed_node(
                &repo,
                "node-1",
                Some(NodeTransport::Tcp),
                Some("192.168.10.20"),
                Some(9443),
            )
            .await;
            sqlx::query(update).execute(repo.pool()).await.unwrap();

            let err = resolve_node_endpoint(&repo, &tls_config(), "node-1")
                .await
                .expect_err("incomplete tcp advertisement must be refused");
            let text = err.to_string();
            assert!(text.contains("NODE_ENDPOINT_INVALID"), "{text}");
            assert!(!text.contains("/run/chv"), "{text}");
            assert!(!text.contains("agents/node-1"), "{text}");
        }
    }

    #[tokio::test]
    async fn unix_mode_refuses_a_tcp_row() {
        let repo = db().await;
        seed_node(
            &repo,
            "node-1",
            Some(NodeTransport::Tcp),
            Some("192.168.10.20"),
            Some(9443),
        )
        .await;
        let mut transport = tls_config();
        transport.mode = AgentTransportMode::Unix;

        let err = resolve_node_endpoint(&repo, &transport, "node-1")
            .await
            .expect_err("unix mode must not dial tcp");
        assert!(err.to_string().contains("mode = unix"), "{err}");
    }

    #[tokio::test]
    async fn tcp_mode_refuses_a_unix_row() {
        let repo = db().await;
        seed_node(&repo, "node-1", Some(NodeTransport::Unix), None, None).await;
        let mut transport = tls_config();
        transport.mode = AgentTransportMode::Tcp;

        let err = resolve_node_endpoint(&repo, &transport, "node-1")
            .await
            .expect_err("tcp mode must not dial a local socket");
        assert!(err.to_string().contains("mode = tcp"), "{err}");
        assert!(!err.to_string().contains("/run/chv"), "{err}");
    }

    #[tokio::test]
    async fn multi_host_auto_refuses_a_persisted_unix_row() {
        let repo = db().await;
        seed_node(&repo, "node-1", Some(NodeTransport::Unix), None, None).await;
        let mut transport = tls_config();
        transport.mode = AgentTransportMode::Auto;
        transport.require_tcp = true;

        let err = resolve_node_endpoint(&repo, &transport, "node-1")
            .await
            .expect_err("a multi-host control plane cannot dial a local socket");
        let text = err.to_string();
        assert!(text.contains("NODE_ENDPOINT_INVALID"), "{text}");
        assert!(text.contains("persisted agent_transport = unix"), "{text}");
        assert!(!text.contains("/run/chv"), "{text}");
    }

    #[tokio::test]
    async fn multi_host_tcp_mode_refuses_a_persisted_unix_row() {
        let repo = db().await;
        seed_node(&repo, "node-1", Some(NodeTransport::Unix), None, None).await;
        let mut transport = tls_config();
        transport.mode = AgentTransportMode::Tcp;
        transport.require_tcp = true;

        let err = resolve_node_endpoint(&repo, &transport, "node-1")
            .await
            .expect_err("multi-host tcp mode cannot dial a local socket");
        let text = err.to_string();
        assert!(text.contains("NODE_ENDPOINT_INVALID"), "{text}");
        assert!(text.contains("persisted agent_transport = unix"), "{text}");
        assert!(!text.contains("/run/chv"), "{text}");
    }

    #[tokio::test]
    async fn single_host_auto_still_resolves_a_unix_row() {
        let repo = db().await;
        seed_node(&repo, "node-1", Some(NodeTransport::Unix), None, None).await;
        let mut transport = tls_config();
        transport.mode = AgentTransportMode::Auto;
        transport.require_tcp = false;

        let resolved = resolve_node_endpoint(&repo, &transport, "node-1")
            .await
            .expect("single-host auto keeps the Unix posture");
        assert_eq!(
            resolved.endpoint,
            NodeEndpoint::unix("/run/chv/agents/node-1.sock")
        );
    }

    #[tokio::test]
    async fn revoked_current_identity_is_refused_before_dialling() {
        for (column, serial) in [
            ("certificate_serial", "client-revoked"),
            ("server_certificate_serial", "server-revoked"),
        ] {
            let repo = db().await;
            seed_node(
                &repo,
                "node-1",
                Some(NodeTransport::Tcp),
                Some("192.168.10.20"),
                Some(9443),
            )
            .await;
            let update_sql = if column == "certificate_serial" {
                "UPDATE nodes SET certificate_serial = ? WHERE node_id = 'node-1'"
            } else {
                "UPDATE nodes SET server_certificate_serial = ? WHERE node_id = 'node-1'"
            };
            sqlx::query(update_sql)
                .bind(serial)
                .execute(repo.pool())
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO node_certificate_revocations \
                 (certificate_serial, node_id, reason) VALUES (?, 'node-1', 'test')",
            )
            .bind(serial)
            .execute(repo.pool())
            .await
            .unwrap();

            let err = resolve_node_endpoint(&repo, &tls_config(), "node-1")
                .await
                .expect_err("a contained node must not be dialled");
            assert!(
                matches!(err, ChvError::AccessDenied { .. }),
                "expected AccessDenied, got {err:?}"
            );
            let text = err.to_string();
            assert!(text.contains("NODE_IDENTITY_REVOKED"), "{text}");
            assert!(
                text.contains("re-enrollment"),
                "the refusal must tell the operator how to recover: {text}"
            );
            assert!(
                !text.contains(serial),
                "dispatch refusals must not echo certificate serials: {text}"
            );
        }
    }

    #[tokio::test]
    async fn missing_node_is_not_found() {
        let repo = db().await;
        let err = resolve_node_endpoint(&repo, &tls_config(), "node-missing")
            .await
            .expect_err("missing node must be refused");
        assert!(matches!(err, ChvError::NotFound { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn tcp_endpoint_rejects_a_non_unicast_advertisement() {
        let repo = db().await;
        // The store accepts the row; the resolver's `NodeEndpoint::tcp`
        // re-checks the shared unicast predicate.
        seed_node(
            &repo,
            "node-1",
            Some(NodeTransport::Tcp),
            Some("127.0.0.1"),
            Some(9443),
        )
        .await;

        let err = resolve_node_endpoint(&repo, &tls_config(), "node-1")
            .await
            .expect_err("loopback advertisement must be refused");
        assert!(err.to_string().contains("NODE_ENDPOINT_INVALID"), "{err}");
    }

    #[test]
    fn unix_socket_substitution_rejects_traversal_shaped_ids() {
        assert!(
            resolve_unix_socket_path("/run/chv/agent-{node_id}.sock", "../../etc/passwd").is_err()
        );
        assert!(resolve_unix_socket_path("/run/chv/agent-{node_id}.sock", "a/b").is_err());
        assert!(resolve_unix_socket_path("/run/chv/agent-{node_id}.sock", "..").is_err());
        assert!(resolve_unix_socket_path("/run/chv/agent-{node_id}.sock", "node-a").is_ok());
        assert!(resolve_unix_socket_path("/run/chv/agent-{node_id}.sock", "node:1").is_ok());
        assert_eq!(
            resolve_unix_socket_path("/run/chv/agent.sock", "../../x").unwrap(),
            PathBuf::from("/run/chv/agent.sock")
        );
    }

    #[test]
    fn record_helpers_match_the_resolver_contract() {
        // Guard the store contract the resolver depends on: a partial tcp row
        // exposes no endpoint and an unknown transport fails closed.
        let record = NodeTransportRecord {
            node_id: "node-1".to_string(),
            agent_transport: "tcp".to_string(),
            agent_grpc_address: Some("192.168.10.20".to_string()),
            agent_grpc_port: None,
            agent_advertise_addr: None,
            agent_endpoint_generation: 9,
        };
        assert_eq!(record.tcp_endpoint(), None);
        assert!(matches!(
            record.resolved_transport(),
            Ok(NodeTransport::Tcp)
        ));
    }
}
