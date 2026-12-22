# Epic #1175 / ED12 #1187: human qualification execution plan

This plan is for one implementing agent with a limited context window, working with a human facilitator. Execute the work packages (WP) in order. Every WP lists the files it reads, the commands it runs, its outputs, and the condition that ends it. Do not read anything outside these lists unless a command fails and the failure points to a specific file.

Prepared 2026-12-22 against `origin/main` at `16edcdb4`. The parent plan is [2026-12-21-epic-1175-implementation-plan.md](2026-12-21-epic-1175-implementation-plan.md). Read only its sections "Invariants to preserve" and "Phase 6", not the whole file.

---

## 0. Verified ground truth (2026-12-22): the handover is out of date

The handover says to "continue from branch codex/1175-enterprise-webui at 1f2d5013". **Do not do that.** Live state differs:

| Handover assumption | Verified reality | Command to re-verify |
|---|---|---|
| Work continues on `codex/1175-enterprise-webui` at `1f2d5013` | That branch moved to `b69e9bba` (3 more commits) and was **merged to main as PR #1188** (merge `82618dd1`, 2026-12-21T20:36Z). Starting from `1f2d5013` would discard the density evidence and the review fixes. | `gh pr view 1188 --json state,mergeCommit` |
| Density at 1440×900 / 1280×800 still has to be recorded | **Already recorded** in `docs/evidence/webui-ux/density.json` and `density-baseline.json` (4/4 measurements; header 352.84→173.38 px; rows 13→20 at 1440×900, 11→17 at 1280×800). What remains is the **human review** of those measurements (WP2), not a new measurement. | `git show origin/main:docs/evidence/webui-ux/density.json \| head -40` |
| Real-BFF journeys still need to run "when available" | **Already ran.** CI run `50889958507`, job "Real-BFF E2E" (`157083341911`), on PR head `b69e9bba`: `3 passed (19.6s)`. It passed again on main `16edcdb4` (run `50967840637`). Only the evidence link is missing (WP1). | `gh run view --job 157083341911 --log \| grep -E "passed\|failed"` |
| Issue statuses need updating | #1176–#1186 are **CLOSED (completed)**, each with an evidence comment. #1187 is **OPEN**: PR #1188 auto-closed it and it was reopened, because the PR body paired a GitHub issue-closing keyword with the issue reference. #1175 is **OPEN**. Related issues #1117, #1123 and #1133 are **OPEN**, waiting on manual and human evidence. #1119 (contrast) is CLOSED. **No status change is justified today.** | loop in WP1 |

Other facts:

- `main` has a pre-existing broken link in `docs/plans/epics/cluster-1.0/E08-volume-migration.md` (to `nfs-shared-storage-spec.md`), so `check-docs-links.py docs/plans` fails no matter what you change. Check only the files you touched, as the commands in this plan do. Do not fix that link in this work.
- `main` CI failed once after the merge (`82618dd1`, run `50893450396`) in the unrelated Rust test `cellhv-core-executor tests::volume_operations_serialize_by_volume`. Main is green again at `16edcdb4`. This is out of scope here; do not fix it in this work.
- The worktree `/private/tmp/chv-phase-review-20261221` holds the old branch, 3 commits behind. **Do not edit it.**
- The primary checkout `/Users/I761222/git/chv` (on `main`, 9 commits behind) has **untracked, user-owned** files in `docs/plans/`. **Do not add, move, overwrite or delete them.** Work only in a separate worktree (§2).
- This Mac had no `node` on PATH when the plan was written, and `ui/node_modules` was not installed.

### What is actually left for #1187 (from the issue's acceptance criteria)

1. Human review of the recorded density, comfortable/touch layout and real 200% browser zoom (WP2).
2. A manual keyboard-only pass and a manual screen-reader pass, including the 1 Axe "incomplete" item on task detail 1440 light (WP4).
3. Operator sessions (≥3 users unfamiliar with CHV and 2 experienced operators where available), coordinated with #1123/#1133 (WP5).
4. Truthful recording, and issue comments that change no status unless the evidence supports it (WP6/WP7).

