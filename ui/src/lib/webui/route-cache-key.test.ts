import { describe, expect, it } from 'vitest';
import {
	activeRouteCacheKey,
	nodesListCacheKey,
	nodesListRequest,
	vmsListCacheKey,
	vmsListRequest
} from './route-cache-key.ts';

describe('active route cache key resolution', () => {
	it('matches exact VMs list page and filter request keys', () => {
		const pageOne = new URLSearchParams();
		const pageTwo = new URLSearchParams('page=2');
		const filtered = new URLSearchParams('page=2&query=api&powerState=running&health=healthy');

		expect(activeRouteCacheKey('/vms', pageOne)).toBe(
			'vms:list:{"page":1,"page_size":50,"filters":{}}'
		);
		expect(activeRouteCacheKey('/vms', pageTwo)).toBe(
			'vms:list:{"page":2,"page_size":50,"filters":{}}'
		);
		expect(activeRouteCacheKey('/vms', filtered)).toBe(
			'vms:list:{"page":2,"page_size":50,"filters":{"query":"api","powerState":"running","health":"healthy"}}'
		);
		expect(activeRouteCacheKey('/vms', filtered)).toBe(vmsListCacheKey(filtered));
		expect(activeRouteCacheKey('/vms/', pageOne)).toBe(vmsListCacheKey(pageOne));
		expect(vmsListRequest(pageOne).filters).toEqual({});
	});

	it('matches exact nodes list filter keys and fixed detail/list keys', () => {
		const nodesFilters = new URLSearchParams('page=3&query=hv&state=TenantReady&maintenance=true');
		expect(activeRouteCacheKey('/nodes', nodesFilters)).toBe(
			'nodes:list:{"page":3,"page_size":50,"filters":{"query":"hv","state":"TenantReady","maintenance":"true"}}'
		);
		expect(activeRouteCacheKey('/nodes', nodesFilters)).toBe(nodesListCacheKey(nodesFilters));
		expect(nodesListRequest(nodesFilters)).toEqual({
			page: 3,
			page_size: 50,
			filters: { query: 'hv', state: 'TenantReady', maintenance: 'true' }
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
