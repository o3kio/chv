import { beforeEach, describe, expect, it } from 'vitest';
import {
	addToRecentSearches,
	buildSearchIndex,
	clearRecentSearches,
	getCommandActions,
	getRecentSearches,
	getSearchCoverage,
	loadRecentSearches,
	resetSearchSession,
	search,
	setSearchCoverage
} from './search.svelte.ts';

const nodes = [
	{
		id: 'node-1',
		name: 'hv-01',
		hostname: 'hv-01',
		status: 'online'
	}
] as any[];

const vms = [
	{
		id: 'vm-1',
		name: 'web-server',
		node_id: 'node-1',
		actual_state: 'running',
		ip_address: '10.0.0.2'
	}
] as any[];

describe('unified search index', () => {
	beforeEach(() => {
		localStorage.clear();
		resetSearchSession();
	});

	it('indexes loaded authorized hosts and instances with stable IDs and placement context', () => {
		buildSearchIndex({ nodes, vms, includeActions: true });
		setSearchCoverage({
			inventoryLoading: false,
			inventoryLoaded: true,
			inventoryError: null,
			hostsCount: 1,
			instancesCount: 1
		});

		const byName = search('web-server');
		expect(byName[0]?.item).toMatchObject({
			type: 'vm',
			id: 'vm-1',
			name: 'web-server',
			resourceId: 'vm-1',
			hostContext: 'Host hv-01 (node-1)',
			route: '/vms/vm-1'
		});

		expect(search('vm-1')[0]?.item.name).toBe('web-server');
		expect(search('hv-01')[0]?.item).toMatchObject({
			type: 'node',
			id: 'node-1',
			resourceId: 'node-1',
			route: '/nodes/node-1'
		});
	});

	it('accepts Instances/VMs and Hosts/Nodes synonyms for pages and resources', () => {
		buildSearchIndex({ nodes, vms, includeActions: true });
		setSearchCoverage({
			inventoryLoading: false,
			inventoryLoaded: true,
			inventoryError: null,
			hostsCount: 1,
			instancesCount: 1
		});

		const vmResults = search('vm');
		expect(vmResults.some((r) => r.item.type === 'page' && r.item.name === 'Instances')).toBe(true);
		expect(vmResults.some((r) => r.item.type === 'vm' && r.item.id === 'vm-1')).toBe(true);

		const nodeResults = search('node');
		expect(nodeResults.some((r) => r.item.type === 'page' && r.item.name === 'Hosts')).toBe(true);
		expect(nodeResults.some((r) => r.item.type === 'node' && r.item.id === 'node-1')).toBe(true);
	});

	it('indexes create/import actions with real form route intents only when enabled', () => {
		buildSearchIndex({ nodes, vms, includeActions: true });
		expect(search('Create instance')[0]?.item.route).toBe('/vms?create=1');
		expect(search('Create network')[0]?.item.route).toBe('/networks?create=1');
		expect(search('Create volume')[0]?.item.route).toBe('/volumes?create=1');
		expect(search('Import image')[0]?.item.route).toBe('/images?import=1');
		expect(getCommandActions().every((action) => action.type === 'action' && action.route)).toBe(
			true
		);

		buildSearchIndex({ nodes, vms });
		expect(search('Create instance')).toEqual([]);
	});

	it('reports truthful inventory coverage state', () => {
		buildSearchIndex({ nodes: [], vms: [], includeActions: true });
		setSearchCoverage({
			inventoryLoading: true,
			inventoryLoaded: false,
			inventoryError: null,
			hostsCount: 0,
			instancesCount: 0
		});
		expect(getSearchCoverage()).toMatchObject({
			inventoryLoading: true,
			inventoryLoaded: false
		});

		setSearchCoverage({
			inventoryLoading: false,
			inventoryLoaded: true,
			inventoryError: 'refresh failed',
			hostsCount: 1,
			instancesCount: 1
		});
		expect(getSearchCoverage().inventoryError).toBe('refresh failed');
	});

	it('bounds recent results and clears them on reset/logout', () => {
		for (let i = 0; i < 14; i += 1) {
			addToRecentSearches({
				id: `page-${i}`,
				type: 'page',
				name: `Page ${i}`,
				route: `/p/${i}`
			});
		}
		expect(getRecentSearches()).toHaveLength(10);
		expect(getRecentSearches()[0]?.id).toBe('page-13');
		expect(JSON.parse(localStorage.getItem('chv-recent-searches') ?? '[]')).toHaveLength(10);

		loadRecentSearches();
		expect(getRecentSearches()).toHaveLength(10);

		clearRecentSearches();
		expect(getRecentSearches()).toEqual([]);
		expect(localStorage.getItem('chv-recent-searches')).toBeNull();

		addToRecentSearches({ id: 'vms', type: 'page', name: 'Instances', route: '/vms' });
		resetSearchSession();
		expect(getRecentSearches()).toEqual([]);
		expect(localStorage.getItem('chv-recent-searches')).toBeNull();
	});

	it('drops stale recent resources when the loaded inventory no longer contains them', () => {
		buildSearchIndex({ nodes, vms, includeActions: true });
		setSearchCoverage({
			inventoryLoading: false,
			inventoryLoaded: true,
			inventoryError: null,
			hostsCount: 1,
			instancesCount: 1
		});
		addToRecentSearches({
			id: 'vm-1',
			type: 'vm',
			name: 'web-server',
			route: '/vms/vm-1',
			resourceId: 'vm-1'
		});
		addToRecentSearches({
			id: 'vm-gone',
			type: 'vm',
			name: 'ghost-vm',
			route: '/vms/vm-gone',
			resourceId: 'vm-gone'
		});
		expect(getRecentSearches().map((item) => item.id)).toEqual(['vm-gone', 'vm-1']);

		// Once the authoritative loaded inventory is refreshed without the
		// resources, stale recents are pruned instead of offered as dead links.
		buildSearchIndex({ nodes, vms: [], includeActions: true });
		expect(getRecentSearches()).toEqual([]);
	});
});
