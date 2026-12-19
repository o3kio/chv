import { cleanup, render, screen } from '@testing-library/svelte';
import { tick } from 'svelte';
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
	// Browser sessions rely on HttpOnly cookies; there is no script-readable token.
	getStoredToken: () => null,
	clearToken: vi.fn()
}));

vi.mock('#lib/bff/nodes.ts', () => ({
	getNode: vi.fn(),
	listNodes: vi.fn()
}));

vi.mock('#lib/bff/vms.ts', () => ({
	getVm: vi.fn(),
	listVms: vi.fn()
}));

import { getNode } from '#lib/bff/nodes.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import { selection } from '#lib/stores/selection.svelte.ts';
import InspectDrawer from './InspectDrawer.svelte';

function nodeDetail(id: string, overrides: Record<string, unknown> = {}) {
	return {
		state: 'ready',
		summary: {
			node_id: id,
			name: 'hv-01',
			cluster: 'default',
			state: 'TenantReady',
			health: 'healthy',
			version: 'v1.0.0',
			cpu: '16',
			memory: '64 GB',
			storage: '1 TB',
			network: '10 Gbps',
			maintenance: false,
			scheduling: true,
			placement: {
				schedulable: true,
				derived_health: 'healthy',
				evidence_age_seconds: 0,
				inventory_age_seconds: 0,
				cpu_threads: 16,
				memory_bytes: 1,
				cpu_committed: 0,
				memory_committed: 0,
				cpu_free: 16,
				memory_free: 1,
				storage_classes: [],
				network_capabilities: [],
				labels: {}
			},
			...overrides
		},
		hostedVms: [],
		recentTasks: [],
		configuration: []
	} as any;
}

async function flush() {
	await Promise.resolve();
	await tick();
	await Promise.resolve();
	await tick();
}

