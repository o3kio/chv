# Post-rc.18 plan — close the open issues and run the first test-environment lanes

**Status:** approved for implementation (2026-12-12); scope decisions recorded
in §11. Implementation starts with W0 (lab refresh) and W3 (E04) in parallel.
**Release track:** `v0.4.0-rc.18` is **superseded** as the stable base;
`v0.4.0-rc.19` was cut and published on 2026-12-14 and opened its Stage C
window, but it is not qualified (the exact-tag real-KVM lane has not run).
**Cluster track:** `cluster-1.0` epics E01/E03/E04/E07/E08/E09, then E10/E11/E14/E13 (E12 superseded by ADR-051/E14).
**Test environment:** the three nested-KVM lab nodes on this host
(`192.168.122.11/.12/.13`), not bare metal. Every result from it is **lab
evidence**, never a qualification claim.

> This plan deliberately separates two questions that have different gates:
>
> 1. **Can `v0.4.0` be tagged stable?** — Stage C window, support matrix, and
>    key-recovery gates. Cluster epics are post-`v0.4.0` work per the program
>    brief and do not block the tag.
> 2. **Are the cluster issues done?** — each epic's own acceptance gate,
>    including the lane it names. Several of those lanes need the test
>    environment, so issue work and lab runs interleave; they cannot be
>    "finished first, tested later" without leaving the issues open.

## 1. Objective and non-claims

Close the open cluster issues with evidence, and use this host's nested lab as
the first test environment. Specifically:

- bring the three lab nodes to `rc.18` and prove a real 3-node multi-host
  topology (CP on one node, agents on the others);
- finish E01's missing package-installed 3-node lane and installer/role
  automation;
- finish E07's remaining invariants and 3-node NFS lane (the attach carrier
  already exists; the evidence doc is stale);
- deliver E04's core-managed snapshot/clone execution;
- land E08 + #893 with portable locators and commit recovery;
- run the E03 3-node VLAN lane and the E09 3-node migration lane;
- run the #480 scenario matrix (deploy, connect, migrate, storage, network,
  failure injection) and record failures, not just passes.

**Not claimed by this plan:** bare-metal qualification, a blackout SLO, 5-node
scale/soak, automatic HA/fencing (E12 superseded by ADR-051/E14), or that
`nfs` is the strategic storage architecture. Those stay with E13/E14 and their
stated lanes; E14 is design-only.

## 2. Ground truth (2026-12-12)

### Release

| Item | State |
|---|---|
| `VERSION` | `0.4.0` |
| Published candidate | `v0.4.0-rc.18`, tag on `77017121`, published 2026-12-12 |
| Exact-tag KVM lane | 6/6 m4.x pass on the tag (`48926688102`), zero FAIL/FORBIDDEN |
| Fresh-host lane | 4/4 pass on the tag (`48933597163`) |
| Stage C | opened 2026-12-12 with a clean install; day 1 only. Earliest 21-day close: **2027-01-02** |
| Stable `v0.4.0` | not tagged; needs the completed window, a current support matrix (last published rc.8), and second-custodian key recovery |

### Modes that matter

- The agent defaults to `authority_mode="core-managed"`
  (`scripts/install.sh:2094`; omitted-config test in
  `cmd/chv-agent/src/main.rs:3367`).
- In core-managed mode the Core runtime returns `Unsupported` for
  `UpdateVm`, `AttachVolume`, `DetachVolume`, `SnapshotVolume`,
  `CloneVolume`, and `SnapshotVm`
  (`crates/chv-agent-runtime-ch/src/core_runtime.rs:1328-1335`), and the legacy
  `migrate_vm` handler returns `UNIMPLEMENTED`
  (`crates/chv-agent-core/src/agent_server.rs:5298-5317`).
- The proven E07 two-node and E09 two-node lanes ran with
  `authority_mode="legacy"`, explicitly opt-in, not the shipped default
  (`docs/evidence/cluster-1.0/E07-nfs-class.md:1399-1415`,
  `docs/evidence/cluster-1.0/E09-live-migration.md:30`).
- Therefore: legacy-mode lanes can prove the storage/migration state machine,
  but they **cannot** close a core-managed gap. Any claim that the default
  install can snapshot, attach an `nfs` volume, or migrate needs the
  core-managed execution path.