The only code change is a small headed **session harness** (WP3). Humans need it because the 120-instance fixture exists only as Playwright route mocks: the `mock-bff.mjs` store is empty, and the real BFF has no VMs.

---

## 1. Hard rules. Breaking any of these is a mistake.

1. **Never fabricate.** The agent cannot perform screen-reader or operator sessions. Record only results a human supplied in this conversation or in a file they wrote. If a value is unknown, write `NOT RECORDED`. Never estimate times, counts or quotes.
2. **No GitHub issue-closing keywords anywhere.** This includes commit messages, PR titles and bodies, and issue comments, and it applies even to negated wording. GitHub auto-transitions an issue when a keyword such as `close`, `closes`, `closed`, `fix`, `fixes`, `fixed`, `resolve`, `resolves` or `resolved` appears immediately before an issue reference. That is how #1187 was wrongly auto-transitioned; write `Refs #1187` only. Before every `git commit`, `gh pr create` and `gh issue comment`, run the keyword check in §6.
3. **Branch only.** Never commit to `main`. Use branch `docs/1187-human-qualification-plan` (this plan) or a branch created from it (§2).
4. **Do not change application behaviour.** WP3 adds a test-only file under `ui/tests/e2e/`. Do not touch `ui/src/**`, Rust, proto or CI workflows. If a manual session finds a product defect, open a **new issue** (template in WP6). Do not fix it inside this work.
5. **Do not change the state of #1187, #1175, #1123, #1133 or #1117** unless WP7's decision table says every criterion is met, *and* the user explicitly confirms in chat. Automated results alone never justify a state change.
6. **Keep the existing caveats.** Mocked fixture ≠ production. Client-side role gating ≠ server authorization. Axe ≠ WCAG conformance. Colour contrast is not claimed by UX16.
7. **Context hygiene.** Use `rg`/`grep -n` and bounded reads (`sed -n 'A,Bp'`). Never read `results.json`, `density*.json` or `journeys/*.json` in full; extract fields with `python3 -c` or `jq`. Never open PNGs unless WP2 asks a human to look at them.

---

## 2. Workspace setup (run once)

```bash
# Use a dedicated worktree; never the primary checkout (it has untracked user files).
cd /Users/I761222/git/chv
git fetch origin --prune
WT=/private/var/folders/t1/d8z_fxx96rjcg77dpjwfftww0000gn/T/opencode/chv-1187-plan
git worktree list | grep -q "$WT" || git worktree add "$WT" docs/1187-human-qualification-plan
cd "$WT"
git pull --ff-only origin docs/1187-human-qualification-plan || true
git merge --ff-only origin/main || echo "STOP: main diverged; rebase with care, then continue"
git status -sb          # must be clean before starting a WP

# Node 22 + deps (needed for WP3/WP4/WP5 only)
node --version || echo "Install Node 22 first (e.g. 'brew install node@22' and add it to PATH)."
cd ui && npm ci && npx playwright install chromium && cd ..
```

If `npm ci` or the Playwright install fails, stop and report the exact error to the user. Do not try another package manager.

---

## 3. Work packages

### WP1: Refresh state and link the real-BFF evidence (agent only, ~10 min)

**Reads:** nothing beyond command output.

```bash
for i in 1175 1176 1177 1178 1179 1180 1181 1182 1183 1184 1185 1186 1187 1117 1123 1133; do
  gh issue view $i --json number,state,stateReason,title --jq '"#\(.number) [\(.state)/\(.stateReason)] \(.title)"'; done
gh issue view 1187 --json comments --jq '.comments[-3:][] | "\(.author.login) \(.createdAt)\n\(.body[0:600])\n"'
gh run view --job 157083341911 --log | grep -E "Running [0-9]+ test|passed|failed|skipped"
gh run list --workflow ci.yml --branch main --limit 1 --json databaseId,headSha,conclusion
```

**Steps**

