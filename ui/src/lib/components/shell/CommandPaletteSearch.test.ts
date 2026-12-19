import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/navigation', () => ({
	goto: vi.fn()
}));

import { goto } from '$app/navigation';
import CommandPalette from './CommandPalette.svelte';
import { closeCommandPalette, openCommandPalette } from '#lib/stores/commandPalette.svelte.ts';
import {
	addToRecentSearches,
	buildSearchIndex,
	getRecentSearches,
	resetSearchSession,
	setSearchCoverage
} from '#lib/stores/search.svelte.ts';

const nodes = [
	{ id: 'node-1', name: 'hv-01', hostname: 'hv-01', status: 'online' }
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

function loadedCoverage() {
	setSearchCoverage({
		inventoryLoading: false,
		inventoryLoaded: true,
		inventoryError: null,
		hostsCount: nodes.length,
		instancesCount: vms.length
	});
}

describe('CommandPalette search and command behavior', () => {
	beforeEach(() => {
		localStorage.clear();
		resetSearchSession();
		vi.mocked(goto).mockClear();
		buildSearchIndex({ nodes, vms, includeActions: true });
		loadedCoverage();
		openCommandPalette();
	});

	afterEach(() => {
		cleanup();
		closeCommandPalette();
		resetSearchSession();
		window.history.replaceState({}, '', '/');
		document.body.style.overflow = '';
	});

	it('renders resource type, name, stable ID, host context, and navigates on selection', async () => {
		render(CommandPalette);
		const input = screen.getByRole('textbox', { name: 'Command search' });

		await fireEvent.input(input, { target: { value: 'web-server' } });
		const options = await screen.findAllByRole('option');
		expect(options).toHaveLength(1);
		const text = options[0].textContent ?? '';
		expect(text).toContain('web-server');
		expect(text).toContain('Instance');
		expect(text).toContain('ID: vm-1');
		expect(text).toContain('Host hv-01 (node-1)');
		expect(options[0].getAttribute('aria-selected')).toBe('true');

		await fireEvent.keyDown(input, { key: 'Enter' });
		await waitFor(() => expect(goto).toHaveBeenCalledWith('/vms/vm-1', { reset: false }));
		expect(getRecentSearches()[0]).toMatchObject({ id: 'vm-1', type: 'vm' });
	});

	it('find a host by its stable ID and routes to Host detail', async () => {
		render(CommandPalette);
		const input = screen.getByRole('textbox', { name: 'Command search' });
		await fireEvent.input(input, { target: { value: 'node-1' } });
		const options = await screen.findAllByRole('option');
		const hostOption = options.find((option) => option.textContent?.includes('hv-01'));
		expect(hostOption).toBeTruthy();
		expect(hostOption?.textContent).toContain('Host');
		expect(hostOption?.textContent).toContain('ID: node-1');

		await fireEvent.click(hostOption!);
		await waitFor(() => expect(goto).toHaveBeenCalledWith('/nodes/node-1', { reset: false }));
	});

	it('opens the real form route for create commands without submitting', async () => {
		render(CommandPalette);
		const input = screen.getByRole('textbox', { name: 'Command search' });
		await fireEvent.input(input, { target: { value: 'Create network' } });
		const options = await screen.findAllByRole('option');
		expect(options).toHaveLength(1);
		expect(options[0].textContent).toContain('Create network');

		await fireEvent.keyDown(input, { key: 'Enter' });
		await waitFor(() => expect(goto).toHaveBeenCalledWith('/networks?create=1', { reset: false }));
	});

	it('preserves compatible list filters when opening a create form from a filtered list', async () => {
		window.history.replaceState({}, '', '/vms?query=web&powerState=running');
		render(CommandPalette);
		const input = screen.getByRole('textbox', { name: 'Command search' });
		await fireEvent.input(input, { target: { value: 'Create instance' } });
		const options = await screen.findAllByRole('option');
		expect(options).toHaveLength(1);

		await fireEvent.keyDown(input, { key: 'Enter' });
		await waitFor(() =>
			expect(goto).toHaveBeenCalledWith('/vms?query=web&powerState=running&create=1', {
				reset: false
			})
		);
	});

	it('recovers gracefully when a recent resource is no longer in loaded inventory', async () => {
		buildSearchIndex({ nodes, vms: [], includeActions: true });
		loadedCoverage();
		addToRecentSearches({
			id: 'vm-gone',
			type: 'vm',
			name: 'ghost-vm',
			route: '/vms/vm-gone',
			resourceId: 'vm-gone'
		});

		render(CommandPalette);
		const options = await screen.findAllByRole('option');
		const ghost = options.find((option) => option.textContent?.includes('ghost-vm'));
		expect(ghost).toBeTruthy();
		await fireEvent.click(ghost!);

		expect(await screen.findByText(/no longer in the loaded inventory/i)).toBeTruthy();
		expect(screen.queryByText(/may have been deleted/i)).toBeNull();
		expect(screen.getByText(/Open Instances to confirm the current list/i)).toBeTruthy();
		expect(goto).not.toHaveBeenCalled();
		expect(getRecentSearches()).toEqual([]);
	});

	it('shows loading and no-results coverage explicitly instead of claiming complete coverage', async () => {
		resetSearchSession();
		setSearchCoverage({
			inventoryLoading: true,
			inventoryLoaded: false,
			inventoryError: null,
			hostsCount: 0,
			instancesCount: 0
		});
		render(CommandPalette);

		expect(screen.getByText(/Loading authorized Hosts and Instances/i)).toBeTruthy();
		expect(screen.getByRole('button', { name: 'Hosts' })).toBeTruthy();
		expect(screen.getByRole('button', { name: 'Instances' })).toBeTruthy();

		const input = screen.getByRole('textbox', { name: 'Command search' });
		await fireEvent.input(input, { target: { value: 'web-server' } });
		expect(await screen.findByText(/No results in pages and actions/i)).toBeTruthy();
	});
});
