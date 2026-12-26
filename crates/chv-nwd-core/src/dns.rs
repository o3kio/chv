use crate::dhcp::{
    is_dnsmasq_running_at, read_optional_bytes, reload_dnsmasq_at, validate_network_id, DhcpStore,
    ScopeWrittenFile,
};
use chv_errors::ChvError;
use tracing::info;

fn is_valid_hostname(hostname: &str) -> bool {
    if hostname.is_empty() || hostname.len() > 253 {
        return false;
    }
    hostname.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    })
}

/// Render the updated shared `dnsmasq-<network>.conf`, preserving the DHCP
/// lines while replacing the DNS-specific ones.
fn build_dns_scope_config(
    existing: &str,
    forwarders: &[&str],
    static_records: &std::collections::HashMap<String, String>,
) -> Result<String, ChvError> {
    // Build DNS lines to inject
    let mut dns_lines: Vec<String> = Vec::new();

    // Enable DNS port (override port=0 which disables DNS)
    dns_lines.push("port=53".to_string());

    // Add forwarders
    for fwd in forwarders {
        if fwd.parse::<std::net::IpAddr>().is_err() {
            return Err(ChvError::InvalidArgument {
                field: "forwarder".to_string(),
                reason: format!("invalid forwarder IP: '{}'", fwd),
            });
        }
        dns_lines.push(format!("server={}", fwd));
    }

    // Add static records (hostname -> IP)
    for (hostname, ip) in static_records {
        if !is_valid_hostname(hostname) {
            return Err(ChvError::InvalidArgument {
                field: "static_records".to_string(),
                reason: format!(
                    "invalid hostname '{}': must be RFC 1123 compliant (alphanumeric, hyphens, max 253 chars)",
                    hostname
                ),
            });
        }
        if ip.parse::<std::net::IpAddr>().is_err() {
            return Err(ChvError::InvalidArgument {
                field: "static_records".to_string(),
                reason: format!("invalid IP for record '{}': '{}'", hostname, ip),
            });
        }
        dns_lines.push(format!("address=/{}/{}", hostname, ip));
    }

    // Rebuild config: take existing DHCP lines, replace DNS lines
    let mut new_config_lines: Vec<String> = Vec::new();
    for line in existing.lines() {
        // Skip old DNS-specific lines we're replacing
        if line.starts_with("port=")
            || line.starts_with("server=")
            || line.starts_with("address=/")
            || line == "no-resolv"
        {
            continue;
        }
        new_config_lines.push(line.to_string());
    }

    // Add DNS config
    new_config_lines.push("no-resolv".to_string());
    new_config_lines.extend(dns_lines);

    Ok(new_config_lines.join("\n") + "\n")
}

