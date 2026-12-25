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

function vm(
	vmId: string,
	name: string,
	observed: string,
	overrides: Partial<VmListItem> = {}
): VmListItem {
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
		last_task: 'created',
		...overrides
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
		expect((screen.getByTestId('bulk-delete-button') as HTMLButtonElement).disabled).toBe(true);
		expect((screen.getByTestId('bulk-migrate-button') as HTMLButtonElement).disabled).toBe(true);
		expect((screen.getByTestId('bulk-snapshot-button') as HTMLButtonElement).disabled).toBe(true);
		const skipped = screen.getAllByTestId('bulk-skipped-start');
		expect(skipped).toHaveLength(2);
		expect(skipped[0]?.textContent).toContain('Requires operator or admin role');
		const snapshotSkipped = screen.getAllByTestId('bulk-skipped-snapshot');
		expect(snapshotSkipped).toHaveLength(2);
		expect(snapshotSkipped[0]?.textContent).toContain('Requires operator or admin role');
	});

	it('exposes delete/snapshot actions and gates migrate on selected node, loading, and load failure states', async () => {
		const onAction = vi.fn();
		const onMigrateTargetChange = vi.fn();
		const items = [vm('vm-1', 'web', 'Stopped'), vm('vm-2', 'db', 'Running')];
		const options = [{ nodeId: 'node-2', name: 'host-2', label: 'host-2 (node-2)' }];
		const baseProps = {
			selectedIds: ['vm-1', 'vm-2'],
			selectedItems: items,
			page,
			role: 'admin',
			roleResolved: true,
			migrateTargetOptions: options,
			onMigrateTargetChange,
			onAction,
			onClearSelection: vi.fn()
		};
		const { rerender } = render(BulkInstanceActionBar, { props: baseProps });

		expect(screen.getByTestId('bulk-preflight-count-delete').textContent).toContain(
			'2 eligible · 0 skipped'
		);
		expect(screen.getByTestId('bulk-preflight-count-snapshot').textContent).toContain(
			'2 eligible · 0 skipped'
		);
		expect(screen.getByTestId('bulk-delete-note').textContent).toContain('Cannot be undone');
		expect(screen.getByTestId('bulk-snapshot-note').textContent).toContain(
			'one shared explicit snapshot name'
		);
		expect(screen.getByTestId('bulk-migrate-note').textContent).toContain('Stop-the-world');
		expect((screen.getByTestId('bulk-migrate-button') as HTMLButtonElement).disabled).toBe(true);
		expect(
			screen
				.getAllByTestId('bulk-skipped-migrate')
				.some((item) => item.textContent?.includes('Select a target host to enable migration'))
		).toBe(true);

		const select = screen.getByTestId('bulk-migrate-target') as HTMLSelectElement;
		expect(select.value).toBe('');
		await fireEvent.change(select, { target: { value: 'node-2' } });
		expect(onMigrateTargetChange).toHaveBeenCalledWith('node-2');

		await fireEvent.click(screen.getByTestId('bulk-delete-button'));
		expect(onAction).toHaveBeenLastCalledWith('delete');
		await fireEvent.click(screen.getByTestId('bulk-snapshot-button'));
		expect(onAction).toHaveBeenLastCalledWith('snapshot');

		await rerender({ ...baseProps, migrateTargetNodeId: 'node-2' });
		expect(screen.getByTestId('bulk-preflight-count-migrate').textContent).toContain(
			'1 eligible · 1 skipped'
		);
		expect(
			screen
				.getAllByTestId('bulk-skipped-migrate')
				.some((item) => item.textContent?.includes('Instance is stopped'))
		).toBe(true);
		expect((screen.getByTestId('bulk-migrate-button') as HTMLButtonElement).disabled).toBe(false);
		await fireEvent.click(screen.getByTestId('bulk-migrate-button'));
		expect(onAction).toHaveBeenLastCalledWith('migrate');

		await rerender({ ...baseProps, migrateNodesLoading: true });
		expect(screen.getByTestId('bulk-migrate-nodes-loading').textContent).toContain(
			'Loading eligible target hosts'
		);
		expect((screen.getByTestId('bulk-migrate-button') as HTMLButtonElement).disabled).toBe(true);

		await rerender({
			...baseProps,
			migrateNodesLoading: false,
			migrateTargetNodeId: 'node-2',
			migrateNodesError: 'BFF unreachable'
		});
		expect(screen.getByTestId('bulk-migrate-nodes-error').textContent).toContain('BFF unreachable');
		expect(screen.getByTestId('bulk-migrate-nodes-error').textContent).toContain(
			'Migration is disabled'
		);
		expect((screen.getByTestId('bulk-migrate-button') as HTMLButtonElement).disabled).toBe(true);

		await rerender({
			...baseProps,
			migrateNodesLoading: false,
			migrateNodesError: null,
			migrateTargetOptions: []
		});
		expect(screen.getByTestId('bulk-migrate-no-targets').textContent).toContain(
			'No eligible target host is available'
		);
		expect((screen.getByTestId('bulk-migrate-button') as HTMLButtonElement).disabled).toBe(true);
	});

	it('gates delete, migrate, and snapshot when manage capability is false', () => {
		render(BulkInstanceActionBar, {
			props: {
				selectedIds: ['vm-1', 'vm-2'],
				selectedItems,
				page,
				role: 'admin',
				roleResolved: true,
				capabilities: { manage: false },
				migrateTargetNodeId: 'node-2',
				migrateTargetOptions: [{ nodeId: 'node-2', name: 'host-2', label: 'host-2 (node-2)' }],
				onAction: vi.fn(),
				onClearSelection: vi.fn()
			}
		});
		expect((screen.getByTestId('bulk-start-button') as HTMLButtonElement).disabled).toBe(true);
		expect((screen.getByTestId('bulk-shutdown-button') as HTMLButtonElement).disabled).toBe(true);
		expect((screen.getByTestId('bulk-delete-button') as HTMLButtonElement).disabled).toBe(true);
		expect((screen.getByTestId('bulk-migrate-button') as HTMLButtonElement).disabled).toBe(true);
		expect((screen.getByTestId('bulk-snapshot-button') as HTMLButtonElement).disabled).toBe(true);
		const snapshotSkipped = screen.getAllByTestId('bulk-skipped-snapshot');
		expect(snapshotSkipped[0]?.textContent).toContain(
			'Lifecycle actions are unavailable for this session'
		);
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

	it('confirms delete with irreversible warning and danger confirmation label', async () => {
		const preflight = preflightBulkVmAction(
			'delete',
			[vm('vm-1', 'web', 'Running'), vm('vm-2', 'db', 'Stopped')],
			{ role: 'admin', roleResolved: true }
		);
		const onConfirm = vi.fn();
		render(BulkInstanceActionDialog, {
			props: { open: true, preflight, onConfirm, onCancel: vi.fn() }
		});
		await new Promise((resolve) => setTimeout(resolve, 0));
		expect(screen.getByRole('dialog').textContent).toContain('Delete instance for 2 instances?');
		const warning = screen.getByTestId('bulk-dialog-warning').textContent ?? '';
		expect(warning).toMatch(/cannot be undone/i);
		expect(warning).toMatch(/does not delete its volumes or their data/i);
		expect(warning).toMatch(/unselected instances/i);
		expect(screen.getByTestId('bulk-confirm-submit').textContent).toContain('Delete 2 instances');
		await fireEvent.click(screen.getByTestId('bulk-confirm-submit'));
		expect(onConfirm).toHaveBeenCalledTimes(1);
	});

	it('confirms migrate with explicit target and stop-the-world warnings', async () => {
		const preflight = preflightBulkVmAction(
			'migrate',
			[
				vm('vm-1', 'web', 'Running', { node_id: 'node-1' }),
				vm('vm-2', 'db', 'Running', { node_id: 'node-2' })
			],
			{ role: 'admin', roleResolved: true, migrateTargetNodeId: 'node-2' }
		);
		const onConfirm = vi.fn();
		render(BulkInstanceActionDialog, {
			props: {
				open: true,
				preflight,
				migrateTargetNodeId: 'node-2',
				migrateTargetLabel: 'host-2 (node-2)',
				onConfirm,
				onCancel: vi.fn()
			}
		});
		await new Promise((resolve) => setTimeout(resolve, 0));
		const warning = screen.getByTestId('bulk-dialog-warning').textContent ?? '';
		expect(warning).toMatch(/stop-the-world/i);
		expect(warning).toMatch(/paused first/i);
		expect(warning).toMatch(/live migration is not available/i);
		expect(warning).toMatch(/no fallback to another host/i);
		expect(warning).toMatch(/already on the target host are skipped/i);
		expect(screen.getByTestId('bulk-migrate-target-summary').textContent).toContain(
			'host-2 (node-2)'
		);
		expect(screen.getByTestId('bulk-migrate-target-summary').textContent).toMatch(
			/no fallback to another\s+host/i
		);
		expect(screen.getByTestId('bulk-dialog-skipped').textContent).toContain(
			'Already on target host node-2'
		);
		expect(screen.getByTestId('bulk-confirm-submit').textContent).toContain('Migrate 1 instance');
		await fireEvent.click(screen.getByTestId('bulk-confirm-submit'));
		expect(onConfirm).toHaveBeenCalledTimes(1);
	});

	it('requires a shared explicit snapshot name and shows truthful snapshot warnings', async () => {
		const preflight = preflightBulkVmAction(
			'snapshot',
			[vm('vm-1', 'web', 'Running'), vm('vm-2', 'db', 'Stopped')],
			{ role: 'admin', roleResolved: true }
		);
		const onSnapshotNameChange = vi.fn();
		const onConfirm = vi.fn();
		render(BulkInstanceActionDialog, {
			props: {
				open: true,
				preflight,
				snapshotName: '',
				snapshotNameError: 'Snapshot name is required',
				onSnapshotNameChange,
				onConfirm,
				onCancel: vi.fn()
			}
		});
		await new Promise((resolve) => setTimeout(resolve, 0));
		const warning = screen.getByTestId('bulk-dialog-warning').textContent ?? '';
		expect(warning).toMatch(/same explicit snapshot name/i);
		expect(warning).toMatch(/not available until its task completes/i);
		expect(warning).toMatch(/include guest memory and device state/i);
		expect(warning).not.toMatch(/crash-consistent/i);
		expect(warning).toMatch(/unselected instances/i);
		expect(screen.getByTestId('bulk-snapshot-name-error').textContent).toContain(
			'Snapshot name is required'
		);
		expect((screen.getByTestId('bulk-confirm-submit') as HTMLButtonElement).disabled).toBe(true);
		expect(screen.queryByLabelText(/description/i)).toBeNull();
		expect(screen.queryByLabelText(/include memory/i)).toBeNull();
		const input = screen.getByTestId('bulk-snapshot-name-input') as HTMLInputElement;
		await fireEvent.input(input, { target: { value: '  nightly-1  ' } });
		expect(onSnapshotNameChange).toHaveBeenCalledWith('  nightly-1  ');
		expect((screen.getByTestId('bulk-confirm-submit') as HTMLButtonElement).disabled).toBe(true);
		expect(onConfirm).not.toHaveBeenCalled();
	});

	it('enables snapshot confirmation only once the name is valid and disables duplicate submission', async () => {
		const preflight = preflightBulkVmAction('snapshot', [vm('vm-1', 'web', 'Running')], {
			role: 'admin',
			roleResolved: true
		});
		const onConfirm = vi.fn();
		const view = render(BulkInstanceActionDialog, {
			props: {
				open: true,
				preflight,
				snapshotName: 'nightly-1',
				snapshotNameError: null,
				onConfirm,
				onCancel: vi.fn()
			}
		});
		await new Promise((resolve) => setTimeout(resolve, 0));
		const input = screen.getByTestId('bulk-snapshot-name-input') as HTMLInputElement;
		expect(input.value).toBe('nightly-1');
		expect(screen.queryByTestId('bulk-snapshot-name-error')).toBeNull();
		const confirm = screen.getByTestId('bulk-confirm-submit') as HTMLButtonElement;
		expect(confirm.disabled).toBe(false);
		expect(confirm.textContent).toContain('Snapshot 1 instance');
		await fireEvent.click(confirm);
		expect(onConfirm).toHaveBeenCalledTimes(1);

		await view.rerender({
			open: true,
			preflight,
			snapshotName: 'nightly-1',
			snapshotNameError: null,
			submitting: true,
			onConfirm,
			onCancel: vi.fn()
		});
		expect((screen.getByTestId('bulk-confirm-submit') as HTMLButtonElement).disabled).toBe(true);
		expect((screen.getByTestId('bulk-confirm-cancel') as HTMLButtonElement).disabled).toBe(true);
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

describe('BulkVmResults new action scope', () => {
	afterEach(() => cleanup());

	it('shows migrate target and shared snapshot name in the run scope', async () => {
		const props = {
			results: [target({ operationId: 'task-1' })],
			isSubmitting: false,
			hasQueued: false,
			retryableIds: [],
			onStopSubmissions: vi.fn(),
			onRetryRejected: vi.fn(),
			onDismiss: vi.fn()
		};
		const view = render(BulkVmResults, {
			props: { ...props, run: { ...run, action: 'migrate', targetNodeId: 'node-2' } }
		});
		expect(screen.getByTestId('bulk-results-scope').textContent).toContain('target node-2');
		await view.rerender({
			...props,
			run: { ...run, action: 'snapshot', snapshotName: 'nightly-1' },
			results: [
				target({ action: 'snapshot', apiAction: 'snapshot', operationId: 'task-snap-1' })
			]
		});
		expect(screen.getByTestId('bulk-results-scope').textContent).toContain(
			'snapshot name nightly-1'
		);
	});
});
