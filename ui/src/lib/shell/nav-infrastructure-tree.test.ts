import { describe, expect, it } from 'vitest';

import {
	UNASSIGNED_BRANCH_KEY,
	buildNavInfrastructureTree,
	classifyNavTreeState,
	getHostExpansionKey,
	getUnassignedExpansionKey,
	isNavTreeExpanded
} from '#lib/shell/nav-infrastructure-tree.ts';

const hosts = [
	{ id: 'node-1', name: 'hv-01', status: 'online' },
	{ id: 'node-2', name: 'hv-02', status: 'online' }
];

const vms = [
	{ id: 'vm-db', name: 'database-01', nodeId: 'node-1', status: 'running' },
	{ id: 'vm-web', name: 'web-01', nodeId: 'node-2', status: 'stopped' },
	{ id: 'vm-pending', name: 'pending-01', nodeId: '', status: 'unknown' }
];

describe('buildNavInfrastructureTree', () => {
	it('retains a differently named host ancestor when an instance matches', () => {
		const tree = buildNavInfrastructureTree({ hosts, vms, query: 'database' });

		expect(tree.isSearching).toBe(true);
		expect(tree.hosts.map((branch) => branch.host.name)).toEqual(['hv-01']);
		expect(tree.hosts[0].vms.map((vm) => vm.name)).toEqual(['database-01']);
		expect(tree.unassigned).toBeNull();
		expect(tree.hasMatches).toBe(true);
	});

	it('exposes all children when the host name matches', () => {
		const tree = buildNavInfrastructureTree({
			hosts: [
				{ id: 'node-1', name: 'hv-01' },
				{ id: 'node-2', name: 'hv-02' }
			],
			vms: [
				{ id: 'vm-1', name: 'database-01', nodeId: 'node-1' },
				{ id: 'vm-2', name: 'web-01', nodeId: 'node-2' }
			],
			query: 'hv-02'
		});

		expect(tree.hosts).toHaveLength(1);
		expect(tree.hosts[0].host.id).toBe('node-2');
		expect(tree.hosts[0].vms.map((vm) => vm.id)).toEqual(['vm-2']);
	});

	it('matches host and instance names case-insensitively and trims the query', () => {
		const byInstance = buildNavInfrastructureTree({ hosts, vms, query: '  DATABASE ' });
		expect(byInstance.hosts[0].vms.map((vm) => vm.id)).toEqual(['vm-db']);

		const byHost = buildNavInfrastructureTree({ hosts, vms, query: 'HV-01' });
		expect(byHost.hosts.map((branch) => branch.host.id)).toEqual(['node-1']);
		expect(byHost.hosts[0].vms.map((vm) => vm.id)).toEqual(['vm-db']);
	});

	it('uses stable resource IDs rather than names for grouping and keys', () => {
		const tree = buildNavInfrastructureTree({
			hosts: [
				{ id: 'host-a', name: 'shared-name' },
				{ id: 'host-b', name: 'shared-name' }
			],
			vms: [
				{ id: 'vm-a', name: 'same-vm', nodeId: 'host-b' },
				{ id: 'vm-b', name: 'same-vm', nodeId: 'host-a' }
			],
			query: 'same-vm'
		});

		expect(tree.hosts.map((branch) => [branch.host.id, branch.vms.map((vm) => vm.id)])).toEqual([
			['host-a', ['vm-b']],
			['host-b', ['vm-a']]
		]);
		expect(getHostExpansionKey('host-a')).toBe('host-host-a');
		expect(getHostExpansionKey('host-a')).not.toBe(getHostExpansionKey('host-b'));
		expect(getUnassignedExpansionKey()).not.toBe(getHostExpansionKey('unassigned'));
	});

	it('places only real unassigned inventory in the Unassigned branch', () => {
		const withUnassigned = buildNavInfrastructureTree({ hosts, vms, query: '' });
		expect(withUnassigned.unassigned?.key).toBe(UNASSIGNED_BRANCH_KEY);
		expect(withUnassigned.unassigned?.vms.map((vm) => vm.id)).toEqual(['vm-pending']);

		const withoutUnassigned = buildNavInfrastructureTree({
			hosts,
			vms: vms.filter((vm) => vm.nodeId),
			query: ''
		});
		expect(withoutUnassigned.unassigned).toBeNull();

		const unknownHost = buildNavInfrastructureTree({
			hosts,
			vms: [{ id: 'vm-orphan', name: 'orphan-01', nodeId: 'missing-node' }],
			query: ''
		});
		expect(unknownHost.unassigned?.vms.map((vm) => vm.id)).toEqual(['vm-orphan']);
	});

	it('finds unassigned instances by name during search', () => {
		const tree = buildNavInfrastructureTree({ hosts, vms, query: 'pending' });
		expect(tree.hosts).toEqual([]);
		expect(tree.unassigned?.vms.map((vm) => vm.id)).toEqual(['vm-pending']);
		expect(tree.hasMatches).toBe(true);
	});

	it('reports no results for a non-matching search and restores full inventory when cleared', () => {
		const noMatch = buildNavInfrastructureTree({ hosts, vms, query: 'does-not-exist' });
		expect(noMatch.hosts).toEqual([]);
		expect(noMatch.unassigned).toBeNull();
		expect(noMatch.visibleVmCount).toBe(0);
		expect(noMatch.hasMatches).toBe(false);
		expect(noMatch.isSearching).toBe(true);

		const cleared = buildNavInfrastructureTree({ hosts, vms, query: '   ' });
		expect(cleared.isSearching).toBe(false);
		expect(cleared.hosts).toHaveLength(2);
		expect(cleared.visibleVmCount).toBe(3);
		expect(cleared.unassigned?.vms).toHaveLength(1);
	});
});

