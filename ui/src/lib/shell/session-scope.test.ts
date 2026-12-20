import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/env/public', () => ({
	PUBLIC_CHV_API_BASE_URL: ''
}));

vi.mock('$app/navigation', () => ({
	goto: vi.fn(),
	refreshAll: vi.fn()
}));

vi.mock('#lib/api/client.ts', () => ({
	isLoggedIn: () => true,
	getStoredToken: () => null
}));

vi.mock('#lib/bff/vms.ts', () => ({
	listVms: vi.fn()
}));

vi.mock('#lib/bff/nodes.ts', () => ({
	listNodes: vi.fn()
}));

import { listNodes } from '#lib/bff/nodes.ts';
import { listVms } from '#lib/bff/vms.ts';
import { bffFetch } from '#lib/bff/client.ts';
import { dashboard } from '#lib/stores/dashboard.svelte.ts';
import { createOverview } from '#lib/helpers/dashboard.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import { selection } from '#lib/stores/selection.svelte.ts';
import { getIsOpen, openCommandPalette } from '#lib/stores/commandPalette.svelte.ts';
import { taskTray } from '#lib/stores/task-tray.svelte.ts';
import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
import { taskStream } from '#lib/stores/task-stream.svelte.ts';
import { architectureCanvasStore } from '#lib/stores/architecture-canvas-store.svelte.ts';
import { architectureDriftStore } from '#lib/stores/architecture-drift-store.svelte.ts';
import { architectureNetboxStore } from '#lib/stores/architecture-netbox-store.svelte.ts';
import { architectureRunsStore } from '#lib/stores/architecture-runs-store.svelte.ts';
import {
	addToRecentSearches,
	buildSearchIndex,
	getRecentSearches,
	getSearchCoverage,
	resetSearchSession,
	setSearchCoverage
} from '#lib/stores/search.svelte.ts';
import { clearSessionScopedState } from './session-scope.ts';

function seedSessionScopedState() {
	buildSearchIndex({
		nodes: [{ id: 'node-1', name: 'hv-01', hostname: 'hv-01', status: 'online' } as any],
		vms: [],
		includeActions: true
	});
	setSearchCoverage({
		inventoryLoading: false,
		inventoryLoaded: true,
		inventoryError: null,
		hostsCount: 1,
		instancesCount: 0
	});
	addToRecentSearches({ id: 'vm-1', type: 'vm', name: 'web-server' });
	openCommandPalette();
	selection.select('vm', 'vm-1', 'web-server');
	liveState.nodes = [{ id: 'node-1', name: 'hv-01' } as any];
	liveState.vms = [{ id: 'vm-1', name: 'web-server' } as any];
	liveState.inventoryLoaded = true;
	dashboard.overview = createOverview('ready');
	dashboard.overview.nodes_total = 4;
	dashboard.lastSuccessAt = 1_000_000;
	dashboard.lastAttemptAt = 1_001_000;
	dashboard.error = 'old account offline';
	dashboard.stale = true;
	dashboard.authExpired = true;
	taskTray.tasks = [{ task_id: 'old-task', status: 'Running' } as any];
	operationOutcomes.begin({ action: 'CreateVm', targetLabel: 'web-1' });
	taskStream.status = 'open';
	architectureCanvasStore.load({
		version: '1.0',
		nodes: [
			{
				id: 'node-host-old',
				type: 'host',
				position: { x: 0, y: 0 },
				data: { kind: 'host', name: 'old' }
			}
		],
		edges: []
	});
	architectureCanvasStore.selectedNodeId = 'node-host-old';
	architectureCanvasStore.dirty = true;
	architectureNetboxStore.state.config = {
		architecture_id: 'arch-1',
		endpoint: 'https://netbox.example.internal',
		token_secret_ref: 'netbox-arch-1',
		token_set: true,
		retention_policy: 'mark_stale',
		enable_post_apply: true,
		custom_field_prefix: 'chv_',
		site_name: 'dc1',
		updated_at: '2026-10-08T09:00:00Z'
	};
	architectureNetboxStore.state.runs = [
		{
			id: 'netrun-1',
			architecture_id: 'arch-1',
			trigger: 'manual',
			status: 'succeeded',
			mode: 'export',
			summary: null,
			error_message: null,
			attempt_count: 1,
			requested_by: null,
			started_at: null,
			finished_at: null,
			created_at: '2026-10-08T09:00:00Z'
		}
	];
	architectureNetboxStore.state.runsError = 'old netbox error';
	architectureNetboxStore.state.lastArchitectureId = 'arch-1';
	architectureDriftStore.state.report = {
		drift_report_id: 'drift-1',
		status: 'drifted',
		findings: [],
		summary: { total: 0, by_type: {} },
		baseline_version_id: 'ver-1',
		computed_at: '2026-10-08T09:00:00Z',
		cache_hit: false,
		error_message: null
	};
	architectureDriftStore.state.error = 'old drift error';
	architectureDriftStore.state.lastArchitectureId = 'arch-1';
	architectureRunsStore.state.currentRun = {
		id: 'run-1',
		architecture_id: 'arch-1',
		architecture_version_id: 'ver-1',
		plan_id: 'plan-1',
		task_id: null,
		status: 'running',
		started_at: null,
		finished_at: null,
		requested_by: null,
		result_json: null,
		error_message: null,
		created_at: '2026-10-08T09:00:00Z',
		updated_at: '2026-10-08T09:00:00Z'
	};
	architectureRunsStore.state.error = 'old run error';
	architectureRunsStore.state.loading = true;
}

