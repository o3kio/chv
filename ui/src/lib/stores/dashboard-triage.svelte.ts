/**
 * Dashboard triage acquisition for monitoring incidents and terminal failure
 * tasks (#1131 review).
 *
 * Incidents are always requested once overview/auth is ready (including when
 * the overview reports zero unresolved alerts) so pending incidents appear.
 * Failed/rejected/conflict tasks are queried separately from `/v1/tasks` so
 * failures older than the overview's LIMIT 5 `recent_tasks` window are still
 * exposed. Both acquisitions are bounded, session-safe, and coalesced per
 * overview success key (no independent polling loop).
 */
import { getStoredToken } from '#lib/api/client.ts';
import { listIncidents, type Incident } from '#lib/bff/alerting.ts';
import { listTasks } from '#lib/bff/tasks.ts';
import type { TaskListItem } from '#lib/bff/types.ts';
import type { TriageFetchState } from '#lib/helpers/dashboard.ts';
import { isAuthExpiryError } from '#lib/webui/freshness.ts';
import { liveState } from './live-state.svelte.ts';
import { registerSessionResetListener } from './session-reset.ts';

export const ATTENTION_FAILURE_STATUS_FILTERS = ['failed', 'rejected', 'conflict'] as const;
/** Keep the separate failure-task queries bounded per status. */
export const MAX_ATTENTION_FAILURE_TASKS = 50;

function finiteTotal(value: unknown, fallback: number): number {
	return typeof value === 'number' && Number.isFinite(value) && value >= 0
		? Math.floor(value)
		: fallback;
}

function taskSortTime(row: TaskListItem): number {
	const finished = row.finished_unix_ms;
	const started = row.started_unix_ms;
	if (typeof finished === 'number' && Number.isFinite(finished)) return finished;
	if (typeof started === 'number' && Number.isFinite(started)) return started;
	return 0;
}

export class DashboardTriageStore {
	incidents = $state<Incident[]>([]);
	incidentsTotal = $state(0);
	incidentsState = $state<TriageFetchState>('idle');
	incidentsStale = $state(false);
	incidentsLoaded = $state(false);

	failureTasks = $state<TaskListItem[]>([]);
	failureTasksTotal = $state(0);
	failureTasksState = $state<TriageFetchState>('idle');
	failureTasksStale = $state(false);
	failureTasksLoaded = $state(false);
	failureTasksPartial = $state(false);
	failureTasksFailedStatuses = $state<string[]>([]);

	private lastKey = '';
	private generation = 0;
	private incidentSeq = 0;
	private failureSeq = 0;
	private failureController: AbortController | null = null;
	private failureRowsByStatus = new Map<string, TaskListItem[]>();
	private failureTotalsByStatus = new Map<string, number>();
	private failureLoadedStatuses = new Set<string>();

	/** Reactive bundle consumed by dashboard attention helpers. */
	get attentionInput() {
		return {
			incidents: this.incidents,
			incidentsTotal: this.incidentsTotal,
			incidentsState: this.incidentsState,
			incidentsStale: this.incidentsStale,
			incidentsLoaded: this.incidentsLoaded,
			failureTasks: this.failureTasks,
			failureTasksTotal: this.failureTasksTotal,
			failureTasksState: this.failureTasksState,
			failureTasksStale: this.failureTasksStale,
			failureTasksLoaded: this.failureTasksLoaded,
			failureTasksPartial: this.failureTasksPartial,
			failureTasksFailedStatuses: this.failureTasksFailedStatuses
		};
	}

	/**
	 * Coalesce incident/failure acquisition to one pass per overview success
	 * key. `authExpired` cancels in-flight work and suppresses requests.
	 */
	sync(key: string, authExpired: boolean): void {
		if (authExpired) {
			this.lastKey = '';
			this.cancelInFlight();
			return;
		}
		if (key === this.lastKey) return;
		this.lastKey = key;
		void this.loadIncidents();
		void this.loadFailureTasks();
	}

	/** Route cleanup: invalidate in-flight work without clearing retained data. */
	dispose(): void {
		this.lastKey = '';
		this.cancelInFlight();
	}

	/** Session reset: abort and clear all account-scoped triage state. */
	reset(): void {
		this.generation += 1;
		this.lastKey = '';
		this.cancelInFlight();
		this.incidents = [];
		this.incidentsTotal = 0;
		this.incidentsState = 'idle';
		this.incidentsStale = false;
		this.incidentsLoaded = false;
		this.failureTasks = [];
		this.failureTasksTotal = 0;
		this.failureTasksState = 'idle';
		this.failureTasksStale = false;
		this.failureTasksLoaded = false;
		this.failureTasksPartial = false;
		this.failureTasksFailedStatuses = [];
		this.failureRowsByStatus.clear();
		this.failureTotalsByStatus.clear();
		this.failureLoadedStatuses.clear();
	}

	private cancelInFlight(): void {
		this.incidentSeq += 1;
		this.failureSeq += 1;
		if (this.failureController) {
			try {
				this.failureController.abort();
			} catch {
				// Already aborted or unavailable in this runtime.
			}
			this.failureController = null;
		}
	}

