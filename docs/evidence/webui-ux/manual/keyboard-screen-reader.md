# ED12 / UX15 manual keyboard and screen-reader review (#1187, #1123)
**Maintainer ruling (2026-12-22):** the absence of a real-AT session is waived; the available automated evidence and blanket user approval are accepted as sufficient for issue closure. The factual `NOT RECORDED`/`User Approved` entries below are unchanged and are not presented as an AT pass. See [evidence.md](../evidence.md#status).

Build SHA: NOT RECORDED · Harness: ux16-operator-session (fixture, mocked) · Reviewer role: NOT RECORDED
AT: NOT RUN — no real assistive-technology session was supplied; no AT name/version, OS/browser, build SHA, or observations were recorded. The rows below are user approval only and not a pass/fail verdict.

| AT + version | OS | Browser + version | Date |
|---|---|---|---|
| NOT RECORDED | NOT RECORDED | NOT RECORDED | NOT RECORDED |

Result legend: `User Approved` is a blanket user confirmation supplied without AT/version/OS/browser/build SHA; it is not a pass/fail verdict or AT evidence. Other outcomes use `pass`/`fail`/`NOT RECORDED`.

| # | Check | AT | Theme | Result (pass/fail/NOT RECORDED; User Approved per legend) | What was announced / observed | Issue |
|---|---|---|---|---|---|---|
| 1 | Skip link / landmark navigation reaches `main#shell-main` | NOT RECORDED | NOT RECORDED | User Approved | User: "I confirm everything is as expected mark all WP4 rows as User Approved" | |
| 2 | Sidebar tree: expand/collapse, reach an instance, focus visible at every stop | NOT RECORDED | NOT RECORDED | User Approved | User: "I confirm everything is as expected mark all WP4 rows as User Approved" | |
| 3 | Command palette (Ctrl/Cmd+K): opens, result list announced, Escape returns focus to invoker | NOT RECORDED | NOT RECORDED | User Approved | User: "I confirm everything is as expected mark all WP4 rows as User Approved" | |
| 4 | Instances table: sort, page with pager, select rows, bulk action; bulk dialog initially focuses Cancel, exact targets announced, Escape closes it | NOT RECORDED | NOT RECORDED | User Approved | User: "I confirm everything is as expected mark all WP4 rows as User Approved" | |
| 5 | Status announcement: Running green Play announced as status ("Running"), not button, no separate tab stop; Start distinct button; desired-running/unobserved and Running/degraded announced differently | NOT RECORDED | NOT RECORDED | User Approved | User: "I confirm everything is as expected mark all WP4 rows as User Approved" | |
| 6 | Tooltip on focus, text announced as description, Escape dismisses; popover deliberate trigger, focus moves in, Escape returns focus; disabled action reason reachable without operating action | NOT RECORDED | NOT RECORDED | User Approved | User: "I confirm everything is as expected mark all WP4 rows as User Approved" | |
| 7 | Task tray: open, reach failed task, open task detail, return; focus restored after Escape | NOT RECORDED | NOT RECORDED | User Approved | User: "I confirm everything is as expected mark all WP4 rows as User Approved" | |
| 8 | Axe incomplete item, task detail 1440 light (`/tasks/task-failed-047`): identify rule and manual verdict | NOT RECORDED | NOT RECORDED | User Approved | User: "I confirm everything is as expected mark all WP4 rows as User Approved" | |
| 9 | Migrate dialog and delete confirmation: consequence text announced before confirm button; confirm not default focus | NOT RECORDED | NOT RECORDED | User Approved | User: "I confirm everything is as expected mark all WP4 rows as User Approved" | |
| 10 | Technical details disclosure: expanded/collapsed state announced; redacted diagnostics read as text | NOT RECORDED | NOT RECORDED | User Approved | User: "I confirm everything is as expected mark all WP4 rows as User Approved" | |
| 11 | 200% zoom plus keyboard: repeat items 3, 4 and 7 | NOT RECORDED | NOT RECORDED | User Approved | User: "I confirm everything is as expected mark all WP4 rows as User Approved" | |

## Axe incomplete item (task detail 1440 light)
Rule ID: NOT RECORDED · Manual verdict: User Approved (blanket user confirmation; not a pass/fail verdict; no AT/DevTools detail)

## Limitations (mocked fixture; Playwright Chromium; not WCAG conformance)

- Mocked deterministic fixture, not production.
- Axe does not establish WCAG conformance, and colour contrast is not claimed by UX16.
- AT status is NOT RUN; the user approved all checklist rows as "User Approved" without supplying AT name/version, OS/browser, build SHA, or the Axe rule ID; those fields remain NOT RECORDED. This is not an AT-specific pass.