function assertArchitectureStoresCleared() {
	expect(architectureCanvasStore.nodes).toEqual([]);
	expect(architectureCanvasStore.edges).toEqual([]);
	expect(architectureCanvasStore.selectedNodeId).toBeNull();
	expect(architectureCanvasStore.dirty).toBe(false);
	expect(architectureNetboxStore.config).toBeNull();
	expect(architectureNetboxStore.runs).toEqual([]);
	expect(architectureNetboxStore.runsError).toBeNull();
	expect(architectureNetboxStore.state.lastArchitectureId).toBeNull();
	expect(architectureDriftStore.report).toBeNull();
	expect(architectureDriftStore.error).toBeNull();
	expect(architectureDriftStore.state.lastArchitectureId).toBeNull();
	expect(architectureRunsStore.currentRun).toBeNull();
	expect(architectureRunsStore.error).toBeNull();
	expect(architectureRunsStore.loading).toBe(false);
}

function assertArchitectureStoresPreserved() {
	expect(architectureCanvasStore.nodes.map((n) => n.id)).toEqual(['node-host-old']);
	expect(architectureCanvasStore.selectedNodeId).toBe('node-host-old');
	expect(architectureCanvasStore.dirty).toBe(true);
	expect(architectureNetboxStore.config?.architecture_id).toBe('arch-1');
	expect(architectureNetboxStore.runs.map((r) => r.id)).toEqual(['netrun-1']);
	expect(architectureNetboxStore.runsError).toBe('old netbox error');
	expect(architectureNetboxStore.state.lastArchitectureId).toBe('arch-1');
	expect(architectureDriftStore.report?.drift_report_id).toBe('drift-1');
	expect(architectureDriftStore.error).toBe('old drift error');
	expect(architectureDriftStore.state.lastArchitectureId).toBe('arch-1');
	expect(architectureRunsStore.currentRun?.id).toBe('run-1');
	expect(architectureRunsStore.error).toBe('old run error');
	expect(architectureRunsStore.loading).toBe(true);
}

function assertSessionScopedStateCleared(options: { preserveArchitecture?: boolean } = {}) {
	expect(getIsOpen()).toBe(false);
	expect(getRecentSearches()).toEqual([]);
	expect(localStorage.getItem('chv-recent-searches')).toBeNull();
	expect(getSearchCoverage()).toMatchObject({
		inventoryLoading: false,
		inventoryLoaded: false,
		hostsCount: 0,
		instancesCount: 0
	});
	expect(selection.active).toMatchObject({ type: 'fleet', id: null, label: 'All resources' });
	expect(liveState.nodes).toEqual([]);
	expect(liveState.vms).toEqual([]);
	expect(liveState.inventoryLoaded).toBe(false);
	expect(dashboard.overview).toMatchObject({ state: 'loading', nodes_total: 0 });
	expect(dashboard.lastSuccessAt).toBeNull();
	expect(dashboard.lastAttemptAt).toBeNull();
	expect(dashboard.error).toBeNull();
	expect(dashboard.stale).toBe(false);
	expect(dashboard.authExpired).toBe(false);
	expect(dashboard.isLoading).toBe(false);
	expect(taskTray.tasks).toEqual([]);
	expect(taskTray.updateState).toBe('idle');
	expect(operationOutcomes.entries).toEqual([]);
	expect(taskStream.status).toBe('idle');
	if (options.preserveArchitecture) {
		assertArchitectureStoresPreserved();
	} else {
		assertArchitectureStoresCleared();
	}
}

