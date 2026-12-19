import { cleanup, render, screen, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/env', () => ({ browser: false }));
vi.mock('$app/env/public', () => ({ PUBLIC_CHV_API_BASE_URL: '' }));
vi.mock('$app/navigation', () => ({
	goto: vi.fn(),
	refreshAll: vi.fn()
}));
vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn(() => null),
	isLoggedIn: vi.fn(() => true),
	clearToken: vi.fn()
}));
vi.mock('#lib/bff/overview.ts', () => ({
	loadOverview: vi.fn()
}));

import { dashboard } from '#lib/stores/dashboard.svelte.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import { taskStream } from '#lib/stores/task-stream.svelte.ts';
import UpdateStatus from './UpdateStatus.svelte';

describe('UpdateStatus live region', () => {
	beforeEach(() => {
		liveState.authExpired = false;
		liveState.inventoryLoaded = false;
		liveState.inventoryError = null;
		liveState.inventoryLastSuccessAt = null;
		liveState.inventoryUpdating = false;
		liveState.cacheStates = {};
		liveState.nodes = [];
		taskStream.status = 'open';
		taskStream.transport = 'sse';
		taskStream.authExpired = false;
		taskStream.lastPollSuccessAt = null;
		taskStream.lastPollFailureAt = null;
		taskStream.pollError = null;
		dashboard.isLoading = false;
		dashboard.stale = false;
		dashboard.authExpired = false;
	});

	afterEach(() => {
		cleanup();
		vi.useRealTimers();
	});

	it('keeps controls and ages outside the live region and announces only semantic state', async () => {
		const { getByTestId } = render(UpdateStatus);
		const root = getByTestId('update-status');
		const announcement = getByTestId('update-live-announcement');

		expect(root.getAttribute('role')).toBeNull();
		expect(root.getAttribute('aria-live')).toBeNull();
		expect(announcement.getAttribute('role')).toBe('status');
		expect(announcement.getAttribute('aria-live')).toBe('polite');
		expect(announcement.getAttribute('aria-atomic')).toBe('true');
		expect(announcement.textContent).toContain('Live updates connected');
		expect(announcement.querySelector('button, a')).toBeNull();
		expect(announcement.textContent).not.toMatch(/Last observed|Last fetch|Refresh|\d+[smhd] ago/);
		expect(root.querySelector('[data-testid="refresh-data"]')).toBeTruthy();

		taskStream.status = 'error';
		taskStream.transport = 'none';
		await waitFor(() =>
			expect(announcement.textContent).toContain('Live updates unavailable')
		);

		liveState.inventoryUpdating = true;
		await waitFor(() => expect(announcement.textContent).toContain('Updating'));

		liveState.inventoryUpdating = false;
		liveState.inventoryLastSuccessAt = Date.now() - 20_000;
		dashboard.stale = true;
		await waitFor(() => expect(announcement.textContent).toContain('Data may be stale'));
		expect(announcement.textContent).not.toMatch(/Last observed|Last fetch|\d+[smhd] ago/);
		expect(announcement.querySelector('button, a')).toBeNull();
	});

	it('does not re-announce ticking fetch ages', async () => {
		vi.useFakeTimers();
		vi.setSystemTime(3_000_000);
		liveState.inventoryLoaded = true;
		liveState.inventoryLastSuccessAt = 3_000_000 - 28_000;
		render(UpdateStatus);
		await tick();
		const announcement = screen.getByTestId('update-live-announcement');
		const lastFetch = screen.getByTestId('update-last-fetch');
		expect(lastFetch.textContent).toContain('28s ago');
		expect(announcement.textContent).toBe('Live updates connected');

		await vi.advanceTimersByTimeAsync(2_000);
		await tick();
		expect(lastFetch.textContent).toContain('30s ago');
		expect(announcement.textContent).toBe('Live updates connected');
	});
});
