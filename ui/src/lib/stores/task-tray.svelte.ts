/**
 * Persistent shell task tray state (#1126).
 *
 * Task rows are fetched from the authorized task list API on an interval and
 * combined with in-session operation outcomes via `buildTaskTrayView`. Only
 * the collapsed UI preference is persisted locally; task data is never cached
 * in browser storage, so a refresh always re-authorizes through the BFF.
 */
import { browser } from '$app/env';
import { getStoredToken } from '#lib/api/client.ts';
import { listTasks } from '#lib/bff/tasks.ts';
import type { ListTasksResponse, TaskListItem } from '#lib/bff/types.ts';
import { operationOutcomes, type OperationOutcomeEntry } from './operation-outcome.svelte.ts';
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

export class TaskTrayStore {
	tasks = $state<TaskListItem[]>([]);
	updateState = $state<TaskTrayUpdateState>('idle');
	lastUpdatedMs = $state<number | null>(null);
	collapsed = $state<boolean>(true);
	preferenceRestored = $state(false);

	private refreshTimer: ReturnType<typeof setInterval> | null = null;
	private inFlight: Promise<void> | null = null;

	view = $derived.by<TaskTrayView>(() =>
		buildTaskTrayView(
			this.tasks,
			operationOutcomes.entries as OperationOutcomeEntry[]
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

		this.updateState = 'refreshing';
		const token = getStoredToken() ?? undefined;
		this.inFlight = listTasks({ page: 1, page_size: MAX_TRAY_TASKS, filters: {} }, token)
			.then((res) => {
				this.tasks = normalizeFetchedItems(res);
				this.lastUpdatedMs = Date.now();
				this.updateState = 'ready';
			})
			.catch((error) => {
				const status = errorStatus(error);
				// Never retain task rows after an authorization failure.
				if (status === 401 || status === 403) {
					this.tasks = [];
				}
				this.updateState = 'error';
			})
			.finally(() => {
				this.inFlight = null;
			});
		return this.inFlight;
	}

	/** Test/lifecycle helper: clear in-memory rows without touching storage. */
	reset(): void {
		this.tasks = [];
		this.updateState = 'idle';
		this.lastUpdatedMs = null;
		this.inFlight = null;
	}
}

export const taskTray = new TaskTrayStore();
