import { render, screen, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { NodeWithResources, VM } from '#lib/api/types.ts';

const appState = vi.hoisted(() => ({
	page: { url: new URL('http://localhost/vms') }
}));

vi.mock('$app/state', () => appState);
vi.mock('$app/navigation', () => ({
	goto: vi.fn(),
	refreshAll: vi.fn()
}));
vi.mock('$app/env/public', () => ({
	PUBLIC_CHV_API_BASE_URL: ''
}));
vi.mock('#lib/api/client.ts', () => ({
	clearToken: vi.fn(),
	createAPIClient: vi.fn(),
	getStoredRole: () => 'admin',
	isLoggedIn: () => false
}));
vi.mock('#lib/stores/task-stream.svelte.ts', () => ({
	taskStream: {
		status: 'idle',
		connect: vi.fn(),
		disconnect: vi.fn(),
		onTaskCompleted: null
	}
}));
vi.mock('#lib/shell/sidebar-instance-operations.ts', () => ({
	deleteSidebarInstance: vi.fn(),
	executeSidebarLifecycleAction: vi.fn(),
	powerOffSidebarInstance: vi.fn()
}));

import { goto } from '$app/navigation';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import SidebarNav from './SidebarNav.svelte';

function vm(actualState: string): VM {
	return {
		id: 'vm-1',
		name: 'web-server',
		node_id: 'node-1',
		image_id: '',
		storage_pool_id: '',
		network_id: '',
		desired_state: actualState,
		actual_state: actualState,
		vcpu: 2,
		memory_mb: 4096,
		disk_path: '',
		seed_iso_path: '',
		workspace_path: ''
	};
}

const node = {
	id: 'node-1',
	name: 'hv-01',
	hostname: 'hv-01',
	ip_address: '',
	status: 'online',
	is_local: false,
	resources: { vms: 1, images: 0, storage_pools: 0, networks: 0 },
	capabilities: '',
	last_seen_at: '',
	created_at: '',
	updated_at: ''
} satisfies NodeWithResources;

describe('SidebarNav instance context menu', () => {
	beforeEach(() => {
		vi.mocked(goto).mockClear();
		liveState.nodes = [node];
		liveState.vms = [vm('running')];
		liveState.inventoryLoading = false;
	});

	afterEach(() => {
		cleanup();
		liveState.vms = [];
		liveState.nodes = [];
	});

	it('reflects live VM status changes while the menu stays open and restores trigger focus on Escape', async () => {
		render(SidebarNav);
		const trigger = await screen.findByRole('button', {
			name: 'Actions for instance web-server'
		});
		expect(trigger.getAttribute('aria-haspopup')).toBe('menu');
		expect(trigger.getAttribute('aria-controls')).toBeNull();
		expect(trigger.getAttribute('aria-expanded')).toBe('false');

		await fireEvent.click(trigger);
		const menu = await screen.findByRole('menu', { name: 'Actions for instance web-server' });
		expect(menu.id).toBe('instance-context-menu');
		expect(trigger.getAttribute('aria-controls')).toBe('instance-context-menu');
		expect(trigger.getAttribute('aria-expanded')).toBe('true');
		await waitFor(() =>
			expect(document.activeElement).toBe(
				screen.getByRole('menuitem', { name: 'Open' })
			)
		);

		const start = screen.getByRole('menuitem', { name: /Start/ });
		const shutdown = screen.getByRole('menuitem', { name: /Shutdown/ });
		expect(start.getAttribute('aria-disabled')).toBe('true');
		expect(shutdown.getAttribute('aria-disabled')).toBe('false');

		liveState.vms = [vm('stopped')];

		await waitFor(() => {
			expect(
				screen.getByRole('menuitem', { name: /Start/ }).getAttribute('aria-disabled')
			).toBe('false');
		});
		expect(
			screen.getByRole('menuitem', { name: /Shutdown/ }).getAttribute('aria-disabled')
		).toBe('true');
		expect(
			screen.getByRole('menuitem', { name: /Shutdown/ }).textContent
		).toContain('Instance is stopped');

		await fireEvent.keyDown(menu, { key: 'Escape' });
		expect(screen.queryByRole('menu')).toBeNull();
		expect(trigger.getAttribute('aria-expanded')).toBe('false');
		expect(trigger.getAttribute('aria-controls')).toBeNull();
		expect(document.activeElement).toBe(trigger);
	});

	it('keeps Power Off after the More actions separator in the sidebar context menu', async () => {
		render(SidebarNav);
		const trigger = await screen.findByRole('button', {
			name: 'Actions for instance web-server'
		});
		await fireEvent.click(trigger);
		const menu = await screen.findByRole('menu', { name: 'Actions for instance web-server' });
		const ids = Array.from(menu.querySelectorAll<HTMLElement>('[role="menuitem"]')).map(
			(item) => item.dataset.actionId
		);
		expect(ids).toEqual([
			'open',
			'console',
			'start',
			'pause',
			'restart',
			'shutdown',
			'poweroff',
			'migrate',
			'rename',
			'delete'
		]);
		const separator = menu.querySelector('[role="separator"]');
		const powerOff = menu.querySelector<HTMLElement>('[role="menuitem"][data-action-id="poweroff"]');
		expect(separator).toBeTruthy();
		expect(powerOff).toBeTruthy();
		expect(
			separator!.compareDocumentPosition(powerOff!) & Node.DOCUMENT_POSITION_FOLLOWING
		).toBeTruthy();
	});

	it('only exposes aria-controls on the trigger whose menu is open', async () => {
		const second = { ...vm('running'), id: 'vm-2', name: 'db-server' };
		liveState.vms = [vm('running'), second];
		render(SidebarNav);
		const webTrigger = await screen.findByRole('button', {
			name: 'Actions for instance web-server'
		});
		const dbTrigger = screen.getByRole('button', { name: 'Actions for instance db-server' });
		expect(webTrigger.getAttribute('aria-controls')).toBeNull();
		expect(dbTrigger.getAttribute('aria-controls')).toBeNull();

		await fireEvent.click(webTrigger);
		const menu = await screen.findByRole('menu', { name: 'Actions for instance web-server' });
		expect(menu.id).toBe('instance-context-menu');
		expect(webTrigger.getAttribute('aria-controls')).toBe('instance-context-menu');
		expect(dbTrigger.getAttribute('aria-controls')).toBeNull();

		await fireEvent.keyDown(menu, { key: 'Escape' });
		expect(screen.queryByRole('menu')).toBeNull();
		expect(webTrigger.getAttribute('aria-controls')).toBeNull();
		expect(dbTrigger.getAttribute('aria-controls')).toBeNull();
	});

	it('lets keyboard activation of the kebab button open its menu without selecting the row', async () => {
		render(SidebarNav);
		const trigger = await screen.findByRole('button', {
			name: 'Actions for instance web-server'
		});
		const row = trigger.closest('.app-nav__instance-row') as HTMLElement;
		expect(row).toBeTruthy();
		trigger.focus();

		for (const key of ['Enter', ' ']) {
			const event = new KeyboardEvent('keydown', {
				key,
				bubbles: true,
				cancelable: true
			});
			trigger.dispatchEvent(event);
			expect(event.defaultPrevented).toBe(false);
		}
		expect(goto).not.toHaveBeenCalled();

		await fireEvent.click(trigger);
		const menu = await screen.findByRole('menu', { name: 'Actions for instance web-server' });
		expect(menu).toBeTruthy();
		expect(trigger.getAttribute('aria-expanded')).toBe('true');
	});

	it('renders instance rows as native links that activate with keyboard navigation', async () => {
		render(SidebarNav);
		const link = await screen.findByRole('link', { name: /web-server/ });
		expect(link.getAttribute('href')).toBe('/vms/vm-1');
		expect(link.className).toContain('app-nav__instance-link');
	});

	it('restores focus to the focusable row link when closing a right-click menu', async () => {
		render(SidebarNav);
		const link = await screen.findByRole('link', { name: /web-server/ });
		const row = link.closest('.app-nav__instance-row') as HTMLElement;
		await fireEvent.contextMenu(row, { clientX: 12, clientY: 12 });

		const menu = await screen.findByRole('menu', { name: 'Actions for instance web-server' });
		await waitFor(() =>
			expect(document.activeElement).toBe(
				screen.getByRole('menuitem', { name: 'Open' })
			)
		);
		await fireEvent.keyDown(menu, { key: 'Escape' });
		expect(screen.queryByRole('menu')).toBeNull();
		expect(document.activeElement).toBe(link);
	});
});
