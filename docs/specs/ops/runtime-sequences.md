# Runtime Sequences

## Boot sequence
1. host OS starts
2. installer-provided prerequisites are verified
3. `chv-agent` starts and loads the local durable cache
4. Current implementation: `chv-stord` and `chv-nwd` start in parallel. Target
   after ADR-028 integration: Volvisor and `chv-nwd` start in parallel; `chv-stord`
   remains only while legacy-owned volumes exist.
5. `chv-agent` evaluates service readiness
6. node reports `HostReady`, then `StorageReady`, then `NetworkReady`
7. node enters `TenantReady`
8. control plane may schedule new workloads

## VM create sequence (current implementation)
1. control plane issues `CreateVm`
2. `chv-agent` validates node readiness and desired-state generation
3. `chv-agent` asks `chv-stord` to open/prepare required volumes
4. `chv-agent` asks `chv-nwd` to ensure topology and attach NICs
5. `chv-agent` prepares Cloud Hypervisor config and API socket
6. `chv-agent` launches the Cloud Hypervisor process
7. `chv-agent` boots the VM via the local API socket
8. observed state is reported upstream

## Volume attach sequence (current implementation)
1. desired attach arrives
2. `chv-agent` validates VM and node state
3. `chv-agent` calls `AttachVolumeToVm` on `chv-stord`
4. `chv-stord` returns export metadata
5. `chv-agent` performs the VMM hotplug action
6. result is reported through telemetry

The existing attach path can hot-plug a reachable VMM and stages
`vm-config.json` when the VMM is absent, but it is not a qualified live-KVM
online-attach claim and is not token-gated. See ADR-053 below for the proposed
online contract and boundaries.

