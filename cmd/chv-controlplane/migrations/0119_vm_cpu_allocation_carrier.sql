-- #1256 slice 3b: additive CP carrier and host CPU topology inventory tables.
--
-- Additive only. No historical migration is edited and no Core migration is
-- added. `vm_cpu_placement` stores portable placement semantics (never node
-- local host CPU ids/quarantine/fingerprint for `exclusive`, and never a
-- profile name). `node_cpu_inventory` / `node_cpu_topology` persist a strict
-- host probe result per live node; absent/non-OK reports withdraw the rows.
CREATE TABLE vm_cpu_placement (
    vm_id TEXT PRIMARY KEY REFERENCES vms(vm_id) ON DELETE CASCADE,
    topology_json TEXT CHECK (
        topology_json IS NULL OR (
            json_valid(topology_json)
            AND json_type(topology_json) = 'object'
            AND length(topology_json) <= 512
        )
    ),
    core_scheduling TEXT CHECK (
        core_scheduling IS NULL OR core_scheduling IN ('Vm', 'Vcpu', 'Off')
    ),
    allocation_mode TEXT CHECK (
        allocation_mode IS NULL OR allocation_mode IN ('explicit', 'exclusive')
    ),
    affinity_json TEXT CHECK (
        affinity_json IS NULL OR (
            json_valid(affinity_json)
            AND json_type(affinity_json) = 'array'
            AND length(affinity_json) <= 1048576
        )
    ),
    CHECK (
        topology_json IS NOT NULL
        OR core_scheduling IS NOT NULL
        OR allocation_mode IS NOT NULL
    ),
    CHECK (
        CASE
            WHEN allocation_mode IS NULL THEN affinity_json IS NULL
            WHEN allocation_mode = 'explicit' THEN affinity_json IS NOT NULL
            WHEN allocation_mode = 'exclusive' THEN
                affinity_json IS NULL
                AND topology_json IS NOT NULL
                AND core_scheduling IS NOT NULL
                AND core_scheduling = 'Vm'
            ELSE 0
        END
    )
);

CREATE TABLE node_cpu_inventory (
    node_id TEXT PRIMARY KEY REFERENCES nodes(node_id) ON DELETE CASCADE,
    architecture TEXT NOT NULL,
    probed_unix_ms INTEGER NOT NULL CHECK (probed_unix_ms >= 0),
    status TEXT NOT NULL CHECK (status IN ('OK', 'PARTIAL', 'UNAVAILABLE')),
    detail TEXT,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now'))
);

CREATE TABLE node_cpu_topology (
    node_id TEXT NOT NULL REFERENCES node_cpu_inventory(node_id) ON DELETE CASCADE,
    host_cpu INTEGER NOT NULL CHECK (host_cpu >= 0),
    online INTEGER NOT NULL CHECK (online IN (0, 1)),
    isolated INTEGER NOT NULL CHECK (isolated IN (0, 1)),
    package_id INTEGER NOT NULL,
    die_id INTEGER,
    core_id INTEGER NOT NULL,
    smt_siblings_json TEXT NOT NULL CHECK (
        json_valid(smt_siblings_json)
        AND json_type(smt_siblings_json) = 'array'
        AND length(smt_siblings_json) <= 256
    ),
    PRIMARY KEY (node_id, host_cpu)
);