### Lab

| Node | Current role | Build |
|---|---|---|
| `.11` | all-in-one (CP + agent + stord + nwd) | `0.4.0` commit `5ebc36bf`, 2026-12-11, installed outside dpkg |
| `.12` | agent + stord + nwd, not enrolled | same |
| `.13` | agent + stord + nwd, not enrolled | same |

- Nested KVM works (`nested=on,profile=host`); nodes have `svm` and
  `/dev/kvm`.
- Networks: mgmt `192.168.122.0/24`, storage `192.168.123.0/24`, migration
  `10.77.0.0/24`, tenant `10.90.0.0/24`.
- `nfs-kernel-server` is available in apt on the nodes and host but is not
  currently installed on the host.
- The manual E01 PKI path is documented and proven, but the installer refuses
  every role (`scripts/install.sh:94-121`); the existing E01 5-node lane used
  debug binaries, not packages (`docs/evidence/cluster-1.0/E01-transport.md:17-18`).

## 3. Open-issue ledger

"Proven" means committed evidence exists. "Missing" is the gate that keeps the
issue open. Sources: live GitHub, the epic docs, and the evidence files.

| Issue | Epic | Proven | Missing to close | Capability claim |
|---|---|---|---|---|
| #863 | E01 transport | mTLS enrollment, rotation, revocation, CP restart, partition, reboot on a 5-node nested lane; manual PKI scripts | package-installed 3-node lane; role/install automation; PKI script tests; docs defects (see W0) | none |
| #865 | E03 VLAN | code, schema, nwd validation, host-fixture lane, BFF placement tests | 3-node VLAN lane over a real/emulated 802.1Q trunk; migration of a VLAN-backed guest | none |
| #866 | E04 snapshot/clone | operation kinds + journal + lock-set tests; legacy handlers; BFF/CLI/UI surfaces exist | CP accept gate refuses core-managed nodes; Core adapter/executor, restart recovery, capability check, projection/status, lab lane | none |
| #869 | E07 NFS | mount probe, class/locator refusals, capacity/health, CP lease grant/epoch, stord witness, agent acquire/release/renewal/self-pause, real 2-node NFS lane; the attach carrier **does** send the `nfs` block and standby open **is** implemented (evidence §9.8 is stale) | **core-managed `AttachVolume`/`DetachVolume` still fail closed**, so the default mode cannot attach an `nfs` volume; 3-node lane; `NFS_UID_MISMATCH`; export registry/`export_ref`; UI/CLI cannot create `nfs`; operator reconciliation for `suspect`/`fenced`; doc/code error-name drift; packaged-unit `ReadWritePaths` | none |
| #870 | E08 volume migration | copy/verify/commit substrate `c53d4a02` unmerged; unit/contract evidence | #893 blockers, merge, 2-/3-node lane, kill-mid-copy | none |
| #893 | E08 follow-up | review findings enumerated | portable locator/`storage_pool_ref` swap + cross-node attach (depends E07 `export_ref`); committed-final recovery after restart; accept-crash lease re-acquire; polling by operation id | none |
| #871 | E09 live migration | E09-lab two-node real-NFS lane, handoff/phase machine, rollback/no-source-resume, most of the refusal matrix | core-managed `migrate_vm`/`cancel_migration` refusals; send-error resume race vs the no-resume rule; 3-node lane (needs E03); missing `MIGRATION_CPU_INCOMPATIBLE`/`MIGRATION_DEST_CAPACITY`/`MIGRATION_SEED_LOCAL`; no shared-mode GARP; no blackout measurement; 5-node/100-migration runs stay E13 | none |
| #872 | E10 rolling upgrade | epic/contract only | everything; depends on E09 | none |
| #873 | E11 backup | epic/contract + 501 fence | everything; depends E04 + E07 | none |
| #874 | E12 HA-lite (superseded by ADR-051/E14) | epic/spec + refusal boundary evidence only; historical, do not implement | n/a — replaced by E14 active-passive CP replication (#1112) | none |
| #1112 | E14 CP replication (replaces E12) | design-only: ADR-051, replication spec/contract, epic, analysis, DR runbook/qualification lane updates | implementation and E13 qualification evidence; depends E01/E02/E06/E09/E11 (E09/M4 and E11/M6 sequencing; E11 is key-separation/contract coordination, not runtime execution) | none |
| #875 | E13 qualification | epic/spec; existing qual lanes are single-host | scale/chaos/security/field pack | none |
| #480 | full-stack test | E01/E03/E07/E09 component lanes exist separately | one 3-node scenario matrix including live migration, storage, networking, failure injection, with results recorded | none |
| #700 | dedicated `chv-stord` user | option B accepted for `v0.4.0` (shipped `User=chv` + systemd sandbox); issue closed `not_planned`; option A deferred post-stable in [#1028](https://github.com/o3kio/chv/issues/1028) | named hardware validator; migration + stord access tests; clean-install/lifecycle/KVM requalification | none |
| #186 | VMware assessment/import | design/backlog | assessment tool + deterministic import path; non-blocking | none |

