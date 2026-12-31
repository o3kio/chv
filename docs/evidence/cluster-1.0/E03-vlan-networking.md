# E03 — access-mode VLAN networking

**Status:** local code and host-fixture verification complete; the 3-node and
5-node KVM lanes, a real 802.1Q switch, real dnsmasq leases, and live migration
of a VLAN-backed guest were **not** run in this environment (see “Not run”).
**Program:** `cluster-1.0`
**Epic:** E03 (network model / ADR-032)
**Spec:** [cluster network VLAN spec](../../specs/cluster/cluster-network-vlan-spec.md)
**Capability claim:** none. This is not a production, hardware, or multi-host
qualification.

## Environment

| Field | Value |
|---|---|
| Source | `feat/e03-vlan-networking`, rebased on main `6268ae34`; review-fix commits |
| OS | Linux (container host), single kernel |
| Privileges | root + `CAP_NET_ADMIN`; host fixture run inside `unshare -n -m` |
| Kernel datapath | `ip` / Linux bridge / 802.1Q VLAN / bond |
| Database | SQLite in-memory through `run_migrations` |
| Real switch | none |
| 3-node / 5-node KVM | not available in this environment |
| dnsmasq | not installed; no real lease was exercised |

## 1. Scope verified

The access-mode model is one VLAN per network, realized per host as
`<uplink>.<vlan>` enslaved to a deterministic per-network bridge, with
untagged VM taps. There is no trunking and no VLAN-aware filtering.

Verified here:

1. **Uplink safety.** The config boundary rejects reserved management/migration
   interfaces, unknown roles, duplicate uplinks, invalid MTUs, and interface
   names over the 15-byte Linux limit. nwd additionally reads the live link and
   refuses a missing, administratively-down or `NO-CARRIER`, already-mastered,
   IP-bearing, non-physical, or too-small-MTU uplink, and rejects a derived
   `<uplink>.<vlan>` name that exceeds IFNAMSIZ. The reserved set is an explicit
   operator list, and `parse_ip_link_kind` is a denylist of known virtual kinds;
   an unknown-but-wrong link is caught only by the live state/master/address
   checks.
2. **Device ownership.** nwd records `vlan_device_owned` when it creates the
   `<uplink>.<vlan>` device. Re-ensuring the same identity preserves that bit.
   Teardown deletes only CHV-owned subinterfaces; an operator-created device is
   reused, validated, and left in place. The per-network bridge carries
   `chv:network:<network_id>`; teardown verifies that alias before deleting a
   bridge, including the journal-loss derived-names path. Adoption of an
   existing derived-name link fails closed unless it is really a Linux bridge
   and does not already carry another network's CHV alias.
3. **Identity reuse after delete.** `0089_network_vlan_fields.sql` adds
   `l2_identity_active`, maintained by `network_desired_state.desired_status`.
   Both unique indexes (`(uplink, vlan)` and untagged-uplink) are active-only,
   so a `Deleting` tombstone stops reserving a live L2 identity while keeping
   its audit fields. Delete → recreate with the same identity succeeds; a live
   conflict still fails.
4. **Gate-off restart safety.** A journaled access-mode topology replayed while
   `network.vlan.enabled = false` is preserved from the journal (no re-apply),
   warned about, its policies recovered, and the daemon keeps serving. New
   access-mode applies remain refused; an explicit delete still tears the
   topology down.
5. **Control-plane fragment path.** `ApplyNetworkDesiredState` enforces the
   gate, the resolved access-mode shape (VLAN range, uplink required, MTU,
   DHCP/role enums, untagged contradictions, migratable segment), the L2
   identity immutability rules, and preserves an omitted `network_class`. An
   access-mode fragment that omits `dhcp_mode` resolves to `external` once and
   that resolved value is what the store writes (no NULL→`chv` mismatch).
