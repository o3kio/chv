-- B1 (#1201): enforce per-VM NIC addressing uniqueness at the database
-- boundary so concurrent attach/replace admissions cannot both persist
-- conflicting optimistic desired-state rows. Duplicate MACs across a VM's
-- NICs and duplicate IPs on the same network are rejected; same-attachment
-- updates (which replace the same row in place) and the same IP on distinct
-- networks remain valid. NULL/blank legacy values are unconstrained.
CREATE UNIQUE INDEX IF NOT EXISTS idx_vm_nic_desired_unique_mac
    ON vm_nic_desired_state (vm_id, lower(trim(mac_address)))
    WHERE mac_address IS NOT NULL AND trim(mac_address) <> '';

CREATE UNIQUE INDEX IF NOT EXISTS idx_vm_nic_desired_unique_network_ip
    ON vm_nic_desired_state (vm_id, network_id, trim(ip_address))
    WHERE ip_address IS NOT NULL AND trim(ip_address) <> '';