## 4. Ordering and rationale

The program brief's dependency graph still holds:
`E01 → (E02) → E03/E04/E07 → E08/E09 → E10/E11 → E14 → E13` (E12 superseded
by E14/ADR-051).

The practical order for this host is:

1. **Test environment first (W0).** Rebuild the lab into the topology every
   later lane needs: CP on one node, two agents enrolled over mTLS, `rc.18`
   binaries. This is both a `rc.18` smoke test and the substrate for E01/E03/
   E07/E09. It also flushes the runbook defects before they are automated.
2. **E01 automation (W1).** Turn the manual path into a repeatable role install
   and rerun the same topology **from packages**. This is E01's actual gate.
3. **E07 invariants + 3-node NFS (W2).** The attach carrier is already wired,
   but E08/E09 depend on the export placement (`export_ref`), the lease
   fail-closed behaviour, and the 3-node proof. E07 also owns the
   standby/stop-release semantics E09 needs.
4. **E04 core-managed snapshot/clone (W3, parallel).** Independent of the
   multi-host path and the prerequisite for E11. It uses the same Core
   executor/journal patterns, so it should be done while that context is warm.
5. **E08 + #893 (W4).** After E07's portable export placement exists; the
   locator swap must not be invented inside E08.
6. **E03 3-node VLAN lane (W5).** Needed by E09-qual preflight and by #480's
   "networking migrated" scenario.
7. **E09 core-managed + 3-node lane (W6).** After E01/E07; the two-node legacy
   lane already proved the state machine, so the work is the core-managed path
   plus the 3-node lane. E03 is only required for the VLAN-backed migration
   scenario/E09-qual, not for a bridged tenant network.
8. **#480 scenario matrix (W7).** Uses W0–W6; records failures as findings.
9. **E10/E11/E14/E13 (W8).** Sequential by dependency; E11 can start once E04
   and E07 are done even if E10 is not. E12 is superseded; E14 is design-only
   until its issue and implementation evidence exist.

E01 can close before E07/E09. E07 can close after its 3-node lane; 5-node
attach races and NFS disconnect stay E13. E09's 5-node/100-migration/SLO work
stays E13; the 3-node functional lane is the near-term gate.

## 5. Workstreams

| Wave | Workstream | Depends on | Can run in parallel with |
|---|---|---|---|
| 1 | W0 lab refresh / 3-node smoke | — | W3 |
| 2 | W1 E01 role install + package lane | W0 | W2, W3 |
| 2 | W2 E07 invariants + 3-node NFS | W0 (code can start earlier) | W1, W3 |
| 2 | W3 E04 core snapshot/clone | — | W0/W1/W2 |
| 3 | W4 E08 + #893 | W2 | W5 |
| 3 | W5 E03 3-node VLAN | W0 | W4 |
| 4 | W6 E09 core-managed + 3-node | W1/W2 (W5 for the VLAN scenario) | — |
| 5 | W7 #480 scenario matrix | W0/W2/W5/W6 | — |
| 6 | W8 E10/E11/E14/E13 | W3/W6 | E11 can start after W3+W2; E12 superseded |

### W0 — Test environment refresh (small, 1–2 days)

Goal: a repeatable 3-node multi-host topology on `rc.18`, with evidence of
enrollment, inventory, and VM lifecycle on two different nodes.

Steps:

