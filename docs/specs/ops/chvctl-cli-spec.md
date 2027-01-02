# `chvctl` CLI Spec

## Purpose
Provide local operator-safe inspection and limited recovery workflows for the CHV platform.

## Principles
- read-first by default
- mutation commands gated by maintenance mode or explicit force policy
- output aligned with node state machine and operation IDs
- structured output via `--output json|yaml` for automation

## Proposed Surfaces (Not Implemented)

ADR-051/E14 (design-only) proposes `chvctl sync status`, `chvctl trust sign`,
and `chv-controlplane adopt --new-instance` / `--record-trust-acks` /
`snapshot verify`. They are not part of the built binary and are specified in
[`chv-control-plane-replication-v1`](../contracts/chv-control-plane-replication-v1.md).

## Implemented Commands

This section documents the binary as built (`cmd/chvctl`); it was
realigned to the real command surface in the #372 live-path-fixes pass —
the previous revision documented commands that never existed and
spellings the binary never accepted.

### Authentication
- `chvctl login --username <username> --password <password>` — authenticate against the control-plane API-only token endpoint (`POST /api/v1/auth/login`) and store the token locally. The browser login (`POST /v1/auth/login`) deliberately returns no token (#660): it sets an HttpOnly session cookie instead, so `chvctl` must use the `/api/v1` surface.

### Virtual Machines
- `chvctl vm list [--state <power_state>] [--node <node_id>] [--name <query>] [--label <key|key=value>]` — List all VMs. Table columns are unchanged; JSON/YAML output carries each API item's additive read-only `desired_generation` (`0` when no desired-state row exists). `--state` maps to the BFF/UI filter key `filters.powerState`, `--node` maps to `filters.nodeId` (`all`/empty omits it), `--name` maps to `filters.query` (the BFF substring search over VM id/name/node and label keys/values), and `--label` maps to BFF `filters.label` (matches a label key or `key=value`). Label selectors are validated locally against the shared bounded label vocabulary before any request.
- `chvctl vm get <vm_id>` (alias: `chvctl vm show <vm_id>`) — Show VM details. JSON/YAML output carries the VM summary's additive read-only `desired_generation` (`0` when no desired-state row exists), which is the control-plane generation fence used by Core-managed snapshot restore; pass that value to `chvctl vm snapshot restore --expected-generation <n>`. Under ADR-022 it also shows the logical boot identity (`boot_mode`, `boot_contract_version`, and for v1 rows `boot_set_digest` for direct kernel boot, `firmware_digest` for firmware boot, `kernel_release` when known, and `cmdline` for direct kernel boot); legacy rows display `boot_mode = firmware` with the v1 identity fields null. Node-local managed artifact paths are never printed as normal VM identity.
- `chvctl vm create <name> [--cpu <n>] [--memory <size>] [--image <ref>] [--network <id>] [--node <node_id>] [--storage-class <local|iscsi|ceph|lvm>] [--disk-size-gb <n>] [--cloud-init <userdata|@file>] [--boot-mode <firmware|direct-kernel>] [--cmdline <cmdline>]` — Create a new VM. `--memory` takes a size string ("512M", "2G"); `--node` overrides default placement; `--storage-class` is validated against the same vocabulary the BFF enforces (the create is rejected if the node does not offer the class); `--cloud-init` takes the userdata inline or reads it from a file with the `@file` form. `--disk-size-gb` is a capacity request: `size_bytes` is `disk_size_gb × 1024^3` and must be at least the selected image's materialized size (raw on-disk length or qcow2 virtual size), so the minimum whole-GiB value is `ceil(materialized_bytes / 1024^3)`. Only the 1..=65536 GiB range is checked synchronously; an undersized value is accepted and then refused by the agent during dispatch with an in-band `CreateVm Failed` / `INVALID_ARGUMENT` instead of creating a VM that can never boot. ADR-022 boot selection: omitted `--boot-mode` defaults to `firmware`; `--boot-mode firmware` requires no cmdline; `--boot-mode direct-kernel` maps to API `direct_kernel`, requires `--cmdline` (validated locally for length and control characters), and requires an image with a prepared direct-kernel boot set; unknown modes are refused locally. Direct-kernel boot is Linux-only v1 and starts as **CODE-SUPPORTED, UNQUALIFIED**; firmware remains the default. The CLI intentionally exposes no `--kernel-path`, `--initramfs-path`, `--firmware-path`, or digest override flags — artifact selection is by durable image/boot-artifact-set identity only.
- `chvctl vm start <vm_id>` — Start a VM
- `chvctl vm stop <vm_id>` — Stop a VM
- `chvctl vm reboot <vm_id>` — Reboot a VM. `chvctl vm restart <vm_id>` is accepted as an alias (same `POST /v1/vms/mutate` action `restart`, `force = false`).
- `chvctl vm delete <vm_id>` — Delete a VM
- `chvctl vm nmi <vm_id>` — Admin-only diagnostic: inject a non-maskable interrupt into a running VM via `POST /v1/vms/mutate` (`action = "nmi"`, `force = false`, fresh `operation_id` per invocation). **This may crash the guest OS**; it does not reboot, stop, or recover the VM. Requires destructive-action confirmation (typed VM id on a TTY, or `--yes`), prints a clear crash warning before the prompt, refuses non-running/unobserved VMs with the server's typed refusal, and never claims guest recovery or survival.
- `chvctl vm migrate <vm_id> --to <node_id> --pause-first [--downtime-ms <ms>] [--timeout-s <seconds>]` — Stop-the-world migrate a VM (the VM pauses for the full transfer). `--pause-first` is required until #394 is proven; without it the command fails closed locally. Optional advanced CHV v53 send tuning `--downtime-ms` and `--timeout-s` are validated locally (`>= 1`) before any request; when omitted the keys are omitted from the request body and the CHV-owned defaults apply (`downtime_ms` 300, `timeout_s` 3600, `timeout_strategy` `Cancel`, `connections` 1). The CLI does not expose `timeout_strategy` or `connections`; the timeout cancellation policy remains `Cancel`
- `chvctl vm set <vm_id> [--name <display_name>] [--description <text> | --clear-description] [--label <key=value> ... | --clear-labels] [--expected-generation <n>] [--wait [--timeout <seconds>]]` — Update VM display name, description, or labels via `POST /v1/vms/metadata`. At least one metadata flag is required; repeated `--label` flags replace the label set and `--clear-labels` clears it; `--description ""` or `--clear-description` clears the description. Names, descriptions, and labels are validated locally with the shared Core-parity rules (malformed labels rejected before send), and `--expected-generation` supplies the positive CAS fence. The accepted task is journaled as `UpdateVmMetadata`; metadata updates do not touch the VMM, rewrite config, or require a stopped VM. `--wait` uses the shared bounded task-watch convention.
- `chvctl vm resize <vm_id> [--cpu <n>] [--memory <size>]` — Resize VM resources
- `chvctl vm disk list <vm_id>` — List volumes attached to a VM from `POST /v1/vms/get` (`summary.attached_volumes`; table columns `volume_id`, `name`, `size`, `device_name`, `read_only`, `health`).
- **Online disk/NIC changes (ADR-053; O2a volume-resize, O2b disk-attach, and O2c live NIC attach default-off/unqualified):** no online flag/verb or capability claim is added to `chvctl`. The O2a online volume-resize, O2b online disk-attach, and O2c live NIC attach paths exist only behind default-false internal gates where the agent does not advertise `online-volume-resize`, `online-volume-attach`, or `online-nic-attach` and CP/BFF require exact `core-managed` authority plus the owning node's exact durable capability report (reusing CP migration `0107_node_feature_capabilities.sql`; no new Core/CP migration; absent/empty/stale/malformed reports and malformed/partial online fields fail closed), with no live-KVM or guest-network qualification. Any future online enablement requires running-VM resize/disk-attach/NIC-attach to be admitted only with explicit online intent and the corresponding default-off/unadvertised token and to fail closed when absent; the stopped/offline `chvctl vm disk resize` and `chvctl vm nic ...` commands below send no online intent and remain refused by the server for running/unknown-state VMs. Running-VM online resize, online disk attach, and live NIC attach/detach/replace remain absent from the CLI. Future online flags must validate locally and preserve server typed refusals/partial-inspect states rather than silently stopping the VM.
- `chvctl vm disk add <vm_id> --size <GiB> [--class <storage-class>] [--name <name>] [--max-bytes-per-sec <bytes/s>] [--max-iops <n>] [--max-bytes-burst <bytes>] [--max-iops-burst <n>] [--wait [--timeout <seconds>]]` — Create a standalone data volume on the VM's current placement node and attach it (A5 two-step contract): `POST /v1/vms/get` for `summary.node_id`, `POST /v1/volumes/create` (`name`, `node_id`, `capacity_bytes = GiB × 1024^3`, optional trimmed `storage_class`, optional validated `qos`), then `POST /v1/volumes/mutate` (`volume_id`, `action = "attach"`, `force = false`, `vm_id`). `--size` is GiB (`1..=65536`); `--name` defaults to `<vm_id>-disk` and must match `^[A-Za-z0-9 ._-]{1,64}$`. Optional disk QoS flags map to Cloud Hypervisor token buckets (rates per second; bursts require their matching rate and are validated locally); QoS takes effect when the new disk is created and attached and is never changed live. With `--wait`, the create task is awaited before the attach is submitted and both tasks share one `--timeout` deadline; without `--wait`, both acceptances are reported with their task ids.
- `chvctl vm disk attach <vm_id> <volume_id> [--wait [--timeout <seconds>]]` — Attach an existing volume via `POST /v1/volumes/mutate` (`volume_id`, `action = "attach"`, `force = false`, `vm_id`).
- `chvctl vm disk detach <vm_id> <volume_id> [--wait [--timeout <seconds>]]` — Destructive: detach a volume via `POST /v1/volumes/mutate` (`volume_id`, `action = "detach"`, `force = false`, `vm_id`). Requires destructive-action confirmation (typed volume id on a TTY, or `--yes`).
- `chvctl vm disk resize <vm_id> <volume_id> --size <GiB> --expected-generation <n> [--wait [--timeout <seconds>]]` — Resize a volume attached to a VM via the same B3 `POST /v1/volumes/mutate` resize path (`volume_id`, `action = "resize"`, `force = false`, `resize_bytes = GiB × 1024^3`, `expected_generation`). `--size` is GiB (`1..=65536`); `--expected-generation` is required and must be positive (`0` is rejected locally). Before any mutation the CLI reads `POST /v1/volumes/get` and verifies `summary.attached_vm_id` matches `<vm_id>`, refusing missing (404 from the read), detached, or mismatched VM/volume relations locally with no resize mutation request (use `volume resize` for detached volumes). Core-managed resize is qualified only for local raw `data` volumes, growth-only, and requires the attached VM to be proven `Stopped` in durable desired and observed state; online/running-VM resize is not exposed and server stopped-VM-only refusals are surfaced verbatim. Resizing grows the virtual disk only; expanding the guest filesystem is the operator's job (the CLI prints this note to status/stderr). Same `--wait`/`--timeout` contract as `volume attach`.
- `chvctl vm nic list <vm_id>` — List NIC attachments from `POST /v1/vms/get` (`summary.attached_nics`; table columns `nic_id`, `network_id`, `network_name`, `mac_address`, `ip_address`, `nic_model`, `addressing_mode`). `nic_id` is the attachment id used by `vm nic remove` and `vm nic set`.
- `chvctl vm nic add <vm_id> --network <network> [--mac <mac>] [--attachment-id <id>] [--wait [--timeout <seconds>]]` — Attach a NIC via `POST /v1/vms/nics/attach` (`vm_id`, `network_id`; optional canonicalized `mac_address` and explicit `attachment_id`). Identifiers are validated locally with the shared safe-identifier rule and `--mac` is canonicalized locally before any request. Omitting `--attachment-id` is a one-shot server allocation: a lost-response retry may allocate a new suffix, so operators must inspect `vm nic list` before retrying; supplying an explicit stable `--attachment-id` lets a retry converge/replay on the control plane. Core network attachment is stopped-VM only by default and running-VM live NIC hot-plug is not exposed through `chvctl` (the ADR-053 O2c path is default-off/unqualified/unadvertised). Same `--wait`/`--timeout` contract as `volume attach`.
- `chvctl vm nic remove <vm_id> <attachment_id> [--wait [--timeout <seconds>]]` — Destructive: detach a NIC via `POST /v1/vms/nics/detach` (`vm_id`, `attachment_id`). Requires destructive-action confirmation (typed attachment id on a TTY, or `--yes`); local validation runs before the prompt. Same `--wait`/`--timeout` contract as `volume attach`.
- `chvctl vm nic set <vm_id> <attachment_id> --network <network> [--wait [--timeout <seconds>]]` — Replace a NIC's network in one operation via `POST /v1/vms/nics/replace` (`vm_id`, `attachment_id`, `network_id`); it never chains separate detach and attach. Running-VM live NIC changes are not exposed through `chvctl`; live detach/replace remain stopped-only. Same `--wait`/`--timeout` contract as `volume attach`.
- `chvctl vm snapshot list <vm_id>` — List snapshots via `POST /v1/vms/snapshots` (`{"vm_id": ...}`); table columns `snapshot_id`, `name`, `description`, `status`, `size_bytes`, `includes_memory`, `created_at`.
- `chvctl vm snapshot create <vm_id> --name <name> [--description <text>] [--wait [--timeout <seconds>]]` — Create a snapshot via `POST /v1/vms/snapshots/create`; optional `description` is omitted when absent. There is no client `includes_memory` option: the BFF derives `includes_memory` from the VM's observed power state (including paused live VMs) and returns no running-VM memory-exclusion warning. The response carries `task_id` and `snapshot_id`; status lines go to stderr in json/yaml mode. Without `--wait`, the accept line names the task id and never claims creation completed.
- `chvctl vm snapshot restore <snapshot_id> [--expected-generation <n>] [--wait [--timeout <seconds>]]` — Destructive: restore via `POST /v1/vms/snapshots/restore` (`snapshot_id`; `expected_generation` is included only when supplied). The BFF derives the VM from the stored snapshot row and refuses running/unknown-state VMs. `--expected-generation 0` is rejected locally; on Core-managed nodes the caller must supply the positive desired generation read from `chvctl vm get <vm_id>` (absent generation sends none and Core-managed fails closed). The CLI cannot auto-fetch the generation because only the snapshot id is given and there is no snapshot-get/global-list endpoint. Requires destructive-action confirmation (typed snapshot id on a TTY, or `--yes`).
- `chvctl vm snapshot delete <snapshot_id> [--wait [--timeout <seconds>]]` — Destructive synchronous delete via `POST /v1/vms/snapshots/delete` (`{"snapshot_id": ...}`; removes the row and confined artifact). The response has no `task_id`: no task is fabricated or polled, and output reports the truthful synchronous response (stderr status mentions no task tracked when `--wait` is set). `--timeout` is validated locally when `--wait` is set. Requires destructive-action confirmation (typed snapshot id on a TTY, or `--yes`).
- `chvctl vm console <vm_id>` — Interactive serial console: fetch `GET /v1/vms/{vm_id}/console-url` (`vm_id`, `node_id`, `url`, `token`, `expires_at`), resolve relative proxied URLs against the configured BFF base (`http`→`ws`, `https`→`wss`), and connect with the short-lived token as the WebSocket subprotocol (`Sec-WebSocket-Protocol` header), never in the URL/query. Relays stdin as binary frames and PTY output raw to stdout; `Ctrl-]` (`0x1D`) detaches cleanly, and stdin EOF closes cleanly. Uses raw terminal mode only on a TTY and falls back to simple stdin otherwise. `--output json|yaml` is refused locally with a usage error because stdout would be raw console bytes; connection failures explain the unreachable/unhealthy path (VM running, node agent/address reachable). The managed proxied path `/ws/vms/{node_id}/{vm_id}/console` is served by the BFF itself on the existing HTTP listener and bridged over the existing agent mTLS gRPC transport (or Unix socket on single-host); it does not require an external proxy map to node `:8444`. Browser and `chvctl` serial console and boot-log access require the installed proxy-only nginx TLS edge (#1345); direct binary `[http_tls]` supports basic WebUI/API only, and the edge does not enable or qualify the managed relay. Legacy `agent_ws_address` direct URLs remain explicit opt-in, and the browser never connects directly to `chv-agent` in the managed path.
- `chvctl vm boot-log <vm_id> [--follow] [--interval <secs>]` — Fetch the serial console log via `POST /v1/vms/console` (`{"vm_id": ...}` → `{vm_id, content, lines}`). Without `--follow`, `table` prints raw content and `json`/`yaml` emit the response as one machine document on stdout. `--follow` polls every `--interval` seconds (default `2`; `0` rejected locally), prints appended deltas or the changed tail, writes a polling-not-streaming notice to stderr, and stops on `Ctrl-C`; `--follow` with `--output json|yaml` is refused locally. Polling only — no live-streaming claim.
- `chvctl vm import <name> --file <path>` — Import a VM from a qcow2 disk image (`POST /v1/vms/import`, the route's first in-tree client). The file is uploaded as a multipart form (a `name` field and the image as the `file` part); the server validates the qcow2 magic and rejects a non-qcow2 file with a 400 naming it. The request carries a non-empty `x-csrf-token` header — the BFF's CSRF layer requires it on multipart (JSON mutations satisfy the same layer by content type alone; the header value is a fixed marker, not a verified secret, because the platform has no CSRF token model). The response carries the server-minted VM `id`, the `name`, a `Pending` desired state, and the node-side `disk_path` the image landed at — no `task_id` (unlike the volume create/delete responses); the journaled `CreateVm` operation is observable through `task list`. The imported VM, its `-disk` volume, and the operation are stamped with the importing operator as owner, and the VM appears in `vm list` immediately

### Nodes
- `chvctl node list` — List compute nodes
- `chvctl node get <node_id>` — Show node details
- `chvctl node drain <node_id> [--allow-workload-stop]` — Drain node (block new placement; evacuate VMs; migrations are stop-the-world until #394 is proven). Running workloads are stopped only when `--allow-workload-stop` is explicitly passed.
- `chvctl node maintenance <node_id> [--enable] [--force] [--reason <reason>]` — Enter (`--enable`) or exit (omitted) maintenance mode. On entry, `--force` permits entering maintenance with workloads still running and `--reason` is recorded on the request.
- `chvctl node pause <node_id>` — Pause (cordon) a node's scheduling (`action = "pause_scheduling"`).
- `chvctl node resume <node_id>` — Resume a node's scheduling (`action = "resume_scheduling"`).
- `chvctl node remove <node_id> --reason <reason> [--allow-workload-stop]` — Admin-only node removal/tombstone; stops running workloads only with `--allow-workload-stop`. Destructive-action confirmation is required (typed node id on a TTY, or `--yes`).
- `chvctl node revoke-certificate <node_id> --reason <reason> [--certificate-serial <serial>] [--expires-at <rfc3339>]` — Admin-only certificate revocation; defaults to the node's active serial, records the reason, and optionally prunes the denylist row after `--expires-at`. Destructive-action confirmation is required (typed node id on a TTY, or `--yes`).

### Volumes
- `chvctl volume list` — List volumes
- `chvctl volume create <name> --node <node_id> --size <bytes|K|M|G|T> [--storage-class <local|iscsi|ceph|lvm>] [--max-bytes-per-sec <bytes/s>] [--max-iops <n>] [--max-bytes-burst <bytes>] [--max-iops-burst <n>]` — Create a standalone data volume on the named node. `--node` is required: standalone volumes have no VM to place them and there is no default placement node (a node the inventory says does not offer the requested class rejects the create). `--size` is **bytes-denominated** — deliberately unlike `vm create`'s GiB-valued `--disk-size-gb`: a bare number is bytes and the `K`/`M`/`G`/`T` suffixes are binary (KiB/MiB/GiB/TiB), e.g. `--size 10G` = 10737418240 bytes, bounded 1 byte ..= 64 TiB (the bound and the class vocabulary are validated client-side against the same shared definitions the BFF enforces). On a core-managed node only backend class `local` (absent or explicit, raw format, no NFS export) is qualified; non-local classes remain legacy-only. The response carries the server-minted `volume_id` and a `task_id` to feed `chvctl task watch`. Attach-at-create is not offered — `attached_vm_id` is a reserved key the BFF rejects with a 400 naming the mutate-attach path (create the volume, then attach via `POST /v1/volumes/mutate`); image seeding is likewise not offered (`seed_image_ref` is a reserved key rejected with a 400)
  Optional QoS flags set per-volume Cloud Hypervisor token-bucket limits (rates per second; bursts require their matching rate; positive bounded integers validated locally against the shared `DiskQos` rules). QoS is persisted on the volume and applied when a disk is created or newly attached; changing QoS on an existing attached disk requires detach/re-attach or VM recreation/new attachment (never live).
- `chvctl volume update-qos <volume_id> [--max-bytes-per-sec <bytes/s>] [--max-iops <n>] [--max-bytes-burst <bytes>] [--max-iops-burst <n>] | --clear [--expected-generation <n>]` — Update a volume's durable per-disk QoS via `POST /v1/volumes/mutate` (`action = "update_qos"`, `qos` object or `null`, optional positive `expected_generation`; `force` is not accepted for this action). At least one QoS flag or `--clear` is required; `--clear` is mutually exclusive with QoS flags; flag bursts require their matching rate. This replaces the whole configuration; for an existing attached disk it takes effect only after detach/re-attach or VM recreation/new attachment — it never changes a live disk's limits. The response is a synchronous audited BFF-direct update (empty `task_id`), not a dispatched VM runtime change.
- `chvctl volume attach <volume_id> --vm <vm_id> [--wait [--timeout <seconds>]]` — Attach a volume via `POST /v1/volumes/mutate` (`volume_id`, `action = "attach"`, `force = false`, `vm_id`). Without `--wait`, prints an acceptance line naming the task id; with `--wait`, polls with the shared bounded deadline (default `--timeout 900`, overflow rejected locally before any POST) and emits one combined `accepted`/`status` document in json/yaml.
- `chvctl volume detach <volume_id> [--wait [--timeout <seconds>]]` — Destructive: detach via `POST /v1/volumes/mutate` (`volume_id`, `action = "detach"`, `force = false`; the BFF resolves the attached VM from the stored row). Requires destructive-action confirmation (typed volume id on a TTY, or `--yes`). Same `--wait`/`--timeout` contract as `volume attach`.
- `chvctl volume resize <volume_id> --size <GiB> [--expected-generation <n>] [--wait [--timeout <seconds>]]` — Resize via `POST /v1/volumes/mutate` (`volume_id`, `action = "resize"`, `force = false`, `resize_bytes = GiB × 1024^3`, and `expected_generation` only when supplied). `--size` is GiB (`1..=65536`); `--expected-generation 0` is rejected locally. On Core-managed nodes resize is qualified for local raw `data` volumes growth-only with a positive `expected_generation`, either detached or attached to a VM proven `Stopped` in durable desired and observed state (status **Open — local raw detached and offline-attached growth-only qualification**), while non-local classes, qcow2/unknown images, and default online/non-stopped attached volumes remain legacy-only/refused; ADR-053 O2a implements an online path only behind a default-off internal gate where the agent does not advertise `online-volume-resize` and CP/BFF require the owning node's exact durable capability report (additive CP migration `0107_node_feature_capabilities.sql`), with no CLI change and no qualification. Growing the guest filesystem is the operator's job. Same `--wait`/`--timeout` contract as `volume attach`. `chvctl vm disk resize` is the VM-relation-checked wrapper for attached volumes (see above).
- `chvctl volume snapshot <volume_id> --name <snapshot>` — Create a volume snapshot
- `chvctl volume clone <volume_id> --name <target_volume_id>` — Clone a volume
- `chvctl volume delete <volume_id>` — Delete a standalone data volume. **Destructive and irreversible**: once the `DeleteVolume` task dispatches, the backing store on the node (the file or LV) is destroyed. While the task is in flight the volume is still listed as `Deleting`; once the task reaches terminal `Succeeded` the volume disappears from `chvctl volume list` and `POST /v1/volumes/get` returns 404, although its rows persist as a `'Deleting'` tombstone for task history and idempotent replay by a direct API caller that repeats the original `expected_generation`. `chvctl` re-reads `/v1/volumes/get` before every delete, so it does not replay: after a terminal failure the rerun sends the bumped generation and gets a 409 `CONFLICT`, and after success the get returns 404 so the rerun cannot send the delete. A terminally failed delete therefore stays visible for inspection/remediation, but rerunning `chvctl volume delete` does not dispatch again; an explicit retry path remains tracked in #522. The request is `POST /v1/volumes/delete` with the single `volume_id` (the `vm delete` body shape); the response carries the accepted `task_id` to feed `chvctl task watch` (which prints the journaled terminal-failure cause if the dispatch fails). Only standalone data volumes (`volume_kind = 'data'` — the `volume create` lineage and its clones) are deletable: a boot disk or VM-embedded volume rejects with a 400 naming the VM lifecycle. An attached volume rejects with a 400 naming the detach path (`POST /v1/volumes/mutate` with action `detach` first) — there is deliberately **no `--force` flag and no `--kind` override**. A volume with an in-flight operation rejects with a 409; a volume covered by an enabled backup schedule rejects with a 400 naming the schedule. On core-managed nodes delete is supported for detached standalone data volumes through the Core-journaled `DeleteVolume` operation (standalone `volume create` on core-managed nodes is supported only for backend class `local` raw data volumes; non-local classes remain refused/legacy-only, and VM-embedded disks remain undeletable). Successful deletion reclaims the backing store on the owning node and is irreversible; the tombstone rows remain for task history/idempotent replay.

- `chvctl volume force-reclaim-clone-target <volume_id> --confirm` — Admin-only repair for a clone target retained after a re-dispatched `CloneVolume` failure (#990). `--confirm` is required; without it the command refuses locally and explains the probe. The command also requires destructive-action confirmation (`Type the name to confirm` on a TTY, or `--yes`). In the binary, the pre-startup non-TTY refusal can supersede the `--confirm` marker check (still fail-closed with no request); with a TTY or `--yes`, the `--confirm` gate runs before destructive confirmation and any POST. With it, the service asks the owning node's agent for a read-only artifact probe of the local carrier (`{volume_id}.img`) and any in-flight `.part` sibling: a published or in-flight artifact returns `409 CONFLICT` and removes nothing, and an unreachable probe returns `503 NODE_UNAVAILABLE` (retryable, nothing removed). Only a clean probe reaches the guarded `BEGIN IMMEDIATE` reclaim, which targets only local-carrier clone targets (a non-local class such as `nfs` is refused because its export locator is not recorded without a session), deletes the target `volumes` + `volume_desired_state` rows, and writes a `ReclaimCloneTarget` audit operation in the same transaction. The command prints the node, locator, probe facts, removed row id, and audit operation id. The probe is point-in-time: make the node quiescent and stop any replayable operation first
- `chvctl volume force-release-lease <volume_id> --holder <node_id> --epoch <n> --confirm-holder <node_id> --reason <reason> --confirm force-release [--confirm-violation-reason <reason>]` — Admin-only reconciliation for a `suspect`/`fenced` NFS volume lease (D-CL1). The `--confirm` marker must be exactly `force-release` and `--confirm-holder` must repeat `--holder`; the server additionally requires `--confirm-violation-reason` to echo a `suspect` lease's reported `violation_reason`. A healthy `held` lease is refused. The command also requires destructive-action confirmation (typed volume id on a TTY, or `--yes`). In the binary, the pre-startup non-TTY refusal can supersede these command-specific marker checks (still fail-closed with no request); with a TTY or `--yes`, the marker checks run before destructive confirmation, then the command calls `POST /admin/volumes/{volume_id}/lease/force-release` and records the reason as durable evidence.
- `chvctl volume migrate <volume_id> [--to-class nfs] [--expected-generation <n>] [--export-ref <ref>] [--wait [--timeout <seconds>]]` — Offline-migrate a local raw volume to the shared NFS class. Detach the volume first; the source stays authoritative until the destination copy verifies and commits, and attach/VM start are refused meanwhile. `--to-class` accepts only `nfs`. Omitted `--expected-generation` is read from `/v1/volumes/get`; omitted `--export-ref` is derived by matching the node's fresh mount identity. With `--wait`, the command polls `POST /v1/volumes/migration-status` by the accepted operation id until a terminal phase or the `--timeout` deadline (default 7200 seconds), and exits non-zero on terminal failure or timeout. In `json`/`yaml` output, `--wait` emits one combined document (`accepted` + final or last observed `status`) on stdout, including before the non-zero exit on terminal failure or timeout, with progress/status lines on stderr.
- `chvctl volume migration-status <volume_id>` — Show the latest offline-migration status for a volume (real phase, bytes copied, digests, and any terminal error code/message).

Volume show is not implemented. No pre-`volume create` volume is deletable (every volume created before the standalone-create surface is VM-embedded lineage with a NULL `volume_kind` — the legacy-residue sweep is tracked separately in #522's design §8).

### Images
- `chvctl image list` — List disk images
- `chvctl image import <name> --url <source_url> [--format <qcow2|raw>]` — Import an image
- `chvctl image delete <image_id>` — Delete an image
- Image boot-set preparation is exposed as the additive operator/admin BFF route `POST /v1/images/prepare-boot` (inspect the image read-only, extract its matching kernel/initramfs set into the node-local managed boot artifact store, and mark the image direct-kernel capable). There is no `chvctl image prepare-boot` command in this tree; the route never modifies the source image and does not accept host path overrides.

### Networks
- `chvctl network list` — List networks
- `chvctl network create <name> --cidr <cidr> [--vlan <1-4094>] [--uplink <iface>] [--dhcp <external|chv|none>] [--mtu <1280-9000>] [--l2-segment <id>] [--migratable] [--role <management|migration|storage|tenant>] [--untagged]`: Create a network. Without access-mode flags this is the legacy host-local bridge network. With an uplink it declares an access-mode network: `--vlan` tags one VLAN on that uplink, and `--untagged` uses the uplink native VLAN. A tagged network must not also pass `--untagged`; the CLI forwards both when both flags are given, and the BFF rejects the contradictory pair with `VLAN_INVALID`. `--l2-segment` declares the shared L2 segment and is required with `--migratable`; a migratable network cannot use CHV DHCP because CHV's dnsmasq is single-host. The BFF rejects `vlan_id` outside 1-4094 with `VLAN_INVALID`, an access-mode network without an uplink with `UPLINK_MISSING`, and any trunk/VLAN-list field with `VLAN_TRUNK_UNSUPPORTED`. Access-mode networking is gated by `[network.vlan] enabled = true`; with the gate off these flags return `FEATURE_DISABLED` instead of being silently ignored. Uplinks must be declared in nwd's `[network.uplinks]`.
- `chvctl network update <network_id> [--vlan <1-4094>] [--uplink <iface>] [--dhcp <external|chv|none>] [--mtu <1280-9000>] [--l2-segment <id>] [--migratable] [--role <management|migration|storage|tenant>] [--untagged]`: Update the mutable access-mode fields (`dhcp`, `mtu`, `migratable`). `vlan_id`, `uplink_iface`, `l2_segment_id`, and `role` are network identity: once set, the BFF refuses a change with `VLAN_CONFLICT` or `ROLE_IMMUTABLE`, so create a new network and migrate VMs instead. An `l2_segment_id` that is still NULL may be set exactly once, which nwd treats as the legacy-row upgrade path.
- `chvctl network delete <network_id>` — Delete a network

### Tasks / Operations
- `chvctl task list` — List tasks/operations
- `chvctl task watch <task_id> [--timeout <seconds>]` — Poll a task until it reaches a terminal status (`Succeeded` exits 0; `Failed`/`Cancelled`/`Rejected`/`Stale`/`Conflict` exit non-zero). The watch is bounded: it gives up after `--timeout` seconds (default 900 = 15 minutes). On a terminally-failed task the watch prints the journaled cause before exiting (`Cause: <error_code> — <error_message>`, e.g. `UNSUPPORTED_BY_AGENT — snapshot_volume is unsupported in core-managed mode`) — the code and the agents' verbatim refusal text the control plane records at terminal failure (#502); a terminal task with no recorded cause prints no cause line, never a placeholder

### Users (Admin)
- `chvctl user list` — List users
- `chvctl user create <username> --password <password> [--role <admin|operator|viewer>]` — Create a user
- `chvctl user delete <user_id>` — Delete a user (takes the user id from `user list`, not the username)

### Migrations
- `chvctl migrate start <vm_id> <target_node> --pause-first [--downtime-ms <ms>] [--timeout-s <seconds>]` — Start a stop-the-world migration (the VM pauses for the full transfer). Delegates to the vm-mutate migrate path (`POST /v1/vms/mutate`) — the same route `chvctl vm migrate` drives; the two commands are equivalent entry points. **`--pause-first` is required**: live/concurrent-write migration is disabled until #394 is proven, so omitting the flag fails closed locally with a usage error and sends no request. Optional advanced CHV v53 send tuning `--downtime-ms` and `--timeout-s` are validated locally (`>= 1`) before any request; when omitted the keys are omitted from the request body and the CHV-owned defaults apply (`downtime_ms` 300, `timeout_s` 3600, `timeout_strategy` `Cancel`, `connections` 1). The CLI does not expose `timeout_strategy` or `connections`; the timeout cancellation policy remains `Cancel`. Operator role; the response carries the `task_id` to feed `chvctl task watch`
- `chvctl vm migrate <vm_id> --to <target_node> --pause-first [--downtime-ms <ms>] [--timeout-s <seconds>]` — Equivalent stop-the-world entry point with the same fail-closed `--pause-first` requirement and optional CHV v53 tuning validation/default behavior
- `chvctl migrate status <migration_id>` — Show a migration's phase and progress counters (`GET /v1/migrations/{id}`, viewer tier; unknown ids are a 404)
- `chvctl migrate cancel <migration_id>` — Request a cooperative cancel of an in-flight migration (`POST /admin/migrations/{id}/cancel` on the control-plane admin surface). **Admin role required** — an operator-role token gets a 403, and the server must be a CP admin endpoint, not a plain BFF bind. The cancel is best-effort: the migration loop observes the flag at a safe point and rolls back; the response's `outcome` distinguishes `requested` from the `already_requested`/`already_terminal` no-ops
- `chvctl migrate list` — List migrations (`GET /v1/migrations`, viewer tier)

Migration ids come from the control plane's migration machinery
(`migrate list` / `migrate status`); a migration started via
`migrate start` or `vm migrate` is tracked as an operation (`task
list`) and as a row on these read routes once the migration loop
records it.

### Health
- `chvctl health check` — Quick control-plane health check
- `chvctl health report <node_id>` — Per-node health report
- `chvctl health cluster` — Cluster-wide health summary

### Completion
- `chvctl completion bash|zsh|fish` — Generate a shell completion script on stdout. Completion is local-only: it does not load server configuration, build a TLS client, or probe the control plane. It uses `clap_complete` (permissively licensed, registry-sourced, consistent with `deny.toml`).

### Version
- `chvctl version` — Show CLI version, git commit, build date, and release channel

## Removed command groups

Two command groups that could only ever 404 were **removed** (#372 §2.2,
§2.4; DP3/DP5 of the adopted design) — their target BFF routes never
existed:

- `chvctl storage list|show|create|delete` — every subcommand 404'd;
  the backing `storage_pools` catalog is a phantom surface nothing in
  provisioning reads or writes (#379 C4; the catalog question is tracked
  in #514 — which later removed the catalog wholesale: the BFF routes,
  the CP stub routes, the UI page, and the table are gone; the storage
  inventory lives at `/volumes` and `chvctl volume list`).
- `chvctl backup list|run` — every subcommand 404'd; even repointed, the
  live `BackupWorker`'s execute is a guaranteed-fail no-op ("Backup is
  not DR" per the production-readiness declaration). The BFF's
  `/v1/backups/*` routes are now **hard-fenced** (`501 NOT_IMPLEMENTED`,
  #654), the UI's backup catalog pages and navigation are removed, and the
  `BackupWorker` scaffold only drains legacy rows.

Invoking either group now fails at argument parsing with
"unrecognized subcommand" — louder and truthful (the old behavior was a
404 from a route that never existed). Scripts carrying the muscle memory
must stop calling them; there was never a working invocation to lose.

## Repointed command group (PR 4 of #372)

The `migrate` group was repointed in PR 4 of the #372 decomposition
(design §2.3/DP4 + DP4b, adopted 2026-10-06) — every subcommand
previously 404'd against BFF routes that were never registered:

- `migrate start` now drives the vm-mutate migrate path
  (`POST /v1/vms/mutate`, wire field `target_node_id`) — the route
  `chvctl vm migrate` always used; the old `POST /v1/migrations` target
  never existed.
- `migrate cancel` now calls the control plane's admin-tier
  `POST /admin/migrations/{id}/cancel` — admin role required, disclosed
  above.
- `migrate status`/`list` read the new viewer-tier
  `GET /v1/migrations[/{id}]` routes added by the same PR (plain
  SELECTs over the real `migrations` table; previously no migration
  read surface existed at the BFF tier).

The subcommand names, arguments, and output conventions are unchanged —
only the routes behind them. There was never a working invocation to
lose (every subcommand 404'd from introduction).

## Configuration and Global Flags

| Flag | Default | Description |
|------|---------|-------------|
| `--server` | `http://localhost:8080` | BFF server URL (env: `CHVCTL_SERVER`) |
| `--token` | (from credentials) | Auth token override (env: `CHVCTL_TOKEN`) |
| `--profile` | — | Named profile from `[profiles.<name>]` in the config file |
| `--ca-cert` | — | Extra PEM CA bundle for the BFF TLS connection (env: `CHVCTL_CA_CERT`) |
| `--output` | `table` | Output format: `table`, `json`, `yaml` |
| `--yes` | off | Skip destructive-action name confirmation (required non-interactively) |
| `--allow-version-mismatch` | off | Override the build/schema handshake refusal (`#856`) |

Connection configuration resolves in this order: CLI flag, environment
variable (`CHVCTL_SERVER`, `CHVCTL_TOKEN`, `CHVCTL_CA_CERT`), selected profile,
top-level config, stored credentials (token only), then the default server URL.
The backward-compatible default remains `http://localhost:8080`; when no source
configured a server, the binary prints a hint to stderr rather than polluting
stdout.

The config file is `~/.config/chvctl/config.toml` on Linux (the platform
config dir; `XDG_CONFIG_HOME` is honored). Profiles use
`[profiles.<name>]` tables with optional `server_url`, `token`, and `ca_cert`
keys. An unknown `--profile` is a local usage error. A missing config file keeps
the defaults; an unreadable or malformed TOML config is a startup error (exit
non-zero with the parse/read error on stderr).

The credentials written by `chvctl login` live under the same platform
config dir (`~/.config/chvctl/credentials` on Linux; `XDG_CONFIG_HOME` is
honored), not `~/.chv/`.

`--ca-cert` (or `CHVCTL_CA_CERT`) reads a PEM certificate bundle and adds its
roots to the reqwest/rustls client builder; a missing, empty, or malformed
bundle is a startup error. The custom roots supplement the compiled-in roots.

## Output Contract

With `--output json` or `--output yaml`, stdout carries **only** one
machine-readable document and all status/acceptance/progress/warning lines go to
stderr; human `table` mode keeps status lines on stdout. YAML output is
generated by `serde-saphyr` (the workspace YAML serializer family, pinned 2.x
matching `chv-architecture-validate`; 3.x migration is tracked by #1024), not a
hand-built formatter. A list is emitted as one YAML document.

Machine-readable command results include: `login` emits
`{"status":"authenticated","username":...,"credentials_saved":true}`; `version`
emits one document with `client` and `server` objects (the server object reports
`status: "available"` with build identity or `status: "unavailable"` with the
reason/error); `volume migrate --wait` and every new task-bearing `--wait`
mutation emit one combined `accepted`/`status` document on success, terminal
failure, and timeout (`vm disk add --wait` combines `volume_create` and
`attach`). `vm snapshot delete --wait` is synchronous and has no task; it emits
the synchronous response as its single document (no `accepted`/`status`
wrapper). `vm boot-log`
without `--follow` emits the console response as one document; `vm console` and
`vm boot-log --follow` refuse `--output json|yaml` locally because their output
would be raw/polled console bytes. Serialization failures are returned as errors
(non-zero exit), not swallowed.

## Destructive Confirmation

Destructive commands (`vm delete`, `vm disk detach`, `vm nic remove`,
`vm snapshot delete`, `vm snapshot restore`, `volume delete`, `volume detach`,
`volume force-reclaim-clone-target`, `volume force-release-lease`,
`image delete`, `network delete`, `node remove`, `node revoke-certificate`,
`user delete`) require the operator to type the target name when prompted
(`Type the name to confirm`). Prompts are written to stderr. The typed target
is the volume id for `vm disk detach`/`volume detach`, the attachment id
(`nic_id`) for `vm nic remove`, and the snapshot id for `vm snapshot
delete`/`vm snapshot restore`. `--yes` skips the prompt. Without a TTY and
without `--yes`, the CLI refuses locally with a usage error before any
network/compatibility probe or request. Because that refusal is a pre-startup
preflight, it can supersede the command-local marker validation on `volume
force-reclaim-clone-target` and `volume force-release-lease`; the invocation
still fails closed and sends no request. With a TTY or `--yes`, the explicit
gates on `volume force-reclaim-clone-target --confirm` and `volume
force-release-lease` remain required.

## Safety Requirements
- local access only unless a future remote operator model is explicitly defined
- destructive commands require typed-name confirmation on a TTY, or explicit `--yes`; non-TTY without `--yes` refuses locally
- mutations must surface acceptance/operation context (status on stderr for json/yaml), policy check result, and operation ID
- failures must map to stable error codes
- `resize` and `delete` operations enforce quota checks and ownership validation
- `drain` operations require `Operator` or `Admin` role
