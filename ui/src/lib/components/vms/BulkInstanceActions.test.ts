import { cleanup, fireEvent, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { VmListItem } from '#lib/bff/types.ts';
import type { BulkVmRunInfo } from '#lib/webui/vm-bulk-controller.svelte.ts';
import {
	preflightBulkVmAction,
	type BulkVmTargetResult
} from '#lib/webui/vm-bulk-actions.ts';
import BulkInstanceActionBar from './BulkInstanceActionBar.svelte';
import BulkInstanceActionDialog from './BulkInstanceActionDialog.svelte';
import BulkVmResults from './BulkVmResults.svelte';

function vm(vmId: string, name: string, observed: string): VmListItem {
	return {
		vm_id: vmId,
		name,
		node_id: 'node-1',
		power_state: observed,
		observed_power_state: observed,
		power_state_source: 'observed',
		health: 'healthy',
		cpu: '2',
		memory: '4 GB',
		volume_count: 1,
		nic_count: 1,
		last_task: 'created'
	};
}

const page = { page: 1, pageSize: 50, totalItems: 75, totalPages: 2 };
const selectedItems = [vm('vm-1', 'web', 'Stopped'), vm('vm-2', 'db', 'Running')];

function target(overrides: Partial<BulkVmTargetResult>): BulkVmTargetResult {
	return {
		vmId: 'vm-1',
		name: 'web',
		action: 'start',
		apiAction: 'start',
		phase: 'accepted',
		operationId: 'task-1',
		outcomeKey: null,
		message: 'Start instance accepted for web (vm-1) — task task-1 is pending.',
		errorCode: null,
		errorMessage: null,
		attempt: 1,
		updatedAt: 1,
		...overrides
	};
}

const run: BulkVmRunInfo = {
	action: 'start',
	selectedCount: 2,
	skipped: [],
	startedAt: 1,
	stopped: false,
	retryCount: 0
};

describe('BulkInstanceActionBar', () => {
	afterEach(() => cleanup());

	it('names the action and selected count, exposes page scope, IDs, and skip reasons', async () => {
		const onAction = vi.fn();
		const onClearSelection = vi.fn();
		render(BulkInstanceActionBar, {
			props: {
				selectedIds: ['vm-1', 'vm-2'],
				selectedItems,
				page,
				role: 'admin',
				roleResolved: true,
				onAction,
				onClearSelection
			}
		});

		expect(screen.getByTestId('bulk-selected-count').textContent).toContain(
			'2 instances selected on this page'
		);
		const scope = screen.getByTestId('bulk-scope-note').textContent ?? '';
		expect(scope).toContain('page 1 of 2');
		expect(scope).toContain('not all matching instances and not other pages');
		expect(screen.getByText('vm-1')).toBeTruthy();
		expect(screen.getByText('vm-2')).toBeTruthy();
		expect(screen.getByTestId('bulk-preflight-count-start').textContent).toContain(
			'1 eligible · 1 skipped'
		);
		expect(screen.getByTestId('bulk-skipped-start').textContent).toContain('Already running');
		expect(screen.getByTestId('bulk-preflight-count-shutdown').textContent).toContain(
			'1 eligible · 1 skipped'
		);
		expect(screen.getByTestId('bulk-skipped-shutdown').textContent).toContain(
			'Instance is stopped'
		);

		const start = screen.getByTestId('bulk-start-button');
		const shutdown = screen.getByTestId('bulk-shutdown-button');
		expect(start.textContent).toContain('Start instance');
		expect(shutdown.textContent).toContain('Shutdown instance');
		await fireEvent.click(start);
		expect(onAction).toHaveBeenLastCalledWith('start');
		await fireEvent.click(shutdown);
		expect(onAction).toHaveBeenLastCalledWith('shutdown');
		await fireEvent.click(screen.getByTestId('bulk-clear-selection'));
		expect(onClearSelection).toHaveBeenCalledTimes(1);
	});

	it('disables mutating bulk actions for viewers with the shared role reason', () => {
		render(BulkInstanceActionBar, {
			props: {
				selectedIds: ['vm-1', 'vm-2'],
				selectedItems,
				page,
				role: 'viewer',
				roleResolved: true,
				onAction: vi.fn(),
				onClearSelection: vi.fn()
			}
		});
		expect((screen.getByTestId('bulk-start-button') as HTMLButtonElement).disabled).toBe(true);
		expect((screen.getByTestId('bulk-shutdown-button') as HTMLButtonElement).disabled).toBe(true);
		const skipped = screen.getAllByTestId('bulk-skipped-start');
		expect(skipped).toHaveLength(2);
		expect(skipped[0]?.textContent).toContain('Requires operator or admin role');
	});
});

describe('BulkInstanceActionDialog', () => {
	afterEach(() => cleanup());

	it('shows eligible/skipped targets, scope, graceful semantics, cancel focus, and Escape', async () => {
		const onConfirm = vi.fn();
		const onCancel = vi.fn();
		const preflight = preflightBulkVmAction('shutdown', [vm('vm-1', 'web', 'Running'), vm('vm-2', 'db', 'Stopped')], {
			role: 'admin',
			roleResolved: true
		});
		render(BulkInstanceActionDialog, {
			props: { open: true, preflight, onConfirm, onCancel }
		});

		await new Promise((resolve) => setTimeout(resolve, 0));
		const dialog = screen.getByRole('dialog');
		expect(dialog.textContent).toContain('Shutdown instance for 2 instances?');
		expect(screen.getByTestId('bulk-dialog-warning').textContent).toContain('graceful');
		expect(screen.getByTestId('bulk-dialog-warning').textContent).toContain('not a force power-off');
		expect(screen.getByTestId('bulk-dialog-eligible').textContent).toContain('vm-1');
		expect(screen.getByTestId('bulk-dialog-skipped').textContent).toContain('Instance is stopped');
		expect(screen.getByTestId('bulk-dialog-stop-note').textContent).toMatch(
			/accepted\s+tasks continue and are not cancelled/
		);
		expect(document.activeElement).toBe(screen.getByTestId('bulk-confirm-cancel'));

		await fireEvent.click(screen.getByTestId('bulk-confirm-submit'));
		expect(onConfirm).toHaveBeenCalledTimes(1);

		await fireEvent.keyDown(window, { key: 'Escape' });
		expect(onCancel).toHaveBeenCalledTimes(1);
	});

	it('disables confirmation when no selected instance is eligible', () => {
		const preflight = preflightBulkVmAction('shutdown', [vm('vm-1', 'web', 'Stopped')], {
			role: 'admin',
			roleResolved: true
		});
		render(BulkInstanceActionDialog, {
			props: { open: true, preflight, onConfirm: vi.fn(), onCancel: vi.fn() }
		});
		expect(screen.getByTestId('bulk-dialog-no-eligible')).toBeTruthy();
		expect((screen.getByTestId('bulk-confirm-submit') as HTMLButtonElement).disabled).toBe(true);
	});
});

describe('BulkVmResults', () => {
	afterEach(() => cleanup());

	it('shows pending, mixed, rejected, and not-submitted states without false success', async () => {
		const onRetryRejected = vi.fn();
		const results = [
			target({ vmId: 'vm-1', name: 'web', phase: 'accepted', operationId: 'task-1' }),
			target({
				vmId: 'vm-2',
				name: 'db',
				phase: 'rejected',
				operationId: null,
				message: 'Rejected Start instance for db (vm-2)',
				errorCode: 'VM_BUSY'
			}),
			target({
				vmId: 'vm-3',
				name: 'cache',
				phase: 'not-submitted',
				operationId: null,
				message: 'Not submitted — submissions were stopped. No request was sent.'
			})
		];
		render(BulkVmResults, {
			props: {
				run: {
					...run,
					selectedCount: 4,
					skipped: [
						{
							vmId: 'vm-4',
							name: 'api',
							action: 'start',
							apiAction: 'start',
							eligible: false,
							reason: 'Already running',
							powerState: 'Running'
						}
					]
				},
				results,
				isSubmitting: false,
				hasQueued: false,
				retryableIds: ['vm-2'],
				onStopSubmissions: vi.fn(),
				onRetryRejected,
				onDismiss: vi.fn()
			}
		});

		expect(screen.getByTestId('bulk-results-headline').textContent).toContain('Mixed outcomes');
		expect(screen.getByTestId('bulk-action-results').getAttribute('data-mixed')).toBe('true');
		expect(screen.getByTestId('bulk-results-detail').textContent).toContain('1 accepted — pending');
		expect(screen.getByTestId('bulk-results-detail').textContent).toContain('1 rejected');
		expect(screen.getByTestId('bulk-results-detail').textContent).toContain('1 not submitted');
		const items = screen.getAllByTestId('bulk-result-item');
		expect(items.map((item) => item.getAttribute('data-phase'))).toEqual([
			'accepted',
			'rejected',
			'not-submitted'
		]);
		const link = screen.getByTestId('bulk-result-task-link');
		expect(link.getAttribute('href')).toBe('/tasks/task-1');
		expect(link.textContent).toContain('View task task-1');
		expect(screen.getByTestId('bulk-result-investigate').getAttribute('href')).toBe(
			'/tasks?query=vm-2'
		);
		expect(screen.getByTestId('bulk-result-error-code').textContent).toBe('VM_BUSY');
		expect(screen.getByTestId('bulk-results-skipped').textContent).toContain('Already running');

		await fireEvent.click(screen.getByTestId('bulk-result-retry'));
		expect(onRetryRejected).toHaveBeenLastCalledWith(['vm-2']);
		await fireEvent.click(screen.getByTestId('bulk-retry-rejected'));
		expect(onRetryRejected).toHaveBeenLastCalledWith();
	});

	it('separates stopping queued submissions from accepted work', async () => {
		const onStopSubmissions = vi.fn();
		render(BulkVmResults, {
			props: {
				run,
				results: [
					target({ vmId: 'vm-1', name: 'web', phase: 'accepted', operationId: 'task-1' }),
					target({ vmId: 'vm-2', name: 'db', phase: 'queued', operationId: null, message: 'Queued' })
				],
				isSubmitting: true,
				hasQueued: true,
				retryableIds: [],
				onStopSubmissions,
				onRetryRejected: vi.fn(),
				onDismiss: vi.fn()
			}
		});
		const stop = screen.getByTestId('bulk-stop-submissions') as HTMLButtonElement;
		expect(stop.disabled).toBe(false);
		expect(screen.getByTestId('bulk-stop-note').textContent).toContain(
			'Stop submissions only prevents queued requests'
		);
		expect(screen.getByTestId('bulk-stop-note').textContent).toContain(
			'accepted work is not cancelled'
		);
		expect(screen.queryByTestId('bulk-dismiss-results')).toBeNull();
		await fireEvent.click(stop);
		expect(onStopSubmissions).toHaveBeenCalledTimes(1);
	});
});
