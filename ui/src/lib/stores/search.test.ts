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

		for (const query of ['vm', 'vms', 'instance', 'instances', 'virtual machine']) {
			const results = search(query);
			expect(results.some((r) => r.item.type === 'page' && r.item.name === 'Instances')).toBe(true);
			expect(results.some((r) => r.item.type === 'vm' && r.item.id === 'vm-1')).toBe(true);
		}

		for (const query of ['node', 'nodes', 'host', 'hosts', 'server', 'machine', 'hypervisor']) {
			const results = search(query);
			expect(results.some((r) => r.item.type === 'page' && r.item.name === 'Hosts')).toBe(true);
			expect(results.some((r) => r.item.type === 'node' && r.item.id === 'node-1')).toBe(true);
		}
	});

	it('matches resources by category synonyms even when IDs are UUID-like', () => {
		const nodeId = '3f1c2d4e-5a6b-4c7d-8e9f-0a1b2c3d4e5f';
		const vmId = '9b8a7c6d-5e4f-4a3b-9c2d-1e0f9a8b7c6d';
		buildSearchIndex({
			nodes: [{ id: nodeId, name: 'rack-a', hostname: 'rack-a', status: 'online' } as any],
			vms: [
				{
					id: vmId,
					name: 'web-server',
					node_id: nodeId,
					actual_state: 'running',
					ip_address: '10.0.0.2'
				} as any
			],
			includeActions: true
		});
		setSearchCoverage({
			inventoryLoading: false,
			inventoryLoaded: true,
			inventoryError: null,
			hostsCount: 1,
			instancesCount: 1
		});

		for (const query of ['vm', 'vms', 'instance', 'instances', 'virtual machine']) {
			expect(
				search(query).some((r) => r.item.type === 'vm' && r.item.id === vmId)
			).toBe(true);
		}

		for (const query of ['node', 'nodes', 'host', 'hosts', 'server', 'machine', 'hypervisor']) {
			expect(
				search(query).some((r) => r.item.type === 'node' && r.item.id === nodeId)
			).toBe(true);
		}
	});

	it('returns no results for punctuation-only queries', () => {
		buildSearchIndex({ nodes, vms, includeActions: true });
		setSearchCoverage({
			inventoryLoading: false,
			inventoryLoaded: true,
			inventoryError: null,
			hostsCount: 1,
			instancesCount: 1
		});

		expect(search('---')).toEqual([]);
		expect(search('!!!')).toEqual([]);
		expect(search('@')).toEqual([]);
		expect(search('   ')).toEqual([]);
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
				id: `vm-${i}`,
				type: 'vm',
				name: `Instance ${i}`
			});
		}
		expect(getRecentSearches()).toHaveLength(10);
		expect(getRecentSearches()[0]?.id).toBe('vm-13');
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

	it('indexes VM labels for palette search without indexing prose descriptions', () => {
		buildSearchIndex({
			nodes,
			vms: [
				{
					...vms[0],
					labels: { env: 'prod', tier: 'web' },
					description: 'prose-secret-only'
				}
			]
		});
		expect(search('env=prod')[0]?.item).toMatchObject({ type: 'vm', id: 'vm-1' });
		expect(search('prod')[0]?.item).toMatchObject({ type: 'vm', id: 'vm-1' });
		expect(search('tier')[0]?.item).toMatchObject({ type: 'vm', id: 'vm-1' });
		expect(search('prose-secret-only')).toEqual([]);
	});

	it('persists only minimal validated recent metadata and drops sensitive fields', () => {
		buildSearchIndex({ nodes, vms, includeActions: true });
		setSearchCoverage({
			inventoryLoading: false,
			inventoryLoaded: true,
			inventoryError: null,
			hostsCount: 1,
			instancesCount: 1
		});
		const indexedVm = search('web-server')[0]!.item;
		addToRecentSearches({
			...indexedVm,
			description: 'State: running · IP: 10.0.0.2',
			hostContext: 'Host hv-01 (node-1)',
			meta: { state: 'running', ip: '10.0.0.2', hostId: 'node-1', hostName: 'hv-01' },
			keywords: 'Instance Instances 10.0.0.2 secret-keyword',
			route: 'https://evil.example/vms/vm-1'
		});

		const raw = localStorage.getItem('chv-recent-searches') ?? '';
		const stored = JSON.parse(raw);
		expect(stored).toEqual([{ id: 'vm-1', type: 'vm', name: 'web-server' }]);
		expect(Object.keys(stored[0]).sort()).toEqual(['id', 'name', 'type']);
		expect(raw).not.toContain('10.0.0.2');
		expect(raw).not.toContain('hv-01');
		expect(raw).not.toContain('running');
		expect(raw).not.toContain('secret-keyword');
		expect(raw).not.toContain('meta');
		expect(raw).not.toContain('route');
		expect(raw).not.toContain('evil.example');

		loadRecentSearches();
		expect(getRecentSearches()[0]).toMatchObject({
			id: 'vm-1',
			type: 'vm',
			route: '/vms/vm-1',
			resourceId: 'vm-1'
		});
		expect(JSON.parse(localStorage.getItem('chv-recent-searches') ?? '[]')).toEqual(stored);
	});

	it('strictly validates stored recents and ignores legacy routes/metadata', () => {
		const vmId = '9b8a7c6d-5e4f-4a3b-9c2d-1e0f9a8b7c6d';
		localStorage.setItem(
			'chv-recent-searches',
			JSON.stringify([
				{
					id: vmId,
					type: 'vm',
					name: 'web-server',
					route: 'javascript:alert(1)',
					meta: { ip: '10.0.0.2' },
					keywords: 'secret'
				},
				{ id: 'vms', type: 'page', name: 'Instances', route: 'https://evil.example' },
				null,
				{ id: '', type: 'vm', name: 'empty-id' },
				{ id: 'vm-x', type: 'vm', name: 'control\nchar' },
				{ id: 'vm-y', type: 'vm', name: 'x'.repeat(201) },
				{ id: 'img-1', type: 'image', name: 'never-indexed' },
				{ id: 'net-1', type: 'network', name: 'never-indexed' },
				{ id: 'unknown-page', type: 'page', name: 'Unknown' },
				{ id: 'unknown-action', type: 'action', name: 'Unknown' }
			])
		);

		loadRecentSearches();
		expect(getRecentSearches().map((item) => `${item.type}:${item.id}`)).toEqual([
			`vm:${vmId}`,
			'page:vms'
		]);
		expect(getRecentSearches()[0]?.route).toBe(`/vms/${vmId}`);
		expect(getRecentSearches()[1]?.route).toBe('/vms');
		expect(localStorage.getItem('chv-recent-searches')).toBe(
			JSON.stringify([
				{ id: vmId, type: 'vm', name: 'web-server' },
				{ id: 'vms', type: 'page', name: 'Instances' }
			])
		);
	});

	it('drops stale recent resources and unsupported types when loaded inventory changes', () => {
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
		// Unsupported/unindexed resource kinds are never accepted as recents.
		addToRecentSearches({ id: 'img-1', type: 'image', name: 'legacy-image' });
		addToRecentSearches({ id: 'net-1', type: 'network', name: 'legacy-network' });
		expect(getRecentSearches().map((item) => item.id)).toEqual(['vm-gone', 'vm-1']);

		// Once the authoritative loaded inventory is refreshed without the
		// resources, stale recents are pruned instead of offered as dead links.
		buildSearchIndex({ nodes, vms: [], includeActions: true });
		expect(getRecentSearches()).toEqual([]);
	});
});