describe('clearSessionScopedState', () => {
	beforeEach(() => {
		vi.mocked(listNodes).mockReset();
		vi.mocked(listVms).mockReset();
		localStorage.clear();
		resetSearchSession();
		selection.clear();
		dashboard.reset();
		liveState.resetInventory();
		taskTray.reset();
		operationOutcomes.clear();
		taskStream.resetSession();
		architectureCanvasStore.reset();
		architectureNetboxStore.reset();
		architectureDriftStore.reset();
		architectureRunsStore.reset();
	});

	afterEach(() => {
		vi.unstubAllGlobals();
	});

	it('clears palette, recents, search index/coverage, selection, inventory, cache, tray, outcomes, and stream together', async () => {
		seedSessionScopedState();
		const oldFetcher = vi.fn().mockResolvedValue({ items: ['old-account'] });
		await liveState.cachedFetch('vms:list', oldFetcher);

		await clearSessionScopedState();

		assertSessionScopedStateCleared();

		const newFetcher = vi.fn().mockResolvedValue({ items: ['new-account'] });
		expect(await liveState.cachedFetch('vms:list', newFetcher)).toEqual({
			items: ['new-account']
		});
		expect(newFetcher).toHaveBeenCalledTimes(1);
	});

	it('clears every architecture designer store on session reset', async () => {
		seedSessionScopedState();

		await clearSessionScopedState();

		expect(architectureCanvasStore.nodes).toEqual([]);
		expect(architectureCanvasStore.edges).toEqual([]);
		expect(architectureCanvasStore.selectedNodeId).toBeNull();
		expect(architectureCanvasStore.dirty).toBe(false);
		expect(architectureNetboxStore.config).toBeNull();
		expect(architectureNetboxStore.runs).toEqual([]);
		expect(architectureNetboxStore.state.lastArchitectureId).toBeNull();
		expect(architectureDriftStore.report).toBeNull();
		expect(architectureDriftStore.state.lastArchitectureId).toBeNull();
		expect(architectureRunsStore.currentRun).toBeNull();
		expect(architectureRunsStore.error).toBeNull();
		expect(architectureRunsStore.loading).toBe(false);
	});

	it('ignores late fetchInventory and cachedFetch responses that settle after clearSessionScopedState', async () => {
		let resolveNodes!: (value: unknown) => void;
		let resolveVms!: (value: unknown) => void;
		vi.mocked(listNodes).mockReturnValue(
			new Promise((resolve) => {
				resolveNodes = resolve;
			}) as any
		);
		vi.mocked(listVms).mockReturnValue(
			new Promise((resolve) => {
				resolveVms = resolve;
			}) as any
		);
		const pendingInventory = liveState.fetchInventory();

		let resolveCached!: (value: unknown) => void;
		const oldFetcher = vi.fn().mockReturnValue(
			new Promise((resolve) => {
				resolveCached = resolve;
			})
		);
		const pendingCache = liveState.cachedFetch('nodes:list', oldFetcher);

		await clearSessionScopedState();
		const staleCache = expect(pendingCache).rejects.toMatchObject({
			name: 'StaleSessionError',
			code: 'STALE_SESSION'
		});
		resolveNodes({
			items: [{ node_id: 'old-node', name: 'old-host', state: 'ready' }],
			page: { page: 1, page_size: 100, total_items: 1 }
		});
		resolveVms({
			items: [
				{
					vm_id: 'old-vm',
					name: 'old-instance',
					node_id: 'old-node',
					power_state: 'Running',
					observed_power_state: 'Running'
				}
			],
			page: { page: 1, page_size: 100, total_items: 1 }
		});
		resolveCached({ items: ['old-account'] });
		await Promise.all([pendingInventory, staleCache]);

		expect(liveState.nodes).toEqual([]);
		expect(liveState.vms).toEqual([]);
		expect(liveState.inventoryLoaded).toBe(false);
		expect(liveState.inventoryError).toBeNull();
		expect(liveState.inventoryLoading).toBe(false);

		const newFetcher = vi.fn().mockResolvedValue({ items: ['new-account'] });
		expect(await liveState.cachedFetch('nodes:list', newFetcher)).toEqual({
			items: ['new-account']
		});
		expect(newFetcher).toHaveBeenCalledTimes(1);
	});

	it('clears every session-scoped store and guards late inventory/cache writes on a BFF 403 reset', async () => {
		let resolveNodes!: (value: unknown) => void;
		let resolveVms!: (value: unknown) => void;
		vi.mocked(listNodes).mockReturnValue(
			new Promise((resolve) => {
				resolveNodes = resolve;
			}) as any
		);
		vi.mocked(listVms).mockReturnValue(
			new Promise((resolve) => {
				resolveVms = resolve;
			}) as any
		);
		const pendingInventory = liveState.fetchInventory();

		let resolveCached!: (value: unknown) => void;
		const oldFetcher = vi.fn().mockReturnValue(
			new Promise((resolve) => {
				resolveCached = resolve;
			})
		);
		const pendingCache = liveState.cachedFetch('vms:list', oldFetcher);
		seedSessionScopedState();

		vi.stubGlobal(
			'fetch',
			vi.fn().mockResolvedValue({
				ok: false,
				status: 403,
				headers: new Headers({ 'content-type': 'application/json' }),
				json: async () => ({ message: 'forbidden', code: 'FORBIDDEN' })
			} as Response)
		);
		await expect(bffFetch('/v1/tasks', { method: 'POST' })).rejects.toMatchObject({
			status: 403
		});

		assertSessionScopedStateCleared({ preserveArchitecture: true });

		const staleCache = expect(pendingCache).rejects.toMatchObject({
			name: 'StaleSessionError',
			code: 'STALE_SESSION'
		});
		resolveNodes({
			items: [{ node_id: 'old-node', name: 'old-host', state: 'ready' }],
			page: { page: 1, page_size: 100, total_items: 1 }
		});
		resolveVms({
			items: [
				{
					vm_id: 'old-vm',
					name: 'old-instance',
					node_id: 'old-node',
					power_state: 'Running',
					observed_power_state: 'Running'
				}
			],
			page: { page: 1, page_size: 100, total_items: 1 }
		});
		resolveCached({ items: ['old-account'] });
		await Promise.all([pendingInventory, staleCache]);

		assertSessionScopedStateCleared({ preserveArchitecture: true });

		const newFetcher = vi.fn().mockResolvedValue({ items: ['new-account'] });
		expect(await liveState.cachedFetch('vms:list', newFetcher)).toEqual({
			items: ['new-account']
		});
		expect(newFetcher).toHaveBeenCalledTimes(1);
	});

	it('preserves mounted architecture stores on a per-action 403 but clears them on termination', async () => {
		seedSessionScopedState();
		vi.stubGlobal(
			'fetch',
			vi.fn().mockResolvedValue({
				ok: false,
				status: 403,
				headers: new Headers({ 'content-type': 'application/json' }),
				json: async () => ({
					message: 'Production export requires admin',
					code: 'PRODUCTION_REQUIRES_ADMIN'
				})
			} as Response)
		);

		await expect(bffFetch('/v1/architectures/netbox/export', { method: 'POST' })).rejects.toMatchObject({
			status: 403
		});
		assertArchitectureStoresPreserved();

		await clearSessionScopedState();
		assertArchitectureStoresCleared();
	});

	it('keeps inventory polling and the task stream alive after an ordinary 403 reset', async () => {
		vi.useFakeTimers();
		try {
			vi.mocked(listNodes).mockResolvedValue({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);
			vi.mocked(listVms).mockResolvedValue({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);

			let streamFetches = 0;
			vi.stubGlobal(
				'fetch',
				vi.fn((input: RequestInfo | URL) => {
					if (String(input).includes('/v1/tasks/stream')) {
						streamFetches += 1;
						return Promise.resolve({
							ok: true,
							status: 200,
							body: {
								getReader: () => ({
									read: () => new Promise(() => {}),
									releaseLock: () => {}
								})
							}
						} as unknown as Response);
					}
					return Promise.resolve({
						ok: false,
						status: 403,
						headers: new Headers({ 'content-type': 'application/json' }),
						json: async () => ({ message: 'forbidden', code: 'FORBIDDEN' })
					} as Response);
				})
			);

			liveState.startInventoryPolling(1000);
			void taskStream.connect(['vm', 'node']);
			await vi.advanceTimersByTimeAsync(0);
			expect(streamFetches).toBe(1);
			expect(taskStream.status).toBe('open');
			expect(
				(liveState as unknown as { inventoryPollId: unknown }).inventoryPollId
			).not.toBeNull();

			seedSessionScopedState();
			await expect(bffFetch('/v1/tasks', { method: 'POST' })).rejects.toMatchObject({
				status: 403
			});
			await vi.advanceTimersByTimeAsync(0);

			// Account-scoped UI state is still cleared, but the mounted shell
			// reconnects its live stream and keeps polling inventory.
			expect(taskTray.tasks).toEqual([]);
			expect(operationOutcomes.entries).toEqual([]);
			expect(streamFetches).toBe(2);
			expect(taskStream.status).toBe('open');
			expect(
				(liveState as unknown as { inventoryPollId: unknown }).inventoryPollId
			).not.toBeNull();

			vi.mocked(listNodes).mockClear();
			await vi.advanceTimersByTimeAsync(1000);
			expect(listNodes).toHaveBeenCalledTimes(1);
		} finally {
			taskStream.disconnect();
			liveState.resetInventory();
			vi.useRealTimers();
		}
	});

	it.each([
		['password-change 403', 403, { message: 'password change required', code: 'PASSWORD_CHANGE_REQUIRED' }],
		['401', 401, { message: 'unauthorized', code: 'UNAUTHORIZED' }]
	])('stops inventory polling and the task stream on session-terminating %s', async (_label, status, body) => {
		vi.useFakeTimers();
		const originalWindow = globalThis.window;
		try {
			vi.mocked(listNodes).mockResolvedValue({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);
			vi.mocked(listVms).mockResolvedValue({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);

			let streamFetches = 0;
			vi.stubGlobal(
				'fetch',
				vi.fn((input: RequestInfo | URL) => {
					if (String(input).includes('/v1/tasks/stream')) {
						streamFetches += 1;
						return Promise.resolve({
							ok: true,
							status: 200,
							body: {
								getReader: () => ({
									read: () => new Promise(() => {}),
									releaseLock: () => {}
								})
							}
						} as unknown as Response);
					}
					return Promise.resolve({
						ok: false,
						status,
						headers: new Headers({ 'content-type': 'application/json' }),
						json: async () => body
					} as Response);
				})
			);

			liveState.startInventoryPolling(1000);
			void taskStream.connect(['vm', 'node']);
			await vi.advanceTimersByTimeAsync(0);
			expect(streamFetches).toBe(1);
			expect(taskStream.status).toBe('open');

			vi.stubGlobal('window', undefined);
			await expect(bffFetch('/v1/tasks', { method: 'POST' })).rejects.toMatchObject({
				status
			});
			await vi.advanceTimersByTimeAsync(0);

			expect(taskStream.status).toBe('idle');
			expect(streamFetches).toBe(1);
			expect(
				(liveState as unknown as { inventoryPollId: unknown }).inventoryPollId
			).toBeNull();
			vi.mocked(listNodes).mockClear();
			await vi.advanceTimersByTimeAsync(2000);
			expect(listNodes).not.toHaveBeenCalled();
		} finally {
			vi.stubGlobal('window', originalWindow);
			taskStream.disconnect();
			liveState.resetInventory();
			vi.useRealTimers();
		}
	});
});
