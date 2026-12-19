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

import { liveState } from '#lib/stores/live-state.svelte.ts';
import { getDisplayNodes } from './topology-layout.svelte.ts';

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

	it('never projects stale, unknown or unreachable host evidence as healthy', () => {
		const now = Date.now();
		liveState.nodes = [
			{
				...baseNode,
				id: 'n-stale',
				name: 'hv-stale',
				state: 'TenantReady',
				health: 'healthy',
				placement: { derived_health: 'healthy' },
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
});