describe('navigation tree expansion', () => {
	it('forces branches open during search without mutating normal expansion', () => {
		const openGroups = { 'cloud-1': false, hosts: false, [getHostExpansionKey('node-1')]: false };

		expect(isNavTreeExpanded(openGroups, 'cloud-1', true)).toBe(true);
		expect(isNavTreeExpanded(openGroups, 'hosts', true)).toBe(true);
		expect(isNavTreeExpanded(openGroups, getHostExpansionKey('node-1'), true)).toBe(true);
		expect(isNavTreeExpanded(openGroups, getUnassignedExpansionKey(), true)).toBe(true);

		// Normal expansion was not changed by searching.
		expect(isNavTreeExpanded(openGroups, 'cloud-1', false)).toBe(false);
		expect(isNavTreeExpanded(openGroups, getHostExpansionKey('node-1'), false)).toBe(false);
		// Clearing the search still restores user-opened branches.
		expect(isNavTreeExpanded({ hosts: true }, 'hosts', false)).toBe(true);
		expect(isNavTreeExpanded({}, getHostExpansionKey('node-1'), false)).toBe(true);
	});

	it('allows an explicit search-time collapse override', () => {
		const overrides = { [getHostExpansionKey('node-1')]: false };
		expect(isNavTreeExpanded({}, getHostExpansionKey('node-1'), true, overrides)).toBe(false);
		expect(isNavTreeExpanded({}, getHostExpansionKey('node-2'), true, overrides)).toBe(true);
	});
});

describe('classifyNavTreeState', () => {
	const base = {
		loading: false,
		loaded: true,
		error: null,
		hostCount: 1,
		vmCount: 1,
		isSearching: false,
		hasMatches: true
	};

	it('distinguishes loading, failed refresh, empty inventory, and search misses', () => {
		expect(classifyNavTreeState({ ...base, loading: true, loaded: false })).toBe('loading');
		expect(classifyNavTreeState({ ...base, loaded: false, error: 'offline', hostCount: 0, vmCount: 0 })).toBe('error');
		expect(classifyNavTreeState({ ...base, hostCount: 0, vmCount: 0, hasMatches: false })).toBe('inventory-empty');
		expect(classifyNavTreeState({ ...base, isSearching: true, hasMatches: false })).toBe('search-empty');
		expect(classifyNavTreeState(base)).toBeNull();
	});

	it('keeps stale inventory visible during a failed refresh but never reports empty', () => {
		expect(classifyNavTreeState({ ...base, error: 'timeout' })).toBeNull();
		expect(classifyNavTreeState({ ...base, error: 'timeout', hostCount: 0, vmCount: 0 })).toBe('error');
	});
});
