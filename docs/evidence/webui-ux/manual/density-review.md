# ED12 density, zoom and touch manual review (#1187)
Build SHA: NOT RECORDED · Reviewer role: NOT RECORDED · Date: NOT RECORDED · Browser/OS: NOT RECORDED · Display scale: NOT RECORDED

## Recorded automated values (from density.json; do not edit numbers)
| Viewport | Theme | Header top px | Complete rows | Row px | Source |
|---|---|---:|---:|---:|---|
| 1440×900 | light | 173.38 | 20 | 32 | density.json |
| 1440×900 | dark | 173.38 | 20 | 32 | density.json |
| 1280×800 | light | 173.38 | 17 | 32 | density.json |
| 1280×800 | dark | 173.38 | 17 | 32 | density.json |

Automated values cross-checked against the "Density measurement" table in `docs/evidence/webui-ux/evidence.md`: match. Source JSON `docs/evidence/webui-ux/density.json` was generated at `2026-12-21T20:08:31.938Z` with Chromium `160.0.8195.19`. Baseline `density-baseline.json` records header top 352.84 px and 13/11 complete rows at 1440×900/1280×800 (not a branch value).

## Human review
| Check | Viewport/zoom | Theme | Outcome (pass/fail/NOT AVAILABLE) | Notes / issue |
|---|---|---|---|---|
| Rows readable, no clipped columns | 1440×900 | light | pass | Human reviewer: "everything works as expected" |
| Rows readable, no clipped columns | 1440×900 | dark | pass | Human reviewer: "everything works as expected" |
| Rows readable, no clipped columns | 1280×800 | light | pass | Human reviewer: "everything works as expected" |
| Rows readable, no clipped columns | 1280×800 | dark | pass | Human reviewer: "everything works as expected" |
| Exception banner: rows remaining, critical controls still in view | 1440×900 | light | pass | Human reviewer: "everything works as expected" |
| Exception banner: rows remaining, critical controls still in view | 1440×900 | dark | pass | Human reviewer: "everything works as expected" |
| Exception banner: rows remaining, critical controls still in view | 1280×800 | light | pass | Human reviewer: "everything works as expected" |
| Exception banner: rows remaining, critical controls still in view | 1280×800 | dark | pass | Human reviewer: "everything works as expected" |
| 200% browser zoom: no page-level horizontal scrolling, clipped dialogs or hidden actions on `/` | 200% | light | pass | Human reviewer: "everything works as expected" |
| 200% browser zoom: no page-level horizontal scrolling, clipped dialogs or hidden actions on `/` | 200% | dark | pass | Human reviewer: "everything works as expected" |
| 200% browser zoom: no page-level horizontal scrolling, clipped dialogs or hidden actions on `/vms` | 200% | light | pass | Human reviewer: "everything works as expected" |
| 200% browser zoom: no page-level horizontal scrolling, clipped dialogs or hidden actions on `/vms` | 200% | dark | pass | Human reviewer: "everything works as expected" |
| 200% browser zoom: no page-level horizontal scrolling, clipped dialogs or hidden actions on `/vms/vm-047` | 200% | light | pass | Human reviewer: "everything works as expected" |
| 200% browser zoom: no page-level horizontal scrolling, clipped dialogs or hidden actions on `/vms/vm-047` | 200% | dark | pass | Human reviewer: "everything works as expected" |
| 200% browser zoom: no page-level horizontal scrolling, clipped dialogs or hidden actions on `/tasks/task-failed-047` | 200% | light | pass | Human reviewer: "everything works as expected" |
| 200% browser zoom: no page-level horizontal scrolling, clipped dialogs or hidden actions on `/tasks/task-failed-047` | 200% | dark | pass | Human reviewer: "everything works as expected" |
| Coarse pointer/touch layout review on a touch device | touch device if available | both | NOT RECORDED | Human did not report touch-device availability |

## Limitations

- This is a mocked deterministic fixture, not a production deployment.
- Automated density measurements do not establish human comfort, touch usability, or browser-zoom behaviour.
- Reviewer metadata (build SHA, reviewer role, date, browser/OS, display scale) was not supplied and is recorded as NOT RECORDED.
- Touch-device availability was not reported; the touch row remains NOT RECORDED.
