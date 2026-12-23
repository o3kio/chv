use crate::dhcp::DhcpStore;
use crate::executor::NetworkExecutor;
use crate::handlers::NetworkServiceImpl;
use crate::link_monitor::{link_health_loop, LinkHealthSnapshot};
use crate::policy_store::PolicyStore;
use crate::state::TopologyTable;
use crate::topology_store::TopologyStore;
use chv_errors::ChvError;
use chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer;
use chv_observability::Metrics;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use tokio::net::UnixListener;
use tokio_stream::wrappers::UnixListenerStream;
use tonic::transport::Server;
use tracing::info;

pub struct NetworkServer<E: NetworkExecutor> {
    inner: NetworkServiceImpl<E>,
    /// Interfaces to monitor for link health. Defaults to ["eth0"].
    monitor_interfaces: Vec<String>,
}

impl<E: NetworkExecutor> NetworkServer<E> {
    pub fn new(executor: E, metrics: Metrics) -> Self {
        let executor = Arc::new(executor);
        let topologies = Arc::new(TopologyTable::new());
        let inner = NetworkServiceImpl::new(executor, topologies, Arc::new(metrics));
        Self {
            inner,
            monitor_interfaces: vec!["eth0".to_string()],
        }
    }

    /// Set the interfaces to monitor for link health.
    pub fn with_monitor_interfaces(mut self, interfaces: Vec<String>) -> Self {
        self.monitor_interfaces = interfaces;
        self
    }

    /// Opt into the durable bridge-only topology journal (rc.8 blocker B9).
    /// The production daemon wires `TopologyStore::default_dir()`; tests that
    /// do not exercise restart recovery leave it unset.
    pub fn with_topology_store(mut self, store: TopologyStore) -> Self {
        self.inner.set_topology_store(Arc::new(store));
        self
    }

    /// Opt into the durable firewall/NAT policy journal (rc.8 B9 follow-up).
    /// Recovery re-applies the last requested policy so a restart or reboot
    /// restores the interface guard set instead of serving an unguarded
    /// recovered topology.
    pub fn with_policy_store(mut self, store: PolicyStore) -> Self {
        self.inner.set_policy_store(Arc::new(store));
        self
    }

    /// Point DHCP reservation persistence at an explicit state/runtime
    /// directory. Production uses the default paths; tests inject a tempdir so
    /// RPC paths never touch the daemon's host state directory.
    pub fn with_dhcp_store(mut self, store: DhcpStore) -> Self {
        self.inner.set_dhcp_store(store);
        self
    }

    /// E03: opt into access-mode VLAN realization with the operator's
    /// `[network]` section. Omitting this call leaves the gate off and no
    /// declared uplinks, so every tagged/cluster request fails closed.
    pub fn with_network_features(mut self, features: chv_config::NetworkFeatures) -> Self {
        self.inner.set_network_features(features);
        self
    }

    pub async fn serve(self, socket_path: &Path) -> Result<(), ChvError> {
        // B9: replay the journaled topologies BEFORE binding the socket, so
        // the first RPC a client sends (including a policy update after a
        // restart) always observes the recovered table. A recovery failure
        // aborts startup loudly instead of serving a partial table.
        self.inner.recover_topologies().await?;
        // Service exposures are journaled separately from topology/policy.
        // Replay them after the tables exist and before the socket is bound so
        // a restart cannot silently drop published ports/NAT.
        self.inner.recover_exposures().await?;

        if let Some(parent) = socket_path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| ChvError::Io {
                    path: parent.to_string_lossy().to_string(),
                    source: e,
                })?;
        }

        if let Err(e) = tokio::fs::remove_file(socket_path).await {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(ChvError::Io {
                    path: socket_path.to_string_lossy().to_string(),
                    source: e,
                });
            }
        }

        let uds = UnixListener::bind(socket_path).map_err(|e| ChvError::Io {
            path: socket_path.to_string_lossy().to_string(),
            source: e,
        })?;

        tokio::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))
            .await
            .map_err(|e| ChvError::Io {
                path: socket_path.to_string_lossy().to_string(),
                source: e,
            })?;

        let uds_stream = UnixListenerStream::new(uds);

        let (health_reporter, health_service) = tonic_health::server::health_reporter();
        health_reporter
            .set_serving::<NetworkServiceServer<NetworkServiceImpl<E>>>()
            .await;

        info!(socket = %socket_path.display(), "starting chv-nwd server");

        // Spawn link health monitoring
        let (link_shutdown_tx, link_shutdown_rx) = tokio::sync::watch::channel(());
        let monitor_interfaces = self.monitor_interfaces.clone();
        tokio::spawn(async move {
            link_health_loop(
                monitor_interfaces,
                30, // check every 30 seconds
                link_shutdown_rx,
                |snapshots: &[LinkHealthSnapshot]| {
                    for snap in snapshots {
                        if !snap.is_up {
                            tracing::warn!(
                                interface = %snap.iface,
                                carrier = snap.carrier,
                                flap_count = snap.flap_count,
                                "link status change detected: interface down"
                            );
                        }
                    }
                },
            )
            .await;
        });

        let result = Server::builder()
            .layer(chv_observability::GrpcMetricsLayer::new())
            .add_service(health_service)
            .add_service(NetworkServiceServer::new(self.inner))
            .serve_with_incoming(uds_stream)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("server error: {e}"),
            });

        // Signal link monitor shutdown
        let _ = link_shutdown_tx.send(());

        result
    }
}
