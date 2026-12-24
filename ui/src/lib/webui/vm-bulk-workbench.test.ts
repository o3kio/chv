import { cleanup, render, screen, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/env/public', () => ({ PUBLIC_CHV_API_BASE_URL: '' }));
vi.mock('$app/navigation', () => ({ goto: vi.fn(), refreshAll: vi.fn() }));
vi.mock('#lib/bff/tasks.ts', () => ({ getTask: vi.fn() }));
vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn(() => 'token'),
	getStoredRole: vi.fn(() => 'admin')
}));
vi.mock('#lib/bff/nodes.ts', () => ({ listNodes: vi.fn() }));
vi.mock('#lib/bff/vms.ts', () => ({ mutateVm: vi.fn(), deleteVm: vi.fn() }));
vi.mock('#lib/bff/snapshots.ts', () => ({ createSnapshot: vi.fn() }));
vi.mock('#lib/stores/mutation.svelte.ts', () => ({
	mutateWithRefresh: vi.fn(),
	isMutationOutcomeError: (err: unknown) =>
		Boolean(err && typeof err === 'object' && 'outcomePhase' in err)
}));

import type { ListNodesResponse, NodeListItem, VmListItem } from '#lib/bff/types.ts';
import { createSnapshot } from '#lib/bff/snapshots.ts';
import { listNodes } from '#lib/bff/nodes.ts';
import { deleteVm, mutateVm } from '#lib/bff/vms.ts';
import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
import type { InstanceActionCapabilities } from '#lib/api/types.ts';
import BulkVmWorkbenchHarness from './BulkVmWorkbenchHarness.svelte';
import type { VmBulkWorkbench } from './vm-bulk-workbench.svelte.ts';