Disk identity (#1251): create, reconcile, and live hot-add derive a stable
20-byte virtio-blk `serial` (`chv` + first 17 lowercase hex chars of
`SHA-256("chv-virtio-blk-serial-v1:" + durable_volume_id)`) from the durable CHV
volume id (`storage_ref`, never an ephemeral attachment id) and include it in
the Cloud Hypervisor payload and persisted `vm-config.json`, while the seed ISO
stays serial-less. Linux guests see `/dev/disk/by-id/virtio-<serial>` (read-only
in VM Hardware → Disks and summary attachments); newly created/hot-added disks
keep the same serial across respawn, replay verifies the live serial, and a
pre-serial persisted config is refused for serial-aware operations and requires
VM recreation/rebuild through the create path (or config regeneration), not
merely a cold boot. Legacy `AddDiskRequest` has no separate volume-id field and
uses its non-empty safe `disk_id` as that durable fallback.

## Online volume resize / disk attach / NIC attach (ADR-053; O2a volume resize, O2b disk attach, and O2c live NIC attach default-off)

These sequences are the ADR-053 target contract, with O2a/O2b/O2c implemented
only behind internal default-false CP/BFF gates. The agent does not advertise
`online-volume-resize`, `online-volume-attach`, or `online-nic-attach`, while
CP/BFF admission requires exact `core-managed` authority and the owning node's
exact durable capability report (reusing additive CP migration
`0107_node_feature_capabilities.sql`; no new Core/CP migration;
absent/empty/stale/malformed reports fail closed `FEATURE_UNAVAILABLE` before
journaling and dispatch rechecks withdrawal), no UI/CLI control, and no
live-KVM or guest-network qualification. Default online requests remain
refused. Production enablement requires the corresponding default-off
compatibility token (`online-volume-resize`, `online-volume-attach`,
`online-nic-attach`) and strict desired+observed `Running` admission before
journaling; absent token/authority or unqualified state/class/format/ownership
fails closed, malformed/partial online fields are refused, and no path may
stop/restart the VM or fall back to stopped/legacy effectors. Stopped/offline
canonical requests/digests stay byte-compatible; old peers/legacy paths fail
closed on online intent.

1. **Online volume resize.** CP/BFF admits explicit online resize with durable
   `attached_vm_id` + exact `attachment_id`, positive generation, growth-only
   local raw `data` bounds. Core journals `ResizeVolume` with volume+VM locks.
   Stord grows the exact local carrier under the per-volume gate/durable claim
   while allowing only the matching active session `(volume_id,
   attachment_handle = attachment_id)` bound to the VM and keeps it open. Only
   after durable storage growth does the runtime call `adapter.resize_disk` for
   the exact disk id/size on the reachable running VMM. Both steps must be
   observed before success; proven-not-applied device failure records a
   storage-grown/device-pending partial state; ambiguous/lost-reply enters
   `InspectRequired`; no truncate/close/restart rollback. Guest must rescan/
   detect capacity and grow filesystems.
2. **Online disk attach.** `AttachVolume` carries additive explicit `online`
   intent plus a safe exact `attachment_id != volume_id`; absent/default fields
   preserve offline behavior. CP/BFF gate `online-volume-attach` and require
   exact `core-managed` authority, the owning node's exact durable capability
   report, local raw `data` volume, clean detached ownership, no lease/copy/
   migration conflict, and a strictly Running VM before journaling. Core
   validates and journals the desired attachment with VM lock; the desired
   attachment remains distinct from observed device/session truth. Runtime
   proves strict Running under durable authority, opens/attaches stord with
   `OpenVolumeRequest.attachment_id` (distinct protocol attachment handle vs
   backend-derived handle), then calls `adapter.add_disk` with the exact disk
   id/image type on the reachable Running VMM. Success requires observed VMM
   device presence (`AddedDiskObservation::Present`), not RPC acceptance alone,
   and records durable step evidence in existing Core events. VMM `NotFound`/
   unreachable/non-running under online intent is a typed failure with no
   `vm-config.json` next-boot staging, no stop/restart/recreate, and no legacy
   `AddDisk`/`add_disk` fallback. Proven `AttachDiskNotApplied` unwinds the new
   session via detach/close; other/ambiguous outcomes preserve the session and
   surface typed failure/`InspectRequired` without destructive rollback or
   blind resend. Guest must enumerate/detect the new disk; no guest filesystem
   automation is claimed.
3. **Live NIC attach.** CP/BFF admits `AttachNetworkRequest.online` only for a
   strictly Running target with the enabled internal gate, exact `core-managed`
   authority, and owning-node durable `online-nic-attach` capability report.
   Admission requires an access-mode network, explicit safe attachment id
   distinct from the network ref/derived `<vm_id>-<network_ref>` id/VM id,
   canonical MAC, complete explicit IPv4 addressing, and no duplicate/conflict;
   online detach/replace are refused and stopped/offline B1 behavior stays
   byte-compatible. Core journals a distinct live operation with VM lock and
   online correlation/authority. nwd ensures topology/firewall and
   transactionally attaches the port/tap/DHCP with canonical
   `<attachment_id>::<network_ref>` identity under its per-network
   serialization; runtime then calls `adapter.add_net` with the exact new NIC
   id/tap/MAC on the reachable running VMM, observes device presence, and
   atomically upserts `vm-config.json` (temp write, fsync, rename, directory
   sync, readback verify) with metadata sidecar/seed convergence and durable
   step events. Proven pre-device failure rolls back only newly created
   port/tap/DHCP state with typed `NetworkAttachmentRollbackFailed`;
   proven-not-applied `add-net` rolls back the new port while preserving
   reused-tap ownership; ambiguous/lost-reply preserves the port and enters
   `InspectRequired`; post-device/config-write failure preserves the live
   NIC/port for idempotent config convergence; no duplicate `add_net` retry,
   no stop/restart/legacy fallback, and no duplicate NIC/port. Guest must
   discover/configure the NIC; host port/device existence is not guest-online
   proof. Live detach and replace remain stopped-only.

After Volvisor integration, new Volvisor-owned volumes use the agent's
Volvisor adapter for storage preparation and attachment fencing. The agent
still performs VMM hotplug and reports the observed attachment phase. Legacy
volumes continue through `chv-stord` until explicit owner migration; the two
services never mutate the same volume.

## Network exposure sequence
1. desired exposure arrives
2. `chv-agent` validates policy
3. `chv-agent` calls `ExposeService` on `chv-nwd`
4. `chv-nwd` applies routing/NAT/firewall/LB config
5. health result is reported upstream