1. Record the current lab state and node ids; preserve VMM processes and the
   lab bridges across the host-side work (the lab VMMs are not under
   `/var/lib/chv/agent/vms/`).
2. Upgrade `.11/.12/.13` to `rc.18` binaries (tarball first; packages in W1).
   Keep each node's identity (`--node-id` / recorded `node-id`).
3. Choose the CP host. Recommended: **node2** as the CP (CP + BFF), node1 and
   node3 as agents. This exercises the "CP is not the first node" shape the
   runbook describes, and the `192.168.122.0/24` management network.
4. Generate the three-CA set with `scripts/gen-multi-host-pki.sh` on node2;
   write the multi-host CP config and each agent config from
   `docs/runbooks/multi-host-pki.md`; mint one bootstrap credential per node
   with `scripts/gen-node-bootstrap-cert.sh`; start agents and wait for
   `TenantReady`.
5. Smoke: `chvctl node list` shows three enrolled nodes with endpoint
   generations; create/start/stop/delete VMs on node1 and node3 through the
   BFF; assert no cross-node volume access and no stale tombstones.
6. Fix the runbook defects found before automating them:
   - bootstrap key installed `0600` by the script vs `0640 root:chv` in the
     runbook; the agent runs as `chv` with `/etc/chv` read-only;
   - the runbook's `enroll-node` command does not exist (enrollment is
     agent-driven);
   - `DEPLOYMENT-ARCHITECTURE.md` still says multi-host is absent.

Evidence: new `docs/evidence/cluster-1.0/E01-lab-rc18-3node.md` (or a clearly
marked section in `E01-transport.md`) with node ids, cert serials redacted,
generation values, inventory, VM ids, and the exact commands. Lab only.

Exit: 3/3 nodes enrolled and `TenantReady`; VM lifecycle on two nodes; defects
fixed in docs/scripts or filed with a blocking note.

### W1 — E01 role install + package-installed 3-node lane (medium, 4–6 days)

Goal: replace the manual configuration with a supported, test-covered role
install, then rerun W0 from packages.

Recommended shape (subject to the E01 review): a dedicated
`scripts/install-cluster-role.sh` that:

- `--role control-plane`: calls `gen-multi-host-pki.sh`, writes
  `controlplane.toml` (`deployment.topology=multi-host`,
  `[tls]`, `[agent_transport] mode=tcp`, `[agent_transport.tls]`), initializes
  the DB, seeds the admin, and mints per-node bootstrap credentials/tokens;
- `--role node`: calls `gen-node-bootstrap-cert.sh`, writes `agent.toml`
  (`control_plane_addr`, `control_plane_ca_cert_path`, bootstrap TLS paths,
  `[agent.grpc]` bind/advertise/port/client CA/allowed identity), installs the
  bootstrap pair with the correct ownership/mode, and does not overwrite an
  enrolled identity;
- refuses partial/mixed shapes and never emits the all-in-one loopback config.

`install.sh --role` can delegate to it once proven; keeping the qualified
all-in-one path untouched is the lower-risk choice for the `v0.4.0` window.

Tests:

- new `tests/scripts/multi-host-pki-contract.sh`: distinct CAs, SAN/EKU, CP
  leaves do not chain to the node CA, file modes, emitted TOMLs load through
  `chv-config`;
- role-install positive/negative tests (idempotent rerun, missing CA, wrong
  node id, mixed all-in-one artifacts);
- the W0 topology rebuilt from `.deb` packages on clean nodes, including one
  agent kill/restart and reconnect with a new endpoint generation.

Evidence: E01 package-installed 3-node lane section; then close #863 with the
explicit non-claim (nested lab, no bare metal, 5-node/partition work remains
E13).

Risks: installer shell complexity; token expiry divergence (the API path seeds
no expiry, the SQLite fallback one hour); CP certificate rotation/expiry has no
alert. Record unfixed items in E01's "Not run"/follow-ups rather than silently
claiming them.

### W2 — E07 completion + 3-node NFS lane (medium–large, 8–12 days)

Goal: refresh E07's truth, close its remaining invariants (including the
default-mode attach gap), and prove the class on three hosts. The attach
carrier **already** sends the four-option `nfs` locator block
(`node_client.rs:2412-2440`, `orchestrator.rs:1586-1622`) and standby open is
implemented (`handlers.rs:385-413`); the evidence doc's "not implemented"
claims are stale.

