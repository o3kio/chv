# Issue #1246: v53.0 advisory-discharge plan

**Date:** 2026-12-29 (status updated 2026-12-30 after the r4 campaign)
**Status:** Plan in force. The r4 fixed-baseline six-leg campaign passed at leg/harness tier on candidate `a806cf8b`, but full `#1246` L1 exit criteria (live full-stack CP-orchestrated production-default TLS preflight/rotation and dedicated D-CL7 cross-host migration) are not satisfied. Pinned Cloud Hypervisor remains v53.0 with visible advisory exposure; no pin move, qualification, or advisory closure is claimed.
**Baseline:** `origin/main@1eb1894697658f72e1a795c7190639d9fc77ef3a` (merge of PR `#1362`); r4 campaign recorded on `2026-12-30` against fixed qualification baseline `a806cf8b085022e7529bc6cf26ab5ebf81b99ec8` (recording baseline `abefae39e7e1409d8e030d26c5b902dffbb054a5`).
**Authority:** [Wave 9 maintainer decisions §3.1](2026-12-29-wave9-maintainer-decisions.md), [ADR-056](../specs/adr/056-migration-memory-stream-tls.md), and the `#1246` evidence records below.

This plan is the written advisory-discharge fallback required by Wave 9
decision §3.1 item 5 after the patched v54.2 r2 six-leg campaign failed
qualification, and it remains in force after the r4 campaign passed only at
leg/harness tier. It changes no code, configuration, pin, capability token, or
release status, and it does not close `#1246`.

## 1. Current pin and scope

The pinned Cloud Hypervisor remains **v53.0**, `cloud-hypervisor-static` SHA-256
`448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`, in every
class-(i) pin reference (`Dockerfile` ARGs, `scripts/install.sh`,
`scripts/integration/qual/env-preflight.sh`, `scripts/integration/kvm-smoke.sh`,
the Cloud Hypervisor reference, and checksum tests).