function vm(
	vmId: string,
	name: string,
	observed: string,
	nodeId = 'node-1'
): VmListItem {
	return {
		vm_id: vmId,
		name,
		node_id: nodeId,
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

function node(nodeId: string, schedulable: boolean): NodeListItem {
	return {
		node_id: nodeId,
		name: `host-${nodeId}`,
		cluster: 'cluster-1',
		state: 'online',
		health: 'healthy',
		cpu: '4',
		memory: '8 GB',
		storage: '100 GB',
		network: '10 Gbps',
		version: '0.4.0',
		maintenance: false,
		active_tasks: 0,
		alerts: 0,
		schedulable
	};
}

function nodeResponse(items: NodeListItem[]): ListNodesResponse {
	return {
		items,
		page: { page: 1, page_size: 100, total_items: items.length },
		filters: { applied: {} }
	};
}

const page = { page: 1, pageSize: 50, totalItems: 2, totalPages: 1 };
const vmItems = [
	vm('vm-1', 'web', 'Running', 'node-1'),
	vm('vm-2', 'db', 'Running', 'node-2')
];

function mountWorkbench(
	items: VmListItem[] = vmItems,
	extra: { urlSearch?: string; capabilities?: InstanceActionCapabilities } = {}
) {
	let bulk!: VmBulkWorkbench;
	const onReady = (value: VmBulkWorkbench) => {
		bulk = value;
	};
	const view = render(BulkVmWorkbenchHarness, {
		props: {
			items,
			page,
			urlSearch: extra.urlSearch ?? '',
			capabilities: extra.capabilities,
			onReady
		}
	});
	return { bulk: () => bulk, onReady, ...view };
}

function state(): HTMLElement {
	return screen.getByTestId('bulk-workbench-state');
}

describe('VmBulkWorkbench new bulk actions', () => {
	beforeEach(() => {
		vi.clearAllMocks();
		operationOutcomes.clear();
		vi.mocked(mutateWithRefresh).mockImplementation(async (fn) => fn());
	});

	afterEach(() => {
		cleanup();
		operationOutcomes.clear();
	});

	it('loads schedulable migrate targets and submits/retries to the explicit host only', async () => {
		vi.mocked(listNodes).mockResolvedValue(
			nodeResponse([node('node-1', true), node('node-2', true), node('node-3', true), node('node-4', false)])
		);
		let attempts = 0;
		vi.mocked(mutateVm).mockImplementation(async (req) => {
			attempts += 1;
			if (attempts === 1) {
				throw Object.assign(new Error('host busy'), { code: 'VM_BUSY' });
			}
			return {
				accepted: true,
				task_id: `task-migrate-${attempts}`,
				vm_id: req.vm_id,
				summary: 'accepted'
			};
		});
		const { bulk: ready } = mountWorkbench();

		await waitFor(() => expect(state().dataset.migrateLoading).toBe('false'));
		expect(listNodes).toHaveBeenCalledWith(
			{ page: 1, page_size: 100, filters: {} },
			'token'
		);
		expect(state().dataset.migrateOptions).toBe('node-1,node-2,node-3');

		const bulk = ready();
		bulk.setSelection(['vm-1', 'vm-2']);
		await waitFor(() => expect(state().dataset.selected).toBe('vm-1,vm-2'));
		bulk.requestAction('migrate');
		expect(bulk.dialogAction).toBeNull();

		bulk.setMigrateTargetNodeId('node-2');
		await waitFor(() => expect(state().dataset.migrateTarget).toBe('node-2'));
		bulk.requestAction('migrate');
		await waitFor(() => expect(state().dataset.dialog).toBe('migrate'));
		expect(bulk.migratePreflight.eligible.map((item) => item.vmId)).toEqual(['vm-1']);
		expect(bulk.migratePreflight.skipped).toEqual([
			expect.objectContaining({
				vmId: 'vm-2',
				reason: 'Already on target host node-2'
			})
		]);

		bulk.confirmAction();
		await waitFor(() => expect(state().dataset.results).toBe('vm-1:rejected'));
		expect(mutateVm).toHaveBeenCalledTimes(1);
		expect(vi.mocked(mutateVm).mock.calls[0]?.[0]).toEqual({
			vm_id: 'vm-1',
			action: 'migrate',
			force: false,
			target_node_id: 'node-2',
			pause_first: true
		});
		expect(bulk.retryableIds).toEqual(['vm-1']);

		bulk.retryRejected();
		await waitFor(() => expect(state().dataset.results).toBe('vm-1:accepted'));
		expect(mutateVm).toHaveBeenCalledTimes(2);
		expect(vi.mocked(mutateVm).mock.calls[1]?.[0]).toEqual({
			vm_id: 'vm-1',
			action: 'migrate',
			force: false,
			target_node_id: 'node-2',
			pause_first: true
		});
		expect(bulk.run?.retryCount).toBe(1);
	});

	it('requires a non-empty trimmed shared snapshot name before submitting', async () => {
		vi.mocked(listNodes).mockResolvedValue(nodeResponse([node('node-1', true)]));
		vi.mocked(createSnapshot).mockImplementation(async (req) => ({
			accepted: true,
			task_id: `task-snapshot-${req.vm_id}`,
			snapshot_id: `snap-${req.vm_id}`,
			vm_id: req.vm_id,
			summary: 'accepted',
			next_refresh_path: `/vms/${req.vm_id}`
		}));
		const { bulk: ready } = mountWorkbench();

		await waitFor(() => expect(state().dataset.migrateLoading).toBe('false'));
		const bulk = ready();
		bulk.setSelection(['vm-1', 'vm-2']);
		await waitFor(() => expect(state().dataset.selected).toBe('vm-1,vm-2'));
		bulk.requestAction('snapshot');
		await waitFor(() => expect(state().dataset.dialog).toBe('snapshot'));
		expect(state().dataset.snapshotName).toBe('');
		expect(state().dataset.snapshotError).toBe('Snapshot name is required');

		bulk.confirmAction();
		expect(createSnapshot).not.toHaveBeenCalled();

		bulk.setSnapshotName('  shared-nightly  ');
		await waitFor(() => expect(state().dataset.snapshotError).toBe(''));
		bulk.confirmAction();
		await waitFor(() =>
			expect(state().dataset.results).toBe('vm-1:accepted,vm-2:accepted')
		);

		expect(createSnapshot).toHaveBeenCalledTimes(2);
		for (const [req] of vi.mocked(createSnapshot).mock.calls) {
			expect(req).toEqual({ vm_id: expect.any(String), name: 'shared-nightly' });
			expect(Object.keys(req).sort()).toEqual(['name', 'vm_id']);
		}
		expect(mutateVm).not.toHaveBeenCalled();
		expect(deleteVm).not.toHaveBeenCalled();
		expect(bulk.run?.snapshotName).toBe('shared-nightly');
	});

	it('disables migrate when target host loading fails and still confirms delete', async () => {
		vi.mocked(listNodes).mockRejectedValue(new Error('BFF unreachable'));
		vi.mocked(deleteVm).mockImplementation(async (req) => ({
			accepted: true,
			task_id: `task-delete-${req.vm_id}`,
			vm_id: req.vm_id,
			summary: 'accepted'
		}));
		const { bulk: ready } = mountWorkbench();

		await waitFor(() => expect(state().dataset.migrateLoading).toBe('false'));
		expect(state().dataset.migrateError).toBe('BFF unreachable');
		expect(state().dataset.migrateOptions).toBe('');

		const bulk = ready();
		bulk.setSelection(['vm-1', 'vm-2']);
		await waitFor(() => expect(state().dataset.selected).toBe('vm-1,vm-2'));
		expect(bulk.migratePreflight.eligible).toHaveLength(0);
		expect(bulk.migratePreflight.skipped[0]?.reason).toBe(
			'Target hosts failed to load; migration is disabled'
		);
		bulk.requestAction('migrate');
		expect(bulk.dialogAction).toBeNull();

		bulk.requestAction('delete');
		await waitFor(() => expect(state().dataset.dialog).toBe('delete'));
		bulk.confirmAction();
		await waitFor(() =>
			expect(state().dataset.results).toBe('vm-1:accepted,vm-2:accepted')
		);
		expect(deleteVm).toHaveBeenCalledTimes(2);
		for (const [req] of vi.mocked(deleteVm).mock.calls) {
			expect(req).toEqual({ vm_id: expect.any(String), requested_by: 'webui' });
		}
		expect(mutateVm).not.toHaveBeenCalled();
		expect(createSnapshot).not.toHaveBeenCalled();
	});

	it('honors the manage capability for workbench preflight and dialog requests', async () => {
		vi.mocked(listNodes).mockResolvedValue(nodeResponse([node('node-1', true), node('node-2', true)]));
		const { bulk: ready } = mountWorkbench(vmItems, { capabilities: { manage: false } });

		await waitFor(() => expect(state().dataset.migrateLoading).toBe('false'));
		const bulk = ready();
		bulk.setMigrateTargetNodeId('node-2');
		bulk.setSelection(['vm-1', 'vm-2']);
		await waitFor(() => expect(state().dataset.migrateTarget).toBe('node-2'));

		expect(bulk.deletePreflight.eligible).toHaveLength(0);
		expect(bulk.migratePreflight.eligible).toHaveLength(0);
		expect(bulk.snapshotPreflight.eligible).toHaveLength(0);
		expect(bulk.snapshotPreflight.skipped[0]?.reason).toBe(
			'Lifecycle actions are unavailable for this session'
		);
		bulk.requestAction('delete');
		bulk.requestAction('migrate');
		bulk.requestAction('snapshot');
		expect(bulk.dialogAction).toBeNull();
	});

	it('exposes reactive capabilities and keeps action bar eligibility aligned with workbench preflight', async () => {
		vi.mocked(listNodes).mockResolvedValue(
			nodeResponse([node('node-1', true), node('node-2', true)])
		);
		const { bulk: ready, rerender, onReady } = mountWorkbench(vmItems, {
			capabilities: { manage: true, migrate: true }
		});

		await waitFor(() => expect(state().dataset.migrateLoading).toBe('false'));
		const bulk = ready();
		expect(bulk.capabilities).toEqual({ manage: true, migrate: true });
		expect(state().dataset.capabilities).toBe('{"manage":true,"migrate":true}');

		bulk.setSelection(['vm-1', 'vm-2']);
		bulk.setMigrateTargetNodeId('node-2');
		await waitFor(() => expect(state().dataset.migrateTarget).toBe('node-2'));
		await waitFor(() => expect(state().dataset.selected).toBe('vm-1,vm-2'));
		expect(bulk.deletePreflight.eligible).toHaveLength(2);
		expect(bulk.migratePreflight.eligible).toHaveLength(1);
		expect((screen.getByTestId('bulk-delete-button') as HTMLButtonElement).disabled).toBe(false);
		expect((screen.getByTestId('bulk-migrate-button') as HTMLButtonElement).disabled).toBe(false);
		expect((screen.getByTestId('bulk-snapshot-button') as HTMLButtonElement).disabled).toBe(false);

		await rerender({
			items: vmItems,
			page,
			urlSearch: '',
			capabilities: { manage: false, migrate: false },
			onReady
		});
		await waitFor(() =>
			expect(state().dataset.capabilities).toBe('{"manage":false,"migrate":false}')
		);
		expect(bulk.deletePreflight.eligible).toHaveLength(0);
		expect(bulk.migratePreflight.eligible).toHaveLength(0);
		expect(bulk.snapshotPreflight.eligible).toHaveLength(0);
		expect(screen.getByTestId('bulk-preflight-delete').dataset.eligible).toBe('0');
		expect(screen.getByTestId('bulk-preflight-migrate').dataset.eligible).toBe('0');
		expect(screen.getByTestId('bulk-preflight-snapshot').dataset.eligible).toBe('0');
		for (const action of ['start', 'shutdown', 'delete', 'migrate', 'snapshot'] as const) {
			expect((screen.getByTestId(`bulk-${action}-button`) as HTMLButtonElement).disabled).toBe(
				true
			);
		}
		expect(screen.getAllByTestId('bulk-skipped-delete')[0]?.textContent).toContain(
			'Lifecycle actions are unavailable for this session'
		);
		expect(screen.getAllByTestId('bulk-skipped-snapshot')[0]?.textContent).toContain(
			'Lifecycle actions are unavailable for this session'
		);
	});

	it('reflects migrate:false from workbench capabilities in migrate preflight and action bar', async () => {
		vi.mocked(listNodes).mockResolvedValue(
			nodeResponse([node('node-1', true), node('node-2', true)])
		);
		const { bulk: ready } = mountWorkbench(vmItems, {
			capabilities: { migrate: false }
		});

		await waitFor(() => expect(state().dataset.migrateLoading).toBe('false'));
		const bulk = ready();
		expect(bulk.capabilities).toEqual({ migrate: false });
		bulk.setSelection(['vm-1', 'vm-2']);
		bulk.setMigrateTargetNodeId('node-2');
		await waitFor(() => expect(state().dataset.migrateTarget).toBe('node-2'));
		await waitFor(() => expect(state().dataset.selected).toBe('vm-1,vm-2'));

		expect(bulk.migratePreflight.eligible).toHaveLength(0);
		expect(bulk.migratePreflight.skipped.map((item) => item.reason)).toEqual([
			'Migration is unavailable for this instance',
			'Migration is unavailable for this instance'
		]);
		expect(screen.getByTestId('bulk-preflight-migrate').dataset.eligible).toBe('0');
		expect((screen.getByTestId('bulk-migrate-button') as HTMLButtonElement).disabled).toBe(true);
		expect(screen.getAllByTestId('bulk-skipped-migrate')[0]?.textContent).toContain(
			'Migration is unavailable for this instance'
		);
		expect((screen.getByTestId('bulk-delete-button') as HTMLButtonElement).disabled).toBe(false);
		expect((screen.getByTestId('bulk-snapshot-button') as HTMLButtonElement).disabled).toBe(false);
		bulk.requestAction('migrate');
		expect(bulk.dialogAction).toBeNull();
	});
});