Work:

1. **Refresh the evidence doc first** (`E07-nfs-class.md` §9.8 and standby/open
   status) and reconcile the code/doc error-name drift
   (`MIGRATION_DISK_BUFFERED_IO` vs `NFS_BUFFERED_IO_NOT_MIGRATABLE`,
   `MIGRATION_DEST_PATH_MISMATCH` vs `NFS_PATH_MISMATCH`).
2. Implement core-managed `AttachVolume`/`DetachVolume`: extend the legacy
   Core adapter to journal the commands, execute them in
   `core_runtime.rs` (stord open + hotplug `add_disk`/`remove_device`), and
   keep the single-writer lease acquire-before-open. Today both are
   `Unsupported`, so the default mode cannot attach an `nfs` volume.
3. Fix the buffered-I/O **fail-open**: when the disk fragment is absent or
   unparseable, the agent logs and continues, so the migration preflight sees
   an empty buffered set (`cache.rs:1320-1367`). Persisted config must fail
   closed before a migratable `nfs` disk is admitted.
4. Add `NFS_UID_MISMATCH` (compare the probe's UID/GID to the cluster
   identity); today it is report-only.
5. Add the portable export placement E08/#893 needs: an `export_ref`/registry
   (new migration + store + resolver). E07 owns this because #893 names it as
   the dependency; do not let E08 invent a second locator model. If review
   defers it, #893 stays explicitly blocked rather than silently absorbed.
6. User-facing gaps: add `nfs` to the WebUI volume-create vocabulary (the
   backend already accepts it) and fix the `chvctl` help text.
7. Operator reconciliation for `suspect`/`fenced` lease rows (force-release
   with recorded evidence); today a `suspect` row locks out with no supported
   remediation and `fenced` has no producer.
8. Build a cheap **single-node hermetic NFS harness** (in-guest NFSv4.2 server,
   unconfined daemons, no `#[ignore]`) covering: no-grant open refused,
   witness epoch fence, destroy under live lease refused, detach release,
   CP-unreachable fail-closed open, renewal→pause→stop→`write_unfenced`, and
   the witness-identity regression. This runs in CI and de-risks the lab.
9. 3-node lane: same export mounted at the same path on all three nodes;
   create raw `migratable` volume, attach on node1, read on node2, refuse a
   second writer, detach, destroy; verify witness and CP epoch. Run it in
   core-managed mode; keep a legacy-mode run only as a comparison, not the
   claim.
10. Platform hardening: the packaged units' `ReadWritePaths` do not include the
    export (D2). Ship a documented drop-in or a config-driven unit; do not
    silently widen `ProtectSystem`.

Exit: #869's 3-node lane and remaining invariants; 5-node race/disconnect/
ENOSPC/ESTALE stay E13.

### W3 — E04 core-managed snapshot/clone (large, 10–14 days, parallel)

Goal: make `SnapshotVm`/`SnapshotVolume`/`CloneVolume` execute through the Core
executor with durable journal/restart semantics.

Work:

1. Remove the CP accept-time refusal for the snapshot family on core-managed
   nodes (`lifecycle.rs:483-536`, `:2253`) and route the request through the
   Core operation path instead of the legacy RPC dispatch.
2. Extend the legacy Core adapter/intents or add a direct submission path for
   `SnapshotVolume`/`CloneVolume`/`SnapshotVm`; the adapter today covers only
   the five VM lifecycle mutations.
3. Runtime execution in `crates/chv-agent-runtime-ch/src/core_runtime.rs` for
   the three operation kinds, using the existing stord prepare calls and
   volume/VM locks; no second writer on the source.
4. Journal/restart dispositions: resume, `OPERATION_IN_DOUBT`, and the
   clone-source lock fallback (the executor's comment at
   `crates/cellhv-core-executor/src/lib.rs:160-166` explicitly says this must
   be revisited before enabling clone).
5. Local-file backend mechanics for raw and qcow2, including capacity refusal.
6. Replace the fail-closed arms in `crates/chv-agent-core/src/agent_server.rs`
   behind a capability check; keep the refusal for unsupported backends.