6. **Placement and host capability probe.** A pre-E03 agent that persists an
   empty capability list is treated as legacy "bridge only", but only for a
   network whose row is genuinely legacy-compatible: class `bridge`/unclassed,
   `dhcp_mode` `chv`/NULL, MTU 1500/NULL, role `tenant`/NULL, not migratable,
   no `l2_segment_id`, no VLAN, and no uplink. A bridge row carrying post-E03
   intent is refused on that agent (it would run CHV DHCP or the wrong
   MTU/role), while `vlan-access` and a named uplink stay fail-closed. A
   non-empty list is binding for every class. The inventory advertises
   `vlan-access`, `vlan-uplink:<name>`, and `vlan-uplink:<name>:mtu=<n>` only
   when the gate is enabled, at least one uplink is declared, **and** the
   shared read-only `chv_common::vlan_support` probe proves the running host
   kernel can realize 8021q VLAN links. Positive proof is `/sys/module/8021q`
   or `/proc/net/vlan`, built-in `CONFIG_VLAN_8021Q=y` (plain config or gzip
   `/proc/config.gz`), `modules.builtin`, or loadable module metadata:
   `modules.alias` must map `alias rtnl-link-vlan 8021q`, `modules.dep` must
   list an exact `8021q.ko`/`.ko.gz`/`.ko.xz`/`.ko.zst`/`.ko.bz2`/`.ko.lz4`
   module whose module file and full recursive dependency closure exist under
   the module root, with an explicit `modules.dep` metadata entry for every
   closure node (a present leaf file with no metadata entry is not accepted),
   and neither `/proc/cmdline` (`module_blacklist=` entries) nor modprobe config
   (`/etc/modprobe.conf`, `/etc/modprobe.d`, `/run/modprobe.d`,
   `/usr/lib/modprobe.d`, `/usr/local/lib/modprobe.d`, `/lib/modprobe.d`) may
   blacklist `8021q` or carry any `install 8021q ...` override (all install
   overrides fail closed unless support is otherwise proven). Gzip
   `/proc/config.gz` (and plain configs) enforce a hard `MAX_CONFIG_BYTES`
   decompressed/read limit and fail closed when exceeded. `.ko.sign` and
   unknown suffixes are rejected, `modules.dep` paths must be relative and
   canonically confined under the module root (no absolute/traversal/symlink
   escape), `CONFIG_VLAN_8021Q=m` alone is not proof, and a directory scan is
   never accepted as a fallback. A requested uplink must be advertised exactly.
   Container/minimal-host assumption: the probe inspects the mount namespace
   visible to the agent/nwd; a containerized daemon must bind-mount the matching
   host `/lib/modules` (or expose the matching config/`/proc/config.gz`),
   otherwise a modular 8021q host fails closed and its VLAN capability is
   withheld.
7. **API validation.** The BFF rejects unknown top-level network fields, an
   explicit `trunk`/trunk-list request, a contradictory
   `untagged = false` + uplink + no tag, and reads back the resolved `untagged`
   flag. DHCP/DNS scope writes derive from `dhcp_mode`; `external`/`none`
   clear a stored CHV scope.
8. **Scope authority.** nwd refuses a DHCP/DNS scope whose topology is not
   `dhcp_mode = chv` and now also refuses an unknown network with a typed
   not-found (a scope cannot exist without an applied topology). The agent
   client inspects the nwd `Result.status`; a `DHCP_SCOPE_NOT_CHV` or other
   non-OK reply becomes a `NetworkUnavailable` error instead of silent success.
9. **Migration.** A pre-E03 network keeps the safe host-local defaults
   (`migratable = 0`, `dhcp_mode = chv`) and is refused for live migration with
   an actionable reason naming `uplink_iface`, `l2_segment_id`, and the upgrade
   behavior. Declared uplink MTUs are treated as operator intent; nwd checks
   the measured link MTU at realize time, and migration refuses an undeclared
   or host-mismatched MTU rather than guessing. Shared-storage migration keeps
   the full ADR-032 preflight (refusing NAT, overlay/VXLAN, CHV DHCP,
   non-migratable or identity-incomplete networks) and, for access-mode/VLAN
   networks, requires both endpoints to advertise `vlan-access` with matching,
   sufficient uplink MTUs. Legacy pause-first `local_precopy` uses only that
   extracted access-mode/VLAN capability and uplink-MTU proof: legacy
   host-local, NAT, overlay, and non-shared-memory VMs remain admissible
   pause-first fallbacks, while an access-mode/VLAN NIC without both-host
   capability is refused before any operation, migration, audit,
   lease/handoff, event, or destination staging/tombstone side effect with a
   typed refusal (`FAILED_PRECONDITION`/`MIGRATION_UNSUPPORTED_NETWORK`). nwd
   independently checks the same probe for a new tagged topology and for active
   tagged topology recovery, returning typed `VLAN_UNSUPPORTED` before any host
   command/journal write or executor mutation. An already-applied tagged
   topology stays idempotently replayable when the probe reports false;
   bridge-only and untagged access-mode topologies remain accepted because they
   do not create an 8021q link.

## 2. Commands and observed results

