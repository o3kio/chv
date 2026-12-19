import { render, screen, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/env/public', () => ({
	PUBLIC_CHV_API_BASE_URL: ''
}));

vi.mock('$app/navigation', () => ({
	goto: vi.fn(),
	refreshAll: vi.fn()
}));

vi.mock('#lib/api/client.ts', () => ({
	isLoggedIn: () => true,
	getStoredToken: () => 'test-token'
}));

vi.mock('#lib/bff/nodes.ts', () => ({
	listNodes: vi.fn()
}));

vi.mock('#lib/bff/vms.ts', () => ({
	listVms: vi.fn()
}));

import { listNodes } from '#lib/bff/nodes.ts';
import { listVms } from '#lib/bff/vms.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import { selection } from '#lib/stores/selection.svelte.ts';
import TopologyCanvas from './TopologyCanvas.svelte';

// jsdom does not implement the Web Animations API used by Svelte transitions.
if (!Element.prototype.animate) {
	Element.prototype.animate = function () {
		const animation = {
			onfinish: null as (() => void) | null,
			cancel() {},
			finish() {},
			effect: null
		};
		queueMicrotask(() => animation.onfinish?.());
		return animation as unknown as Animation;
	};
}

describe('TopologyCanvas refresh', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
		vi.mocked(listNodes).mockReset();
		vi.mocked(listVms).mockReset();
		selection.clear();
		liveState.nodes = [
			{
				id: 'node-1',
				name: 'hv-01',
				hostname: 'hv-01',
				ip_address: '',
				status: 'online',
				is_local: false,
				resources: { vms: 0, images: 0, storage_pools: 0, networks: 0 },
				capabilities: '',
				last_seen_at: '',
				created_at: '',
				updated_at: ''
			}
		];
		liveState.vms = [];
		liveState.inventoryLoaded = true;
		liveState.inventoryLoading = false;
		liveState.inventoryError = null;
	});

	afterEach(() => {
		cleanup();
		vi.useRealTimers();
	});

	it('catches a failed inventory refresh and surfaces the retained inventory error', async () => {
		const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
		vi.mocked(listNodes).mockRejectedValue(new Error('inventory unavailable'));
		vi.mocked(listVms).mockRejectedValue(new Error('inventory unavailable'));
		render(TopologyCanvas);

		const canvas = screen.getByRole('application', { name: 'Interactive topology' });
		await fireEvent.contextMenu(canvas, { clientX: 24, clientY: 24 });
		const refresh = await screen.findByRole('menuitem', { name: /Refresh topology/i });
		await fireEvent.click(refresh);

		await waitFor(() =>
			expect(screen.getByTestId('topology-inventory-error').textContent).toContain(
				'inventory unavailable'
			)
		);
		expect(liveState.inventoryError).toBe('inventory unavailable');
		expect(liveState.nodes.map((node) => node.id)).toEqual(['node-1']);
		consoleError.mockRestore();
	});

	it('ticks host status in the rendered topology and stays non-healthy through failed polling', async () => {
		vi.useFakeTimers();
		vi.setSystemTime(12_000_000);
		liveState.nodes = [
			{
				id: 'node-aging',
				name: 'hv-aging',
				hostname: 'hv-aging',
				ip_address: '',
				status: 'online',
				is_local: false,
				resources: { vms: 0, images: 0, storage_pools: 0, networks: 0 },
				capabilities: '',
				last_seen_at: '',
				created_at: '',
				updated_at: '',
				state: 'TenantReady',
				health: 'healthy',
				placement: { derived_health: 'healthy', evidence_age_seconds: 0, inventory_age_seconds: 0 },
				observation_age_seconds: 0,
				inventory_age_seconds: 0,
				metadata_received_at_ms: 12_000_000
			}
		];
		const { unmount } = render(TopologyCanvas);
		await tick();
		const canvas = screen.getByRole('application', { name: 'Interactive topology' });
		const nodeGroup = () => canvas.querySelector('.node-group');
		expect(nodeGroup()?.getAttribute('data-status')).toBe('healthy');

		await vi.advanceTimersByTimeAsync(16_000);
		await tick();
		expect(nodeGroup()?.getAttribute('data-status')).toBe('unknown');

		liveState.inventoryError = 'inventory offline';
		await vi.advanceTimersByTimeAsync(30_000);
		await tick();
		expect(nodeGroup()?.getAttribute('data-status')).toBe('unknown');

		const clearSpy = vi.spyOn(globalThis, 'clearInterval');
		unmount();
		expect(clearSpy).toHaveBeenCalled();
	});
});