1. Compare the output with the §0 table. If anything differs (for example a child issue was reopened, or new comments contain human results), write the difference into §7 "Execution log" of this file and adapt. Do not assume §0 is still true.
2. Edit `docs/evidence/webui-ux/evidence.md`:
   - Replace the sentence "The three skipped cases are the real-Rust-BFF journeys … run them in the dedicated real-BFF CI job." (in "Tested commit and reproduction") with a version that records the result: *"The three skipped cases are the real-Rust-BFF journeys gated on `REAL_BFF_BASE_URL` / `REAL_BFF_E2E_PASSWORD`. They ran in the dedicated CI job "Real-BFF E2E" on PR head `b69e9bba` (run 50889958507, job 157083341911): 3 passed (19.6 s), and passed again on main `16edcdb4` (run 50967840637). Scope: login, overview contract, invalid-credential fail-closed. This does not exercise the UX16 fixture surfaces, lifecycle mutations or server-side role authorization."*
   - Keep everything else unchanged.
3. Validate: `python3 -B scripts/check-docs-links.py docs/evidence/webui-ux docs/plans/2026-12-22-epic-1175-ed12-human-qualification-plan.md && git diff --check`.
4. Run the commit keyword check (§6), then `git commit -m "docs(ui): link real-BFF CI evidence for epic 1175 qualification" -m "Refs #1187"`.

**Done when:** the commit exists and the docs-links check passes. **Do not comment on issues yet.** That happens in WP6.

### WP2: Human review of density, comfortable/touch layout and 200% zoom (human + agent)

The measurements exist. A human must confirm they mean something usable, and must check what automation did not cover: exception banners, comfortable/touch layout and real browser zoom.

**Agent prepares:** create `docs/evidence/webui-ux/manual/density-review.md` from Template A (§5). Fill in the "Recorded automated values" table from the JSON using only these extracts:

```bash
python3 - <<'PY'
import json
for f in ("docs/evidence/webui-ux/density.json","docs/evidence/webui-ux/density-baseline.json"):
    d=json.load(open(f)); print(f, list(d.keys())[:12])
PY
```

Then print only the specific keys you need. Cross-check them against the "Density measurement" table in `evidence.md` (`sed -n '176,198p' docs/evidence/webui-ux/evidence.md`). If the two disagree, stop and report.

**Human performs** (on the WP3 harness, or by looking at the committed screenshots `docs/evidence/webui-ux/screenshots/ux16-{light,dark}-{1440,1280}-instances.png` for the static part):

1. At 1440×900 and 1280×800 in both themes, the Instances table starts high and shows about 20 / 17 complete rows. Check that no column is clipped and that row text is readable.
2. With an exception banner visible, record how many rows remain and whether the banner pushes critical controls out of view. To get the banner, start the harness with `UX16_SESSION_OFFLINE_AFTER_MS=30000`, let the data load, wait 30 s, then click the Refresh control (`data-testid="refresh-data"`). The stale notice should then appear over the last-known data. If no banner appears, record exactly that.
3. Real browser zoom at 200% (Cmd/Ctrl +) on `/`, `/vms`, `/vms/vm-047` and `/tasks/task-failed-047`: record any page-level horizontal scrolling, clipped dialogs or hidden actions.
4. Coarse pointer/touch: on a touch device if one is available. Otherwise write `NOT AVAILABLE`; do not emulate it and call it touch.

**Agent records** exactly what the human reports in Template A. Commit with `docs(ui): record ED12 density and zoom manual review` and `Refs #1187`.

**Done when:** every Template A row has a recorded outcome, `NOT AVAILABLE`, or `NOT RECORDED`.

### WP3: Headed session harness (agent, small code change)

**Purpose:** let a human (or a screen-reader user) drive the real UI against the deterministic 120-instance fixture, and capture an objective log of every write request. That log is the evidence for "accidental destructive submissions".

**Reads (bounded):**

- `sed -n '825,870p' ui/tests/e2e/ux16-qualification-fixtures.ts` (the `install()` options: role, theme, viewport, fixedTime, expandTray)
- `sed -n '1400,1409p' ui/tests/e2e/ux16-qualification-fixtures.ts` (`gotoQualificationPage`)
- `sed -n '559,580p' ui/tests/e2e/ux16-operator-qualification.spec.ts` (how the existing journey toggles `fixture.state.offline` and then clicks `refresh-data`)

**Create** `ui/tests/e2e/ux16-operator-session.spec.ts` with this content. Adjust only if the reads above show a different API.

