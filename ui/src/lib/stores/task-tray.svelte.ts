/**
 * Persistent shell task tray state (#1126).
 *
 * Task rows are fetched from the authorized task list API on an interval and
 * combined with in-session operation outcomes via `buildTaskTrayView`. Active
 * and recent-failed tasks are queried separately so an older active task is
 * never hidden behind newer completed rows, and server totals keep counts and
 * truncation truthful when a query response is capped.
 *
 * Only the collapsed UI preference is persisted locally; task data is never
 * cached in browser storage, so a refresh always re-authorizes through the BFF.
 */
import { browser } from '$app/env';
import { getStoredToken } from '#lib/api/client.ts';
import { listTasks } from '#lib/bff/tasks.ts';
import type { ListTasksResponse, TaskListItem } from '#lib/bff/types.ts';
import { operationOutcomes, type OperationOutcomeEntry } from './operation-outcome.svelte.ts';
import { registerSessionResetListener } from './session-reset.ts';
import {
	buildTaskTrayView,
	MAX_TRAY_TASKS,
	type TaskTrayItem,
	type TaskTrayView
} from '#lib/webui/task-tray-model.ts';

export type TaskTrayUpdateState = 'idle' | 'refreshing' | 'ready' | 'error';

export const TASK_TRAY_REFRESH_MS = 15_000;
export const TASK_TRAY_COLLAPSED_KEY = 'chv-task-tray-collapsed';

function readCollapsedPreference(): boolean {
	if (!browser || typeof window === 'undefined') return true;
	try {
		const stored = window.localStorage.getItem(TASK_TRAY_COLLAPSED_KEY);
		if (stored === null) return true;
		return stored !== '0';
	} catch {
		return true;
	}
}

function writeCollapsedPreference(collapsed: boolean): void {
	if (!browser || typeof window === 'undefined') return;
	try {
		window.localStorage.setItem(TASK_TRAY_COLLAPSED_KEY, collapsed ? '1' : '0');
	} catch {
		// Private mode / storage disabled: tray still works for this session.
	}
}

function errorStatus(error: unknown): number {
	if (error && typeof error === 'object' && 'status' in error) {
		const status = (error as { status?: unknown }).status;
		return typeof status === 'number' ? status : 0;
	}
	return 0;
}

function normalizeFetchedItems(res: ListTasksResponse | null | undefined): TaskListItem[] {
	if (!res || !Array.isArray(res.items)) return [];
	return res.items.slice(0, MAX_TRAY_TASKS);
}

function serverTotal(res: ListTasksResponse | null | undefined): number {
	const total = res?.page?.total_items;
	if (typeof total === 'number' && Number.isFinite(total) && total >= 0) {
		return Math.floor(total);
	}
	return normalizeFetchedItems(res).length;
}

export class TaskTrayStore {
	tasks = $state<TaskListItem[]>([]);
	updateState = $state<TaskTrayUpdateState>('idle');
	lastUpdatedMs = $state<number | null>(null);
	collapsed = $state<boolean>(true);
	preferenceRestored = $state(false);

	private activeServerCount = $state(0);
	private failureServerCount = $state(0);
	private refreshTimer: ReturnType<typeof setInterval> | null = null;
	private inFlight: Promise<void> | null = null;
	private inFlightController: AbortController | null = null;
	private generation = 0;
	private requestSeq = 0;

	view = $derived.by<TaskTrayView>(() =>
		buildTaskTrayView(
			this.tasks,
			operationOutcomes.entries as OperationOutcomeEntry[],
			{
				activeCount: this.activeServerCount,
				failureCount: this.failureServerCount
			}
		)
	);

	get active(): TaskTrayItem[] {
		return this.view.active;
	}

	get recentFailures(): TaskTrayItem[] {
		return this.view.recentFailures;
	}

	get activeCount(): number {
		return this.view.activeCount;
	}

	get failureCount(): number {
		return this.view.failureCount;
	}

	restorePreference(): void {
		if (this.preferenceRestored) return;
		this.collapsed = readCollapsedPreference();
		this.preferenceRestored = true;
	}

	setCollapsed(collapsed: boolean): void {
		this.collapsed = collapsed;
		writeCollapsedPreference(collapsed);
	}

	toggle(): void {
		this.setCollapsed(!this.collapsed);
	}

	start(): void {
		if (!browser) return;
		this.restorePreference();
		void this.refresh();
		if (!this.refreshTimer) {
			this.refreshTimer = setInterval(() => {
				void this.refresh();
			}, TASK_TRAY_REFRESH_MS);
		}
	}

	stop(): void {
		if (this.refreshTimer) {
			clearInterval(this.refreshTimer);
			this.refreshTimer = null;
		}
	}

	refresh(): Promise<void> {
		if (!browser) return Promise.resolve();
		if (this.inFlight) return this.inFlight;

		const generation = this.generation;
		const requestId = ++this.requestSeq;
		const token = getStoredToken() ?? undefined;
		const isCurrent = () =>
			this.generation === generation &&
			this.requestSeq === requestId &&
			(getStoredToken() ?? undefined) === token;

		this.updateState = 'refreshing';
		const controller = new AbortController();
		this.inFlightController = controller;

		const activeRequest = listTasks(
			{ page: 1, page_size: MAX_TRAY_TASKS, filters: { window: 'active' } },
			token,
			controller.signal
		);
		const failureRequest = listTasks(
			{ page: 1, page_size: MAX_TRAY_TASKS, filters: { status: 'Failed' } },
			token,
			controller.signal
		);

		const promise = Promise.all([activeRequest, failureRequest])
			.then(([activeRes, failureRes]) => {
				// A reset/logout/account change invalidates this request; a late
				// response must never repopulate cleared tray state.
				if (!isCurrent()) return;
				this.tasks = [
					...normalizeFetchedItems(activeRes),
					...normalizeFetchedItems(failureRes)
				];
				this.activeServerCount = serverTotal(activeRes);
				this.failureServerCount = serverTotal(failureRes);
				this.lastUpdatedMs = Date.now();
				this.updateState = 'ready';
			})
			.catch((error) => {
				if (!isCurrent()) return;
				const status = errorStatus(error);
				// Never retain task rows or operation outcomes after an
				// authorization failure.
				if (status === 401 || status === 403) {
					this.reset();
					operationOutcomes.clear();
					this.updateState = 'error';
					return;
				}
				this.updateState = 'error';
			})
			.finally(() => {
				if (this.generation === generation && this.requestSeq === requestId) {
					this.inFlight = null;
					this.inFlightController = null;
				}
			});

		this.inFlight = promise;
		return promise;
	}

	/** Test/lifecycle helper: clear in-memory rows without touching storage. */
	reset(): void {
		// Invalidate any in-flight request and abort its network work before
		// clearing state so a late resolution or rejection is ignored.
		this.generation += 1;
		this.requestSeq += 1;
		if (this.inFlightController) {
			try {
				this.inFlightController.abort();
			} catch {
				// Already aborted or unavailable in this runtime.
			}
			this.inFlightController = null;
		}
		this.inFlight = null;
		this.stop();
		this.tasks = [];
		this.activeServerCount = 0;
		this.failureServerCount = 0;
		this.updateState = 'idle';
		this.lastUpdatedMs = null;
	}
}

export const taskTray = new TaskTrayStore();
registerSessionResetListener(() => taskTray.reset());
