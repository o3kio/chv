//! Read-only `NetworkRepository` used by the Architecture Designer fleet
//! checks. The `networks` table carries identity/display columns plus the
//! E03 access-mode VLAN identity (`vlan_id`); `cidr` (and `gateway`, etc.)
//! live on `network_desired_state`. We join the two so a single `list()` call
//! yields what the validator needs.
//!
//! The live realized bridge name is not yet surfaced by agent inventory, so
//! the `bridge` field stays `None`; Architecture-Designer fleet checks for
//! `BRIDGE_UNAVAILABLE` therefore never fire against a real fleet. `vlan_id`
//! is modeled now, so `VLAN_UNAVAILABLE` can reflect a real network.
//!
//! Read-only by design — networks are created/updated through the
//! existing CRUD path (`crate::desired_state::NetworkDesiredStateInput`).

use crate::{StoreError, StorePool};
use sqlx::Row;

/// Flat view of a network row joined with its desired-state CIDR.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkRow {
    pub id: String,
    pub name: String,
    /// Always `None` until agent inventory surfaces the realized bridge.
    /// Kept on the row so callers can map straight to `NetworkInfo` without
    /// an extra branch.
    pub bridge: Option<String>,
    /// Access-mode VLAN tag; `None` is the untagged/historical network.
    pub vlan_id: Option<i64>,
    pub cidr: Option<String>,
}

#[derive(Clone)]
pub struct NetworkRepository {
    pool: StorePool,
}

impl NetworkRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &StorePool {
        &self.pool
    }

    /// List every network with its desired-state CIDR (when known).
    ///
    /// #499: a deleted network keeps its rows as a `'Deleting'` NDS
    /// tombstone (the physical `networks` row survives the delete so the
    /// tombstone can exist — the FK cascades the other way). Tombstoned
    /// networks are excluded here so the Architecture Designer's fleet
    /// checks never see a deleted network as a placeable target — the
    /// NULL-safe predicate is the #522 DP9 discipline byte-exactly.
    pub async fn list(&self) -> Result<Vec<NetworkRow>, StoreError> {
        let rows = sqlx::query(
            r#"
            SELECT
                n.network_id   AS id,
                n.display_name AS name,
                n.vlan_id      AS vlan_id,
                d.cidr         AS cidr
            FROM networks n
            LEFT JOIN network_desired_state d ON d.network_id = n.network_id
            WHERE (d.desired_status IS NULL OR d.desired_status != 'Deleting')
            ORDER BY n.network_id
            "#,
        )
        .fetch_all(&self.pool)
        .await?;

        rows.iter()
            .map(|row| {
                Ok(NetworkRow {
                    id: row.try_get("id")?,
                    name: row.try_get("name")?,
                    bridge: None,
                    vlan_id: row.try_get("vlan_id")?,
                    cidr: row.try_get("cidr")?,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::create_test_pool;

    #[tokio::test]
    async fn list_returns_networks_with_cidr_from_desired_state() {
        let pool = create_test_pool().await;

        // Seed one network with a desired-state CIDR.
        sqlx::query(
            r#"INSERT INTO networks (network_id, display_name, network_class)
               VALUES ('net-1', 'edge', 'bridge')"#,
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            r#"INSERT INTO network_desired_state
               (network_id, desired_generation, desired_status, cidr)
               VALUES ('net-1', 1, 'Active', '10.0.0.0/24')"#,
        )
        .execute(&pool)
        .await
        .unwrap();

        let repo = NetworkRepository::new(pool);
        let rows = repo.list().await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "net-1");
        assert_eq!(rows[0].name, "edge");
        assert_eq!(rows[0].cidr.as_deref(), Some("10.0.0.0/24"));
        assert!(rows[0].bridge.is_none());
        assert!(rows[0].vlan_id.is_none());
    }

    #[tokio::test]
    async fn access_mode_l2_columns_persist_and_absent_fields_preserve_stored_values() {
        use crate::desired_state::{
            DesiredStateRepository, NetworkDesiredStateInput, NetworkL2Input,
        };
        use chv_controlplane_types::domain::{Generation, ResourceId};

        let pool = create_test_pool().await;
        let repo = DesiredStateRepository::new(pool.clone());

        let base = |generation: u64, l2: NetworkL2Input| NetworkDesiredStateInput {
            network_id: ResourceId::new("net-l2").unwrap(),
            node_id: None,
            display_name: "l2".to_string(),
            network_class: Some("bridge".to_string()),
            l2,
            desired_generation: Generation::new(generation),
            desired_status: Some("Active".to_string()),
            requested_by: None,
            updated_by: None,
            firewall_rules_json: None,
            nat_rules_json: None,
            dhcp_scope_json: None,
            dns_enabled: None,
            dns_scope_json: None,
            requested_unix_ms: generation as i64,
        };

        repo.upsert_network(&base(
            1,
            NetworkL2Input {
                vlan_id: Some(100),
                uplink_iface: Some("eno1".to_string()),
                l2_segment_id: Some("rack-a".to_string()),
                mtu: Some(9000),
                dhcp_mode: Some("external".to_string()),
                migratable: Some(true),
                untagged: Some(false),
                role: Some("tenant".to_string()),
            },
        ))
        .await
        .unwrap();

        type Row = (
            Option<i64>,
            Option<String>,
            Option<String>,
            i64,
            String,
            i64,
            i64,
            String,
        );
        let read = || {
            let pool = pool.clone();
            async move {
                let row: Row = sqlx::query_as(
                    "SELECT vlan_id, uplink_iface, l2_segment_id, mtu, dhcp_mode, migratable, \
                     untagged, role FROM networks WHERE network_id = 'net-l2'",
                )
                .fetch_one(&pool)
                .await
                .unwrap();
                row
            }
        };

        let stored = read().await;
        assert_eq!(stored.0, Some(100));
        assert_eq!(stored.1.as_deref(), Some("eno1"));
        assert_eq!(stored.2.as_deref(), Some("rack-a"));
        assert_eq!(stored.3, 9000);
        assert_eq!(stored.4, "external");
        assert_eq!(stored.5, 1);
        assert_eq!(stored.6, 0);
        assert_eq!(stored.7, "tenant");

        // An older fragment writer that knows nothing about E03 sends an
        // all-`None` identity. It must not reset the stored values.
        repo.upsert_network(&base(2, NetworkL2Input::default()))
            .await
            .unwrap();
        assert_eq!(
            read().await,
            stored,
            "absent l2 fields must preserve the stored access-mode identity"
        );
    }

    #[tokio::test]
    async fn list_reports_the_stored_vlan_tag() {
        let pool = create_test_pool().await;
        sqlx::query(
            r#"INSERT INTO networks (network_id, display_name, network_class, vlan_id, uplink_iface)
               VALUES ('net-tagged', 'tagged', 'bridge', 100, 'eno1')"#,
        )
        .execute(&pool)
        .await
        .unwrap();

        let repo = NetworkRepository::new(pool);
        let rows = repo.list().await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].vlan_id, Some(100));
        assert!(
            rows[0].bridge.is_none(),
            "the live bridge is not yet surfaced by agent inventory"
        );
    }
}