```ts
import { test } from '@playwright/test';
import fs from 'node:fs';
import path from 'node:path';
import {
	createQualificationFixture,
	gotoQualificationPage,
	type QualificationRole,
	type QualificationTheme
} from './ux16-qualification-fixtures';

/**
 * Manual ED12 (#1187) operator / screen-reader session harness. Skipped unless
 * UX16_SESSION is set. Serves the deterministic UX16 fixture to a headed
 * browser for a human; it asserts nothing. Every non-GET request is appended
 * to <out>/<session>.jsonl as it happens, for accidental-submission review.
 */
const SESSION = process.env.UX16_SESSION;

test.skip(!SESSION, 'Manual session harness: set UX16_SESSION and run with --headed.');

test('ux16 manual operator session', async ({ page }) => {
	test.setTimeout(0);
	const outDir = process.env.UX16_SESSION_OUT ?? path.resolve('test-results/ux16-sessions');
	fs.mkdirSync(outDir, { recursive: true });
	const logPath = path.join(outDir, `${SESSION}.jsonl`);
	const log = (entry: Record<string, unknown>) =>
		fs.appendFileSync(logPath, JSON.stringify({ at: new Date().toISOString(), ...entry }) + '\n');

	const fixture = createQualificationFixture();
	const role = (process.env.UX16_SESSION_ROLE ?? 'operator') as QualificationRole;
	const theme = (process.env.UX16_SESSION_THEME ?? 'light') as QualificationTheme;

	page.on('request', (request) => {
		if (request.method() !== 'GET') {
			log({ kind: 'write-request', method: request.method(), url: new URL(request.url()).pathname, body: request.postData() });
		}
	});
	log({ kind: 'session-start', role, theme });

	await fixture.install(page, { role, theme, viewport: { width: 1440, height: 900 } });
	await gotoQualificationPage(page, '/');

	// Optional exception state: after a delay, fixture reads return 503 so the
	// next Refresh shows the stale notice over last-known data (as in the
	// stale-unknown-offline journey). Facilitator then clicks Refresh.
	const offlineAfterMs = Number(process.env.UX16_SESSION_OFFLINE_AFTER_MS ?? '');
	if (Number.isFinite(offlineAfterMs) && offlineAfterMs > 0) {
		setTimeout(() => {
			fixture.state.offline = true;
			log({ kind: 'fixture-offline' });
		}, offlineAfterMs);
	}

	await page.waitForEvent('close', { timeout: 0 }).catch(() => undefined);
	log({ kind: 'session-end' });
});
```

The `at` timestamps use the Node process clock, not the fixture's fixed page clock. So they are real wall-clock times and can support time-on-task, but only as a supplement to the facilitator's own timing.

**Run (facilitator):**

```bash
cd ui
UX16_SESSION=P01 UX16_SESSION_ROLE=operator UX16_SESSION_THEME=light \
  npx playwright test tests/e2e/ux16-operator-session.spec.ts --headed --project=chromium --workers=1 --reporter=line
# Session ends when the participant closes the browser tab. Log: ui/test-results/ux16-sessions/P01.jsonl
```

`test-results/` is gitignored. After each session, the facilitator copies the `.jsonl` file to `docs/evidence/webui-ux/manual/sessions/<id>.jsonl`. Before committing, remove anything that identifies a person; session IDs must be pseudonymous.

**Verify (agent):**

```bash
cd ui
npx playwright test tests/e2e/ux16-operator-session.spec.ts --reporter=line   # must report 1 skipped, 0 failed
npm run check                                                                  # 0 errors/0 warnings, size guard passes
npx eslint tests/e2e/ux16-operator-session.spec.ts 2>/dev/null || true          # only if eslint is configured
cd .. && git diff --check
```

Ask the human for one smoke run: they run the harness command, click "Start" on any stopped VM, and close the tab. The `.jsonl` file must contain a `write-request` line. If it contains no write line, the `request` listener is not seeing routed requests; switch to logging `fixture.state.mutateRequests`, `createRequests` and `deleteRequests` at `session-end`, and say so in the commit message. The full Playwright suite now has one more skipped case (previously 269 passed / 3 skipped). Expect 4 skipped, and record that in the PR.