7. Verify the existing BFF/CLI/UI surfaces project Core operation status and
   errors correctly (they already exist for the legacy path).
8. Single-node lab lane: stopped-VM snapshot, running-VM pause/snapshot/resume,
   clone, agent restart mid-copy; 3-node lane if the lane budget allows.

Exit: #866's scope; cross-host/shared-storage snapshot/clone remains E11.

### W4 — E08 + #893 (medium, 5–8 days, after W2)

Rebase/merge the `feat/e08-volume-migration` branch (`c53d4a02`, no merge
conflicts with current main), then close the three blockers:

1. portable locator / `storage_pool_ref` swap and cross-node attach, using
   E07's export placement rather than a new E08 column;
2. committed-final recovery after stord/CP restart (adopt or guarded discard);
3. lease re-acquisition/recovery between accept-journal and grant.

Lower-priority review items (basenames in status, typed error mapping, poll by
operation id) go in the same PR if cheap, otherwise a follow-up. Run the 2-node
offline copy/verify/commit/rollback lane and a kill-mid-copy case. Close #893;
#870 can close after the 3-node start-on-node-b check or be explicitly scoped
to the 2-node lane with the 3-node remainder on E13.

### W5 — E03 3-node VLAN lane (medium, 4–6 days)

Goal: exercise the merged VLAN code on three nodes and a real/emulated 802.1Q
trunk, then migrate a VLAN-backed guest.

Work:

1. Build the trunk/access topology on the lab (host bridge with VLAN filtering
   or a managed switch if available). Record whether it is a switch or a
   Linux-bridge emulation; do not call the emulation "real switch".
2. Create a VLAN network, place a VM on each node, verify tag isolation and
   DHCP/lease behavior with real dnsmasq.
3. Migrate a VLAN-backed guest across nodes (with E09 W6 if not already
   possible in the legacy lane).
4. Record the pre-E03 empty-capability refusal and the post-E03 placement path.

Exit: #865's 3-node lane; 5-node/real-hardware stays E13.

### W6 — E09 core-managed execution + 3-node lane (medium–large, 6–10 days)

The two-node E09-lab already proves the phase machine and handoff in legacy
mode, and the CP shared state machine is mode-agnostic. The blocking surface is
two explicit agent refusals (`migrate_vm`, `cancel_migration`), plus a latent
resume race that must be fixed before any longer lane.

Work:

1. **Fix the resume race first.** `source_should_resume_after_send_failure`
   resumes the paused source on a non-timeout error after `send_migration`, but
   `wait_for_send_completion` treats a CH-resumed source as a definitive send
   failure. A transient API error can therefore resume the source after the CP
   has recorded `send_invoked_at`, violating no-resume. Fix the predicate and
   add a regression test that fails on the old code.
2. Replace the core-managed `migrate_vm` refusal with a dispatch into the
   existing shared source/destination arms, preserving intent-before-send and
   no-resume; do the same for `cancel_migration`.
3. Write the single-writer justification: migration does not mutate Core-owned
   desired state outside the CP orchestration (the CP owns the durable
   `migrations` row, placement commit, and volume lease epoch). If review finds
   a Core-owned mutation, add the Core operation kind instead of bypassing the
   journal.
4. Verify the destination standby create in core mode (created, not booted;
   `serial_mode=off`), the `handoff_prepared` ticket, and activation E+1.
5. 3-node lane: source → destination → third node as the CP observer; run
   repeated migrations, inject destination pre-cutover failure, CP restart
   post-cutover, and cancel. Measure wall-clock cutover but do **not** claim
   the blackout SLO.
6. Keep `pause_first=true` + `shared_storage_memory` refused with
   `MIGRATION_PAUSE_FIRST_UNSUPPORTED`.

Out of scope here: `MIGRATION_CPU_INCOMPATIBLE`, `MIGRATION_DEST_CAPACITY`,
`MIGRATION_SEED_LOCAL`, shared-mode GARP, `blackout_clock_verified`, 5-node and
100-migration runs. Those stay E09-qual/E13 and are recorded as not run.

Exit: #871's functional 3-node lane and the core-managed path; E09-qual's
5-node/SLO claims stay E13 and are not made here.

### W7 — #480 scenario matrix (small–medium, after W0/W2/W5/W6)