/// Apply a DNS scope to a network's dnsmasq config under the shared
/// per-network guard (in-process mutex + OS flock) so it serializes with the
/// DHCP scope/hosts mutators on the same conf file. The write is atomic and
/// rolled back to exact prior bytes if starting dnsmasq fails.
pub async fn ensure_dns_scope(
    store: &DhcpStore,
    network_id: &str,
    forwarders: &[&str],
    static_records: &std::collections::HashMap<String, String>,
) -> Result<(), ChvError> {
    validate_network_id(network_id)?;
    tokio::fs::create_dir_all(store.runtime_dir())
        .await
        .map_err(|e| ChvError::Io {
            path: store.runtime_dir().to_string_lossy().to_string(),
            source: e,
        })?;
    store.ensure_state_dir().await?;
    let _guard = store.acquire_guard(network_id).await?;

    let conf = store.conf_path(network_id);
    let existing_bytes = read_optional_bytes(&conf).await?;
    let existing = existing_bytes
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    if existing.is_empty() {
        return Err(ChvError::NetworkUnavailable {
            resource: "dnsmasq".to_string(),
            reason: format!(
                "no dnsmasq config for network '{}': ensure topology is created first",
                network_id
            ),
        });
    }
    store.scope_write_delay().await;
    let new_config = build_dns_scope_config(&existing, forwarders, static_records)?;

    let mut written: Vec<ScopeWrittenFile> = Vec::new();
    if let Err(error) = store
        .snapshot_and_write_scope_file_checked(&conf, new_config.as_bytes(), &mut written)
        .await
    {
        return Err(store.rollback_scope_failure(&written, error).await);
    }

    if is_dnsmasq_running_at(store.runtime_dir(), network_id).await {
        reload_dnsmasq_at(store.runtime_dir(), network_id).await;
        info!(network_id = %network_id, forwarder_count = forwarders.len(), "DNS scope updated, dnsmasq reloaded");
    } else if let Err(error) = store.spawn_dnsmasq(network_id).await {
        return Err(store.rollback_scope_failure(&written, error).await);
    } else {
        info!(network_id = %network_id, forwarder_count = forwarders.len(), "DNS scope applied, dnsmasq started");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn test_store_paths_use_runtime_dir_abstraction() {
        let store = DhcpStore::new("/tmp/state", "/tmp/run");
        assert_eq!(
            store.conf_path("net-1").to_str().unwrap(),
            "/tmp/run/dnsmasq-net-1.conf"
        );
        assert_eq!(
            store.pid_path("net-1").to_str().unwrap(),
            "/tmp/run/dnsmasq-net-1.pid"
        );
    }

    #[tokio::test]
    async fn ensure_dns_scope_restores_prior_config_on_start_failure() {
        let dir = tempfile::tempdir().unwrap();
        let store = DhcpStore::new(dir.path().join("state"), dir.path().join("run"));
        let network_id = "net-dns-start-fail";
        tokio::fs::create_dir_all(store.runtime_dir())
            .await
            .unwrap();
        let conf = store.conf_path(network_id);
        let prior = "interface=br-dns\nbind-interfaces\nport=0\ndhcp-range=10.0.0.10,10.0.0.20,255.255.255.0,12h\nno-resolv\n";
        tokio::fs::write(&conf, prior).await.unwrap();
        store.fail_next_dnsmasq_start();
        let mut records = HashMap::new();
        records.insert("vm.example".to_string(), "10.0.0.5".to_string());
        let err = ensure_dns_scope(&store, network_id, &["1.1.1.1"], &records)
            .await
            .expect_err("injected start failure must abort");
        assert!(
            matches!(err, ChvError::NetworkUnavailable { .. }),
            "got {err:?}"
        );
        assert_eq!(
            tokio::fs::read_to_string(&conf).await.unwrap(),
            prior,
            "DNS start failure must restore the exact prior shared config"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_dhcp_and_dns_scopes_serialize_without_clobbering_shared_config() {
        struct ChildGuard(std::process::Child);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let store = DhcpStore::new(dir.path().join("state"), dir.path().join("run"));
        let network_id = "net-scope-race";
        tokio::fs::create_dir_all(store.runtime_dir())
            .await
            .unwrap();
        store.ensure_state_dir().await.unwrap();
        let conf = store.conf_path(network_id);
        tokio::fs::write(
            &conf,
            "interface=br-race\nbind-interfaces\nport=0\nno-resolv\n",
        )
        .await
        .unwrap();
        // A stable live pid that ignores SIGHUP lets both scope operations
        // take the running-dnsmasq reload path without spawning a real daemon.
        let child = std::process::Command::new("sh")
            .args(["-c", "trap '' HUP; exec sleep 30"])
            .spawn()
            .unwrap();
        let pid = child.id();
        let _child = ChildGuard(child);
        tokio::fs::write(store.pid_path(network_id), pid.to_string())
            .await
            .unwrap();
        store.set_scope_write_delay_ms(150);

        let dhcp_store = store.clone();
        let dhcp_task = tokio::spawn(async move {
            dhcp_store
                .ensure_dhcp_scope(
                    network_id,
                    "10.0.0.0/24",
                    "10.0.0.10",
                    "10.0.0.20",
                    &[],
                    Some(1500),
                )
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let dns_store = store.clone();
        let dns_task = tokio::spawn(async move {
            let mut records = HashMap::new();
            records.insert("vm.example".to_string(), "10.0.0.5".to_string());
            ensure_dns_scope(&dns_store, network_id, &["1.1.1.1"], &records).await
        });
        let (dhcp_result, dns_result) = tokio::join!(dhcp_task, dns_task);
        dhcp_result.unwrap().expect("DHCP scope must succeed");
        dns_result.unwrap().expect("DNS scope must succeed");

        let final_config = tokio::fs::read_to_string(&conf).await.unwrap();
        assert!(
            final_config.contains("dhcp-range=10.0.0.10,10.0.0.20,255.255.255.0,12h"),
            "DHCP lines must survive the concurrent DNS scope: {final_config}"
        );
        assert!(
            final_config.contains("dhcp-option=3,10.0.0.1"),
            "DHCP gateway option must survive: {final_config}"
        );
        assert!(
            final_config.contains("port=53"),
            "DNS must remain enabled after the concurrent DHCP rewrite: {final_config}"
        );
        assert!(
            final_config.contains("server=1.1.1.1"),
            "DNS forwarder must survive the concurrent DHCP rewrite: {final_config}"
        );
        assert!(
            final_config.contains("address=/vm.example/10.0.0.5"),
            "static DNS record must survive the concurrent DHCP rewrite: {final_config}"
        );
        assert!(
            store.hosts_path(network_id).exists(),
            "DHCP scope must still create the hosts file"
        );
    }

    #[test]
    fn build_dns_config_preserves_dhcp_lines_and_replaces_dns_lines() {
        let existing = "interface=br-test\nbind-interfaces\nport=0\ndhcp-range=10.0.0.10,10.0.0.20,255.255.255.0,12h\ndhcp-option=3,10.0.0.1\ndhcp-option=6,1.1.1.1\ndhcp-hostsfile=/tmp/hosts\nexcept-interface=lo\nno-resolv\nserver=9.9.9.9\n";
        let mut records = HashMap::new();
        records.insert("vm.example".to_string(), "10.0.0.5".to_string());
        let config = build_dns_scope_config(existing, &["1.1.1.1"], &records).unwrap();
        assert!(config.contains("dhcp-range=10.0.0.10,10.0.0.20,255.255.255.0,12h"));
        assert!(config.contains("port=53"));
        assert!(!config.contains("port=0"));
        assert!(config.contains("server=1.1.1.1"));
        assert!(!config.contains("server=9.9.9.9"));
        assert!(config.contains("address=/vm.example/10.0.0.5"));
    }
}