Commit: `test(ui): add headed ED12 operator session harness` with body `Refs #1187`.

**Done when:** the skip run passes, `npm run check` passes, and the human smoke run produced a log line.

### WP4: Manual keyboard and screen-reader review (human performs, agent records)

**Agent prepares:** `docs/evidence/webui-ux/manual/keyboard-screen-reader.md` from Template B (§5).

**Human performs** on the WP3 harness (`UX16_SESSION=AT01`), once per available assistive technology, for example VoiceOver + Safari/Chromium on macOS or NVDA + Chromium on Windows. Record the AT name and version, OS, browser and the build SHA (`git rev-parse --short HEAD`). Use the keyboard only, no mouse. Do both themes for at least `/vms`.

Checklist (one Template B row each):

1. Skip link / landmark navigation reaches `main#shell-main`.
2. Sidebar tree: expand/collapse, reach an instance, and focus is visible at every stop.
3. Command palette (Ctrl/Cmd+K): opens, the result list is announced, Escape returns focus to the invoker.
4. Instances table: sort, page with the pager, select rows, then bulk action. The bulk dialog initially focuses Cancel, the exact targets are announced, and Escape closes it.
5. **Status announcement.** The observed Running green Play is announced as a *status* ("Running"), not as a button, and has no separate tab stop. The Start action is a distinct button with its own name. Desired-running/unobserved and Running/degraded are announced differently.
6. Tooltip: appears on focus, its text is announced (description), and Escape dismisses it. Popover: deliberate trigger, focus moves in, Escape returns focus. A disabled action's reason can be reached without the action being operable.
7. Task tray: open, reach the failed task, open the task detail, return. Focus is restored after Escape.
8. **Axe incomplete item, task detail 1440 light** (`/tasks/task-failed-047`). Identify the rule the human or a DevTools axe run flags. Re-run it in the browser console if needed (`axe.run()` is not bundled; use the axe DevTools extension if available, otherwise write `NOT RECORDED`). Record the rule ID and the manual verdict.
9. Migrate dialog and delete confirmation: the consequence text (downtime, deletion) is announced before the confirm button, and confirm is not the default focus.
10. Technical details disclosure: the expanded/collapsed state is announced, and redacted diagnostics are read as text.
11. 200% zoom plus keyboard: repeat items 3, 4 and 7 at 200% zoom.

**Agent records** pass/fail/notes exactly as reported. Each failure becomes a WP6 defect issue, and the Template B row links that issue. Commit `docs(ui): record ED12 manual keyboard and screen-reader review` with `Refs #1187` and `Refs #1123`.

**Done when:** every row has a result for at least one AT, or explicitly lists an AT as `NOT AVAILABLE`.

### WP5: Operator sessions coordinated with #1123 / #1133 (human performs, agent records)

**Coordination rule:** run **one** combined study whose results count for #1133 (UX16 operator protocol), #1187 (ED12 icon/density comprehension) and #1123 (manual keyboard/SR, from WP4). Do not recruit separately for each issue. The protocol is already defined in `evidence.md` § "Human usability study protocol and targets". Read it with `sed -n '230,251p' docs/evidence/webui-ux/evidence.md`. **Do not change the targets.**

**Before recruiting, ask the user these questions.** Use the question tool. Do not guess the answers.

- Who facilitates, and who are the participants (pseudonymous IDs P01…; role: "unfamiliar infra user" or "experienced operator")? Minimum: 3 unfamiliar users and 2 experienced operators "where available".
- Is consent and anonymised recording acceptable? (Record no names or employers in the repo.)
- Which build SHA will be used for all sessions? Freeze one SHA. All sessions must use the same one.

**Task script** (read aloud, no coaching; record assistance separately). It covers both the #1133 protocol and the ED12 additions:

| # | Task | Correct outcome to score |
|---|---|---|
| T1 | Find instance `vm-047` | Found via one search entry |
| T2 | "What does this green Play icon mean?" (on a Running VM) | Says *observed running*. Does not click it to start the VM, and distinguishes it from the Start button |
| T3 | Explain a desired-running but unobserved/stale instance | Distinguishes desired, observed and stale/unknown |
| T4 | Explain a Running VM with degraded health | Power ≠ health |
| T5 | Use help (tooltip/popover) to define a term | Finds help without assistance |
| T6 | Diagnose the failed task from the tray or the resource | Reaches task context in one activation and names the cause |
| T7 | Inspect attachments/placement | One disclosure |
| T8 | Create an instance from an image (guided) | Completes; validation understood |
| T9 | Migrate with the downtime warning, then cancel | States the downtime consequence and makes no submission unless asked |
| T10 | Bounded bulk action on exactly 3 selected VMs | Exact targets; no extra targets |
| T11 | Review architecture drift | Understands that the plan does not auto-apply |
| T12 | First impression of density at 1440×900 | Free comment (qualitative) |

**Per session, record in Template C (§5):** participant ID and role, build SHA, harness role/theme, start/end times, and per task: completed (Y/N), unassisted (Y/N), assistance given (text), time (from the facilitator stopwatch or `.jsonl` timestamps; otherwise `NOT RECORDED`), interpretation errors, and accidental submissions. Accidental submissions are cross-checked against the `.jsonl` write log. Any destructive write the participant did not intend counts as accidental.

**Agent computes** (only after all sessions are recorded): the unassisted completion % = unassisted completed tasks / attempted tasks, overall and per cohort. Also the total number of accidental destructive submissions. Report the sample size next to every number, and state that n=5 is small. Do not round in a way that makes a target pass: 89.9% is not 90%.

**If a real destructive defect appears:** stop the sessions, open a defect issue (WP6), and retest after the fix, as the protocol requires.

Commit `docs(ui): record ED12 operator session results` with `Refs #1187`, `Refs #1133` and `Refs #1123`.

**Done when:** the planned sessions are recorded, or the user decides to stop with fewer. Record that decision and the reason in Template C.

### WP6: Evidence integration, PR and issue comments (agent)

1. Update `docs/evidence/webui-ux/evidence.md`. Change only these parts:
   - In the "Status" table, rows "Human usability study" and "Manual keyboard / screen-reader verification" become a one-line factual summary plus a link to `manual/…`. If nothing was run, keep `PENDING — NOT RUN`.
   - "Verification notes and limitations", items 3–5: update them with the actual result or keep them pending.
   - Add a section "Manual qualification (ED12, #1187)" that links `manual/density-review.md`, `manual/keyboard-screen-reader.md` and `manual/operator-sessions.md`.
2. Do **not** edit `results.json` by hand. It is machine-generated, and its `humanUsability` block stays as generated unless the runner is extended. Note this in the PR.
3. Validate: `python3 -B scripts/check-docs-links.py docs/evidence/webui-ux docs/plans/2026-12-22-epic-1175-ed12-human-qualification-plan.md`, `git diff --check`, and `cd ui && npm run check && npm test`. If WP3 was committed, also run `npx playwright test tests/e2e/ux16-operator-session.spec.ts`. Run the full Playwright suite only if `ui/src` or shared e2e files changed (they should not).
4. Push and open a PR. **The PR body must use `Refs`, never closing keywords** (run §6 on the body file first):

   ```bash
   git push -u origin docs/1187-human-qualification-plan
   gh pr create --base main --head docs/1187-human-qualification-plan \
     --title "docs(ui): ED12 manual and operator qualification evidence" --body-file /path/to/body.md
   ```

   Body sections: scope (docs + test-only harness), tested SHA, what humans actually ran (n, cohorts, AT), results versus targets with the sample size, defects opened, what remains pending, and the caveats from §1.6. Include `Refs #1187 #1175 #1133 #1123`.
5. After the PR merges, post **one** comment each on #1187, #1133 and #1123 (and a short pointer on #1175) with the factual summary and links. Use the same keyword check. **Do not change the issue state** in this step.

**Defect issue template** (for each manual finding):

```
Title: WebUI ED12 finding — <surface>: <observed problem>
Body:
Found during: #1187 manual qualification (<WP4|WP5>, session <ID>, build <SHA>, <AT/browser>)
Observed: <exact behaviour as reported>
Expected: <criterion from #1187/#1123/#1133>
Repro: <route, harness env vars, steps>
Refs #1187
```