describe('InspectDrawer node status freshness', () => {
	beforeEach(() => {
		liveState.nodes = [];
		liveState.vms = [];
		selection.clear();
		vi.mocked(getNode).mockReset();
	});

	afterEach(() => {
		cleanup();
		vi.useRealTimers();
		vi.restoreAllMocks();
	});

	it('ages node status from fetch receipt time across stale thresholds', async () => {
		vi.useFakeTimers();
		vi.setSystemTime(5_000_000);
		vi.mocked(getNode).mockResolvedValueOnce(nodeDetail('node-1'));
		selection.select('node', 'node-1', 'hv-01');

		const { unmount } = render(InspectDrawer);
		await flush();
		expect(getNode).toHaveBeenCalledWith({ node_id: 'node-1' });
		expect(screen.getByText(/Status: ONLINE/)).toBeTruthy();

		// Healthy observation is still fresh through the 15s boundary, then
		// ages to unknown while the inspector remains open.
		await vi.advanceTimersByTimeAsync(15_000);
		await tick();
		expect(screen.getByText(/Status: ONLINE/)).toBeTruthy();

		await vi.advanceTimersByTimeAsync(1_000);
		await tick();
		expect(screen.getByText(/Status: UNKNOWN/)).toBeTruthy();

		const clearSpy = vi.spyOn(globalThis, 'clearInterval');
		unmount();
		expect(clearSpy).toHaveBeenCalled();
	});

	it('labels stale node observations as stale instead of absent', async () => {
		vi.useFakeTimers();
		vi.setSystemTime(7_000_000);
		const fresh = nodeDetail('node-1').summary.placement;
		vi.mocked(getNode).mockResolvedValueOnce(
			nodeDetail('node-stale', {
				placement: {
					...fresh,
					evidence_age_seconds: 120,
					inventory_age_seconds: 10
				}
			})
		);
		selection.select('node', 'node-stale', 'hv-stale');

		render(InspectDrawer);
		await flush();
		expect(screen.getByText(/Status: UNKNOWN · STALE/)).toBeTruthy();
		const note = screen.getByTestId('posture-stale');
		expect(note.textContent).toMatch(/Stale observation/);
		expect(note.textContent).toMatch(/2m ago/);
		expect(screen.queryByText(/No observation is available/)).toBeNull();
	});

	it('ignores a superseded detail response and keeps the current selection loading', async () => {
		let resolveA!: (value: unknown) => void;
		let resolveB!: (value: unknown) => void;
		vi.mocked(getNode).mockImplementation(
			({ node_id }) =>
				new Promise((resolve) => {
					if (node_id === 'node-a') resolveA = resolve;
					else resolveB = resolve;
				}) as any
		);
		selection.select('node', 'node-a', 'Host A');
		render(InspectDrawer);
		await flush();
		expect(screen.getByText('Loading details…')).toBeTruthy();

		selection.select('node', 'node-b', 'Host B');
		await flush();
		expect(getNode).toHaveBeenCalledWith({ node_id: 'node-b' });
		expect(screen.getByText('Loading details…')).toBeTruthy();

		resolveA(nodeDetail('node-a', { name: 'hv-a', version: 'v-a' }));
		await flush();
		expect(screen.queryByText('v-a')).toBeNull();
		expect(screen.getByText('Loading details…')).toBeTruthy();

		resolveB(nodeDetail('node-b', { name: 'hv-b', version: 'v-b' }));
		await flush();
		expect(screen.queryByText('Loading details…')).toBeNull();
		expect(screen.getByText('v-b')).toBeTruthy();
		expect(screen.queryByText('v-a')).toBeNull();
	});

	it('ignores a stale detail rejection after a newer selection resolved', async () => {
		let rejectA!: (reason: unknown) => void;
		let resolveB!: (value: unknown) => void;
		vi.mocked(getNode).mockImplementation(
			({ node_id }) =>
				new Promise((resolve, reject) => {
					if (node_id === 'node-a') rejectA = reject;
					else resolveB = resolve;
				}) as any
		);
		const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
		selection.select('node', 'node-a', 'Host A');
		render(InspectDrawer);
		await flush();

		selection.select('node', 'node-b', 'Host B');
		await flush();
		resolveB(nodeDetail('node-b', { name: 'hv-b', version: 'v-b' }));
		await flush();
		expect(screen.getByText('v-b')).toBeTruthy();

		rejectA(new Error('old detail failed'));
		await flush();
		expect(screen.getByText('v-b')).toBeTruthy();
		expect(screen.queryByText('Loading details…')).toBeNull();
		expect(consoleError).not.toHaveBeenCalled();
		consoleError.mockRestore();
	});

	it('recomputes status reactively from live inventory updates', async () => {
		vi.useFakeTimers();
		vi.setSystemTime(6_000_000);
		vi.mocked(getNode).mockResolvedValueOnce(
			nodeDetail('node-1', {
				health: 'healthy',
				placement: {
					...nodeDetail('node-1').summary.placement,
					evidence_age_seconds: 0,
					inventory_age_seconds: 0
				}
			})
		);
		selection.select('node', 'node-1', 'hv-01');

		render(InspectDrawer);
		await flush();
		expect(screen.getByText(/Status: ONLINE/)).toBeTruthy();

		await vi.advanceTimersByTimeAsync(1_000);
		liveState.nodes = [
			{
				id: 'node-1',
				name: 'hv-01',
				hostname: 'hv-01',
				ip_address: '',
				status: 'online',
				is_local: false,
				resources: { vms: 0, images: 0, storage_pools: 0, networks: 0 },
				capabilities: '',
				last_seen_at: '',
				created_at: '',
				updated_at: '',
				state: 'TenantReady',
				health: 'healthy',
				placement: {
					derived_health: 'unreachable',
					evidence_age_seconds: 0,
					inventory_age_seconds: 0
				},
				observation_age_seconds: 0,
				inventory_age_seconds: 0,
				metadata_received_at_ms: 6_001_000
			} as any
		];
		await tick();
		expect(screen.getByText(/Status: OFFLINE/)).toBeTruthy();
	});
});