The pin stays unchanged until a reviewed candidate passes the full `#448`
D6-(b) six-leg campaign on a clean fixed baseline, including the fixed M4.2
clean-install leg, plus advisory/CVE re-check and production-default TLS
qualification per ADR-056. `#1246` stays open until those criteria pass.
At the 2026-12-30 r4 candidate/re-pin decision the pin does not move; final
per-row `#1262` dispositions are recorded in the
[Cloud Hypervisor reference](../specs/ops/cloud-hypervisor-reference.md#post-v53-upstream-feature-tracking-1262)
(no row adopted; eleven rows deferred and `cpus.kvm_hint_realtime` won't-do),
and no independent `#1262` code lane is opened.

## 2. Trigger and context

- **Candidate provenance (`#1352`):** the merged provenance record
  [migration-tls-seccomp-v542-patched-candidate-1246.md](../evidence/migration-tls-seccomp-v542-patched-candidate-1246.md)
  and its text patch
  [1246-v54.2-restart-syscall.patch](../evidence/patches/1246-v54.2-restart-syscall.patch)
  document a narrow custom v54.2 build. Its only source delta adds
  `SYS_restart_syscall` to `migration_thread_rules()` and
  `migration_tcp_worker_thread_rules()`, preserving the v54.2 `SYS_open` and
  `SYS_stat` rules and both advisory fixes. The custom build is not an upstream
  release artifact. Three adapter-level production-default freeze/resume runs
  passed, which was feasibility evidence only: no pin move, six-leg campaign,
  production-default TLS qualification, or advisory closure was claimed.
- **r2 six-leg campaign (`PR #1363`):** the fresh campaign in `PR #1363`
  (`evidence/1246-six-leg-requal-r2`), with evidence recorded under
  `docs/evidence/vmm-requalification/v54.2-restart-syscall-patched-requal-r2/`,
  completed all six `#448` D6-(b) legs but is **NOT QUALIFIED**. (The earlier
  patched-candidate campaign is preserved on main under
  [v54.2-restart-syscall-patched](../evidence/vmm-requalification/v54.2-restart-syscall-patched/README.md).)
- **M4.2 Leg B failure:** packaged-default clean install failed 49 PASS / 1
  FAIL because packaged `docs/examples/controlplane.toml` omitted
  `[tls].client_ca_path`. Production-default `chv-controlplane` therefore
  failed closed at startup with the untyped
  `Internal("mTLS required: set client_ca_path ...")` instead of the contracted
  typed `failed to read CA certificate` validation. This was a genuine
  product/packaging defect, not a harness or environment failure.
- **Packaging fix:** PR `#1362`, merged at `1eb18946`, added
  `client_ca_path = "/etc/chv/certs/ca.crt"` to
  [docs/examples/controlplane.toml](../examples/controlplane.toml) and added
  packaging assertions covering both `[tls]` and `[http_tls]`. The r4 campaign
  re-ran M4.2 Leg B cleanly on fixed baseline `a806cf8b` and it passed
  (50 PASS / 0 FAIL / 0 WARN, `NRestarts=2`, typed
  `failed to read CA certificate: No such file or directory (os error 2)`).
- **r4 fixed-baseline campaign (2026-12-30):** recorded under
  [v54.2-restart-syscall-patched-requal-r4](../evidence/vmm-requalification/v54.2-restart-syscall-patched-requal-r4/README.md).
  All six `#448` D6-(b) legs passed on `a806cf8b`, including M4.2, M4.3, M4.4
  (on attempt 2 after a preserved harness-only console-rotation race), M4.5,
  M4.6, serial re-check (E3 socket-late residual remains open), and the
  security regression. Adapter/runtime-level live migration TLS qualification
  passed for root and non-root (`uid 997`) × shared TCP, `local_precopy` TCP,
  and `unix:` with PCAP/raw-scan TLS proof and zero plaintext hits. **Full L1
  exit criteria are still not satisfied:** the live TLS harness did not run
  full `chvctl → BFF → CP → agent → stord/nwd` orchestration, live CP
  preflight-before-journaling/`migration_intent`, CP-orchestrated
  rotation/CSR/advertise ordering, or a dedicated D-CL7 cross-host migration
  over a real inter-host path. Therefore the pin stays v53.0 and this plan
  remains in force.

## 3. Visible advisory table and CHV exposure rationale

Fresh upstream advisory snapshots on 2026-12-29 (preserved in the
[leg 06 security-regression record](../evidence/vmm-requalification/v54.2-restart-syscall-patched/06-security-regression.md))
and again on 2026-12-30 (r4
[leg 06 security-regression record](../evidence/vmm-requalification/v54.2-restart-syscall-patched-requal-r4/06-security-regression.md))
list two high-severity advisories that affect pinned v53.0:

| Advisory | Class | Affected | Patched | Pinned v53.0 status |
|---|---|---|---|---|
| `GHSA-3r3x-6hgg-2m38` | Use-after-free in virtio-pmem during VM shutdown | `<= v54.0` | `v53.1`, `v54.1` | **Affected** by recorded vulnerable range |
| `GHSA-v7p5-939x-236r` / `CVE-2026-149223` | Host file exfiltration via guest-triggered QCOW2 metadata corruption | `<= v54.1` | `v55.0`, `v54.2` | **Affected** by recorded vulnerable range |

Older advisories in the snapshot (`GHSA-f47p-p25q-83rh` /
`CVE-2026-45782` and `GHSA-jmr4-g2hv-mjj6` / `CVE-2026-27211`) are patched
before v53.0. Both post-v53.0 advisories remain open against the pin; the v54.2
patched candidate lies outside their recorded vulnerable ranges, and the r4
runtime security-regression checks completed rc=0, but no advisory-closure or
CVE-runtime claim is made because the candidate is not qualified (full L1/TLS
gates not satisfied), the pin stays v53.0, and the runtime checks do not
establish closure.

**CHV exposure rationale:**

- **virtio-pmem (`GHSA-3r3x-6hgg-2m38`):** CHV has no virtio-pmem
  configuration or hotplug surface. The pinned launch shape passes only
  `--no-shutdown --api-socket <path>`, and restore/persisted-config validation
  treats `pmem` as unsupported (`UNSUPPORTED_SECTIONS` in
  `crates/chv-agent-runtime-ch/src/restore_marker.rs`), rejecting non-empty
  values. Upstream v53.0 contains `--pmem` and `/vm.add-pmem`, but CHV does not
  produce them. Exposure is therefore latent in the pinned binary rather than
  reachable through CHV-supported configuration; it is still present because
  the affected upstream code is in the pinned binary.
- **QCOW2 metadata (`GHSA-v7p5-939x-236r` / `CVE-2026-149223`):** CHV supports
  `raw` and `qcow2` disk image types. `qcow2` is legal on non-migratable
  volumes, and `chvctl vm import` uploads a qcow2 image after validating its
  magic. Those paths attach a qcow2 disk to a Cloud Hypervisor VM, which parses
  the affected image metadata on pinned v53.0. Shared-storage migration refuses
  qcow2 with `MIGRATION_UNSUPPORTED_QCOW2` (migratable volumes must be `raw`),
  which removes qcow2 from the migration path but not from non-migratable or
  imported disks. Exposure depends on deployment disk format and operator
  image/guest trust; CHV does not provide a separate QCOW2 metadata sanitizer.
- **Migration/TLS interaction:** pinned v53.0's `migration_thread_rules()`
  lacks `SYS_open` and `SYS_stat`, so under production-default seccomp the
  migration worker is killed while loading TLS material. Native TLS is
  mandatory for every `tcp:` memory stream with no plaintext fallback, so
  production-default `tcp:` migration fails closed and remains unqualified.
  This is a functional/qualification blocker, not an advisory fix.

## 4. Bounded mitigations and compensating controls

These controls reduce reachability or impact but do not fix the upstream
defects and do not eliminate v53.0's advisory exposure.

1. **Default seccomp stays intact.** Production launch uses only
   `--no-shutdown --api-socket <path>` through `vmm_launch_args` /
   `vmm_launch_command`. The guard test
   `vmm_launch_command_keeps_default_seccomp_and_production_shape` asserts that
   exact argv and rejects production-source `--seccomp`, `false`, `log`, and
   `errno` usage. No qualification or deployment may weaken seccomp to work
   around the migration TLS failure.
2. **No plaintext migration fallback.** Every `tcp:` memory stream requires
   role-correct native TLS material per ADR-056; missing, malformed, expired,
   mismatched, or unreadable material fails closed before transfer. On v53.0
   the production-default TLS path fails closed on the seccomp gap and is not a
   qualified capability.
3. **QCOW2 migration refused.** Migration preflight rejects any non-`raw`
   migratable volume with `MIGRATION_UNSUPPORTED_QCOW2` as a terminal refusal
   before dispatch, keeping shared-storage migration on raw disks. This does
   not remove exposure for non-migratable or imported qcow2 disks.
4. **No virtio-pmem enablement.** CHV exposes no pmem configuration path and
   restore validation rejects non-empty `pmem`; do not add or authorize pmem
   configuration while v53.0 remains pinned.
5. **Deployment-level controls (operator responsibility, not product-enforced).**
   Prefer `raw` disks for untrusted workloads; restrict who may create or
   import qcow2-backed VMs; treat guest-controlled qcow2 disks as untrusted
   input and contain host impact through normal isolation, patching, and
   monitoring; and do not represent v53.0 `tcp:` migration as a qualified or
   production-default capability.

## 5. Discharge trigger and exit criteria

**Re-evaluation trigger:** any reviewed candidate (an upstream release or a
narrow reproducible patched build with recorded provenance and independent
review to `NO FINDINGS`) that contains both advisory fixes, closes the migration
seccomp gaps (`SYS_open` and `SYS_stat` in `migration_thread_rules()`;
`SYS_restart_syscall` in both migration rule sets) without weakening seccomp,
and is checked against a fresh advisory/release snapshot. Until discharge, also
re-check the advisory and release snapshot whenever a new upstream release,
advisory, or candidate appears, and record the result without closing exposure.

**Exit criteria before any pin move or advisory discharge:**

1. Candidate provenance, source/build reproducibility, artifact digests, and
   independent review are complete. A custom build is never presented as an
   upstream release artifact.
2. The full `#448` D6-(b) six-leg requalification campaign passes on a clean
   fixed baseline, including the fixed M4.2 clean-install leg using the `#1362`
   packaged-config fix, with evidence in a new versioned
   `docs/evidence/vmm-requalification/` directory. All six legs must complete
   and pass; failed or skipped legs are not replaced by partial evidence.
3. The advisory/CVE re-check completes for the candidate, including any
   required runtime security-regression evidence, and confirms the qualified
   tuple closes the recorded exposure. Closure is recorded only for what the
   evidence proves.
4. Production-default TLS qualification per ADR-056 passes against the same
   candidate with no weakened seccomp and no plaintext fallback.
5. Only then may every class-(i) pin reference move atomically in one reviewed
   change, with a new resolution line recorded and historical evidence left
   unchanged. Close the advisory exposure only when the qualified tuple closes
   it; keep `#1246` open until the qualification criteria pass, and keep the
   `#1262` rows `defer` pending that deliberate re-pin decision.
6. If any gate fails, stop, keep pinned v53.0 and this plan in force, record the
   failure, and make no partial closure or pin move.

**r4 exit-criteria status (2026-12-30):** criteria 1 and 2 are satisfied at the
leg/harness tier on fixed baseline `a806cf8b` (all six legs completed and
passed, M4.2 clean-install fixed, provenance and hashes recorded, fresh
advisory snapshot and runtime security checks completed). Criterion 3 is not
claimed as closure. Criterion 4 is only partially met: production-default TLS
passed at **adapter/runtime** tier for root and non-root, but live full-stack
CP-orchestrated preflight-before-journaling/`migration_intent`,
rotation/CSR/advertise ordering, and dedicated D-CL7 cross-host migration were
not exercised. Because criterion 4 is not fully met, the stop rule in item 6
applies: pinned v53.0 and this plan remain in force, with no partial closure
or pin move.

## 6. Explicit non-claims

- No Cloud Hypervisor pin move; pinned v53.0 and its digest are unchanged.
- No qualification, selection, or release-artifact claim for the custom patched
  v54.2 candidate or any other candidate; it is not an upstream release.
- No advisory closure, CVE-fix, or runtime security-regression pass claim for
  v53.0 or the candidate.
- No production-default TLS migration qualification claim; v53.0 `tcp:`
  migration remains fail-closed and unqualified.
- No claim that the mitigations eliminate advisory exposure or make v53.0 safe
  for the two recorded advisories.
- No capability/token enablement, default change, seccomp weakening, release
  status change, or `CHANGELOG` change.
- No `#1246` closure and no `#1262` feature adoption; no independent `#1262`
  code lane. At the 2026-12-30 r4 decision no `#1262` row is adopted
  (eleven deferred, `cpus.kvm_hint_realtime` won't-do).
- No claim that the r4 campaign qualifies the candidate at full L1: the live
  TLS run is adapter/runtime-level, not full-stack CP-orchestrated, and no
  dedicated D-CL7 cross-host migration was executed.
- No claim that the missing r4 archive manifest/scripts/final host guard/root
  `tls-local` host guard exist.
- No claim that the serial E3 socket-late residual is fixed.

## 7. References

- [Wave 9 maintainer decisions](2026-12-29-wave9-maintainer-decisions.md)
- [ADR-056: Native TLS for the Cloud Hypervisor Migration Memory Stream](../specs/adr/056-migration-memory-stream-tls.md)
- [Cloud Hypervisor reference](../specs/ops/cloud-hypervisor-reference.md)
- [Fix feasibility and requalification record](../evidence/migration-tls-seccomp-fix-feasibility-1246.md)
- [v54.2 freeze/resume seccomp disposition](../evidence/migration-tls-seccomp-v542-requalification-1246.md)
- [Patched v54.2 candidate provenance record](../evidence/migration-tls-seccomp-v542-patched-candidate-1246.md)
- [v54.2 restart-syscall patch](../evidence/patches/1246-v54.2-restart-syscall.patch)
- [Frozen Wave 6 migration TLS qualification record](../evidence/migration-memory-stream-tls-qualification-1246.md)
- [v53.0 D6-(b) campaign pattern](../evidence/vmm-requalification/v53.0/README.md)
- [Earlier patched v54.2 campaign record](../evidence/vmm-requalification/v54.2-restart-syscall-patched/README.md)
- [Earlier patched campaign leg 05 smokes](../evidence/vmm-requalification/v54.2-restart-syscall-patched/05-smokes.md)
- [Earlier patched campaign leg 06 security regression](../evidence/vmm-requalification/v54.2-restart-syscall-patched/06-security-regression.md)
- [r4 fixed-baseline six-leg campaign record](../evidence/vmm-requalification/v54.2-restart-syscall-patched-requal-r4/README.md)
- [r4 live TLS qualification record](../evidence/vmm-requalification/v54.2-restart-syscall-patched-requal-r4/07-migration-tls-qualification.md)
- [Packaged control-plane config](../examples/controlplane.toml)