All commands were run from the worktree root with
`CARGO_TARGET_DIR=/tmp/opencode/chv-target` (shared build directory).

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast
cargo test --workspace --doc
```

Host fixture (real `ip` datapath; private network namespace):

```bash
unshare -n -m bash -c '
  mkdir -p /run/netns && mount -t tmpfs tmpfs /run/netns
  ip link add d0 type dummy && ip link add bond0 type bond mode active-backup
  ip link set d0 master bond0 && ip link set bond0 up mtu 9000
  ip link add d1 type dummy && ip link add bond1 type bond mode active-backup
  ip link set d1 master bond1 && ip link set bond1 up mtu 9000
  cargo test -p chv-nwd-core --test vlan_datapath_host -- --ignored --test-threads=1'
```

Captured host-fixture result:

```text
running 5 tests
test derived_teardown_refuses_a_bridge_without_the_chv_alias ... ok
test operator_owned_vlan_subinterface_survives_teardown ... ok
test tagged_access_mode_is_realized_on_a_bond_uplink ... ok
test untagged_access_mode_enslaves_the_uplink_directly ... ok
test vm_tap_lands_untagged_on_the_deterministic_bridge_and_never_moves ... ok

test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
```

The fixture refuses to run when `/proc/self/ns/net` is PID 1's namespace, and
removes every bridge, subinterface, tap, and netns it created. A bond with no
slave is `NO-CARRIER`/`state DOWN` even when administratively up, which is why
the fixture adds a dummy slave; the live uplink gate correctly refuses the
carrier-less bond.

Deterministic review-fix rows (run per package):

| Area | Test(s) | Result |
|---|---|---|
| Config uplink safety | `chv-config --lib network` | 3 passed |
| Inventory capability advertisement | `chv-agent-core --lib inventory` | 20 passed |
| nwd L2 validation/ownership | `chv-nwd-core --lib l2_validation_tests` | 16 passed |
| nwd replay/ownership teardown | `chv-nwd-core --test nwd_daemon gate_off_replay`, `journaled_access_topology_delete` | 2 passed |
| Store identity/index/trigger | `chv-controlplane-store --lib a_deleting_network`, `l2_identity_columns_are_immutable`, `additive_network_fragments` | 4 passed |
| Placement fail-closed/uplink | `chv-controlplane-store --lib placement` | 22 passed |
| BFF legacy-compatible predicate | `chv-webui-bff --lib network_binding_tests` | 3 passed |
| BFF placement integration (empty vs post-E03 agent) | `chv-webui-bff --test network_resolution` (`vm_create_default_bridge_places_on_empty_capability_agent`, `vm_create_refuses_post_e03_bridge_intent_on_empty_capability_agent`, `vm_create_accepts_post_e03_bridge_intent_on_post_e03_agent`) | 3 passed |
| Agent surfaces nwd scope refusal | `chv-agent-core --lib nwd_dhcp_and_dns_scope_refusals_are_surfaced` | 1 passed |
| nwd scope refusal / unknown network | `chv-nwd-core --test nwd_daemon dhcp_and_dns_scope_refuse` | 1 passed |
| Fragment gate/shape/identity | `chv-controlplane-service --lib network_fragment_tests` | 3 passed |
| Pre-E03 migration refusal | `chv-controlplane-service --lib a_pre_e03_default_network_refusal_is_actionable` | 1 passed |
| BFF routes/read model/scope | `chv-webui-bff --test network_delete` | 17 passed |
| 8021q probe hardened cases | `chv-common --lib vlan_support` | 5 passed |
| Inventory probe-gated capability | `chv-agent-core --lib network_capabilities` | 2 passed |
| nwd pre-staging/refusal/replay/untagged | `chv-nwd-core --test nwd_daemon tagged_topology_refuses_unsupported_8021q_before_staging`, `existing_tagged_topology_replay_succeeds_when_probe_false`, `bridge_only_and_untagged_access_topologies_accept_when_probe_false` | 3 passed |
| nwd recovery probe refusal | `chv-nwd-core --test nwd_daemon recovery_refuses_tagged_topology_without_8021q_probe_before_executor` | 1 passed |
| CP shared/local_precopy capability preflight | `chv-controlplane-service --lib shared_preflight_requires_matching_declared_uplink_mtus`, `local_precopy_preflight_requires_vlan_access_on_source_and_destination`, `local_precopy_preserves_legacy_nat_and_overlay_pause_first_fallback` | 3 passed |
| CP admission refusal side-effect absence | `chv-controlplane-service --lib test_lifecycle_migrate_vm_refuses_unproven_vlan_capability_before_side_effects` | 1 passed |
| Legacy/non-VLAN placement unaffected | `chv-controlplane-store --lib probe_unproven_bridge_only_node_places_legacy_bridge_and_refuses_vlan` | 1 passed |

The workspace run is the release gate:

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo test --workspace --no-fail-fast` | 162 suites, 4359 passed, 0 failed, 33 ignored |
| `cargo test --workspace --doc` | 39 doc-test suites, exit 0 |

