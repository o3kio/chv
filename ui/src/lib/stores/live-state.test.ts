import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/env/public', () => ({
	PUBLIC_CHV_API_BASE_URL: ''
}));

vi.mock('$app/navigation', () => ({
	refreshAll: vi.fn()
}));

vi.mock('#lib/api/client.ts', () => ({
	isLoggedIn: () => true,
	clearToken: vi.fn()
}));

vi.mock('#lib/bff/vms.ts', () => ({
	listVms: vi.fn()
}));

vi.mock('#lib/bff/nodes.ts', () => ({
	listNodes: vi.fn()
}));

import { refreshAll } from '$app/navigation';
import { clearToken } from '#lib/api/client.ts';
import { listNodes } from '#lib/bff/nodes.ts';
import { listVms } from '#lib/bff/vms.ts';
import { liveState } from './live-state.svelte';
import { buildCapacityOverview } from '#lib/helpers/dashboard.ts';
import { operationOutcomes } from './operation-outcome.svelte';
import { toast } from './toast.svelte';

describe('liveState', () => {
	beforeEach(() => {
		liveState.clearCache();
		liveState.nodes = [];
		liveState.vms = [];
		liveState.inventoryLoaded = false;
		liveState.inventoryError = null;
		liveState.inventoryLoading = true;
		liveState.inventoryLastSuccessAt = null;
		liveState.inventoryLastAttemptAt = null;
		liveState.inventoryUpdating = false;
		liveState.nodeInventoryScope = { loaded: 0, total: null, complete: true, error: null };
		liveState.authExpired = false;
		liveState.setActiveRoutePath(null);
		liveState.stopInventoryPolling();
		vi.mocked(clearToken).mockClear();
		vi.useRealTimers();
		vi.restoreAllMocks();
	});

	it('caches fetch results', async () => {
		const fetcher = vi.fn().mockResolvedValue({ data: 42 });
		const r1 = await liveState.cachedFetch('test-key', fetcher);
		const r2 = await liveState.cachedFetch('test-key', fetcher);
		expect(r1).toEqual({ data: 42 });
		expect(r2).toEqual({ data: 42 });
		expect(fetcher).toHaveBeenCalledTimes(1);
	});

	it('invalidates cache by pattern', async () => {
		const fetcher = vi.fn().mockResolvedValue({ data: 1 });
		await liveState.cachedFetch('vms:list', fetcher);
		liveState.invalidateCachePattern('vms:');
		await liveState.cachedFetch('vms:list', fetcher);
		expect(fetcher).toHaveBeenCalledTimes(2);
	});

	it('computes pinnedVMs from running VMs', () => {
		liveState.vms = [
			{ id: '1', actual_state: 'running', name: 'A' } as any,
			{ id: '2', actual_state: 'stopped', name: 'B' } as any,
			{ id: '3', actual_state: 'running', name: 'C' } as any,
			{ id: '4', actual_state: 'running', name: 'D' } as any,
		];
		expect(liveState.pinnedVms.length).toBe(3);
		expect(liveState.pinnedVms[0].name).toBe('A');
	});

	it('maps desired and observed power state separately (#799)', async () => {
		vi.mocked(listNodes).mockResolvedValue({
			items: [],
			page: { page: 1, page_size: 100, total_items: 0 }
		} as any);
		vi.mocked(listVms).mockResolvedValue({
			items: [
				{
					vm_id: 'vm-observed',
					name: 'observed',
					node_id: 'n-1',
					power_state: 'Running',
					desired_power_state: 'Running',
					observed_power_state: 'Running',
					power_state_source: 'observed',
					health: 'healthy',
					cpu: '2',
					memory: '4 GiB',
					volume_count: 0,
					nic_count: 0,
					last_task: ''
				},
				{
					vm_id: 'vm-projected',
					name: 'projected',
					node_id: 'n-1',
					power_state: 'Running',
					desired_power_state: 'Running',
					observed_power_state: null,
					power_state_source: 'desired',
					health: 'unknown',
					cpu: '2',
					memory: '4 GiB',
					volume_count: 0,
					nic_count: 0,
					last_task: ''
				},
			{
				vm_id: 'vm-authority-failed',
				name: 'authority-failed',
				node_id: 'n-1',
				power_state: 'Failed',
				desired_power_state: 'Running',
				observed_power_state: null,
				power_state_source: 'authority',
				health: 'critical',
				cpu: '2',
				memory: '4 GiB',
				volume_count: 0,
				nic_count: 0,
				last_task: ''
			}
		],
		page: { page: 1, page_size: 100, total_items: 3 },
			filters: { applied: {} }
		} as any);

		await liveState.fetchInventory();

		expect(liveState.vms[0].desired_state).toBe('running');
		expect(liveState.vms[0].actual_state).toBe('running');
		// The CP projection is never promoted to an observation.
		expect(liveState.vms[1].desired_state).toBe('running');
		expect(liveState.vms[1].actual_state).toBe('unknown');
		// An authority Failed signal stays Failed (unlike a desired projection).
		expect(liveState.vms[2].actual_state).toBe('failed');
	});

	it('keeps loaded inventory and records the error on a failed refresh (#1120)', async () => {
		vi.mocked(listNodes).mockResolvedValueOnce({
			items: [{ node_id: 'node-1', name: 'hv-01', state: 'ready' }],
			page: { page: 1, page_size: 100, total_items: 1 }
		} as any);
		vi.mocked(listVms).mockResolvedValueOnce({
			items: [],
			page: { page: 1, page_size: 100, total_items: 0 }
		} as any);
		await liveState.fetchInventory();
		expect(liveState.inventoryLoaded).toBe(true);
		expect(liveState.nodes.map((node) => node.id)).toEqual(['node-1']);

		vi.mocked(listNodes).mockRejectedValueOnce(new Error('network down'));
		vi.mocked(listVms).mockRejectedValueOnce(new Error('network down'));
		const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
		await expect(liveState.fetchInventory()).rejects.toThrow('network down');

		expect(liveState.inventoryError).toBe('network down');
		expect(liveState.inventoryLoaded).toBe(true);
		expect(liveState.nodes.map((node) => node.id)).toEqual(['node-1']);

		vi.mocked(listNodes).mockResolvedValueOnce({
			items: [{ node_id: 'node-1', name: 'hv-01', state: 'ready' }],
			page: { page: 1, page_size: 100, total_items: 1 }
		} as any);
		vi.mocked(listVms).mockResolvedValueOnce({
			items: [],
			page: { page: 1, page_size: 100, total_items: 0 }
		} as any);
		await liveState.fetchInventory();
		expect(liveState.inventoryError).toBeNull();
		consoleError.mockRestore();
	});

	it('paginates host inventory past 100 hosts and includes page-2 capacity hotspots', async () => {
		const page1 = Array.from({ length: 100 }, (_, index) => ({
			node_id: `node-${index + 1}`,
			name: `hv-${String(index + 1).padStart(3, '0')}`,
			state: 'TenantReady',
			health: 'healthy',
			placement: {
				evidence_age_seconds: 0,
				inventory_age_seconds: 0,
				cpu_threads: 16,
				cpu_committed: 4,
				memory_bytes: 64 * 1024 ** 3,
				memory_committed: 16 * 1024 ** 3
			}
		}));
		const page2Hotspot = {
			node_id: 'node-101',
			name: 'hv-101',
			state: 'TenantReady',
			health: 'degraded',
			placement: {
				evidence_age_seconds: 0,
				inventory_age_seconds: 0,
				cpu_threads: 10,
				cpu_committed: 9,
				memory_bytes: 20 * 1024 ** 3,
				memory_committed: 17 * 1024 ** 3
			}
		};
		const pagesRequested: number[] = [];
		vi.mocked(listNodes).mockImplementation(async (req) => {
			pagesRequested.push(req.page);
			if (req.page === 1) {
				return {
					items: page1,
					page: { page: 1, page_size: 100, total_items: 101 }
				} as any;
			}
			return {
				items: [page2Hotspot],
				page: { page: 2, page_size: 100, total_items: 101 }
			} as any;
		});
		vi.mocked(listVms).mockResolvedValue({
			items: [],
			page: { page: 1, page_size: 100, total_items: 0 }
		} as any);

		await liveState.fetchInventory();

		expect(pagesRequested).toEqual([1, 2]);
		expect(liveState.nodes).toHaveLength(101);
		expect(liveState.nodes.at(-1)?.id).toBe('node-101');
		expect(liveState.inventoryError).toBeNull();
		expect(liveState.inventoryLastSuccessAt).not.toBeNull();
		expect(liveState.nodeInventoryScope).toEqual({
			loaded: 101,
			total: 101,
			complete: true,
			error: null
		});
		const capacity = buildCapacityOverview(liveState.nodes, Date.now(), liveState.nodeInventoryScope);
		expect(capacity.scopeComplete).toBe(true);
		expect(capacity.scopeLabel).toContain('Global fleet allocation');
		expect(capacity.scopeLabel).toContain('101 of 101 hosts reporting capacity');
		expect(
			capacity.hotspots.some(
				(hotspot) => hotspot.nodeId === 'node-101' && hotspot.resource === 'cpu'
			)
		).toBe(true);
	});

	it('retains loaded host pages and discloses partial scope when a later page fails', async () => {
		const page1 = Array.from({ length: 100 }, (_, index) => ({
			node_id: `node-${index + 1}`,
			name: `hv-${index + 1}`,
			state: 'TenantReady',
			health: 'healthy'
		}));
		vi.mocked(listNodes).mockImplementation(async (req) => {
			if (req.page === 1) {
				return {
					items: page1,
					page: { page: 1, page_size: 100, total_items: 101 }
				} as any;
			}
			throw new Error('network down');
		});
		vi.mocked(listVms).mockResolvedValue({
			items: [],
			page: { page: 1, page_size: 100, total_items: 0 }
		} as any);
		const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});

		await expect(liveState.fetchInventory()).rejects.toThrow(/Host inventory page 2 failed/);

		expect(liveState.nodes).toHaveLength(100);
		expect(liveState.inventoryLoaded).toBe(true);
		expect(liveState.inventoryError).toContain('Host inventory page 2 failed: network down');
		expect(liveState.nodeInventoryScope).toMatchObject({
			loaded: 100,
			total: 101,
			complete: false
		});
		expect(liveState.nodeInventoryScope.error).toContain('Host inventory page 2 failed');
		expect(liveState.hasStaleData).toBe(true);
		consoleError.mockRestore();
	});

	it('discards in-flight host pagination after resetInventory', async () => {
		let resolvePage2!: (value: any) => void;
		const calls: number[] = [];
		const page1 = Array.from({ length: 100 }, (_, index) => ({
			node_id: `node-${index + 1}`,
			name: `hv-${index + 1}`,
			state: 'TenantReady',
			health: 'healthy'
		}));
		vi.mocked(listNodes).mockImplementation((req) => {
			calls.push(req.page);
			if (req.page === 1) {
				return Promise.resolve({
					items: page1,
					page: { page: 1, page_size: 100, total_items: 101 }
				} as any);
			}
			return new Promise((resolve) => {
				resolvePage2 = resolve;
			}) as any;
		});
		vi.mocked(listVms).mockResolvedValue({
			items: [],
			page: { page: 1, page_size: 100, total_items: 0 }
		} as any);

		const pending = liveState.fetchInventory();
		await vi.waitFor(() => expect(calls).toEqual([1, 2]));
		liveState.resetInventory();
		resolvePage2({
			items: [{ node_id: 'node-101', name: 'hv-101', state: 'TenantReady' }],
			page: { page: 2, page_size: 100, total_items: 101 }
		});
		await pending;

		expect(liveState.nodes).toEqual([]);
		expect(liveState.inventoryLoaded).toBe(false);
		expect(liveState.inventoryError).toBeNull();
		expect(liveState.inventoryLastSuccessAt).toBeNull();
		expect(liveState.nodeInventoryScope).toEqual({
			loaded: 0,
			total: null,
			complete: true,
			error: null
		});
	});

	it('coalesces poll ticks while a slow multi-page inventory crawl is in flight', async () => {
		vi.useFakeTimers();
		try {
			const page1 = Array.from({ length: 100 }, (_, index) => ({
				node_id: `node-${index + 1}`,
				name: `hv-${index + 1}`,
				state: 'TenantReady',
				health: 'healthy'
			}));
			let resolvePage2!: (value: any) => void;
			const pageRequests: number[] = [];
			vi.mocked(listNodes).mockImplementation((req) => {
				pageRequests.push(req.page);
				if (req.page === 1) {
					return Promise.resolve({
						items: page1,
						page: { page: 1, page_size: 100, total_items: 101 }
					} as any);
				}
				return new Promise((resolve) => {
					resolvePage2 = resolve;
				}) as any;
			});
			vi.mocked(listVms).mockResolvedValue({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);

			const fetchSpy = vi.spyOn(liveState, 'fetchInventory');
			liveState.startInventoryPolling(10_000);
			await vi.advanceTimersByTimeAsync(10_000);
			expect(fetchSpy).toHaveBeenCalledTimes(1);
			expect(pageRequests).toEqual([1, 2]);
			const crawl = fetchSpy.mock.results[0].value as Promise<void>;
			expect(liveState.inventoryUpdating).toBe(true);

			// Three poll intervals elapse while page 2 is still pending. No tick
			// may start a second overlapping crawl.
			await vi.advanceTimersByTimeAsync(30_000);
			expect(fetchSpy).toHaveBeenCalledTimes(1);
			expect(pageRequests).toEqual([1, 2]);

			resolvePage2({
				items: [{ node_id: 'node-101', name: 'hv-101', state: 'TenantReady' }],
				page: { page: 2, page_size: 100, total_items: 101 }
			});
			await crawl;
			expect(liveState.inventoryLoaded).toBe(true);
			expect(liveState.nodes).toHaveLength(101);
			expect(liveState.inventoryUpdating).toBe(false);

			// The next tick after settlement starts a fresh acquisition.
			await vi.advanceTimersByTimeAsync(10_000);
			expect(fetchSpy).toHaveBeenCalledTimes(2);
			expect(pageRequests.slice(0, 4)).toEqual([1, 2, 1, 2]);
			liveState.stopInventoryPolling();
			resolvePage2({
				items: [{ node_id: 'node-101', name: 'hv-101', state: 'TenantReady' }],
				page: { page: 2, page_size: 100, total_items: 101 }
			});
			await (fetchSpy.mock.results[1].value as Promise<void>);
			fetchSpy.mockRestore();
		} finally {
			vi.useRealTimers();
		}
	});

	it('lets a manual refresh supersede an in-flight crawl and ignores stale out-of-order results', async () => {
		let resolveOldNodes!: (value: any) => void;
		let resolveOldVms!: (value: any) => void;
		let nodeCalls = 0;
		let vmCalls = 0;
		vi.mocked(listNodes).mockImplementation(() => {
			nodeCalls += 1;
			if (nodeCalls === 1) {
				return new Promise((resolve) => {
					resolveOldNodes = resolve;
				}) as any;
			}
			return Promise.resolve({
				items: [{ node_id: 'new-node', name: 'new-host', state: 'TenantReady', health: 'healthy' }],
				page: { page: 1, page_size: 100, total_items: 1 }
			} as any);
		});
		vi.mocked(listVms).mockImplementation(() => {
			vmCalls += 1;
			if (vmCalls === 1) {
				return new Promise((resolve) => {
					resolveOldVms = resolve;
				}) as any;
			}
			return Promise.resolve({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);
		});
		(refreshAll as ReturnType<typeof vi.fn>).mockResolvedValue(undefined);

		const oldCrawl = liveState.fetchInventory();
		expect(nodeCalls).toBe(1);
		expect(vmCalls).toBe(1);

		const manualRefresh = liveState.refreshNow();
		expect(nodeCalls).toBe(2);
		expect(vmCalls).toBe(2);
		await manualRefresh;
		expect(liveState.nodes.map((node) => node.id)).toEqual(['new-node']);
		expect(liveState.inventoryLoaded).toBe(true);
		expect(liveState.inventoryUpdating).toBe(false);

		// The older crawl settles late; it must not overwrite the newer manual acquisition.
		resolveOldNodes({
			items: [{ node_id: 'old-node', name: 'old-host', state: 'ready' }],
			page: { page: 1, page_size: 100, total_items: 1 }
		});
		resolveOldVms({
			items: [],
			page: { page: 1, page_size: 100, total_items: 0 }
		});
		await oldCrawl;
		expect(liveState.nodes.map((node) => node.id)).toEqual(['new-node']);
		expect(liveState.inventoryError).toBeNull();
		expect(liveState.inventoryUpdating).toBe(false);
	});

	it('coalesces default fetchInventory callers onto the same in-flight acquisition', async () => {
		let resolveNodes!: (value: any) => void;
		let resolveVms!: (value: any) => void;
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
		const first = liveState.fetchInventory();
		const second = liveState.fetchInventory();
		expect(second).toBe(first);
		expect(listNodes).toHaveBeenCalledTimes(1);
		expect(listVms).toHaveBeenCalledTimes(1);
		resolveNodes({
			items: [{ node_id: 'node-1', name: 'hv-01', state: 'TenantReady', health: 'healthy' }],
			page: { page: 1, page_size: 100, total_items: 1 }
		});
		resolveVms({
			items: [],
			page: { page: 1, page_size: 100, total_items: 0 }
		});
		await Promise.all([first, second]);
		expect(liveState.nodes.map((node) => node.id)).toEqual(['node-1']);
	});

	it('stops polling and discards a slow inventory crawl after auth expiry', async () => {
		vi.useFakeTimers();
		try {
			let resolveNodes!: (value: any) => void;
			let resolveVms!: (value: any) => void;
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
			liveState.startInventoryPolling(10_000);
			const pending = liveState.fetchInventory();
			expect(listNodes).toHaveBeenCalledTimes(1);
			liveState.markAuthExpired();
			expect(liveState.authExpired).toBe(true);

			await vi.advanceTimersByTimeAsync(30_000);
			expect(listNodes).toHaveBeenCalledTimes(1);
			expect(listVms).toHaveBeenCalledTimes(1);

			resolveNodes({
				items: [{ node_id: 'old-node', name: 'old-host', state: 'ready' }],
				page: { page: 1, page_size: 100, total_items: 1 }
			});
			resolveVms({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			});
			await pending;
			expect(liveState.nodes).toEqual([]);
			expect(liveState.vms).toEqual([]);
			expect(liveState.inventoryLoaded).toBe(false);
			expect(liveState.inventoryError).toBeNull();
			expect(liveState.inventoryUpdating).toBe(false);
			expect(liveState.inventoryLoading).toBe(false);
		} finally {
			vi.useRealTimers();
		}
	});

	it('stops host pagination when a later page reports auth expiry', async () => {
		const page1 = Array.from({ length: 100 }, (_, index) => ({
			node_id: `node-${index + 1}`,
			name: `hv-${index + 1}`,
			state: 'TenantReady',
			health: 'healthy'
		}));
		vi.mocked(listNodes).mockImplementation(async (req) => {
			if (req.page === 1) {
				return {
					items: page1,
					page: { page: 1, page_size: 100, total_items: 101 }
				} as any;
			}
			throw Object.assign(new Error('unauthorized'), { status: 401 });
		});
		vi.mocked(listVms).mockResolvedValue({
			items: [],
			page: { page: 1, page_size: 100, total_items: 0 }
		} as any);
		const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});

		await expect(liveState.fetchInventory()).rejects.toThrow('unauthorized');

		expect(liveState.authExpired).toBe(true);
		expect(liveState.nodes).toEqual([]);
		expect(liveState.inventoryLoaded).toBe(false);
		expect(liveState.nodeInventoryScope.complete).toBe(true);
		consoleError.mockRestore();
	});

	it('preserves prior inventory and propagates refresh failure truthfully', async () => {
		vi.mocked(listNodes).mockResolvedValue({
			items: [],
			page: { page: 1, page_size: 100, total_items: 0 }
		} as any);
		vi.mocked(listVms).mockResolvedValue({
			items: [
				{
					vm_id: 'vm-1',
					name: 'web',
					node_id: 'n-1',
					power_state: 'Running',
					desired_power_state: 'Running',
					observed_power_state: 'Running',
					health: 'healthy'
				}
			],
			page: { page: 1, page_size: 100, total_items: 1 },
			filters: { applied: {} }
		} as any);
		await liveState.fetchInventory();
		expect(liveState.vms).toHaveLength(1);
		vi.mocked(listVms).mockRejectedValue(new Error('inventory down'));

		await expect(liveState.fetchInventory()).rejects.toThrow('inventory down');
		expect(liveState.vms).toHaveLength(1);
		expect(liveState.vms[0].id).toBe('vm-1');
	});

	it('returns stale data on fetch error if cache exists', async () => {
		vi.useFakeTimers();
		const fetcher = vi.fn().mockResolvedValueOnce({ data: 'fresh' }).mockRejectedValueOnce(new Error('network'));
		const r1 = await liveState.cachedFetch('key', fetcher);
		expect(r1).toEqual({ data: 'fresh' });

		// Advance time beyond TTL
		vi.advanceTimersByTime(31_000);

		const r2 = await liveState.cachedFetch('key', fetcher);
		expect(r2).toEqual({ data: 'fresh' });
		vi.useRealTimers();
	});

	it('invalidates expected resource patterns for node, volume and network-policy terminal tasks', () => {
		operationOutcomes.clear();
		toast.clear();
		const refreshSpy = vi
			.spyOn(liveState, 'invalidateAndRefresh')
			.mockResolvedValue(undefined);
		const handle = (liveState as any).handleTaskCompleted.bind(liveState);

		handle({
			task_id: 'op-drain',
			status: 'Succeeded',
			summary: 'DrainNode',
			resource_kind: 'node',
			resource_id: 'node-1',
			event_unix_ms: 1
		});
		handle({
			task_id: 'op-attach',
			status: 'Succeeded',
			summary: 'AttachVolume',
			resource_kind: 'volume',
			resource_id: 'vol-1',
			event_unix_ms: 2
		});
		handle({
			task_id: 'op-policy',
			status: 'Failed',
			summary: 'UpdateNetworkPolicy',
			resource_kind: 'network',
			resource_id: 'net-1',
			event_unix_ms: 3,
			error_code: 'POLICY_FAILED',
			error_message: 'rule apply failed'
		});
		handle({
			task_id: 'op-kind-fallback',
			status: 'Succeeded',
			summary: 'FutureNodeOperation',
			resource_kind: 'Node',
			resource_id: 'node-2',
			event_unix_ms: 4
		});

		expect(refreshSpy).toHaveBeenCalledWith(
			expect.objectContaining({ patterns: ['nodes:'], detailId: 'node-1' })
		);
		expect(refreshSpy).toHaveBeenCalledWith(
			expect.objectContaining({ patterns: ['volumes:'], detailId: 'vol-1' })
		);
		expect(refreshSpy).toHaveBeenCalledWith(
			expect.objectContaining({ patterns: ['networks:'], detailId: 'net-1' })
		);
		expect(refreshSpy).toHaveBeenCalledWith(
			expect.objectContaining({ patterns: ['nodes:'], detailId: 'node-2' })
		);
		expect(refreshSpy).toHaveBeenCalledTimes(4);
		toast.clear();
	});

	it('resetInventory clears the account-scoped API cache', async () => {
		const oldFetcher = vi.fn().mockResolvedValue({ items: ['old-account'] });
		await liveState.cachedFetch('vms:list', oldFetcher);
		expect(oldFetcher).toHaveBeenCalledTimes(1);

		liveState.resetInventory();

		const newFetcher = vi.fn().mockResolvedValue({ items: ['new-account'] });
		const next = await liveState.cachedFetch('vms:list', newFetcher);
		expect(oldFetcher).toHaveBeenCalledTimes(1);
		expect(newFetcher).toHaveBeenCalledTimes(1);
		expect(next).toEqual({ items: ['new-account'] });
	});

	it('resetInventory clears freshness metadata and ignores old in-flight updating state', async () => {
		vi.useFakeTimers();
		try {
			vi.setSystemTime(10_000_000);
			vi.mocked(listNodes).mockResolvedValueOnce({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);
			vi.mocked(listVms).mockResolvedValueOnce({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);
			await liveState.fetchInventory();
			expect(liveState.inventoryLastSuccessAt).toBe(10_000_000);
			expect(liveState.inventoryLastAttemptAt).toBe(10_000_000);

			let resolveOldNodes!: (value: any) => void;
			let resolveOldVms!: (value: any) => void;
			vi.mocked(listNodes).mockReturnValueOnce(
				new Promise((resolve) => {
					resolveOldNodes = resolve;
				}) as any
			);
			vi.mocked(listVms).mockReturnValueOnce(
				new Promise((resolve) => {
					resolveOldVms = resolve;
				}) as any
			);
			const oldPending = liveState.fetchInventory();
			expect(liveState.inventoryUpdating).toBe(true);

			liveState.resetInventory();
			expect(liveState.inventoryLastSuccessAt).toBeNull();
			expect(liveState.inventoryLastAttemptAt).toBeNull();
			expect(liveState.inventoryUpdating).toBe(false);
			expect(liveState.inventoryLoaded).toBe(false);
			expect(liveState.inventoryError).toBeNull();

			let resolveNewNodes!: (value: any) => void;
			let resolveNewVms!: (value: any) => void;
			vi.mocked(listNodes).mockReturnValueOnce(
				new Promise((resolve) => {
					resolveNewNodes = resolve;
				}) as any
			);
			vi.mocked(listVms).mockReturnValueOnce(
				new Promise((resolve) => {
					resolveNewVms = resolve;
				}) as any
			);
			vi.setSystemTime(10_005_000);
			const newPending = liveState.fetchInventory();
			expect(liveState.inventoryUpdating).toBe(true);
			expect(liveState.inventoryLastAttemptAt).toBe(10_005_000);

			// The old generation settling must not write data or clear the new
			// session's in-flight indicator.
			resolveOldNodes({
				items: [{ node_id: 'old-node', name: 'old-host', state: 'ready' }],
				page: { page: 1, page_size: 100, total_items: 1 }
			});
			resolveOldVms({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			});
			await oldPending;
			expect(liveState.nodes).toEqual([]);
			expect(liveState.inventoryLastSuccessAt).toBeNull();
			expect(liveState.inventoryUpdating).toBe(true);

			resolveNewNodes({
				items: [{ node_id: 'new-node', name: 'new-host', state: 'TenantReady', health: 'healthy' }],
				page: { page: 1, page_size: 100, total_items: 1 }
			});
			resolveNewVms({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			});
			await newPending;
			expect(liveState.nodes.map((node) => node.id)).toEqual(['new-node']);
			expect(liveState.inventoryLastSuccessAt).toBe(10_005_000);
			expect(liveState.inventoryUpdating).toBe(false);
		} finally {
			vi.useRealTimers();
		}
	});

	it('does not mark a first new-session inventory failure stale after resetInventory', async () => {
		vi.useFakeTimers();
		const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
		try {
			vi.setSystemTime(10_100_000);
			vi.mocked(listNodes).mockResolvedValueOnce({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);
			vi.mocked(listVms).mockResolvedValueOnce({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);
			await liveState.fetchInventory();
			expect(liveState.inventoryLastSuccessAt).toBe(10_100_000);

			liveState.resetInventory();
			vi.setSystemTime(10_105_000);
			vi.mocked(listNodes).mockRejectedValueOnce(new Error('new session offline'));
			vi.mocked(listVms).mockResolvedValueOnce({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);
			await expect(liveState.fetchInventory()).rejects.toThrow('new session offline');
			expect(liveState.inventoryLastSuccessAt).toBeNull();
			expect(liveState.inventoryLastAttemptAt).toBe(10_105_000);
			expect(liveState.inventoryError).toBe('new session offline');
			expect(liveState.hasStaleData).toBe(false);
			expect(liveState.lastSuccessfulFetchAt).toBeNull();
		} finally {
			consoleError.mockRestore();
			vi.useRealTimers();
		}
	});

	it('ignores an in-flight fetchInventory that resolves after resetInventory', async () => {
		let resolveNodes!: (value: any) => void;
		let resolveVms!: (value: any) => void;
		vi.mocked(listNodes).mockReturnValue(
			new Promise((resolve) => {
				resolveNodes = resolve;
			})
		);
		vi.mocked(listVms).mockReturnValue(
			new Promise((resolve) => {
				resolveVms = resolve;
			})
		);

		const pending = liveState.fetchInventory();
		liveState.resetInventory();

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
		await pending;

		expect(liveState.nodes).toEqual([]);
		expect(liveState.vms).toEqual([]);
		expect(liveState.inventoryLoaded).toBe(false);
		expect(liveState.inventoryError).toBeNull();
		expect(liveState.inventoryLoading).toBe(false);
	});

	it('ignores an in-flight fetchInventory failure after resetInventory', async () => {
		let rejectNodes!: (reason?: unknown) => void;
		let rejectVms!: (reason?: unknown) => void;
		vi.mocked(listNodes).mockReturnValue(
			new Promise((_resolve, reject) => {
				rejectNodes = reject;
			})
		);
		vi.mocked(listVms).mockReturnValue(
			new Promise((_resolve, reject) => {
				rejectVms = reject;
			})
		);
		const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});

		const pending = liveState.fetchInventory();
		liveState.resetInventory();
		rejectNodes(new Error('old session failed'));
		rejectVms(new Error('old session failed'));
		await pending;

		expect(liveState.inventoryError).toBeNull();
		expect(liveState.inventoryLoaded).toBe(false);
		expect(liveState.inventoryLoading).toBe(false);
		consoleError.mockRestore();
	});

	it('rejects an in-flight cachedFetch result after clearCache without leaking old data', async () => {
		let resolveFetcher!: (value: any) => void;
		const oldFetcher = vi.fn().mockReturnValue(
			new Promise((resolve) => {
				resolveFetcher = resolve;
			})
		);
		const pending = liveState.cachedFetch('nodes:list', oldFetcher);
		liveState.clearCache();
		resolveFetcher({ items: ['old-account'] });
		await expect(pending).rejects.toThrow(/session changed/i);

		const newFetcher = vi.fn().mockResolvedValue({ items: ['new-account'] });
		expect(await liveState.cachedFetch('nodes:list', newFetcher)).toEqual({
			items: ['new-account']
		});
		expect(newFetcher).toHaveBeenCalledTimes(1);
	});

	it('does not fall back to a pre-reset cache entry when the refresh fails', async () => {
		vi.useFakeTimers();
		try {
			const oldFetcher = vi.fn().mockResolvedValue({ items: ['old-account'] });
			await liveState.cachedFetch('key', oldFetcher);
			vi.advanceTimersByTime(31_000);

			let rejectFetcher!: (reason?: unknown) => void;
			const staleFetcher = vi.fn().mockReturnValue(
				new Promise((_resolve, reject) => {
					rejectFetcher = reject;
				})
			);
			const pending = liveState.cachedFetch('key', staleFetcher);
			liveState.clearCache();
			rejectFetcher(new Error('network'));
			await expect(pending).rejects.toMatchObject({
				name: 'StaleSessionError',
				code: 'STALE_SESSION'
			});
			expect(liveState.cacheStates['key']).toBeUndefined();
		} finally {
			vi.useRealTimers();
		}
	});

	describe('invalidateAndRefresh', () => {
		beforeEach(() => {
			// refreshAll is the imported reference to the mocked $app/navigation export.
			(refreshAll as ReturnType<typeof vi.fn>).mockClear();
			(refreshAll as ReturnType<typeof vi.fn>).mockResolvedValue(undefined);
		});

		it('invalidates each pattern via invalidateCachePattern', async () => {
			const patternSpy = vi
				.spyOn(liveState, 'invalidateCachePattern');
			vi.spyOn(liveState, 'fetchInventory').mockResolvedValue(undefined);

			await liveState.invalidateAndRefresh({ patterns: ['vms:', 'nodes:'] });

			expect(patternSpy).toHaveBeenCalledWith('vms:');
			expect(patternSpy).toHaveBeenCalledWith('nodes:');
			expect(patternSpy).toHaveBeenCalledTimes(2);
		});

		it('invalidates the per-resource cache key when detailId is provided alongside patterns', async () => {
			vi.spyOn(liveState, 'fetchInventory').mockResolvedValue(undefined);

			// Pre-populate the per-resource cache entry that the detail view would read.
			const detailFetcher = vi.fn().mockResolvedValue({ id: 'abc-123', name: 'web-1' });
			await liveState.cachedFetch('vms:abc-123', detailFetcher);
			expect(detailFetcher).toHaveBeenCalledTimes(1);

			await liveState.invalidateAndRefresh({
				patterns: ['vms:'],
				detailId: 'abc-123'
			});

			// After invalidation, the next read must re-fetch — the per-resource
			// key was dropped, not just the list-level pattern entries.
			await liveState.cachedFetch('vms:abc-123', detailFetcher);
			expect(detailFetcher).toHaveBeenCalledTimes(2);
		});

		it('calls fetchInventory when sidebar is true', async () => {
			const inventorySpy = vi
				.spyOn(liveState, 'fetchInventory')
				.mockResolvedValue(undefined);

			await liveState.invalidateAndRefresh({ sidebar: true });

			expect(inventorySpy).toHaveBeenCalledTimes(1);
		});

		it('does not call fetchInventory when sidebar is false (or omitted)', async () => {
			const inventorySpy = vi
				.spyOn(liveState, 'fetchInventory')
				.mockResolvedValue(undefined);

			await liveState.invalidateAndRefresh({ sidebar: false });
			await liveState.invalidateAndRefresh({});

			expect(inventorySpy).not.toHaveBeenCalled();
		});

		it('always calls refreshAll() from $app/navigation', async () => {
			vi.spyOn(liveState, 'fetchInventory').mockResolvedValue(undefined);

			await liveState.invalidateAndRefresh({ patterns: ['vms:'] });

			expect(refreshAll).toHaveBeenCalledTimes(1);
		});

		it('runs invalidation immediately and again after delayMs when delayMs > 0', async () => {
			vi.useFakeTimers();
			try {
				const patternSpy = vi.spyOn(liveState, 'invalidateCachePattern');
				vi.spyOn(liveState, 'fetchInventory').mockResolvedValue(undefined);

				await liveState.invalidateAndRefresh({
					patterns: ['vms:'],
					delayMs: 500
				});

				// Immediate pass: one call.
				expect(patternSpy).toHaveBeenCalledTimes(1);

				// Before the delay elapses, no further calls.
				vi.advanceTimersByTime(499);
				expect(patternSpy).toHaveBeenCalledTimes(1);

				// After the delay elapses, the deferred pass runs.
				vi.advanceTimersByTime(1);
				expect(patternSpy).toHaveBeenCalledTimes(2);
				expect(patternSpy).toHaveBeenLastCalledWith('vms:');
			} finally {
				vi.useRealTimers();
			}
		});

		it('clears prior refresh failures after invalidateAndRefresh succeeds', async () => {
			operationOutcomes.clear();
			toast.clear();
			operationOutcomes.recordRefreshUnknown(
				{ action: 'CreateVm', targetLabel: 'web-1' },
				null,
				'inventory 503',
				'request:refresh-recover'
			);
			expect(operationOutcomes.byKey('request:refresh-recover')?.refreshError).toBe('inventory 503');
			vi.spyOn(liveState, 'fetchInventory').mockResolvedValue(undefined);

			await liveState.invalidateAndRefresh({ patterns: ['vms:'] });

			// An unbacked refresh placeholder is discarded once the covering
			// refresh succeeds instead of lingering without a refresh error.
			expect(operationOutcomes.byKey('request:refresh-recover')).toBeUndefined();
		});

		it('propagates fetchInventory failure from invalidateAndRefresh so callers can report refresh-unknown', async () => {
			vi.spyOn(liveState, 'fetchInventory').mockRejectedValue(new Error('sidebar refresh failed'));

			await expect(
				liveState.invalidateAndRefresh({ patterns: ['vms:'], sidebar: true })
			).rejects.toThrow('sidebar refresh failed');
		});

		it('propagates a 401 inventory refresh instead of completing refresh success', async () => {
			const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
			try {
				liveState.inventoryLoaded = true;
				vi.mocked(listNodes).mockRejectedValueOnce(
					Object.assign(new Error('unauthorized'), { status: 401 })
				);
				vi.mocked(listVms).mockResolvedValueOnce({
					items: [],
					page: { page: 1, page_size: 100, total_items: 0 }
				} as any);

				await expect(
					liveState.invalidateAndRefresh({ patterns: ['vms:'], sidebar: true })
				).rejects.toMatchObject({ status: 401 });
				expect(liveState.authExpired).toBe(true);
				expect(liveState.inventoryError).toBeNull();
				expect(liveState.hasStaleData).toBe(false);
				expect(refreshAll).not.toHaveBeenCalled();
			} finally {
				consoleError.mockRestore();
			}
		});

		it('is a no-op under SSR (browser=false)', async () => {
			// Re-import the module with $app/env.browser stubbed to false
			// to exercise the SSR guard at the top of invalidateAndRefresh.
			vi.resetModules();
			vi.doMock('$app/env', () => ({ browser: false }));
			vi.doMock('$app/env/public', () => ({ PUBLIC_CHV_API_BASE_URL: '' }));
			const navMock = { refreshAll: vi.fn() };
			vi.doMock('$app/navigation', () => navMock);

			try {
				const mod = await import('./live-state.svelte');
				const ssrLiveState = mod.liveState;

				const patternSpy = vi.spyOn(ssrLiveState, 'invalidateCachePattern');
				const inventorySpy = vi.spyOn(ssrLiveState, 'fetchInventory');

				await ssrLiveState.invalidateAndRefresh({
					patterns: ['vms:'],
					sidebar: true,
					detailId: 'abc-123',
					delayMs: 100
				});

				expect(patternSpy).not.toHaveBeenCalled();
				expect(inventorySpy).not.toHaveBeenCalled();
				expect(navMock.refreshAll).not.toHaveBeenCalled();
			} finally {
				vi.doUnmock('$app/env');
				vi.doUnmock('$app/navigation');
				vi.doUnmock('$app/env/public');
				vi.resetModules();
			}
		});
		it('ignores a task-completion refresh result after session clear', async () => {
			operationOutcomes.clear();
			toast.clear();
			const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
			vi.spyOn(console, 'error').mockImplementation(() => {});
			let rejectRefresh!: (error: unknown) => void;
			vi.spyOn(liveState, 'invalidateAndRefresh').mockImplementation(
				() => new Promise((_, reject) => { rejectRefresh = reject; }) as never
			);
			const handle = (liveState as unknown as {
				handleTaskCompleted: (task: Record<string, unknown>) => void;
			}).handleTaskCompleted.bind(liveState);
			handle({
				task_id: 'op-clear-race',
				status: 'Failed',
				summary: 'CreateVm',
				resource_kind: 'vm',
				resource_id: 'vm-1',
				event_unix_ms: 1,
				error_code: 'AGENT_REJECTED',
				error_message: 'boom'
			});
			expect(operationOutcomes.byOperationId('op-clear-race')).toBeTruthy();
			operationOutcomes.clear();
			errorSpy.mockClear();
			rejectRefresh(new Error('refresh failed'));
			await Promise.resolve();
			await Promise.resolve();
			expect(operationOutcomes.entries).toEqual([]);
			expect(errorSpy).not.toHaveBeenCalled();
		});

		it('ignores immediate refresh completion after session clear during sidebar fetch', async () => {
			operationOutcomes.clear();
			toast.clear();
			const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
			let resolveInventory!: () => void;
			vi.spyOn(liveState, 'fetchInventory').mockImplementation(
				() => new Promise<void>((resolve) => { resolveInventory = resolve; })
			);
			const refreshMock = refreshAll as ReturnType<typeof vi.fn>;
			refreshMock.mockClear().mockResolvedValue(undefined);
			const pending = liveState.invalidateAndRefresh({ patterns: ['vms:'], sidebar: true });
			operationOutcomes.clear();
			operationOutcomes.recordRefreshUnknown(
				{ action: 'CreateVm', targetLabel: 'web-1' },
				null,
				'new failure',
				'request:new',
				undefined,
				{ patterns: ['vms:'], sidebar: true }
			);
			errorSpy.mockClear();
			resolveInventory();
			await pending;
			expect(refreshMock).not.toHaveBeenCalled();
			expect(operationOutcomes.byKey('request:new')?.refreshError).toBe('new failure');
			expect(errorSpy).not.toHaveBeenCalled();
		});

		it('skips a deferred refresh that fires after session clear and leaves new state intact', async () => {
			vi.useFakeTimers();
			try {
				operationOutcomes.clear();
				toast.clear();
				const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
				const refreshMock = refreshAll as ReturnType<typeof vi.fn>;
				refreshMock.mockClear().mockResolvedValue(undefined);
				await liveState.invalidateAndRefresh({
					patterns: ['vms:'],
					sidebar: false,
					delayMs: 500
				});
				expect(refreshMock).toHaveBeenCalledTimes(1);

				operationOutcomes.clear();
				operationOutcomes.recordRefreshUnknown(
					{ action: 'CreateVm', targetLabel: 'web-1' },
					null,
					'new failure',
					'request:new',
					undefined,
					{ patterns: ['vms:'], sidebar: false }
				);
				errorSpy.mockClear();
				await vi.advanceTimersByTimeAsync(500);
				expect(refreshMock).toHaveBeenCalledTimes(1);
				expect(operationOutcomes.byKey('request:new')?.refreshError).toBe('new failure');
				expect(errorSpy).not.toHaveBeenCalled();
			} finally {
				vi.useRealTimers();
			}
		});

		it('ignores deferred refresh success or failure completing after session clear', async () => {
			vi.useFakeTimers();
			try {
				operationOutcomes.clear();
				toast.clear();
				const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
				const refreshMock = refreshAll as ReturnType<typeof vi.fn>;

				let resolveDeferred!: () => void;
				refreshMock
					.mockReset()
					.mockResolvedValueOnce(undefined)
					.mockImplementationOnce(
						() => new Promise<void>((resolve) => { resolveDeferred = resolve; })
					);
				await liveState.invalidateAndRefresh({
					patterns: ['vms:'],
					sidebar: false,
					delayMs: 500
				});
				await vi.advanceTimersByTimeAsync(500);
				expect(refreshMock).toHaveBeenCalledTimes(2);
				operationOutcomes.clear();
				operationOutcomes.recordRefreshUnknown(
					{ action: 'CreateVm', targetLabel: 'web-1' },
					null,
					'new failure',
					'request:new-success',
					undefined,
					{ patterns: ['vms:'], sidebar: false }
				);
				errorSpy.mockClear();
				resolveDeferred();
				await Promise.resolve();
				await Promise.resolve();
				expect(operationOutcomes.byKey('request:new-success')?.refreshError).toBe('new failure');
				expect(errorSpy).not.toHaveBeenCalled();

				let rejectDeferred!: (error: unknown) => void;
				refreshMock
					.mockReset()
					.mockResolvedValueOnce(undefined)
					.mockImplementationOnce(
						() => new Promise<void>((_, reject) => { rejectDeferred = reject; })
					);
				await liveState.invalidateAndRefresh({
					patterns: ['vms:'],
					sidebar: false,
					delayMs: 500
				});
				await vi.advanceTimersByTimeAsync(500);
				expect(refreshMock).toHaveBeenCalledTimes(2);
				operationOutcomes.clear();
				operationOutcomes.recordRefreshUnknown(
					{ action: 'CreateVm', targetLabel: 'web-1' },
					null,
					'new failure',
					'request:new-failure',
					undefined,
					{ patterns: ['vms:'], sidebar: false }
				);
				errorSpy.mockClear();
				rejectDeferred(new Error('deferred failed'));
				await Promise.resolve();
				await Promise.resolve();
				expect(operationOutcomes.byKey('request:new-failure')?.refreshError).toBe('new failure');
				expect(errorSpy).not.toHaveBeenCalled();
			} finally {
				vi.useRealTimers();
			}
		});

	});
	it('tracks acquisition time separately and retains aged inventory across repeated failures then recovers', async () => {
		vi.useFakeTimers();
		try {
			vi.setSystemTime(2_000_000);
			vi.mocked(listNodes).mockResolvedValueOnce({
				items: [
					{
						node_id: 'node-1',
						name: 'hv-01',
						state: 'Unknown',
						health: 'unknown',
						placement: {
							schedulable: false,
							derived_health: 'unknown',
							evidence_age_seconds: null,
							inventory_age_seconds: null,
							cpu_threads: 0,
							memory_bytes: 0,
							cpu_committed: 0,
							memory_committed: 0,
							cpu_free: 0,
							memory_free: 0,
							storage_classes: [],
							network_capabilities: [],
							labels: {}
						}
					}
				],
				page: { page: 1, page_size: 100, total_items: 1 }
			} as any);
			vi.mocked(listVms).mockResolvedValueOnce({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);
			await liveState.fetchInventory();
			expect(liveState.nodes[0].status).toBe('unknown');
			expect(liveState.nodes[0].observation_age_seconds).toBeNull();
			expect(liveState.nodes[0].metadata_received_at_ms).toBe(2_000_000);
			expect(liveState.inventoryLastSuccessAt).toBe(2_000_000);
			expect(liveState.inventoryUpdating).toBe(false);

			const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
			vi.setSystemTime(2_060_000);
			vi.mocked(listNodes).mockRejectedValueOnce(new Error('still offline'));
			vi.mocked(listVms).mockRejectedValueOnce(new Error('still offline'));
			await expect(liveState.fetchInventory()).rejects.toThrow('still offline');
			expect(liveState.nodes).toHaveLength(1);
			expect(liveState.inventoryLastSuccessAt).toBe(2_000_000);
			expect(liveState.inventoryLastAttemptAt).toBe(2_060_000);
			expect(liveState.hasStaleData).toBe(true);

			vi.setSystemTime(2_100_000);
			vi.mocked(listNodes).mockRejectedValueOnce(new Error('offline again'));
			vi.mocked(listVms).mockRejectedValueOnce(new Error('offline again'));
			await expect(liveState.fetchInventory()).rejects.toThrow('offline again');
			expect(liveState.nodes).toHaveLength(1);
			expect(liveState.inventoryLastSuccessAt).toBe(2_000_000);

			vi.mocked(listNodes).mockResolvedValueOnce({
				items: [
					{
						node_id: 'node-1',
						name: 'hv-01',
						state: 'TenantReady',
						health: 'healthy',
						placement: {
							schedulable: true,
							derived_health: 'healthy',
							evidence_age_seconds: 5,
							inventory_age_seconds: 20,
							cpu_threads: 16,
							memory_bytes: 1,
							cpu_committed: 0,
							memory_committed: 0,
							cpu_free: 16,
							memory_free: 1,
							storage_classes: [],
							network_capabilities: [],
							labels: {}
						}
					}
				],
				page: { page: 1, page_size: 100, total_items: 1 }
			} as any);
			vi.mocked(listVms).mockResolvedValueOnce({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);
			await liveState.fetchInventory();
			expect(liveState.nodes[0].status).toBe('online');
			expect(liveState.nodes[0].observation_age_seconds).toBe(5);
			expect(liveState.inventoryLastSuccessAt).toBe(2_100_000);
			expect(liveState.inventoryError).toBeNull();
			expect(liveState.hasStaleData).toBe(false);
			consoleError.mockRestore();
		} finally {
			vi.useRealTimers();
		}
	});

	it('records cached fallback freshness metadata and clears it on recovery', async () => {
		vi.useFakeTimers();
		try {
			vi.setSystemTime(3_000_000);
			const fetcher = vi
				.fn()
				.mockResolvedValueOnce({ data: 'fresh' })
				.mockRejectedValueOnce(new Error('network'));
			await liveState.cachedFetch('overview', fetcher);
			expect(liveState.cacheStates.overview).toMatchObject({
				lastSuccessAt: 3_000_000,
				stale: false,
				fallback: false
			});
			vi.setSystemTime(3_040_000);
			const stale = await liveState.cachedFetch('overview', fetcher);
			expect(stale).toEqual({ data: 'fresh' });
			expect(liveState.cacheStates.overview).toMatchObject({
				lastSuccessAt: 3_000_000,
				stale: true,
				fallback: true,
				failed: true,
				lastError: 'network'
			});
			expect(liveState.hasCacheFallback).toBe(true);
			expect(liveState.lastSuccessfulFetchAt).toBe(3_000_000);

			vi.setSystemTime(3_050_000);
			fetcher.mockResolvedValueOnce({ data: 'recovered' });
			await liveState.cachedFetch('overview', fetcher);
			expect(liveState.cacheStates.overview).toMatchObject({
				lastSuccessAt: 3_050_000,
				stale: false,
				fallback: false,
				failed: false,
				lastError: null
			});
			expect(liveState.hasCacheFallback).toBe(false);
		} finally {
			vi.useRealTimers();
		}
	});

	it('keeps cached fallback data during a failed manual refresh and recovers on retry', async () => {
		vi.useFakeTimers();
		try {
			vi.setSystemTime(4_000_000);
			const fetcher = vi
				.fn()
				.mockResolvedValueOnce({ nodes_total: 2 })
				.mockRejectedValueOnce(new Error('offline'))
				.mockResolvedValueOnce({ nodes_total: 3 });
			await liveState.cachedFetch('overview', fetcher);
			const fetchSpy = vi.spyOn(liveState, 'fetchInventory').mockResolvedValue(undefined);
			const nav = (refreshAll as ReturnType<typeof vi.fn>);
			let observedDuringRefresh: unknown = null;
			nav.mockImplementationOnce(async () => {
				observedDuringRefresh = await liveState.cachedFetch('overview', fetcher);
			});
			await liveState.refreshNow();
			expect(observedDuringRefresh).toEqual({ nodes_total: 2 });
			expect(liveState.cacheStates.overview.fallback).toBe(true);

			vi.setSystemTime(4_020_000);
			nav.mockImplementationOnce(async () => {
				observedDuringRefresh = await liveState.cachedFetch('overview', fetcher);
			});
			await liveState.refreshNow();
			expect(observedDuringRefresh).toEqual({ nodes_total: 3 });
			expect(liveState.cacheStates.overview.fallback).toBe(false);
			fetchSpy.mockRestore();
		} finally {
			vi.useRealTimers();
		}
	});

	it('starts only one inventory polling timer on repeated starts', async () => {
		vi.useFakeTimers();
		try {
			const fetchSpy = vi.spyOn(liveState, 'fetchInventory').mockResolvedValue(undefined);
			liveState.startInventoryPolling(10_000);
			liveState.startInventoryPolling(10_000);
			await vi.advanceTimersByTimeAsync(10_000);
			expect(fetchSpy).toHaveBeenCalledTimes(1);
			await vi.advanceTimersByTimeAsync(10_000);
			expect(fetchSpy).toHaveBeenCalledTimes(2);
			liveState.stopInventoryPolling();
			await vi.advanceTimersByTimeAsync(20_000);
			expect(fetchSpy).toHaveBeenCalledTimes(2);
			fetchSpy.mockRestore();
		} finally {
			vi.useRealTimers();
		}
	});

	it('stops polling and unauthorized updates on 401 auth expiry', async () => {
		vi.useFakeTimers();
		try {
			liveState.inventoryLoaded = true;
			liveState.nodes = [{ id: 'node-1', name: 'hv-01', status: 'online' } as any];
			vi.mocked(listNodes).mockClear();
			vi.mocked(listVms).mockClear();
			vi.mocked(listNodes).mockRejectedValueOnce(
				Object.assign(new Error('unauthorized'), { status: 401 })
			);
			vi.mocked(listVms).mockResolvedValueOnce({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);
			const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
			const stopSpy = vi.spyOn(liveState, 'stopInventoryPolling');

			await expect(liveState.fetchInventory()).rejects.toMatchObject({ status: 401 });
			expect(liveState.authExpired).toBe(true);
			expect(stopSpy).toHaveBeenCalled();
			expect(clearToken).toHaveBeenCalled();
			expect(liveState.inventoryError).toBeNull();
			expect(liveState.hasStaleData).toBe(false);
			expect(liveState.nodes).toHaveLength(1);

			const callsAfterFailure = vi.mocked(listNodes).mock.calls.length;
			liveState.startInventoryPolling(10_000);
			await vi.advanceTimersByTimeAsync(20_000);
			await liveState.fetchInventory();
			await liveState.refreshNow();
			expect(vi.mocked(listNodes).mock.calls.length).toBe(callsAfterFailure);
			consoleError.mockRestore();
		} finally {
			vi.useRealTimers();
		}
	});

	it('returns stale cache on failure but throws on 401 instead of serving protected data', async () => {
		vi.useFakeTimers();
		try {
			vi.setSystemTime(5_000_000);
			const fetcher = vi.fn().mockResolvedValueOnce({ secret: true });
			await liveState.cachedFetch('overview', fetcher);
			vi.setSystemTime(5_040_000);
			const authError = Object.assign(new Error('unauthorized'), { status: 401 });
			fetcher.mockRejectedValueOnce(authError);
			await expect(liveState.cachedFetch('overview', fetcher)).rejects.toThrow('unauthorized');
			expect(liveState.authExpired).toBe(true);
			expect(liveState.cacheStates.overview.fallback).toBe(false);
			expect(liveState.cacheStates.overview.failed).toBe(true);
		} finally {
			vi.useRealTimers();
		}
	});

	it('maps node health, placement and maintenance fail-closed', async () => {
		vi.mocked(listNodes).mockResolvedValueOnce({
			items: [
				{
					node_id: 'node-unreachable',
					name: 'hv-unreachable',
					state: 'TenantReady',
					health: 'healthy',
					maintenance: false,
					placement: {
						schedulable: true,
						derived_health: 'unreachable',
						evidence_age_seconds: 0,
						inventory_age_seconds: 0,
						cpu_threads: 8,
						memory_bytes: 1,
						cpu_committed: 0,
						memory_committed: 0,
						cpu_free: 8,
						memory_free: 1,
						storage_classes: [],
						network_capabilities: [],
						labels: {}
					}
				},
				{
					node_id: 'node-unknown',
					name: 'hv-unknown',
					state: 'TenantReady',
					health: 'unknown',
					maintenance: false
				},
				{
					node_id: 'node-maint',
					name: 'hv-maint',
					state: 'TenantReady',
					health: 'healthy',
					maintenance: true
				}
			],
			page: { page: 1, page_size: 100, total_items: 3 }
		} as any);
		vi.mocked(listVms).mockResolvedValueOnce({
			items: [],
			page: { page: 1, page_size: 100, total_items: 0 }
		} as any);

		await liveState.fetchInventory();

		expect(liveState.nodes.map((node) => node.status)).toEqual(['offline', 'unknown', 'maintenance']);
		expect(liveState.nodes[0].placement?.derived_health).toBe('unreachable');
		expect(liveState.nodes[2].maintenance).toBe(true);
	});

	it('rejects a fresh cache hit after auth expiry', async () => {
		const fetcher = vi.fn().mockResolvedValue({ secret: true });
		await liveState.cachedFetch('fresh-secret', fetcher);
		liveState.markAuthExpired();
		await expect(liveState.cachedFetch('fresh-secret', fetcher)).rejects.toThrow(/session expired/i);
		expect(fetcher).toHaveBeenCalledTimes(1);
	});

	it('rejects old-session success and failure settlements as stale without mutating cache state', async () => {
		vi.useFakeTimers();
		try {
			vi.setSystemTime(6_000_000);
			const initial = vi.fn().mockResolvedValueOnce({ secret: 'cached' });
			await liveState.cachedFetch('fallback-secret', initial);
			vi.setSystemTime(6_031_000);

			let rejectFetch: (reason: unknown) => void = () => {};
			const pendingFailure = new Promise((_resolve, reject) => {
				rejectFetch = reject;
			});
			const fallbackPromise = liveState.cachedFetch('fallback-secret', () => pendingFailure);
			liveState.markAuthExpired();
			rejectFetch(new Error('network failed'));
			await expect(fallbackPromise).rejects.toMatchObject({
				name: 'StaleSessionError',
				code: 'STALE_SESSION'
			});
			expect(liveState.cacheStates['fallback-secret']).toMatchObject({
				fallback: false,
				stale: false,
				failed: false
			});

			liveState.clearAuthExpired();
			let resolveFetch: (value: unknown) => void = () => {};
			const pendingSuccess = new Promise((resolve) => {
				resolveFetch = resolve;
			});
			const lateSuccess = liveState.cachedFetch('late-secret', () => pendingSuccess);
			liveState.markAuthExpired();
			resolveFetch({ secret: 'late' });
			await expect(lateSuccess).rejects.toMatchObject({
				name: 'StaleSessionError',
				code: 'STALE_SESSION'
			});
			expect(liveState.cacheStates['late-secret']).toBeUndefined();
			expect(liveState.hasCacheFailure).toBe(false);
			expect(liveState.hasStaleData).toBe(false);
		} finally {
			vi.useRealTimers();
		}
	});

	it('rejects old-session success settling after markAuthExpired or re-login without failed or stale state', async () => {
		let resolveExpired: (value: unknown) => void = () => {};
		const expiredSuccess = liveState.cachedFetch(
			'old:expired:success',
			() =>
				new Promise((resolve) => {
					resolveExpired = resolve;
				})
		);
		liveState.markAuthExpired();
		resolveExpired({ secret: 'old-expired-account' });
		await expect(expiredSuccess).rejects.toMatchObject({
			name: 'StaleSessionError',
			code: 'STALE_SESSION'
		});
		expect(liveState.cacheStates['old:expired:success']).toBeUndefined();
		expect(liveState.hasCacheFailure).toBe(false);
		expect(liveState.hasStaleData).toBe(false);

		liveState.clearAuthExpired();
		let resolveRelogin: (value: unknown) => void = () => {};
		const reloginSuccess = liveState.cachedFetch(
			'old:relogin:success',
			() =>
				new Promise((resolve) => {
					resolveRelogin = resolve;
				})
		);
		liveState.markAuthExpired();
		liveState.clearAuthExpired();
		resolveRelogin({ secret: 'old-relogin-account' });
		await expect(reloginSuccess).rejects.toMatchObject({
			name: 'StaleSessionError',
			code: 'STALE_SESSION'
		});
		expect(liveState.cacheStates['old:relogin:success']).toBeUndefined();
		expect(liveState.hasCacheFailure).toBe(false);
		expect(liveState.hasStaleData).toBe(false);
	});

	it('scopes cache recovery per key and preserves unrelated fallback/stale visibility', async () => {
		vi.useFakeTimers();
		try {
			vi.setSystemTime(7_000_000);
			const fallbackFetcher = vi
				.fn()
				.mockResolvedValueOnce({ data: 'old' })
				.mockRejectedValueOnce(new Error('old offline'))
				.mockResolvedValueOnce({ data: 'recovered' });
			await liveState.cachedFetch('old:fallback', fallbackFetcher);
			vi.setSystemTime(7_031_000);
			await expect(liveState.cachedFetch('old:fallback', fallbackFetcher)).resolves.toEqual({
				data: 'old'
			});
			expect(liveState.hasCacheFallback).toBe(true);

			const failing = vi
				.fn()
				.mockRejectedValueOnce(new Error('old failed'))
				.mockResolvedValueOnce({ data: 'ok' });
			await expect(liveState.cachedFetch('old:failed', failing)).rejects.toThrow('old failed');
			expect(liveState.hasCacheFailure).toBe(true);

			// A success on another key must not hide or delete an active cached
			// fallback, but it does prune failure records for keys that never
			// retained cached data so they cannot pin global stale state forever.
			const unrelated = vi.fn().mockResolvedValue({ data: 'new' });
			await liveState.cachedFetch('new:key', unrelated);
			expect(liveState.hasCacheFallback).toBe(true);
			expect(liveState.cacheStates['old:fallback']).toMatchObject({
				fallback: true,
				stale: true,
				failed: true
			});
			expect(liveState.cacheStates['old:failed']).toBeUndefined();
			expect(liveState.hasCacheFailure).toBe(true);
			expect(liveState.lastSuccessfulFetchAt).toBe(7_031_000);

			// Same-key recovery clears only that key's failure/fallback state.
			await liveState.cachedFetch('old:fallback', fallbackFetcher);
			expect(liveState.cacheStates['old:fallback']).toMatchObject({
				fallback: false,
				stale: false,
				failed: false
			});
			expect(liveState.hasCacheFallback).toBe(false);
			expect(liveState.hasCacheFailure).toBe(false);
		} finally {
			vi.useRealTimers();
		}
	});

	it('inventory recovery preserves unrelated cached fallback entries and stale indicators', async () => {
		vi.useFakeTimers();
		try {
			vi.setSystemTime(8_000_000);
			const overviewFetcher = vi
				.fn()
				.mockResolvedValueOnce({ data: 'overview' })
				.mockRejectedValueOnce(new Error('overview offline'))
				.mockResolvedValueOnce({ data: 'overview fresh' });
			await liveState.cachedFetch('overview', overviewFetcher);
			vi.setSystemTime(8_031_000);
			await expect(liveState.cachedFetch('overview', overviewFetcher)).resolves.toEqual({
				data: 'overview'
			});

			const detailFetcher = vi
				.fn()
				.mockResolvedValueOnce({ node_id: 'node-1' })
				.mockRejectedValueOnce(new Error('detail offline'));
			await liveState.cachedFetch('nodes:detail:node-1', detailFetcher);
			vi.setSystemTime(8_062_000);
			await expect(liveState.cachedFetch('nodes:detail:node-1', detailFetcher)).resolves.toEqual({
				node_id: 'node-1'
			});
			expect(liveState.hasCacheFallback).toBe(true);
			expect(liveState.hasCacheFailure).toBe(true);

			vi.mocked(listNodes).mockResolvedValueOnce({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);
			vi.mocked(listVms).mockResolvedValueOnce({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);
			vi.setSystemTime(8_070_000);
			await liveState.fetchInventory();
			expect(liveState.cacheStates.overview).toMatchObject({ fallback: true, stale: true });
			expect(liveState.cacheStates['nodes:detail:node-1']).toMatchObject({
				fallback: true,
				stale: true
			});
			expect(liveState.hasCacheFallback).toBe(true);
			expect(liveState.hasStaleData).toBe(true);
			expect(liveState.lastSuccessfulFetchAt).toBe(8_070_000);

			// Inventory success must not delete the unrelated cached payloads.
			await expect(
				liveState.cachedFetch('overview', () => Promise.reject(new Error('still offline')))
			).resolves.toEqual({ data: 'overview' });
			await expect(
				liveState.cachedFetch('nodes:detail:node-1', () =>
					Promise.reject(new Error('detail still offline'))
				)
			).resolves.toEqual({ node_id: 'node-1' });
			expect(liveState.cacheStates.overview).toMatchObject({ fallback: true, stale: true });
			expect(liveState.cacheStates['nodes:detail:node-1']).toMatchObject({
				fallback: true,
				stale: true
			});

			// Recovering the overview key clears only that key; the active detail
			// fallback remains visible until its own revalidation succeeds.
			await liveState.cachedFetch('overview', overviewFetcher);
			expect(liveState.cacheStates.overview).toMatchObject({
				fallback: false,
				stale: false,
				failed: false
			});
			expect(liveState.cacheStates['nodes:detail:node-1']).toMatchObject({
				fallback: true,
				stale: true
			});
			expect(liveState.hasCacheFallback).toBe(true);
			expect(liveState.hasStaleData).toBe(true);
		} finally {
			vi.useRealTimers();
		}
	});

	it('ignores in-flight success after auth expiry and keeps stale data gated', async () => {
		vi.useFakeTimers();
		try {
			let resolveNodes: (value: unknown) => void = () => {};
			const nodesPromise = new Promise((resolve) => {
				resolveNodes = resolve;
			});
			vi.mocked(listNodes).mockReturnValueOnce(nodesPromise as any);
			vi.mocked(listVms).mockResolvedValueOnce({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);
			const fetchPromise = liveState.fetchInventory();
			liveState.markAuthExpired();
			resolveNodes({
				items: [{ node_id: 'node-late', name: 'late', state: 'online' }],
				page: { page: 1, page_size: 100, total_items: 1 }
			} as any);
			await fetchPromise;
			expect(liveState.authExpired).toBe(true);
			expect(liveState.inventoryLoaded).toBe(false);
			expect(liveState.nodes).toHaveLength(0);

			const fetcher = vi.fn().mockResolvedValueOnce({ secret: 'late' });
			const cachePromise = liveState.cachedFetch('late-key', fetcher);
			await expect(cachePromise).rejects.toThrow(/session expired/i);
		} finally {
			vi.useRealTimers();
		}
	});

	it('does not record stale inventory errors for late rejection or 401 after auth expiry and re-login', async () => {
		const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
		try {
			liveState.inventoryLoaded = true;
			liveState.inventoryLastSuccessAt = 1_000;
			liveState.nodes = [{ id: 'node-1', name: 'hv-01', status: 'online' } as any];
			vi.mocked(listVms).mockResolvedValue({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);

			let rejectNodes: (reason: unknown) => void = () => {};
			vi.mocked(listNodes).mockReturnValueOnce(
				new Promise((_resolve, reject) => {
					rejectNodes = reject;
				}) as any
			);
			const lateFailure = liveState.fetchInventory();
			liveState.markAuthExpired();
			rejectNodes(new Error('late network failure'));
			await expect(lateFailure).resolves.toBeUndefined();
			expect(liveState.inventoryError).toBeNull();
			expect(liveState.hasStaleData).toBe(false);

			// A late 401 from the previous session must reject callers so they do
			// not record refresh success, but must not re-expire a fresh login.
			liveState.clearAuthExpired();
			let rejectUnauthorized: (reason: unknown) => void = () => {};
			vi.mocked(listNodes).mockReturnValueOnce(
				new Promise((_resolve, reject) => {
					rejectUnauthorized = reject;
				}) as any
			);
			const late401 = liveState.fetchInventory();
			liveState.markAuthExpired();
			liveState.clearAuthExpired();
			rejectUnauthorized(Object.assign(new Error('unauthorized'), { status: 401 }));
			await expect(late401).rejects.toMatchObject({ status: 401 });
			expect(liveState.authExpired).toBe(false);
			expect(liveState.inventoryError).toBeNull();
			expect(liveState.hasStaleData).toBe(false);
		} finally {
			consoleError.mockRestore();
		}
	});

	it('keeps the active route failed key until recovery while pruning off-route failures', async () => {
		vi.useFakeTimers();
		try {
			vi.setSystemTime(9_050_000);
			const activeKey = 'vms:list:{"page":1,"page_size":50,"filters":{}}';
			liveState.setActiveRouteKey(activeKey, '/vms');
			await expect(
				liveState.cachedFetch(activeKey, () => Promise.reject(new Error('vms offline')))
			).rejects.toThrow('vms offline');
			await expect(
				liveState.cachedFetch('nodes:list:off-route', () =>
					Promise.reject(new Error('nodes offline'))
				)
			).rejects.toThrow('nodes offline');
			expect(liveState.hasCacheFailure).toBe(true);

			vi.mocked(listNodes).mockResolvedValueOnce({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);
			vi.mocked(listVms).mockResolvedValueOnce({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);
			vi.setSystemTime(9_060_000);
			await liveState.fetchInventory();

			expect(liveState.cacheStates[activeKey]).toMatchObject({
				failed: true,
				stale: true
			});
			expect(liveState.cacheStates['nodes:list:off-route']).toBeUndefined();
			expect(liveState.hasCacheFailure).toBe(true);

			await expect(
				liveState.cachedFetch(activeKey, () => Promise.resolve({ items: [] }))
			).resolves.toEqual({ items: [] });
			expect(liveState.cacheStates[activeKey]).toMatchObject({
				failed: false,
				stale: false
			});
			expect(liveState.hasCacheFailure).toBe(false);

			// A failure on the newly loaded active-route query persists until
			// leaving or recovering; leaving the route prunes it as obsolete.
			const secondActiveKey = 'vms:list:{"page":2,"page_size":50,"filters":{}}';
			liveState.setActiveRouteKey(secondActiveKey, '/vms');
			await expect(
				liveState.cachedFetch(secondActiveKey, () =>
					Promise.reject(new Error('page two offline'))
				)
			).rejects.toThrow('page two offline');
			expect(liveState.cacheStates[secondActiveKey]).toBeDefined();
			liveState.setActiveRoutePath('/');
			expect(liveState.cacheStates[secondActiveKey]).toBeUndefined();
			expect(liveState.hasCacheFailure).toBe(false);
		} finally {
			vi.useRealTimers();
		}
	});

	it('prunes an obsolete in-flight failure when it settles after a route key change', async () => {
		const oldKey = 'vms:list:{"page":1,"page_size":50,"filters":{}}';
		const newKey = 'vms:list:{"page":2,"page_size":50,"filters":{}}';
		liveState.setActiveRouteKey(oldKey, '/vms');
		let rejectOld: (reason: unknown) => void = () => {};
		const pending = liveState.cachedFetch(
			oldKey,
			() =>
				new Promise((_resolve, reject) => {
					rejectOld = reject;
				})
		);
		expect(liveState.cacheStates[oldKey]).toMatchObject({ inFlightCount: 1 });

		// A page/query change makes the still-in-flight old key obsolete.
		liveState.setActiveRouteKey(newKey, '/vms');
		expect(liveState.cacheStates[oldKey]).toMatchObject({ inFlightCount: 1 });

		rejectOld(new Error('old page offline'));
		await expect(pending).rejects.toThrow('old page offline');
		expect(liveState.cacheStates[oldKey]).toBeUndefined();
		expect(liveState.cacheStates[newKey]).toBeUndefined();
		expect(liveState.hasCacheFailure).toBe(false);
		expect(liveState.hasStaleData).toBe(false);

		// The newly active key's own failure must still be retained.
		await expect(
			liveState.cachedFetch(newKey, () => Promise.reject(new Error('new page offline')))
		).rejects.toThrow('new page offline');
		expect(liveState.cacheStates[newKey]).toMatchObject({ failed: true, stale: true });
	});

	it('retains only the exact active list key across page and filter changes', async () => {
		const pageOneKey = 'vms:list:{"page":1,"page_size":50,"filters":{}}';
		const pageTwoKey = 'vms:list:{"page":2,"page_size":50,"filters":{}}';
		const filteredKey = 'vms:list:{"page":2,"page_size":50,"filters":{"query":"api"}}';

		liveState.setActiveRouteKey(pageOneKey, '/vms');
		await expect(
			liveState.cachedFetch(pageOneKey, () => Promise.reject(new Error('page one offline')))
		).rejects.toThrow('page one offline');
		expect(liveState.cacheStates[pageOneKey]).toMatchObject({ failed: true, stale: true });

		// Switching page replaces the active query key and prunes the obsolete
		// failed key even though the pathname (and layout route) is unchanged.
		liveState.setActiveRouteKey(pageTwoKey, '/vms');
		expect(liveState.cacheStates[pageOneKey]).toBeUndefined();
		expect(liveState.hasCacheFailure).toBe(false);

		await expect(
			liveState.cachedFetch(pageTwoKey, () => Promise.reject(new Error('page two offline')))
		).rejects.toThrow('page two offline');
		expect(liveState.cacheStates[pageTwoKey]).toBeDefined();

		// A same-pathname synchronization must not clear the exact active key.
		liveState.setActiveRoutePath('/vms');
		expect(liveState.cacheStates[pageTwoKey]).toBeDefined();

		// A filter change produces a new exact key and prunes page two's failure.
		liveState.setActiveRouteKey(filteredKey, '/vms');
		expect(liveState.cacheStates[pageTwoKey]).toBeUndefined();
		expect(liveState.hasCacheFailure).toBe(false);

		await expect(
			liveState.cachedFetch(filteredKey, () => Promise.reject(new Error('filter offline')))
		).rejects.toThrow('filter offline');
		expect(liveState.cacheStates[filteredKey]).toBeDefined();
		await expect(
			liveState.cachedFetch(filteredKey, () => Promise.resolve({ items: [] }))
		).resolves.toEqual({ items: [] });
		expect(liveState.hasCacheFailure).toBe(false);
	});

	it('clears an off-route failed key without cached data once another fetch succeeds', async () => {
		liveState.setActiveRoutePath('/');
		vi.useFakeTimers();
		try {
			vi.setSystemTime(9_000_000);
			const failedRoute = vi.fn().mockRejectedValueOnce(new Error('route offline'));
			await expect(liveState.cachedFetch('vms:list:off-route', failedRoute)).rejects.toThrow(
				'route offline'
			);
			expect(liveState.hasCacheFailure).toBe(true);
			expect(liveState.cacheStates['vms:list:off-route']).toMatchObject({
				failed: true,
				stale: true
			});

			vi.mocked(listNodes).mockResolvedValueOnce({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);
			vi.mocked(listVms).mockResolvedValueOnce({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);
			vi.setSystemTime(9_010_000);
			await liveState.fetchInventory();

			expect(liveState.cacheStates['vms:list:off-route']).toBeUndefined();
			expect(liveState.hasCacheFailure).toBe(false);
			expect(liveState.hasStaleData).toBe(false);
			expect(liveState.lastSuccessfulFetchAt).toBe(9_010_000);
		} finally {
			vi.useRealTimers();
		}
	});

	it('refreshNow prunes obsolete failed keys while preserving active cached fallbacks', async () => {
		vi.useFakeTimers();
		try {
			vi.setSystemTime(9_100_000);
			const consoleWarn = vi.spyOn(console, 'warn').mockImplementation(() => {});
			const fallbackFetcher = vi
				.fn()
				.mockResolvedValueOnce({ data: 'cached' })
				.mockRejectedValueOnce(new Error('offline'));
			await liveState.cachedFetch('overview', fallbackFetcher);
			vi.setSystemTime(9_131_000);
			await expect(liveState.cachedFetch('overview', fallbackFetcher)).resolves.toEqual({
				data: 'cached'
			});
			await expect(
				liveState.cachedFetch('nodes:list:dead', () => Promise.reject(new Error('offline')))
			).rejects.toThrow('offline');

			expect(liveState.hasCacheFallback).toBe(true);
			expect(liveState.cacheStates['nodes:list:dead']).toBeDefined();
			vi.spyOn(liveState, 'fetchInventory').mockResolvedValue(undefined);
			(refreshAll as ReturnType<typeof vi.fn>).mockResolvedValue(undefined);

			await liveState.refreshNow();
			expect(liveState.cacheStates['nodes:list:dead']).toBeUndefined();
			expect(liveState.cacheStates.overview).toMatchObject({
				fallback: true,
				stale: true
			});
			expect(liveState.hasCacheFallback).toBe(true);
			expect(liveState.hasStaleData).toBe(true);
			consoleWarn.mockRestore();
		} finally {
			vi.useRealTimers();
		}
	});

	it('ignores cachedFetch settlement from the old auth epoch after re-login', async () => {
		vi.useFakeTimers();
		try {
			vi.setSystemTime(9_200_000);

			// Pending success after markAuthExpired -> clearAuthExpired (re-login)
			// must not overwrite or populate the new session's cache.
			let resolveOld: (value: unknown) => void = () => {};
			const oldSuccess = liveState.cachedFetch(
				'old:success',
				() =>
					new Promise((resolve) => {
						resolveOld = resolve;
					})
			);
			liveState.markAuthExpired();
			liveState.clearAuthExpired();
			vi.setSystemTime(9_201_000);
			const replacement = vi.fn().mockResolvedValue({ secret: 'new-account' });
			await expect(liveState.cachedFetch('old:success', replacement)).resolves.toEqual({
				secret: 'new-account'
			});
			resolveOld({ secret: 'old-account' });
			await expect(oldSuccess).rejects.toThrow(/session changed/i);
			expect(liveState.cacheStates['old:success']).toMatchObject({
				lastSuccessAt: 9_201_000,
				stale: false,
				fallback: false,
				failed: false
			});
			// Fresh hit serves the new session's cached data without refetching.
			await expect(liveState.cachedFetch('old:success', replacement)).resolves.toEqual({
				secret: 'new-account'
			});
			expect(replacement).toHaveBeenCalledTimes(1);

			// A pending old-epoch response must reject even when the new session
			// has no replacement request for that key yet.
			let resolveUnreplaced: (value: unknown) => void = () => {};
			const unreplacedOld = liveState.cachedFetch(
				'old:unreplaced',
				() =>
					new Promise((resolve) => {
						resolveUnreplaced = resolve;
					})
			);
			liveState.markAuthExpired();
			liveState.clearAuthExpired();
			resolveUnreplaced({ secret: 'old-account-unreplaced' });
			await expect(unreplacedOld).rejects.toThrow(/session changed/i);
			expect(liveState.cacheStates['old:unreplaced']).toBeUndefined();

			// Late network failure must not record stale/error state for the new session.
			let rejectOld: (reason: unknown) => void = () => {};
			const oldFailure = liveState.cachedFetch(
				'old:failure',
				() =>
					new Promise((_resolve, reject) => {
						rejectOld = reject;
					})
			);
			liveState.markAuthExpired();
			liveState.clearAuthExpired();
			rejectOld(new Error('old network failure'));
			await expect(oldFailure).rejects.toMatchObject({
				name: 'StaleSessionError',
				code: 'STALE_SESSION'
			});
			expect(liveState.cacheStates['old:failure']).toBeUndefined();
			expect(liveState.hasCacheFailure).toBe(false);
			expect(liveState.hasStaleData).toBe(false);

			// Late 401 must not re-expire the fresh login.
			vi.mocked(clearToken).mockClear();
			let rejectOld401: (reason: unknown) => void = () => {};
			const old401 = liveState.cachedFetch(
				'old:401',
				() =>
					new Promise((_resolve, reject) => {
						rejectOld401 = reject;
					})
			);
			liveState.markAuthExpired();
			liveState.clearAuthExpired();
			vi.mocked(clearToken).mockClear();
			rejectOld401(Object.assign(new Error('unauthorized'), { status: 401 }));
			await expect(old401).rejects.toMatchObject({
				name: 'StaleSessionError',
				code: 'STALE_SESSION'
			});
			expect(liveState.authExpired).toBe(false);
			expect(clearToken).not.toHaveBeenCalled();
			expect(liveState.cacheStates['old:401']).toBeUndefined();
			expect(liveState.hasCacheFailure).toBe(false);
		} finally {
			vi.useRealTimers();
		}
	});

	it('ignores an in-flight inventory success after auth expiry and re-login', async () => {
		const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
		try {
			let resolveOldNodes: (value: unknown) => void = () => {};
			vi.mocked(listNodes).mockReturnValueOnce(
				new Promise((resolve) => {
					resolveOldNodes = resolve;
				}) as any
			);
			vi.mocked(listVms).mockResolvedValueOnce({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);
			const oldFetch = liveState.fetchInventory();
			liveState.markAuthExpired();
			liveState.clearAuthExpired();

			vi.mocked(listNodes).mockResolvedValueOnce({
				items: [{ node_id: 'node-new', name: 'new-session', state: 'TenantReady', health: 'healthy' }],
				page: { page: 1, page_size: 100, total_items: 1 }
			} as any);
			vi.mocked(listVms).mockResolvedValueOnce({
				items: [],
				page: { page: 1, page_size: 100, total_items: 0 }
			} as any);
			await liveState.fetchInventory();
			const newSuccessAt = liveState.inventoryLastSuccessAt;
			expect(liveState.nodes.map((node) => node.id)).toEqual(['node-new']);

			resolveOldNodes({
				items: [{ node_id: 'node-old', name: 'old-session', state: 'TenantReady', health: 'healthy' }],
				page: { page: 1, page_size: 100, total_items: 1 }
			} as any);
			await expect(oldFetch).resolves.toBeUndefined();
			expect(liveState.nodes.map((node) => node.id)).toEqual(['node-new']);
			expect(liveState.inventoryLastSuccessAt).toBe(newSuccessAt);
			expect(liveState.authExpired).toBe(false);
			expect(liveState.inventoryError).toBeNull();
		} finally {
			consoleError.mockRestore();
		}
	});

});
