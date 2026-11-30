# Real-KVM full lane (m4.3–m4.8) — v0.4.0-rc.9

**Status:** `PASS` — the rc.9 product tree has both a green full lane and a
green **exact-tag** `m4.4`:

- [46438537855](https://github.com/o3kio/chv/actions/runs/46438537855) —
  full lane (m4.3–m4.8) on the **final** harness revision
  (`qual/rc.9-harness` @ `87039f35`, byte-identical to the harness merged in
  [PR #788](https://github.com/o3kio/chv/pull/788)), based on the rc.9 tag
  commit `3fc61d75`. The product tree is verified byte-identical to
  `v0.4.0-rc.9`; all six scenarios pass (`m4.4`: exactly one route; teardown:
  no new journals or namespaces; zero `FAIL`/`FORBIDDEN` lines).
- [46403218536](https://github.com/o3kio/chv/actions/runs/46403218536) —
  the first full lane on the same product tree, on the initial
  journal-isolation revision (`3dffae4b`). All six scenarios pass.
- [46432615523](https://github.com/o3kio/chv/actions/runs/46432615523) —
  `m4.4-network` on the **literal tag ref** `v0.4.0-rc.9` (sha
  `3fc61d75`), dispatched immediately after a sweep run on the fixed harness.
  Passed in 386 s: `exactly one host route`, `network delete cleaned up all
  host state`, zero `FORBIDDEN`/`FAIL` lines.
- `m4.3` and `m4.5`–`m4.8` also pass on the literal tag in
  [46413253146](https://github.com/o3kio/chv/actions/runs/46413253146).

A literal-tag **full lane** cannot pass `m4.4` on rc.9, and
[46413253146](https://github.com/o3kio/chv/actions/runs/46413253146) proves
it: it started on a swept-clean host and still failed `m4.4` with **2
routes**, because `m4.4` replayed the journal of `m4.3`'s own deployment
network. rc.9 introduced durable nwd journals; the tag's harness never clears
them, and it deletes only the link/table at teardown. Running `m4.4` alone
(no `m4.3` journal before it) passes on the same tag. The earlier
[46392935101](https://github.com/o3kio/chv/actions/runs/46392935101) failed
for the accumulated cross-lane form of the same defect (30 routes). None of
these failures is a product regression. **No field evidence is claimed.**

**Candidate:** `v0.4.0-rc.9`, tag object
`edfb0f5bf67f323d257d70d930f5a5a8417376e0`, commit
`3fc61d751b1ac8b283ad0a0727468b2bdd6ce59e`.
**Environment:** self-hosted `chv-kvm` runner (`runner-2404`) with `/dev/kvm`,
passwordless sudo, and the persisted `/var/lib/chv/qual` root. This is the CI
qualification runner, **not** `field-host-1`; nothing here is field evidence.

## Results — the original failing run (46392935101)

Downloaded from artifact `nightly-kvm-full-46392935101`:

| Scenario | Result | Duration | Disposition |
|---|---|---|---|
| `m4.3-lifecycle` | pass | 476 s | valid |
| `m4.4-network` | **fail** | 875 s | **invalid runner state** — see below |
| `m4.5-storage` | pass | 618 s | valid |
| `m4.6-migration` | pass | 177 s | valid |
| `m4.7-faults` | pass | 388 s | valid |
| `m4.8-perf-soak` | pass | 797 s | valid |

## Why m4.4 failed

The first failed host-stack assertion after attach reported:

```text
[QUAL][FAIL] FORBIDDEN: 30 host routes for 10.200.0.0/24 — an orphaned
bridge from a previous lane still owns the prefix: 10.200.0.0/24 dev
br-121f5ec7d902 ... linkdown ; ... ; 10.200.0.0/24 dev br-31cdf0669efd ...
```

`br-31cdf0669efd` is the network this run created; the other 29 routes belong
to bridges from earlier lanes. Linux resolves `10.200.0.0/24` through the
**first** route, so every host→guest ping went to a link-down stale bridge.
That produced the cascade of misleading assertions:

```text
[QUAL][FAIL] FORBIDDEN: policy allows ICMP but guest connectivity still fails
[QUAL][FAIL] FORBIDDEN: guest connectivity lost with nwd down
[QUAL][FAIL] FORBIDDEN: guest connectivity lost after nwd restart
[QUAL][FAIL] FORBIDDEN: host → guest-1 ping FAILED with the policy applied
```

The product data plane was working: guest-3 on the **distinct** operator CIDR
`10.99.0.0/24` was directly reachable (`host → guest-3 directly reachable
(10.99.0.114)`) in the same run.

### Root cause

`nwd` hardcodes its durable state root to
`/var/lib/chv/nwd/{topologies,policies,exposures,dhcp}` (`chv-nwd-core`
`topology_store.rs`, `policy_store.rs`, `exposure_store.rs`, `dhcp.rs`) and
replays every journaled topology on startup (`handlers.rs
recover_topologies`, whose log line is `recovering journaled network
topologies`). `fabric` is a fifth nwd root but the qualification config never
enables it, so it is deliberately excluded from the sweep.
That path is **host-global** — outside `CHV_QUAL_ROOT` and outside the
per-deployment test directory. The harness deleted the bridges and nft tables
at teardown but never the journals, so every deployment recreated every
earlier deployment's bridge with the same `10.200.0.1/24` gateway.

The preserved `m4.4` `nwd.log` names the source directly:

```text
recovering journaled network topologies count=29 dir=/var/lib/chv/nwd/topologies
ensuring topology network_id=121f5ec7... bridge=br-121f5ec7d902 ...
...
ensuring topology network_id=31cdf066... bridge=br-31cdf0669efd ...
```

The 29 replayed bridges are exactly the 29 stale routes; the current network
became route #30.

### This was a four-week ratchet

Every full lane after 2026-11-05 failed the same way, and the stale-route
count ratcheted up week over week:

| Date | Run | `10.200.0.0/24` routes |
|---|---|---|
| 2026-11-09 | [42602086699](https://github.com/o3kio/chv/actions/runs/42602086699) | 5 |
| 2026-11-16 | [43848078799](https://github.com/o3kio/chv/actions/runs/43848078799) | 14 |
| 2026-11-23 | [45165645231](https://github.com/o3kio/chv/actions/runs/45165645231) | 22 |
| 2026-11-30 | [46392935101](https://github.com/o3kio/chv/actions/runs/46392935101) | 30 |

The last green full lane was
[42067288852](https://github.com/o3kio/chv/actions/runs/42067288852) on
2026-11-05 — a manual `workflow_dispatch` on `release/v0.4.0-rc.2`, not the
Monday schedule (which has been red since its first full lane on 2026-11-09).
It is **not** evidence that the rc.9 tag harness can pass: the harness files
are equivalent for these scenarios (`deploy.sh`, `m4.3-lifecycle.sh`, and
m4.4's route check are unchanged between `c1effc7` and `3fc61d75`), but the
rc.9 candidate introduced the durable nwd journals that the harness does not
clean, so the same steps behave differently. `m4.3` and `m4.5`–`m4.8` passed
throughout; only `m4.4` was invalidated by the route conflict.

## Fix and disposition

Harness fix only (no product path changes): [PR #788](https://github.com/o3kio/chv/pull/788)
adds deployment-scoped nwd journal isolation (`lib.sh`), clears the journals
in the nightly preflight sweep (`nightly-run.sh`), snapshots/removes only the
current deployment's entries and its leak-prone `ns-<network_id>` namespaces
(`deploy.sh`), and makes a duplicate qualification route a fatal runner
precondition in `m4.4-network.sh`. The preflight sweep now fails closed on any
residual CHV link, namespace, qualification-CIDR route (honouring
`QUAL_NETWORK_CIDR`), or journal entry.

The tag's harness cannot pass m4.4 in a **full lane** on rc.9, from any
starting state:

- within a lane, `m4.3`'s deployment journals its persistent network and the
  tag teardown deletes only the link and nft table, so `m4.4`'s fresh `nwd`
  replays that journal and sees two routes for `10.200.0.0/24`. This is what
  run [46413253146](https://github.com/o3kio/chv/actions/runs/46413253146)
  shows after a swept-clean start (`count=1`, network `cbcc14d5…`, exactly
  `m4.3`'s network);
- across lanes, those journals accumulate, producing the 5/14/22/30-route
  history above.

`m4.4` itself is not affected: run
[46432615523](https://github.com/o3kio/chv/actions/runs/46432615523) on the
literal tag passes when `m4.3` does not run before it, because `m4.4` deletes
its own network in Leg E (`network delete cleaned up all host state`). The
defect is the full-lane ordering plus the tag harness's missing journal
cleanup, not the scenario or the candidate.

The final harness revision (`87039f35`, after the last defensive enumeration
change) also passed the `lane=chaos` fault matrix
([46434410398](https://github.com/o3kio/chv/actions/runs/46434410398)) with
`no new nwd journal entries remain` and `no new CHV network namespaces
remain`, exercising the sweep and per-deployment teardown paths.

The fixed harness removes each deployment's own entries at teardown, so
`m4.4` starts clean *within* the lane, and the preflight sweep clears
prior-lane residue. Qualification therefore uses both a ref cut **from the
tag** whose only delta is this harness fix for the full lane (product tree
verified identical), and the literal tag for an isolated `m4.4` run after a
sweep:

```text
git diff --quiet v0.4.0-rc.9..HEAD -- . \
  ':!scripts/integration/qual' ':!tests/scripts/qual-harness-invariants.sh' ':!docs'
```

## Qualification runs

1. **Full lane on the final harness — PASS.** [46438537855](https://github.com/o3kio/chv/actions/runs/46438537855)
   ran the full lane on `qual/rc.9-harness` @ `87039f35` (base = rc.9 tag
   commit `3fc61d75`; harness content byte-identical to the #788 merge
   `5ba75867`). The recorded candidate SHA is
   `87039f350976b964b9be0f808dffb7fccc346ac6`, and the product tree is
   verified identical to the tag. All six scenarios passed (`m4.3` 457 s,
   `m4.4` 390 s, `m4.5` 589 s, `m4.6` 160 s, `m4.7` 359 s, `m4.8` 778 s);
   `m4.4` reports `exactly one host route for 10.200.0.0/24`, teardown reports
   `no new nwd journal entries remain` and `no new CHV network namespaces
   remain`, and there are zero `FAIL`/`FORBIDDEN` lines in any scenario log.
2. **Full lane on the initial harness revision — PASS.** [46403218536](https://github.com/o3kio/chv/actions/runs/46403218536)
   ran the same six scenarios on `qual/rc.9-harness` @ `3dffae4b` (the first
   journal-isolation revision), candidate SHA
   `3dffae4bc765f68c5ead8ecf207bed27849c2d7d`, also 6/6 green.
3. **Literal tag ref, `m4.4` alone — PASS.** [46432615523](https://github.com/o3kio/chv/actions/runs/46432615523)
   ran `lane=full`, `scenarios=m4.4-network` on `v0.4.0-rc.9` (sha
   `3fc61d75`) immediately after [46422170656](https://github.com/o3kio/chv/actions/runs/46422170656)
   swept the host on `qual/rc.9-harness` @ `e82daa25`. Result: pass in 386 s,
   `exactly one host route for 10.200.0.0/24`, `network delete cleaned up all
   host state`, zero `FORBIDDEN`/`FAIL` lines, candidate SHA
   `3fc61d751b1ac8b283ad0a0727468b2bdd6ce59e`. This is a literal-tag pass,
   not a tag-derived pass.
4. **Literal tag ref, full lane — structural harness failure, not a product
   result.** [46413253146](https://github.com/o3kio/chv/actions/runs/46413253146)
   ran the full lane on `v0.4.0-rc.9` (sha `3fc61d75`) after a sweep. `m4.4`
   failed with **2 routes** (`br-cbcc14d51976` linkdown + the current
   `br-a1f8365f94c5`). The preserved `nwd.log` shows `recovering journaled
   network topologies count=1` for network
   `cbcc14d5c8b0573903763dd34eec0e70` — exactly the network `m4.3` created in
   the same lane. `m4.3`'s own teardown log deletes `br-cbcc14d51976` and
   `chv-cbcc14d5…`, but the tag harness has no journal removal, so the
   journal survived. `m4.3` and `m4.5`–`m4.8` passed in this run. It is
   retained as the control that explains why the full-lane ordering needs the
   harness fix; it does not indicate a product fault.

Every scenario now has a green run on the literal tag (`m4.3` and `m4.5`–`m4.8`
in 46413253146; `m4.4` in 46432615523), and the whole sequence is green in one
run on the byte-identical product tree with the final harness (46438537855;
also 46403218536 on the earlier revision). rc.9 has valid `m4.4` evidence; the
remaining stable blockers are Stage C field evidence and D6 signing, not this
scenario.

The stable-prep commit remains `v0.4.0-rc.9` + `docs/**`/`CHANGELOG.md` only;
this harness fix is not part of that delta and does not change the published
artifact.
