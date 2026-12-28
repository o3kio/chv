-- #1213: durable stopped-VM ISO media and firmware boot-order desired state.
--
-- Additive only. Existing vm_desired_state rows keep NULL boot_order_json
-- (meaning "no explicit boot-order hint"/legacy default), and the new
-- vm_media_desired_state table starts empty with no rewrite of existing
-- rows. Host ISO files are operator-owned: detach deletes only desired-state
-- rows and never touches the node-local source file.
ALTER TABLE vm_desired_state ADD COLUMN boot_order_json TEXT CHECK (
    boot_order_json IS NULL
    OR (
        json_valid(boot_order_json)
        AND json_type(boot_order_json) = 'array'
        AND length(boot_order_json) <= 65536
    )
);

CREATE TABLE IF NOT EXISTS vm_media_desired_state (
    vm_id text NOT NULL REFERENCES vms (vm_id) ON DELETE CASCADE,
    attachment_id text NOT NULL CHECK (
        length(attachment_id) > 0
        AND length(attachment_id) <= 128
        AND attachment_id NOT IN ('.', '..')
        AND instr(attachment_id, '/') = 0
        AND instr(attachment_id, char(0)) = 0
    ),
    source_path text NOT NULL CHECK (
        length(source_path) > 0
        AND length(source_path) <= 4096
        AND substr(source_path, 1, 1) = '/'
        AND instr(source_path, char(0)) = 0
        AND instr(source_path, '/../') = 0
        AND source_path NOT LIKE '%/..'
    ),
    desired_status text NOT NULL DEFAULT 'Attached' CHECK (
        desired_status IN ('Attached', 'Detached')
    ),
    created_at text NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    updated_at text NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    PRIMARY KEY (vm_id, attachment_id)
);

CREATE INDEX IF NOT EXISTS idx_vm_media_desired_vm_id
    ON vm_media_desired_state (vm_id);
