import { describe, expect, it } from 'vitest';
import {
	activeRouteCacheKey,
	nodesListCacheKey,
	nodesListRequest,
	vmsListCacheKey,
	vmsListRequest
} from './route-cache-key.ts';

describe('active route cache key resolution', () => {
	it('matches exact VMs list page, filter, and sort request keys', () => {
		const pageOne = new URLSearchParams();
		const pageTwo = new URLSearchParams('page=2');
		const filtered = new URLSearchParams('page=2&query=api&powerState=running&health=healthy');
		const sorted = new URLSearchParams(
			'page=2&query=api&power_state=running&health=healthy&node_id=node-7&sort=name&dir=desc&page_size=25'
		);

		expect(activeRouteCacheKey('/vms', pageOne)).toBe(
			'vms:list:{"page":1,"page_size":50,"filters":{},"sort":{"field":"vm_id","direction":"asc"}}'
		);
		expect(activeRouteCacheKey('/vms', pageTwo)).toBe(
			'vms:list:{"page":2,"page_size":50,"filters":{},"sort":{"field":"vm_id","direction":"asc"}}'
		);
		expect(activeRouteCacheKey('/vms', filtered)).toBe(
			'vms:list:{"page":2,"page_size":50,"filters":{"query":"api","powerState":"running","health":"healthy"},"sort":{"field":"vm_id","direction":"asc"}}'
		);
		expect(activeRouteCacheKey('/vms', sorted)).toBe(
			'vms:list:{"page":2,"page_size":25,"filters":{"query":"api","powerState":"running","health":"healthy","nodeId":"node-7"},"sort":{"field":"name","direction":"desc"}}'
		);
		expect(activeRouteCacheKey('/vms', filtered)).toBe(vmsListCacheKey(filtered));
		expect(activeRouteCacheKey('/vms/', pageOne)).toBe(vmsListCacheKey(pageOne));
		expect(vmsListRequest(pageOne).filters).toEqual({});
		const labelFiltered = new URLSearchParams('label=env%3Dprod');
		expect(vmsListRequest(labelFiltered).filters).toEqual({ label: 'env=prod' });
		expect(vmsListCacheKey(labelFiltered)).toContain('"filters":{"label":"env=prod"}');
	});

	it('matches exact nodes list filter, sort, and normalization request keys', () => {
		const nodesFilters = new URLSearchParams('page=3&query=hv&state=TenantReady&maintenance=true');
		const normalized = new URLSearchParams(
			'page=nan&query=%20hv%20&state=ready&maintenance=TRUE&sort=cpu&dir=desc&page_size=25'
		);
		expect(activeRouteCacheKey('/nodes', nodesFilters)).toBe(
			'nodes:list:{"page":3,"page_size":50,"filters":{"query":"hv","state":"TenantReady","maintenance":"true"},"sort":{"field":"node_id","direction":"asc"}}'
		);
		expect(activeRouteCacheKey('/nodes', nodesFilters)).toBe(nodesListCacheKey(nodesFilters));
		expect(activeRouteCacheKey('/nodes', normalized)).toBe(
			'nodes:list:{"page":1,"page_size":25,"filters":{"query":"hv","state":"online","maintenance":"true"},"sort":{"field":"cpu","direction":"desc"}}'
		);
		expect(nodesListRequest(nodesFilters)).toEqual({
			page: 3,
			page_size: 50,
			filters: { query: 'hv', state: 'TenantReady', maintenance: 'true' },
			sort: { field: 'node_id', direction: 'asc' }
		});
		expect(activeRouteCacheKey('/networks', new URLSearchParams('query=lan'))).toBe(
			'networks:list'
		);
		expect(activeRouteCacheKey('/', new URLSearchParams())).toBe('overview');
		expect(activeRouteCacheKey('/nodes/node%201', new URLSearchParams('tab=vms'))).toBe(
			'nodes:detail:node 1'
		);
		expect(activeRouteCacheKey('/vms/vm-1', new URLSearchParams('tab=console'))).toBe(
			'vms:detail:vm-1'
		);
		expect(activeRouteCacheKey('/networks/net-1', new URLSearchParams())).toBe(
			'networks:detail:net-1'
		);
		expect(activeRouteCacheKey('/tasks', new URLSearchParams())).toBeNull();
	});
});
