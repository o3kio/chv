import { render, screen, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import MaintenanceWindowCancelDialog from './MaintenanceWindowCancelDialog.svelte';
import { cancelMaintenanceWindow } from '#lib/bff/maintenance.ts';
import { BFFError } from '#lib/bff/client.ts';
import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
import type { MaintenanceWindowView } from '#lib/webui/maintenance.ts';

vi.mock('#lib/bff/maintenance.ts', () => ({
	cancelMaintenanceWindow: vi.fn()
}));
vi.mock('#lib/stores/mutation.svelte.ts', () => ({
	mutateWithRefresh: vi.fn()
}));
vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn(() => 'test-token')
}));

const WINDOW: MaintenanceWindowView = {
	window_id: 'win-1',
	reason: 'kernel upgrade',
	status: 'scheduled',
	scopeKind: 'node',
	scopeId: 'node-1',
	scopeLabel: 'hv-01 (node-1)',
	hostName: 'hv-01',
	startsAt: '12/24/2026, 11:00:00 AM',
	endsAt: '12/24/2026, 12:00:00 PM',
	requestedBy: 'u-ops',
	updatedBy: 'u-ops',
	startedAt: '—',
	endedAt: '—',
	createdAt: '12/23/2026, 10:00:00 AM',
	updatedAt: '12/23/2026, 10:00:00 AM',
	affectedNodes: 1,
	affectedNodesKnown: true,
	affectedNodesLabel: '1 host',
	cancellable: true
};

const CANCELLED = {
	accepted: true,
	window: {
		window_id: 'win-1',
		name: 'kernel upgrade',
		status: 'cancelled',
		start_time: '2026-12-24T11:00:00Z',
		end_time: '2026-12-24T12:00:00Z'
	},
	audit_id: 'audit-2'
};

describe('MaintenanceWindowCancelDialog', () => {
	beforeEach(() => {
		vi.mocked(cancelMaintenanceWindow).mockReset().mockResolvedValue(CANCELLED);
		vi.mocked(mutateWithRefresh)
			.mockReset()
			.mockImplementation(async (fn: () => Promise<unknown>) => fn());
	});

	afterEach(() => {
		cleanup();
	});

	it('confirms cancellation and states that only the window record changes', () => {
		render(MaintenanceWindowCancelDialog, { props: { open: true, window: WINDOW } });
		expect(screen.getByText('Cancel maintenance window?')).toBeTruthy();
		expect(screen.getByText('kernel upgrade')).toBeTruthy();
		expect(screen.getByText(/Scope: node · hv-01 \(node-1\)/)).toBeTruthy();
		expect(screen.getByText(/changes only this window record/i)).toBeTruthy();
		expect(screen.getByText(/does not exit maintenance/i)).toBeTruthy();
		expect(screen.getByText(/change any host or workload state/i)).toBeTruthy();
	});

	it('labels a legacy non-node scope truthfully without calling it a host', () => {
		render(MaintenanceWindowCancelDialog, {
			props: {
				open: true,
				window: {
					...WINDOW,
					scopeKind: 'cluster',
					scopeId: 'cluster-prod',
					scopeLabel: 'cluster cluster-prod',
					hostName: null
				}
			}
		});
		expect(screen.getByText('Scope: cluster · cluster cluster-prod')).toBeTruthy();
		expect(screen.queryByText(/^Host:/)).toBeNull();
	});

	it('cancels through mutateWithRefresh and reports the terminal result', async () => {
		const onCancelled = vi.fn();
		render(MaintenanceWindowCancelDialog, {
			props: { open: true, window: WINDOW, onCancelled }
		});
		await fireEvent.click(screen.getByRole('button', { name: /^Cancel window$/ }));

		await waitFor(() => expect(onCancelled).toHaveBeenCalledWith(CANCELLED));
		expect(cancelMaintenanceWindow).toHaveBeenCalledWith(
			{ window_id: 'win-1' },
			'test-token'
		);
		expect(mutateWithRefresh).toHaveBeenCalledWith(
			expect.any(Function),
			expect.objectContaining({
				patterns: ['maintenance:', 'nodes:'],
				skipOperationNormalization: true,
				throwOnRefreshFailure: true,
				successMessage: 'Maintenance window cancelled',
				errorMessage: 'Failed to cancel maintenance window'
			})
		);
	});

	it('retains the dialog and shows a typed 409 error for terminal rows', async () => {
		const onCancelled = vi.fn();
		vi.mocked(mutateWithRefresh).mockRejectedValueOnce(
			new BFFError(
				'maintenance window win-1 is already cancelled and cannot be cancelled',
				409,
				'WINDOW_NOT_CANCELLABLE'
			)
		);
		render(MaintenanceWindowCancelDialog, {
			props: { open: true, window: WINDOW, onCancelled }
		});
		await fireEvent.click(screen.getByRole('button', { name: /^Cancel window$/ }));

		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain('WINDOW_NOT_CANCELLABLE');
		expect(onCancelled).not.toHaveBeenCalled();
		expect(screen.getByRole('dialog')).toBeTruthy();
	});

	it('disables confirmation for viewers with a role hint', () => {
		render(MaintenanceWindowCancelDialog, {
			props: {
				open: true,
				window: WINDOW,
				disabled: true,
				disabledReason: 'Requires operator or admin role'
			}
		});
		expect(screen.getByText('Requires operator or admin role')).toBeTruthy();
		const confirm = screen.getByRole('button', { name: /^Cancel window$/ }) as HTMLButtonElement;
		expect(confirm.disabled).toBe(true);
	});
});
