# Real-KVM full lane (m4.3–m4.8) — v0.4.0-rc.18

**Status:** `PASS` on the release head `931b82db` (pre-tag). This is the head
lane that authorises cutting `v0.4.0-rc.18`; it is **not** exact-tag evidence
and **not** field evidence. The exact-tag lane on the published tag is a
separate required run.

- [Run 48920153109](https://github.com/o3kio/chv/actions/runs/48920153109) —
  `workflow_dispatch` `full` on `931b82db` (2026-12-12T02:36Z), the merge of
  [#921](https://github.com/o3kio/chv/pull/921). All six scenarios pass:
  zero `FAIL`/`FORBIDDEN` lines, warnings limited to the documented classes
  below.

**Candidate:** `v0.4.0-rc.18` (tag to be cut from the docs-only release-prep
commit on this head). The product tree measured here is the product tree of
the tag; only `CHANGELOG.md` and `docs/` differ.
**Environment:** self-hosted `chv-kvm` runner with `/dev/kvm`, passwordless
sudo, and the persisted `/var/lib/chv/qual` root. This is the CI
qualification runner, **not** a field host; nothing here is field or
bare-metal evidence.

## Results

Downloaded from artifact `nightly-kvm-full-48920153109`:

| Scenario | Result | Duration |
|---|---|---|
| `m4.3-lifecycle` | pass | 449 s |
| `m4.4-network` | pass | 368 s |
| `m4.5-storage` | pass | 570 s |
| `m4.6-migration` | pass | 160 s |
| `m4.7-faults` | pass | 346 s |
| `m4.8-perf-soak` | pass | 791 s |

The job ran 2026-12-12T02:36:05Z → 03:22:06Z.

## Harness gates exercised

Both new `TenantReady` gates fired and the legs then passed:

```text
m4.4:      [PASS] node returned to TenantReady after nwd restart
m4.5 Leg C:[PASS] node returned to TenantReady after stord restart
m4.5 Leg G:[PASS] node returned to TenantReady after the LVM restart
m4.7 F3:   [PASS] F3 retry: node returned to TenantReady after stord respawn
m4.7 F4:   [PASS] F4 retry: node returned to TenantReady after nwd respawn
```

These gate the create that follows a supervised-child or agent restart. The
two earlier 2026-12-12 lanes failed those creates with
`PLACEMENT_UNSATISFIABLE ... lifecycle state is Degraded`:

- [48903981698](https://github.com/o3kio/chv/actions/runs/48903981698) on
  `f1abd7d8` — m4.4 and m4.5 Leg C (fixed by
  [#919](https://github.com/o3kio/chv/pull/919)).
- [48913210110](https://github.com/o3kio/chv/actions/runs/48913210110) on
  `2f1c9581` — m4.5 Leg G (fixed by
  [#921](https://github.com/o3kio/chv/pull/921)); m4.4 and m4.7 passed in the
  same run.

The refusal was contract-correct in both cases: the health tick that observed
the child down reported `Degraded`, and the agent reports `TenantReady` again
only on a later 5 s tick. The harness now polls the control plane's observed
state instead of socket liveness or inventory freshness.

## Warnings (documented classes, not failures)

| Scenario | Warning | Class |
|---|---|---|
| `m4.3` | `BFF list still renders the VM after delete` | M2.5 deferred-scope retention (authority-side delete) |
| `m4.4` | `no ARP entry for 10.200.0.141` | informational neighbor-table check; host→guest policy connectivity passed |
| `m4.5` | volume row/backing retained after VM delete | M2.5 residual class |
| `m4.7` | F1/F4 `CreateVm window missed (op state 'Succeeded')` | kill-window heuristic; recovery assertions unchanged and passed |
| `m4.8` | soak preamble VMs remain visible after delete | documented M2.5 deferred scope; each cycle's physical cleanup is asserted |

## What this does and does not claim

- It claims the six M4 scenarios pass on the rc.18 product tree in the CI
  KVM environment, with the two gate fixes in place.
- It does **not** claim exact-tag qualification, a completed Stage C window,
  field/bare-metal evidence, multi-host operation, or any cluster-1.0
  capability. The lane is single-node; cluster features have their own
  lab/contract evidence and remain unqualified for production.
- rc.18's Stage C window opens only with its first clean install from the
  published artifacts, which is recorded separately.