## 3. What each negative row proves

| Row | Behaviour |
|---|---|
| `network_uplink_config_validation_fails_closed` | reserved/unknown-role/overlong names are refused at config load |
| `reserved_management_or_migration_interface_is_never_an_uplink` | a reserved NIC cannot be named as an uplink |
| `derived_vlan_interface_name_must_fit_ifnamsiz` | a long uplink + tag is refused before `ip link add` |
| `uplink_gate_refuses_bridge_and_small_mtu`, down/master/IP tests | live link facts are the last gate in nwd |
| `operator_owned_vlan_subinterface_survives_teardown` | only CHV-created VLAN devices are deleted |
| `derived_teardown_refuses_a_bridge_without_the_chv_alias` | a same-named foreign bridge survives teardown |
| `a_deleting_network_frees_its_l2_identity_for_recreate` | delete → recreate reuses `(uplink, vlan)` |
| `a_deleting_network_frees_the_untagged_uplink_slot` | delete → recreate reuses a native-VLAN uplink |
| `gate_off_replay_preserves_an_access_topology_without_reapplying` | disabling the gate does not respawn-loop nwd |
| `journaled_access_topology_delete_passes_owned_l2_to_the_fallback` | journal-loss teardown still knows device ownership |
| `network_create_refuses_trunking_and_unknown_fields` | trunk/unknown keys are loud 400s |
| `contradictory_untagged_flag_is_refused_on_the_route` | M6 contradictory shape is refused |
| `non_chv_dhcp_never_records_a_chv_scope` | external/none clears CHV DHCP **and** DNS scope |
| `network_read_model_reports_the_resolved_untagged_flag` | read model derives `untagged` from state |
| `bridge_adoption_requires_a_real_bridge_and_no_foreign_alias` | a non-bridge or another network's bridge is refused before stamping |
| `dhcp_and_dns_scope_refuse_when_topology_dhcp_mode_is_not_chv` | external/none and an unknown network cannot start a CHV scope via a direct caller |
| `nwd_dhcp_and_dns_scope_refusals_are_surfaced` | a non-OK nwd `Result.status` is an agent error, not silent success |
| `test_apply_access_fragment_without_dhcp_mode_resolves_external` | omitted fragment DHCP stores `external`, never a post-commit 500 |
| `empty_capabilities_mean_legacy_bridge_only` | CP-first upgrade keeps a truly default `bridge` placeable while `vlan-access` stays refused |
| `post_e03_node_accepts_a_bridge_with_non_default_intent` | a non-empty capability list keeps normal class matching, so post-E03 bridge intent is allowed |
| `vm_create_refuses_post_e03_bridge_intent_on_empty_capability_agent` | external DHCP, MTU 9000, non-tenant role, or migratable is refused on a pre-E03 agent |
| `vm_create_accepts_post_e03_bridge_intent_on_post_e03_agent` | the same bridge intent places once the agent advertises `bridge`/`vlan-access` |
| `probe_requires_alias_and_complete_dependency_closure_and_rejects_non_modules` | missing direct/transitive dependency, missing explicit `modules.dep` entry for a present closure leaf, missing `rtnl-link-vlan` alias, `.sign`/unknown suffix module and dependency files, and metadata-absent/stale fallback all fail closed |
| `probe_rejects_unconfined_module_paths_and_symlink_escape` | traversal, absolute paths, and module/dependency symlink escapes are refused |
| `probe_rejects_cmdline_and_all_modprobe_blocks_and_install_overrides` | `/proc/cmdline module_blacklist=`, `blacklist 8021q` in `/etc/modprobe.conf`/modprobe directories (including `/usr/local/lib/modprobe.d`), and any `install 8021q ...` override refuse support; comments/options do not |
| `probe_supports_gzip_proc_config_builtin_vlan` | gzip `/proc/config.gz` proves built-in `=y`; `=m` alone still does not; oversized gzip and plain configs over `MAX_CONFIG_BYTES` fail closed |
| `network_capabilities_withhold_vlan_when_8021q_support_is_unproven` | probe false withholds `vlan-access`/uplink facts while bridge remains advertised |
| `tagged_topology_refuses_unsupported_8021q_before_staging` | nwd refuses new tagged ensure with typed `VLAN_UNSUPPORTED` before state/journal/host mutation |
| `recovery_refuses_tagged_topology_without_8021q_probe_before_executor` | recovery refuses journaled tagged topology before executor mutation and leaves journal/table untouched |
| `existing_tagged_topology_replay_succeeds_when_probe_false` | existing tagged topology replay is idempotent with no executor call even when probe false |
| `bridge_only_and_untagged_access_topologies_accept_when_probe_false` | probe gates only 8021q creation; bridge-only and untagged access topologies still apply |
| `local_precopy_preflight_requires_vlan_access_on_source_and_destination` | legacy local_precopy refuses access-mode/VLAN NICs unless both hosts advertise capability/MTU proof |
| `local_precopy_preserves_legacy_nat_and_overlay_pause_first_fallback` | pause-first local_precopy still accepts legacy host-local, NAT, and overlay networks (only access-mode/VLAN NICs require 8021q proof) |
| `test_lifecycle_migrate_vm_refuses_unproven_vlan_capability_before_side_effects` | CP admission refusal types `MIGRATION_UNSUPPORTED_NETWORK` and leaves operations/migrations/audit/lease/events/desired-state unchanged |

