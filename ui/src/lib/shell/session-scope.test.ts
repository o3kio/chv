import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/env/public', () => ({
	PUBLIC_CHV_API_BASE_URL: ''
}));

vi.mock('$app/navigation', () => ({
	refreshAll: vi.fn()
}));

vi.mock('#lib/api/client.ts', () => ({
	isLoggedIn: () => true
}));

vi.mock('#lib/bff/vms.ts', () => ({
	listVms: vi.fn()
}));

vi.mock('#lib/bff/nodes.ts', () => ({
	listNodes: vi.fn()
}));

import { dashboard } from '#lib/stores/dashboard.svelte.ts';
import { createOverview } from '#lib/helpers/dashboard.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import { selection } from '#lib/stores/selection.svelte.ts';
import { getIsOpen, openCommandPalette } from '#lib/stores/commandPalette.svelte.ts';
import {
	addToRecentSearches,
	buildSearchIndex,
	getRecentSearches,
	getSearchCoverage,
	resetSearchSession,
	setSearchCoverage
} from '#lib/stores/search.svelte.ts';
import { clearSessionScopedState } from './session-scope.ts';

describe('clearSessionScopedState', () => {
	beforeEach(() => {
		localStorage.clear();
		resetSearchSession();
		selection.clear();
		dashboard.reset();
		liveState.resetInventory();
	});

	it('clears palette, recents, search index/coverage, selection, inventory, and cache together', async () => {
		buildSearchIndex({
			nodes: [{ id: 'node-1', name: 'hv-01', hostname: 'hv-01', status: 'online' } as any],
			vms: [],
			includeActions: true
		});
		setSearchCoverage({
			inventoryLoading: false,
			inventoryLoaded: true,
			inventoryError: null,
			hostsCount: 1,
			instancesCount: 0
		});
		addToRecentSearches({ id: 'vm-1', type: 'vm', name: 'web-server' });
		openCommandPalette();
		selection.select('vm', 'vm-1', 'web-server');
		liveState.nodes = [{ id: 'node-1', name: 'hv-01' } as any];
		liveState.vms = [{ id: 'vm-1', name: 'web-server' } as any];
		liveState.inventoryLoaded = true;
		dashboard.overview = createOverview('ready');
		dashboard.overview.nodes_total = 4;
		dashboard.lastSuccessAt = 1_000_000;
		dashboard.lastAttemptAt = 1_001_000;
		dashboard.error = 'old account offline';
		dashboard.stale = true;
		dashboard.authExpired = true;

		const oldFetcher = vi.fn().mockResolvedValue({ items: ['old-account'] });
		await liveState.cachedFetch('vms:list', oldFetcher);

		await clearSessionScopedState();

		expect(getIsOpen()).toBe(false);
		expect(getRecentSearches()).toEqual([]);
		expect(localStorage.getItem('chv-recent-searches')).toBeNull();
		expect(getSearchCoverage()).toMatchObject({
			inventoryLoading: false,
			inventoryLoaded: false,
			hostsCount: 0,
			instancesCount: 0
		});
		expect(selection.active).toMatchObject({ type: 'fleet', id: null, label: 'All resources' });
		expect(liveState.nodes).toEqual([]);
		expect(liveState.vms).toEqual([]);
		expect(liveState.inventoryLoaded).toBe(false);
		expect(dashboard.overview).toMatchObject({ state: 'loading', nodes_total: 0 });
		expect(dashboard.lastSuccessAt).toBeNull();
		expect(dashboard.lastAttemptAt).toBeNull();
		expect(dashboard.error).toBeNull();
		expect(dashboard.stale).toBe(false);
		expect(dashboard.authExpired).toBe(false);
		expect(dashboard.isLoading).toBe(false);

		const newFetcher = vi.fn().mockResolvedValue({ items: ['new-account'] });
		expect(await liveState.cachedFetch('vms:list', newFetcher)).toEqual({
			items: ['new-account']
		});
		expect(newFetcher).toHaveBeenCalledTimes(1);
	});
});
