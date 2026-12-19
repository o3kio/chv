import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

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

import { liveState } from '#lib/stores/live-state.svelte.ts';
import { getDisplayNodes, startTopologyClock } from './topology-layout.svelte.ts';

const baseNode = {
	id: 'node-1',
	name: 'hv-01',
	hostname: 'hv-01',
	ip_address: '',
	status: 'online' as const,
	is_local: false,
	resources: { vms: 0, images: 0, storage_pools: 0, networks: 0 }
};

describe('topology host status projection', () => {
	beforeEach(() => {
		liveState.vms = [];
	});

	afterEach(() => {
		vi.useRealTimers();
		vi.restoreAllMocks();
	});

	it('never projects stale, unknown or unreachable host evidence as healthy', () => {
		const now = Date.now();
		liveState.nodes = [
			{
				...baseNode,
				id: 'n-stale',
				name: 'hv-stale',
				state: 'TenantReady',
				health: 'healthy',
				placement: { derived_health: 'healthy', evidence_age_seconds: 120, inventory_age_seconds: 0 },
				observation_age_seconds: 120,
				inventory_age_seconds: 0,
				metadata_received_at_ms: now
			},
			{
				...baseNode,
				id: 'n-unknown',
				name: 'hv-unknown',
				state: 'TenantReady',
				health: 'unknown'
			},
			{
				...baseNode,
				id: 'n-unreachable',
				name: 'hv-unreachable',
				state: 'TenantReady',
				health: 'healthy',
				placement: { derived_health: 'unreachable' },
				observation_age_seconds: 0,
				inventory_age_seconds: 0,
				metadata_received_at_ms: now
			}
		];

		const byId = new Map(getDisplayNodes().map((node) => [node.id, node.status]));
		expect(byId.get('n-stale')).toBe('unknown');
		expect(byId.get('n-unknown')).toBe('unknown');
		expect(byId.get('n-unreachable')).toBe('warning');
	});

	it('ages topology host status from receipt time across observation thresholds', () => {
		vi.useFakeTimers();
		vi.setSystemTime(10_000_000);
		const stop = startTopologyClock();
		try {
			liveState.inventoryError = null;
			liveState.nodes = [
				{
					...baseNode,
					id: 'n-aging',
					name: 'hv-aging',
					state: 'TenantReady',
					health: 'healthy',
					placement: { derived_health: 'healthy', evidence_age_seconds: 0, inventory_age_seconds: 0 },
					observation_age_seconds: 0,
					inventory_age_seconds: 0,
					metadata_received_at_ms: 10_000_000
				}
			];
			expect(getDisplayNodes()[0].status).toBe('healthy');

			// Strict >15s boundary: 15s is still fresh, 16s becomes unknown.
			vi.advanceTimersByTime(15_000);
			expect(getDisplayNodes()[0].status).toBe('healthy');
			vi.advanceTimersByTime(1_000);
			expect(getDisplayNodes()[0].status).toBe('unknown');

			// Inventory polling fails, so no newer receipt time arrives and the
			// host must never fall back to healthy as the clock advances.
			liveState.inventoryError = 'inventory offline';
			vi.advanceTimersByTime(30_000);
			expect(getDisplayNodes()[0].status).toBe('unknown');
		} finally {
			stop();
			liveState.inventoryError = null;
		}
	});

	it('refcounts and cleans up the shared topology clock', () => {
		vi.useFakeTimers();
		vi.setSystemTime(11_000_000);
		const setIntervalSpy = vi.spyOn(globalThis, 'setInterval');
		const clearIntervalSpy = vi.spyOn(globalThis, 'clearInterval');
		liveState.nodes = [
			{
				...baseNode,
				id: 'n-clock',
				name: 'hv-clock',
				state: 'TenantReady',
				health: 'healthy',
				placement: { derived_health: 'healthy', evidence_age_seconds: 0, inventory_age_seconds: 0 },
				observation_age_seconds: 0,
				inventory_age_seconds: 0,
				metadata_received_at_ms: 11_000_000
			}
		];
		const stopFirst = startTopologyClock();
		const stopSecond = startTopologyClock();
		expect(setIntervalSpy).toHaveBeenCalledTimes(1);
		expect(getDisplayNodes()[0].status).toBe('healthy');

		stopFirst();
		expect(clearIntervalSpy).not.toHaveBeenCalled();
		stopSecond();
		expect(clearIntervalSpy).toHaveBeenCalledTimes(1);

		// Once stopped the clock no longer advances, so statuses do not tick.
		vi.advanceTimersByTime(20_000);
		expect(getDisplayNodes()[0].status).toBe('healthy');
	});
});