Run and record, on the three nested nodes:

- 3-node deploy and connect;
- VM lifecycle on each node;
- storage: local raw and `nfs` raw create/attach/detach/destroy;
- live migration and network continuity (tenant/VLAN);
- failure injection: agent kill/restart, node reboot, storage disconnect,
  migration cancel, CP restart;
- fabric extension boundary (what is and is not claimed for distant nodes).

Close #480 only if the matrix runs; file every failure as an issue rather than
hiding it in the evidence prose.

### W8 — Later epics (after the above)

- **E10** rolling upgrade: compatibility matrix, CP-first, drain by migration,
  durable per-node state. Depends W6.
- **E11** backup/restore: pause-snapshot-resume, NFS export, manifests,
  restore validation. Depends W3 + W2; can run before E10 if capacity allows.
- **E14** active-passive control-plane replication and recovery: verified
  bundles, durable peer ack, optional S3, manual fenced promotion, sync UI.
  Depends E01/E02/E06/E09/E11 (E09/M4 and E11/M6 sequencing; E11 is
  key-separation/contract coordination, not runtime execution; ADR-051;
  supersedes E12 HA-lite host fencing/restart). E12 is historical only.
- **E13** qualification: 3/5-node scale, 40–100 VMs, chaos, security, support
  matrix, field evidence.
