import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/bff/networks.ts', () => ({
	listNetworks: vi.fn()
}));

vi.mock('#lib/bff/nodes.ts', () => ({
	listNodes: vi.fn()
}));

import { listNetworks } from '#lib/bff/networks.ts';
import { listNodes } from '#lib/bff/nodes.ts';
import { loadNetworksFromBff, loadNodesFromBff } from './bff-resources.ts';

describe('loadNetworksFromBff', () => {
	beforeEach(() => {
		vi.mocked(listNetworks).mockReset();
	});

	it('maps full network capability fields from the BFF list response', async () => {
		vi.mocked(listNetworks).mockResolvedValue({
			items: [
				{
					network_id: 'net-vlan',
					name: 'vlan-200',
					network_class: 'vlan-access',
					health: 'healthy',
					exposure: 'private',
					is_default: false,
					vlan_id: 200,
					uplink_iface: 'eth1',
					l2_segment_id: 'rack-a/leaf1',
					mtu: 1400,
					dhcp_mode: 'external',
					role: 'tenant',
					migratable: true,
					untagged: false
				},
				{
					network_id: 'net-legacy',
					name: 'legacy',
					uplink: 'eth0'
				}
			],
			page: { page: 1, page_size: 200, total_items: 2 },
			filters: { applied: {} }
		});

		const networks = await loadNetworksFromBff('token');

		expect(networks[0]).toMatchObject({
			id: 'net-vlan',
			name: 'vlan-200',
			network_class: 'vlan-access',
			vlan_id: 200,
			uplink_iface: 'eth1',
			l2_segment_id: 'rack-a/leaf1',
			mtu: 1400,
			dhcp_mode: 'external',
			role: 'tenant',
			migratable: true,
			untagged: false
		});
		expect(networks[1]).toMatchObject({
			id: 'net-legacy',
			network_class: null,
			vlan_id: null,
			uplink_iface: 'eth0',
			l2_segment_id: null,
			mtu: null,
			dhcp_mode: null,
			role: null,
			migratable: false,
			untagged: false
		});
		expect(listNetworks).toHaveBeenCalledWith('token');
	});
});

const placement = {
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
};

function item(overrides: Record<string, unknown> = {}) {
	return {
		node_id: 'node-1',
		name: 'hv-01',
		cluster: 'default',
		state: 'TenantReady',
		health: 'healthy',
		cpu: '16',
		memory: '64 GB',
		storage: '1 TB',
		network: '10 Gbps',
		version: 'v1',
		maintenance: false,
		active_tasks: 0,
		alerts: 0,
		placement,
		...overrides
	};
}

describe('loadNodesFromBff node projection', () => {
	beforeEach(() => {
		vi.mocked(listNodes).mockReset();
	});

	it('maps health, stale placement and maintenance fail-closed while preserving metadata', async () => {
		vi.mocked(listNodes).mockResolvedValueOnce({
			items: [
				item({ node_id: 'n-online', name: 'hv-online' }),
				item({
					node_id: 'n-stale',
					name: 'hv-stale',
					placement: { ...placement, evidence_age_seconds: 120 }
				}),
				item({
					node_id: 'n-unreachable',
					name: 'hv-unreachable',
					health: 'unreachable',
					placement: { ...placement, derived_health: 'unreachable' }
				}),
				item({ node_id: 'n-unknown', name: 'hv-unknown', health: 'unknown' }),
				item({ node_id: 'n-maint', name: 'hv-maint', maintenance: true })
			],
			page: { page: 1, page_size: 200, total_items: 5 },
			filters: { applied: {} }
		} as any);

		const nodes = await loadNodesFromBff();

		expect(nodes.map((node) => node.status)).toEqual([
			'online',
			'unknown',
			'offline',
			'unknown',
			'maintenance'
		]);
		expect(nodes[1].placement?.derived_health).toBe('healthy');
		expect(nodes[1].observation_age_seconds).toBe(120);
		expect(nodes[4].maintenance).toBe(true);
		expect(nodes.every((node) => typeof node.metadata_received_at_ms === 'number')).toBe(true);
	});
});