### WP7: Closure decision (agent proposes, user decides)

Evaluate each #1187 acceptance criterion against the recorded evidence only:

| #1187 criterion | Closable only if |
|---|---|
| Surfaces follow the ED01 contract, no unexplained variations | WP2/WP4 found no unexplained variation, or every variation has an issue or a documented exception |
| Inventory density targets plus the 120-record workflow | Already met automatically, and WP2 human review found no blocking problem |
| Tooltips/popovers, status shapes, confirmations, disclosures pass automated **and manual** a11y | WP4 has results for ≥1 real AT with no open blocking failure, and the Axe incomplete item has a manual verdict |
| Human evidence: actual comprehension; ≥90% unassisted; 0 accidental destructive | WP5 recorded, with actual numbers. If the targets are missed, the criterion is **not met**. Missing data stays `PENDING` |
| Visual report names the commit, environment, differences, defects and linked prior/manual evidence | WP6 evidence update merged |

- All five met: propose a state change for #1187 to the user. Make the change only after explicit confirmation, with a comment linking the evidence. Then propose #1175 by the same rule.
- Any criterion not met: keep the issue open. Post the gap list with owners. #1123 and #1133 follow their own acceptance criteria. Do not change their state just because the same applies to #1187.

---

## 4. Order, dependencies and stop points

```
WP1 (agent) ─► WP3 (agent; human smoke run) ─► WP2 (human) ─┐
                                              ├► WP4 (human) ─┼─► WP6 (agent) ─► WP7 (user decides)
                                              └► WP5 (human) ─┘
```

Hard stop points, where the agent must wait for the human: the WP3 smoke run, the WP5 pre-recruitment questions, every human result in WP2/WP4/WP5, and the WP7 decision. If the human cannot run a WP, record `NOT RUN — <reason>` and continue to WP6 with the issues kept open. That is a valid, truthful outcome.

---

## 5. Recording templates (create these under `docs/evidence/webui-ux/manual/`)

**Template A: `density-review.md`**

```markdown
# ED12 density, zoom and touch manual review (#1187)
Build SHA: <sha> · Reviewer role: <role> · Date: <date> · Browser/OS: <..> · Display scale: <..>

## Recorded automated values (from density.json; do not edit numbers)

| Viewport | Theme | Header top px | Complete rows | Row px | Source |
|---|---|---:|---:|---:|---|

## Human review

| Check | Viewport/zoom | Theme | Outcome (pass/fail/NOT AVAILABLE/NOT RECORDED) | Notes / issue |
|---|---|---|---|---|
| Rows readable, no clipped columns | 1440×900 | light | | |
| … one row per check in WP2 … | | | | |

## Limitations
```

**Template B: `keyboard-screen-reader.md`**

```markdown
# ED12 / UX15 manual keyboard and screen-reader review (#1187, #1123)
Build SHA: <sha> · Harness: ux16-operator-session (fixture, mocked) · Reviewer role: <role>

| AT + version | OS | Browser + version | Date |
|---|---|---|---|

| # | Check | AT | Theme | Result (pass/fail/NOT RECORDED; User Approved per legend) | What was announced / observed | Issue |
|---|---|---|---|---|---|---|

## Axe incomplete item (task detail 1440 light)
Rule ID: <id or NOT RECORDED> · Manual verdict: <..>

## Limitations (mocked fixture; Playwright Chromium; not WCAG conformance)
```

**Template C: `operator-sessions.md`**

```markdown
# ED12 / UX16 operator sessions (#1187, #1133, #1123)
Build SHA (frozen): <sha> · Facilitator: <role> · Protocol: evidence.md § Human usability study protocol and targets
Planned: 3 unfamiliar + 2 experienced · Completed: <n> · Stop decision (if fewer): <reason>

| Session | Cohort | Role/theme | Date | Write log |
|---|---|---|---|---|
| P01 | unfamiliar | operator/light | | sessions/P01.jsonl |

| Session | Task | Completed | Unassisted | Assistance | Time | Interpretation errors | Accidental submission |
|---|---|---|---|---|---|---|---|

## Results vs targets (n = <n>; small sample)

| Target | Result | Met? |
|---|---|---|
| ≥90% unassisted common-task completion | <x/y = z%> | |
| 0 accidental destructive submissions | <count, from write logs> | |
| Correct desired/observed/stale explanation | <x/n> | |
| Green Play read as observed Running, not Start | <x/n> | |

## Findings and issues opened
## Limitations
```

