import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render } from '@testing-library/svelte';
import { tick } from 'svelte';
import PlanTtlBadge from './PlanTtlBadge.svelte';

const NOW = Date.parse('2026-06-01T12:00:00.000Z');
const iso = (ms: number) => new Date(ms).toISOString();

describe('PlanTtlBadge', () => {
	afterEach(() => {
		cleanup();
		vi.useRealTimers();
		vi.restoreAllMocks();
	});

	it('renders expired immediately when plan status is expired even with a future timestamp', () => {
		const { getByTestId, queryByTestId } = render(PlanTtlBadge, {
			props: {
				expiresAt: iso(NOW + 15 * 60 * 1000),
				status: 'expired',
				nowMs: NOW
			}
		});
		expect(getByTestId('plan-ttl-expired').textContent).toContain('expired — regenerate');
		expect(queryByTestId('plan-ttl-countdown')).toBeNull();
	});

	it('renders expired for an invalid timestamp', () => {
		const { getByTestId, queryByTestId } = render(PlanTtlBadge, {
			props: {
				expiresAt: 'not-a-timestamp',
				status: 'ready_to_apply',
				nowMs: NOW
			}
		});
		expect(getByTestId('plan-ttl-expired').textContent).toContain('expired — regenerate');
		expect(queryByTestId('plan-ttl-countdown')).toBeNull();
	});

	it('treats the exact expiry boundary as expired', () => {
		const { getByTestId, queryByTestId } = render(PlanTtlBadge, {
			props: {
				expiresAt: iso(NOW),
				status: 'ready_to_apply',
				nowMs: NOW
			}
		});
		expect(getByTestId('plan-ttl-expired').textContent).toContain('expired — regenerate');
		expect(queryByTestId('plan-ttl-countdown')).toBeNull();
	});

	it('shows a countdown for a future valid expiry', () => {
		const { getByTestId, queryByTestId } = render(PlanTtlBadge, {
			props: {
				expiresAt: iso(NOW + 125_000),
				status: 'ready_to_apply',
				nowMs: NOW
			}
		});
		expect(getByTestId('plan-ttl-countdown').textContent).toContain('expires in 2:05');
		expect(queryByTestId('plan-ttl-expired')).toBeNull();
	});

	it('does not create a local interval when nowMs is supplied', async () => {
		const setIntervalSpy = vi.spyOn(globalThis, 'setInterval');
		const { unmount } = render(PlanTtlBadge, {
			props: { expiresAt: iso(NOW + 60_000), status: 'ready_to_apply', nowMs: NOW }
		});
		await tick();
		expect(setIntervalSpy).not.toHaveBeenCalled();
		unmount();
	});

	it('ticks independently with a fallback interval and clears it on unmount', async () => {
		vi.useFakeTimers();
		vi.setSystemTime(NOW);
		const { getByTestId, queryByTestId, unmount } = render(PlanTtlBadge, {
			props: { expiresAt: iso(NOW + 2500), status: 'ready_to_apply' }
		});
		await tick();
		expect(getByTestId('plan-ttl-countdown').textContent).toContain('expires in 0:02');
		await vi.advanceTimersByTimeAsync(3000);
		await tick();
		expect(getByTestId('plan-ttl-expired').textContent).toContain('expired — regenerate');
		expect(queryByTestId('plan-ttl-countdown')).toBeNull();
		unmount();
	});
});
