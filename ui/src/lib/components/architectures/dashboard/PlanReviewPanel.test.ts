import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render } from '@testing-library/svelte';
import { tick } from 'svelte';
import PlanReviewPanel from './PlanReviewPanel.svelte';
import type { Architecture, PlanResult } from '#lib/bff/architectures.ts';

const ARCHITECTURE: Architecture = {
	id: 'arch-1',
	name: 'demo',
	display_name: null,
	description: null,
	environment: 'development',
	status: 'draft',
	owner_user_id: null,
	last_validation_status: null,
	last_fleet_check_status: null,
	version_number: 1,
	created_at: '2026-01-01T00:00:00Z',
	updated_at: '2026-01-01T00:00:00Z',
	archived_at: null
};

function planExpiringAt(expiresAt: string): PlanResult {
	return {
		plan_id: 'plan-1',
		architecture_id: 'arch-1',
		architecture_version: 1,
		architecture_version_id: 'ver-1',
		status: 'ready_to_apply',
		mode: 'apply',
		summary: { create: 1, update: 0, delete: 0, replace: 0, no_op: 0, warnings: 0 },
		changes: [
			{
				action: 'create',
				resource_type: 'instance',
				resource_name: 'web',
				resource_ref: 'instance/web',
				description: 'Create instance web',
				risk: 'low',
				requires_confirmation: false
			}
		],
		warnings: [],
		expires_at: expiresAt,
		created_at: new Date().toISOString()
	};
}

describe('PlanReviewPanel expiry reactivity', () => {
	afterEach(() => {
		cleanup();
		vi.useRealTimers();
	});

	it('reacts when the TTL elapses without a prop change', async () => {
		vi.useFakeTimers();
		const expiresAt = new Date(Date.now() + 2500).toISOString();
		const plan = planExpiringAt(expiresAt);
		const { getByTestId, queryByTestId } = render(PlanReviewPanel, {
			props: {
				architecture: ARCHITECTURE,
				planResult: plan,
				onGenerate: vi.fn(),
				onDiscard: vi.fn(),
				onApply: vi.fn().mockResolvedValue(true)
			}
		});

		expect((getByTestId('plan-apply-button') as HTMLButtonElement).disabled).toBe(false);
		expect(queryByTestId('plan-applicability-banner')).toBeNull();
		expect(getByTestId('plan-ttl-countdown')).toBeTruthy();

		await vi.advanceTimersByTimeAsync(3000);
		await tick();

		const banner = getByTestId('plan-applicability-banner');
		expect(banner.getAttribute('data-reason')).toBe('expired');
		expect(banner.textContent).toMatch(/plan expired/i);
		expect((getByTestId('plan-apply-button') as HTMLButtonElement).disabled).toBe(true);
		expect(getByTestId('plan-ttl-expired')).toBeTruthy();
	});

	it('uses a shared reactive nowMs prop to invalidate applicability', async () => {
		const expiresMs = Date.parse('2026-06-01T12:00:00Z');
		const plan = planExpiringAt(new Date(expiresMs).toISOString());
		const { getByTestId, queryByTestId, rerender } = render(PlanReviewPanel, {
			props: {
				architecture: ARCHITECTURE,
				planResult: plan,
				nowMs: expiresMs - 1000,
				onGenerate: vi.fn(),
				onDiscard: vi.fn(),
				onApply: vi.fn().mockResolvedValue(true)
			}
		});

		expect((getByTestId('plan-apply-button') as HTMLButtonElement).disabled).toBe(false);
		expect(queryByTestId('plan-applicability-banner')).toBeNull();

		await rerender({
			architecture: ARCHITECTURE,
			planResult: plan,
			nowMs: expiresMs + 1000,
			onGenerate: vi.fn(),
			onDiscard: vi.fn(),
			onApply: vi.fn().mockResolvedValue(true)
		});
		await tick();

		expect(getByTestId('plan-applicability-banner').getAttribute('data-reason')).toBe('expired');
		expect((getByTestId('plan-apply-button') as HTMLButtonElement).disabled).toBe(true);
	});

	it('rejects a ready plan from another architecture even when versions match', async () => {
		const plan = { ...planExpiringAt(new Date(Date.now() + 60_000).toISOString()), architecture_id: 'arch-other' };
		const { getByTestId } = render(PlanReviewPanel, {
			props: {
				architecture: ARCHITECTURE,
				planResult: plan,
				nowMs: Date.now(),
				onGenerate: vi.fn(),
				onDiscard: vi.fn(),
				onApply: vi.fn().mockResolvedValue(true)
			}
		});
		await tick();
		const banner = getByTestId('plan-applicability-banner');
		expect(banner.getAttribute('data-reason')).toBe('mismatch');
		expect(banner.textContent).toMatch(/another architecture/i);
		expect((getByTestId('plan-apply-button') as HTMLButtonElement).disabled).toBe(true);
	});

	it('renders the expired badge for a status-expired plan with a future timestamp', async () => {
		const plan = {
			...planExpiringAt(new Date(Date.now() + 60_000).toISOString()),
			status: 'expired' as const
		};
		const { getByTestId, queryByTestId } = render(PlanReviewPanel, {
			props: {
				architecture: ARCHITECTURE,
				planResult: plan,
				nowMs: Date.now(),
				onGenerate: vi.fn(),
				onDiscard: vi.fn(),
				onApply: vi.fn().mockResolvedValue(true)
			}
		});
		await tick();
		expect(getByTestId('plan-ttl-expired').textContent).toContain('expired — regenerate');
		expect(queryByTestId('plan-ttl-countdown')).toBeNull();
		expect((getByTestId('plan-apply-button') as HTMLButtonElement).disabled).toBe(true);
		expect(getByTestId('plan-applicability-banner').getAttribute('data-reason')).toBe('expired');
	});

	it('does not start local timers when the shared nowMs clock is supplied', async () => {
		const setIntervalSpy = vi.spyOn(globalThis, 'setInterval');
		const plan = planExpiringAt(new Date(Date.now() + 60_000).toISOString());
		const { unmount } = render(PlanReviewPanel, {
			props: {
				architecture: ARCHITECTURE,
				planResult: plan,
				nowMs: Date.now(),
				onGenerate: vi.fn(),
				onDiscard: vi.fn(),
				onApply: vi.fn().mockResolvedValue(true)
			}
		});
		await tick();
		expect(setIntervalSpy).not.toHaveBeenCalled();
		unmount();
		setIntervalSpy.mockRestore();
	});

	it('creates fallback timer(s) only without a shared clock and clears them on unmount', async () => {
		const setIntervalSpy = vi.spyOn(globalThis, 'setInterval');
		const clearIntervalSpy = vi.spyOn(globalThis, 'clearInterval');
		const plan = planExpiringAt(new Date(Date.now() + 60_000).toISOString());
		const { unmount } = render(PlanReviewPanel, {
			props: {
				architecture: ARCHITECTURE,
				planResult: plan,
				onGenerate: vi.fn(),
				onDiscard: vi.fn(),
				onApply: vi.fn().mockResolvedValue(true)
			}
		});
		await tick();
		const handles = setIntervalSpy.mock.results.map((result) => result.value);
		expect(handles.length).toBeGreaterThan(0);
		unmount();
		for (const handle of handles) {
			expect(clearIntervalSpy).toHaveBeenCalledWith(handle);
		}
		setIntervalSpy.mockRestore();
		clearIntervalSpy.mockRestore();
	});
});
