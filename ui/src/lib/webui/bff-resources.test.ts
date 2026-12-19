import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/bff/networks.ts', () => ({
	listNetworks: vi.fn()
}));

import { listNetworks } from '#lib/bff/networks.ts';
import { loadNetworksFromBff } from './bff-resources.ts';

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