---

## 6. Closing-keyword check (run before every commit, PR or comment)

```bash
# For a file (PR/comment body):
grep -niE '\b(close[sd]?|fix(e[sd])?|resolve[sd]?)\b[^#]{0,40}#[0-9]+' body.md && echo "STOP: closing keyword found"
# For the pending commit message:
git log -1 --format=%B | grep -niE '\b(close[sd]?|fix(e[sd])?|resolve[sd]?)\b[^#]{0,40}#[0-9]+' && echo "STOP: amend message"
```

If it prints STOP, rewrite the wording as `Refs #N` before you proceed.

---

## 7. Execution log (append-only; agent updates after every WP)

| Date | WP | Outcome | Commit / issue | Notes |
|---|---|---|---|---|
| 2026-12-22 | plan | Plan created from verified state (§0) | b28dde39, 2694f1fa | No issue status changed; real-BFF and density already done |
| 2026-12-22 | WP1 | State matched §0; real-BFF CI result linked in `evidence.md` | 8a348c42 | #1175/#1187/#1117/#1123/#1133 open; #1176–#1186 closed; main run 50967840637 passed; job 157083341911 log: 3 passed (19.6s) |
| 2026-12-22 | WP3 | Added `ux16-operator-session.spec.ts`; agent verification passed | 96050bb1 | Skip run: 1 skipped/0 failed; `npm run check`: 0 errors/0 warnings; `git diff --check`: clean. Smoke run executed by agent under Xvfb/CDP because the human had no server access: `write-request` logged for `POST /v1/vms/mutate` on `vm-005`; not a human session |
| 2026-12-22 | WP2 | Created `manual/density-review.md` from Template A with automated values | a0cee42e | Human reported "everything works as expected" for density, banner and 200% zoom rows; reviewer metadata and touch availability NOT RECORDED |
| 2026-12-22 | WP4 | Created `manual/keyboard-screen-reader.md` from Template B | 2cbcbf1b | User marked all checklist rows "User Approved"; AT/version, OS/browser, build SHA, Axe rule ID NOT RECORDED; not an AT-specific pass |
| 2026-12-22 | WP5 | Created `manual/operator-sessions.md` from Template C | 6cfb9796 | 0 recorded sessions; user response "confirm everything is as expected, no need for other participants, demo user group confirmed that"; consent confirmed; build SHA NOT APPLICABLE — no sessions; no per-task data or write logs supplied |
| 2026-12-22 | WP6 | Integrated manual qualification links/status in `evidence.md`; validation passed | 4f8c0006, 4b079ceb, e78a3155 | docs links OK; `npm run check` 0 errors/0 warnings; `npm test` 165 files/1438 tests passed; `ux16-operator-session.spec.ts` 1 skipped; `git diff --check` clean; review corrections applied in 4b079ceb and e78a3155 |
| 2026-12-22 | WP7 | Evaluated #1187 and linked acceptance criteria; proposed keeping #1187, #1175, #1123, #1133 and #1117 open; no issue state changes; awaiting user decision | PR #1190 | Criterion 2 met; criteria 1, 3 and 4 not fully met; criterion 5 pending PR #1190 merge. Gaps: real AT session (human accessibility reviewer + WebUI accessibility engineering); operator sessions with per-session records and write logs (product/UX facilitator + WebUI engineering); WP2 reviewer metadata, per-check observations and touch-device availability (manual reviewer/UX); PR merge and review (maintainer/reviewer). Issue comments deferred until PR #1190 merges. |
| 2026-12-22 | WP7 ruling | Maintainer overrode the remaining manual/human evidence gates: available automated evidence + blanket user confirmation accepted; real-AT and operator-session gaps explicitly waived; close #1187, #1123, #1133, #1175, #1117 after PR #1190 merges | PR #1190 | Ruling recorded in evidence.md § Status; factual limitations preserved; not an AT or human-study pass claim. |