## 4. Not run

These lanes are owned by E03 qualification and by E13; nothing here is a claim
about them:

- 3-node and 5-node nested-KVM / bare-metal lanes: the same VLAN realized on
  every node and ARP/ping across hosts on one VLAN.
- A real 802.1Q switch: trunk/native-VLAN configuration, PVID, and switch-side
  MTU.
- Real DHCP/DNS: dnsmasq leases and external-server behaviour.
- Real live migration of a VLAN-backed VM, GARP observation, and no-duplicate
  MAC/IP at the switch.
- KVM guest traffic at MTU 1500 and 9000.
- Multi-host fence/partition behaviour around a network delete.
- CI execution of the host fixture: it is `#[ignore]`d and runs only on a
  privileged local host.

These are explicitly listed in the epic test plan and the VLAN spec §14. A
container leg or several processes on one kernel does not count as
`MULTI-HOST-VERIFIED`.

## 5. Residual risks

- The host fixture proves the local `ip` datapath, not a switch or a second
  host. Bond/switch interaction (LACP, native VLAN) is unverified.
- `NO-CARRIER` is treated as down for uplink admission. A production bond must
  have an active slave, or the network will be refused (fail closed).
- The journal is the durable recovery record; in-memory `TopologyState` is not
  serialized. A delete after journal loss relies on the deterministic names and
  the CHV bridge alias, and refuses to delete an unaliased bridge.
- IPv6 guest traffic is not filtered by the E03 policy set.
- H1 is only as strong as its inputs: the management/migration exclusion relies
  on the explicit `network.reserved_interfaces` list, and
  `parse_ip_link_kind` is a denylist of known virtual kinds. A misconfigured
  reserved list or an unknown virtual kind is caught only by the live
  state/master/address checks, not by name.
- Gate-off replay restores the journaled topology and in-memory state; it does
  **not** re-verify the kernel datapath (bridge, subinterface, tap). It is
  bounded to "gate off + reboot while no live VMs are attached"; a missing
  device is not repaired until the gate is re-enabled and the network is
  re-applied.
- The host fixture is a local, `#[ignore]`d test that is **not** run in CI. It
  proves the `ip` datapath in a private netns, not a CI gate.
- Unreleased-branch limitation: `TopologySpec.vlan_device_owned` (field 19) has
  no wire-compatible upgrade path from an earlier unreleased E03 build. The
  branch was never released, so the safe default (`false` = preserve the
  device) is the only contract; do not deploy a mixed pre-release build and
  expect ownership to be recovered.
- Unreleased-branch limitation: migration `0089` is final for this branch and
  was not re-created. A database that applied an earlier unreleased `0089`
  must be rebuilt; there is no in-place upgrade from those throwaway schemas.
- The 8021q probe is a static read-only check of sysfs/proc/config/module
  metadata in the caller's mount namespace. It does not execute `modprobe` or
  create a test VLAN link; stale module metadata, a kernel/module mismatch, or
  a container that does not expose the host's matching `/lib/modules`/
  `/proc/config.gz` fails closed (withholds VLAN capability), never open.
- Targeted review-fix rows were run in this environment; they are not a
  production or multi-host qualification claim and do not replace the unrun
  lanes in §4.