	async loadIncidents(): Promise<void> {
		const generation = this.generation;
		const seq = ++this.incidentSeq;
		const token = getStoredToken() ?? undefined;
		const isCurrent = () => generation === this.generation && seq === this.incidentSeq;
		this.incidentsState = 'loading';
		try {
			const response = await listIncidents(
				{ include_resolved: false, limit: 100 },
				token
			);
			if (!isCurrent()) return;
			const active = (Array.isArray(response?.incidents) ? response.incidents : []).filter(
				(incident) => incident.status !== 'resolved'
			);
			this.incidents = active;
			this.incidentsTotal =
				typeof response?.total === 'number' && Number.isFinite(response.total)
					? Math.max(0, Math.floor(response.total))
					: active.length;
			this.incidentsLoaded = true;
			this.incidentsStale = false;
			this.incidentsState = 'ready';
		} catch (err) {
			if (!isCurrent()) return;
			if (isAuthExpiryError(err)) {
				liveState.markAuthExpired();
				return;
			}
			this.incidentsState = 'error';
			if (this.incidentsLoaded) {
				// Retain the last successful incident rows and mark them stale.
				this.incidentsStale = true;
			} else {
				this.incidents = [];
				this.incidentsTotal = 0;
				this.incidentsStale = false;
			}
		}
	}

	async loadFailureTasks(): Promise<void> {
		const generation = this.generation;
		const seq = ++this.failureSeq;
		const token = getStoredToken() ?? undefined;
		const controller = new AbortController();
		this.failureController?.abort();
		this.failureController = controller;
		const isCurrent = () =>
			generation === this.generation &&
			seq === this.failureSeq &&
			!controller.signal.aborted;
		this.failureTasksState = 'loading';
		try {
			const settled = await Promise.allSettled(
				ATTENTION_FAILURE_STATUS_FILTERS.map((status) =>
					listTasks(
						{
							page: 1,
							page_size: MAX_ATTENTION_FAILURE_TASKS,
							filters: { status }
						},
						token,
						controller.signal
					)
				)
			);
			if (!isCurrent()) return;
			const authRejection = settled.find(
				(result): result is PromiseRejectedResult =>
					result.status === 'rejected' && isAuthExpiryError(result.reason)
			);
			if (authRejection) {
				liveState.markAuthExpired();
				return;
			}
			const failedStatuses: string[] = [];
			let anySuccess = false;
			settled.forEach((result, index) => {
				const status = ATTENTION_FAILURE_STATUS_FILTERS[index];
				if (result.status === 'fulfilled') {
					anySuccess = true;
					const response = result.value;
					const items = Array.isArray(response?.items)
						? response.items.slice(0, MAX_ATTENTION_FAILURE_TASKS)
						: [];
					const rows = items.filter(
						(row): row is TaskListItem =>
							Boolean(row) && typeof row.task_id === 'string' && row.task_id.length > 0
					);
					this.failureRowsByStatus.set(status, rows);
					this.failureTotalsByStatus.set(
						status,
						finiteTotal(response?.page?.total_items, items.length)
					);
					this.failureLoadedStatuses.add(status);
				} else {
					failedStatuses.push(status);
				}
			});
			const byId = new Map<string, TaskListItem>();
			let total = 0;
			for (const status of ATTENTION_FAILURE_STATUS_FILTERS) {
				if (!this.failureLoadedStatuses.has(status)) continue;
				total += this.failureTotalsByStatus.get(status) ?? 0;
				for (const row of this.failureRowsByStatus.get(status) ?? []) {
					byId.set(row.task_id, row);
				}
			}
			const merged = Array.from(byId.values())
				.sort((a, b) => taskSortTime(b) - taskSortTime(a))
				.slice(0, MAX_ATTENTION_FAILURE_TASKS);
			this.failureTasks = merged;
			this.failureTasksTotal = total;
			this.failureTasksLoaded = this.failureLoadedStatuses.size > 0;
			this.failureTasksStale = failedStatuses.some((status) =>
				this.failureLoadedStatuses.has(status)
			);
			this.failureTasksFailedStatuses = failedStatuses;
			this.failureTasksPartial = failedStatuses.length > 0 && anySuccess;
			this.failureTasksState = failedStatuses.length === 0 ? 'ready' : 'error';
		} catch (err) {
			if (!isCurrent()) return;
			if (isAuthExpiryError(err)) {
				liveState.markAuthExpired();
				return;
			}
			this.failureTasksState = 'error';
			this.failureTasksPartial = false;
			if (this.failureTasksLoaded) {
				this.failureTasksStale = true;
			} else {
				this.failureTasks = [];
				this.failureTasksTotal = 0;
				this.failureTasksStale = false;
			}
		} finally {
			if (this.failureController === controller) {
				this.failureController = null;
			}
		}
	}
}

export const dashboardTriage = new DashboardTriageStore();
registerSessionResetListener(() => dashboardTriage.reset());