- **#700** dedicated `chv-stord` user: option B accepted for `v0.4.0`
  (shipped `User=chv` + systemd sandbox); issue closed `not_planned`. Option A
  is post-stable and tracked in [#1028](https://github.com/o3kio/chv/issues/1028);
  it needs a named hardware validator and migration/stord access tests.
- **#186** assessment/import: backlog, non-blocking.

## 6. Stable `v0.4.0` track (parallel, does not wait for E01–E09)

| Gate | Action |
|---|---|
| Stage C window | run day-2+ checks on the clean `rc.18` host daily/periodically; record in `docs/plans/2026-11-05-v0.4.0-field-qualification.md`; earliest close 2027-01-02 |
| Support matrix | produce an `rc.18` matrix; the last published one is rc.8 |
| Key recovery | second-custodian recovery exercise |
| Exact-tag evidence | already recorded; keep the head-lane authorisation separate |
| Tag | signed annotated tag, release workflow approval, `make_latest` only for stable |

> **2026-12-14 update:** the rc.18 window is **superseded** and is not the
> operable window. rc.19 replaces it: it was cut from the frozen tree and
> published on 2026-12-14, and a fresh 21–30 day window opened with the clean
> rc.19 install that day. The fresh-host lane passed locally at the tag; the
> exact-tag real-KVM lane on the rc.19 ref has **not run**. See
> [`docs/release/current-status.md`](../release/current-status.md)
> and the rc.18 → rc.19 amendment in
> [`docs/plans/2026-11-05-v0.4.0-field-qualification.md`](2026-11-05-v0.4.0-field-qualification.md).
> The `rc.18`/`2027-01-02` entries above are retained as the superseded plan.

Day-2+ checks that were planned for the clean `rc.18` host: VM
create/start/stop/delete and drift, network create/attach/delete, local volume
lifecycle, agent restart and adoption, control-plane restart, audit/task
visibility, and a fresh `chvctl` command surface check. Keep the exact commands
and observed drift counts; do not summarize a failure as a pass. **This
paragraph is retained as the superseded plan.** The rc.19 window runs the
equivalent checks on the clean rc.19 host; day 1 (the #857 create → start →
delete drill) is recorded in
[`docs/evidence/production-readiness/v0.4.0-rc19/clean-install-day1.md`](../evidence/production-readiness/v0.4.0-rc19/clean-install-day1.md).
The day-2+ checks have not run.

If the user wants cluster epics included in `v0.4.0`, the stable tag must wait
for them and the window must be interpreted accordingly. Recommendation: do
**not** couple them; the program brief already targets cluster-1.0 post-
`v0.4.0`.

## 7. Evidence and claims

Every lane gets its own evidence section with:

- source commit + binary/package hashes;
- topology, authority mode, and PKI/cert serials (redacted);
- exact commands and the observed results;
- explicit "not run" table and non-claims;
- lab-only vs package-installed vs bare-metal boundary.

Claim rules:

- Legacy-mode results never close a core-managed gap.
- A nested-lab lane never becomes "MULTI-HOST-VERIFIED" or a production/KVM
  qualification.
- A single-kernel container or fresh-host run is not migration/storage
  evidence.
- No blackout SLO without `blackout_clock_verified` and the 3/5-node runs.

## 8. PR and merge protocol

- One branch/PR per workstream or defensible slice; commits verified-signed.
- Review loop with a subagent until no findings remain; fix or explicitly defer
  each finding with a linked issue.
- Merge commits, not squash, to preserve evidence SHAs.
- Before merging to protected `main`: add the temporary self-bypass actor to
  ruleset `17358522`, merge, remove the actor immediately, then verify all five
  rules (`deletion`, `non_fast_forward`, `required_signatures`,
  `pull_request`, `required_status_checks`).
- Update `docs/release/current-status.md` only when the release state changes,
  not for cluster evidence.

## 9. Validation ladder

Per slice:

```bash
cargo check -p <package>
cargo nextest run -p <package> --no-fail-fast
cargo clippy -p <package> --all-targets -- -D warnings
cargo fmt --all --check
```

Before declaring a slice complete: the repository full gates
(`cargo nextest run --workspace --no-fail-fast`,
`cargo test --workspace --doc`, workspace clippy/build, `ui` build) as
required by `AGENTS.md`. Shell install/PKI changes add their script tests and a
clean-host/package smoke.

## 10. Risks and blockers

| Risk | Impact | Mitigation |
|---|---|---|
| Core-managed runtime refuses the operations the issues target | lanes pass only in legacy mode, issues stay open | sequence W2/W3/W6 to implement the runtime paths, not just test them |
| E09 core-managed migration is a side-effect path outside the Core journal | either a single-writer violation or an unnecessary new operation kind | require the written justification in W6; add the Core operation only if review finds a Core-owned mutation |
| E09 send-error resume race | source resumes after the CP recorded send, violating no-resume | fix before the 3-node lane; regression test on the old code |
| E07 buffered-I/O preflight fails open on an unparseable fragment | a non-O_DIRECT migratable disk can enter migration | persist/fail closed; add a test for absent and malformed fragments |
| E07 `suspect` lease has no operator remediation | a failed race needs database surgery | add force-release with recorded evidence before the 3-node race lane |
| E07 core-managed attach/detach is `Unsupported` | default install cannot attach an `nfs` volume; lane would only prove legacy mode | implement the Core adapter/runtime path in W2, or explicitly record the gap and keep #869 open |
| E07 export registry/`export_ref` is missing | E08's cross-node attach cannot land | W2 owns it; do not invent a locator in E08 |
| Lab is nested KVM and `rc.18` runs outside dpkg | not package evidence | W1 rebuilds from packages; keep lab vs package vs bare-metal boundaries |
| Installer role work destabilizes the qualified all-in-one path | `v0.4.0` regression | separate role installer; leave `install.sh` all-in-one untouched until proven |
| Bootstrap key mode and token-expiry defects | enrollment failures / long-lived tokens | fix in W0/W1 and test |
| Stage C window runs only 21–30 days | stable tag waits until 2027-01 | run checks continuously; do not shorten silently |

## 11. Decisions (confirmed 2026-12-12)

1. **Stable `v0.4.0` scope:** ship on the release gates alone; cluster-1.0
   continues after the tag. The Stage C window and support matrix are not
   coupled to E01–E09.
2. **First environment topology:** CP on node2; node1 and node3 are enrolled
   agents.
3. **Near-term tranche:** W0 first, then W1 + W2 in parallel with W3.
4. **E09 core-managed:** enable the proven shared path in core-managed mode
   behind the written single-writer justification, after fixing the send-resume
   race. Do not add a Core operation kind unless review finds a Core-owned
   mutation.
5. **E07 default-mode attach:** implement core-managed
   `AttachVolume`/`DetachVolume` and run the 3-node NFS lane in the shipped
   default mode.

E08: land `c53d4a02` with the #893 fixes in one PR; merging the substrate first
would ship a path that cannot swap the locator or recover a committed copy.

Implementation starts with W0 (lab refresh) and W3 (E04) in parallel, because
they touch different files and neither depends on the other.
