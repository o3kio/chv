import { describe, expect, it } from 'vitest';
import type { NodeListItem, VmListItem } from '#lib/bff/types.ts';
import {
	BULK_PHASE_LABELS,
	bulkActionMeta,
	bulkMigrateTargetOptions,
	bulkTaskInvestigationHref,
	bulkVmOperationContext,
	normalizeBulkSnapshotName,
	preflightBulkVmAction,
	resolveBulkTargetView,
	summarizeBulkPhases,
	validateBulkSnapshotName,
	type BulkVmTargetResult
} from './vm-bulk-actions.ts';

function vm(vmId: string, observed: string | null, overrides: Partial<VmListItem> = {}): VmListItem {
	return {
		vm_id: vmId,
		name: `name-${vmId}`,
		node_id: 'node-1',
		power_state: observed ?? 'Running',
		observed_power_state: observed,
		power_state_source: observed ? 'observed' : 'desired',
		health: 'healthy',
		cpu: '2',
		memory: '4 GB',
		volume_count: 1,
		nic_count: 1,
		last_task: 'created',
		...overrides
	};
}

function node(overrides: Partial<NodeListItem> = {}): NodeListItem {
	return {
		node_id: 'node-1',
		name: 'host-1',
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
		schedulable: true,
		...overrides
	};
}

function result(overrides: Partial<BulkVmTargetResult> = {}): BulkVmTargetResult {
	return {
		vmId: 'vm-1',
		name: 'name-vm-1',
		action: 'start',
		apiAction: 'start',
		phase: 'accepted',
		operationId: 'task-1',
		outcomeKey: null,
		message: 'Start instance accepted',
		errorCode: null,
		errorMessage: null,
		attempt: 1,
		updatedAt: 1,
		...overrides
	};
}

describe('bulk instance action preflight', () => {
	it('uses the canonical per-instance rules for start and graceful shutdown', () => {
		const items = [
			vm('vm-stopped', 'Stopped'),
			vm('vm-running', 'Running'),
			vm('vm-paused', 'Paused'),
			vm('vm-failed', 'Failed')
		];
		const start = preflightBulkVmAction('start', items, { role: 'admin', roleResolved: true });
		expect(start.selectedCount).toBe(4);
		expect(start.eligible.map((item) => item.vmId)).toEqual([
			'vm-stopped',
			'vm-paused',
			'vm-failed'
		]);
		expect(start.skipped).toHaveLength(1);
		expect(start.skipped[0]?.vmId).toBe('vm-running');
		expect(start.skipped[0]?.reason).toBe('Already running');
		expect(start.eligible.every((item) => item.apiAction === 'start')).toBe(true);

		const shutdown = preflightBulkVmAction('shutdown', items, {
			role: 'operator',
			roleResolved: true
		});
		expect(shutdown.eligible.map((item) => item.vmId)).toEqual(['vm-running', 'vm-paused']);
		expect(shutdown.eligible.every((item) => item.apiAction === 'stop')).toBe(true);
		expect(shutdown.skipped.map((item) => item.vmId)).toEqual(['vm-stopped', 'vm-failed']);
		expect(shutdown.skipped[0]?.reason).toBe('Instance is stopped');
		expect(bulkActionMeta('shutdown').warning).toMatch(/graceful/i);
		expect(bulkActionMeta('shutdown').warning).toMatch(/not a force power-off/i);
	});

	it('never treats a desired projection as an observed power state', () => {
		const projected = vm('vm-proj', null, {
			power_state: 'Running',
			power_state_source: 'desired',
			observed_power_state: null
		});
		const authority = vm('vm-auth', null, {
			power_state: 'Failed',
			power_state_source: 'authority',
			observed_power_state: null
		});
		const start = preflightBulkVmAction('start', [projected, authority], {
			role: 'admin',
			roleResolved: true
		});
		expect(start.eligible.map((item) => item.vmId)).toEqual(['vm-proj', 'vm-auth']);
		expect(start.selected.find((item) => item.vmId === 'vm-proj')?.powerState).toBe('Unknown');

		const shutdown = preflightBulkVmAction('shutdown', [projected, authority], {
			role: 'admin',
			roleResolved: true
		});
		expect(shutdown.eligible).toHaveLength(0);
		expect(shutdown.skipped.find((item) => item.vmId === 'vm-proj')?.reason).toBe(
			'Power state not observed'
		);
	});

	it('disables mutating bulk preflight for viewers and unresolved roles', () => {
		const items = [vm('vm-stopped', 'Stopped')];
		const viewer = preflightBulkVmAction('start', items, { role: 'viewer', roleResolved: true });
		expect(viewer.eligible).toHaveLength(0);
		expect(viewer.skipped[0]?.reason).toBe('Requires operator or admin role');

		const unresolved = preflightBulkVmAction('start', items, { role: 'admin', roleResolved: false });
		expect(unresolved.eligible).toHaveLength(0);
		expect(unresolved.skipped[0]?.reason).toBe('Checking permissions...');

		const unknown = preflightBulkVmAction('start', items, { role: 'guest', roleResolved: true });
		expect(unknown.eligible).toHaveLength(0);
		expect(unknown.skipped[0]?.reason).toBe('Role not confirmed; sign in again');
	});

	it('deduplicates selected ids and keeps selected count truthful', () => {
		const items = [vm('vm-stopped', 'Stopped'), vm('vm-stopped', 'Stopped')];
		const preflight = preflightBulkVmAction('start', items, { role: 'admin', roleResolved: true });
		expect(preflight.selectedCount).toBe(1);
		expect(preflight.eligible).toHaveLength(1);
	});
});

describe('bulk delete, migrate, and snapshot preflight', () => {
	it('preflights delete for admins regardless of observed power state and gates viewers/manage=false', () => {
		const items = [
			vm('vm-running', 'Running'),
			vm('vm-stopped', 'Stopped'),
			vm('vm-unknown', null, {
				power_state: 'Running',
				power_state_source: 'desired',
				observed_power_state: null
			})
		];
		const admin = preflightBulkVmAction('delete', items, { role: 'admin', roleResolved: true });
		expect(admin.selectedCount).toBe(3);
		expect(admin.eligible.map((item) => item.vmId)).toEqual([
			'vm-running',
			'vm-stopped',
			'vm-unknown'
		]);
		expect(admin.eligible.every((item) => item.apiAction === 'delete')).toBe(true);
		expect(admin.skipped).toHaveLength(0);

		const viewer = preflightBulkVmAction('delete', items, { role: 'viewer', roleResolved: true });
		expect(viewer.eligible).toHaveLength(0);
		expect(viewer.skipped.every((item) => item.reason === 'Requires operator or admin role')).toBe(
			true
		);

		const managedOff = preflightBulkVmAction('delete', items, {
			role: 'admin',
			roleResolved: true,
			capabilities: { manage: false }
		});
		expect(managedOff.eligible).toHaveLength(0);
		expect(managedOff.skipped[0]?.reason).toBe(
			'Lifecycle actions are unavailable for this session'
		);
	});

	it('preflights migrate using state/role rules and skips instances already on the selected target', () => {
		const items = [
			vm('vm-run-1', 'Running', { node_id: 'node-1' }),
			vm('vm-paused-1', 'Paused', { node_id: 'node-1' }),
			vm('vm-run-target', 'Running', { node_id: 'node-2' }),
			vm('vm-stopped', 'Stopped', { node_id: 'node-1' }),
			vm('vm-unknown', null, {
				power_state: 'Running',
				power_state_source: 'desired',
				observed_power_state: null,
				node_id: 'node-1'
			})
		];
		const admin = preflightBulkVmAction('migrate', items, {
			role: 'admin',
			roleResolved: true,
			migrateTargetNodeId: 'node-2'
		});
		expect(admin.eligible.map((item) => item.vmId)).toEqual(['vm-run-1', 'vm-paused-1']);
		expect(admin.eligible.every((item) => item.apiAction === 'migrate')).toBe(true);
		expect(admin.skipped.find((item) => item.vmId === 'vm-run-target')?.reason).toBe(
			'Already on target host node-2'
		);
		expect(admin.skipped.find((item) => item.vmId === 'vm-stopped')?.reason).toBe(
			'Instance is stopped'
		);
		expect(admin.skipped.find((item) => item.vmId === 'vm-unknown')?.reason).toBe(
			'Power state not observed'
		);
	});

	it('refuses migrate without a selected target or when target loading fails, with role/capability precedence', () => {
		const items = [vm('vm-run-1', 'Running', { node_id: 'node-1' })];
		const noTarget = preflightBulkVmAction('migrate', items, { role: 'admin', roleResolved: true });
		expect(noTarget.eligible).toHaveLength(0);
		expect(noTarget.skipped[0]?.reason).toBe('Select a target host to enable migration');

		const loadFailed = preflightBulkVmAction('migrate', items, {
			role: 'admin',
			roleResolved: true,
			migrateTargetNodeId: 'node-2',
			migrateTargetUnavailableReason: 'Target hosts failed to load; migration is disabled'
		});
		expect(loadFailed.eligible).toHaveLength(0);
		expect(loadFailed.skipped[0]?.reason).toBe(
			'Target hosts failed to load; migration is disabled'
		);

		const viewer = preflightBulkVmAction('migrate', items, {
			role: 'viewer',
			roleResolved: true,
			migrateTargetNodeId: 'node-2'
		});
		expect(viewer.eligible).toHaveLength(0);
		expect(viewer.skipped[0]?.reason).toBe('Requires operator or admin role');

		const migrateOff = preflightBulkVmAction('migrate', items, {
			role: 'admin',
			roleResolved: true,
			migrateTargetNodeId: 'node-2',
			capabilities: { migrate: false }
		});
		expect(migrateOff.eligible).toHaveLength(0);
		expect(migrateOff.skipped[0]?.reason).toBe('Migration is unavailable for this instance');
	});

	it('preflights snapshot for all selected rows with shared role/manage gating', () => {
		const items = [
			vm('vm-running', 'Running'),
			vm('vm-stopped', 'Stopped'),
			vm('vm-unknown', null, {
				power_state: 'Running',
				power_state_source: 'desired',
				observed_power_state: null
			})
		];
		const admin = preflightBulkVmAction('snapshot', items, { role: 'operator', roleResolved: true });
		expect(admin.eligible.map((item) => item.vmId)).toEqual([
			'vm-running',
			'vm-stopped',
			'vm-unknown'
		]);
		expect(admin.eligible.every((item) => item.apiAction === 'snapshot')).toBe(true);

		const viewer = preflightBulkVmAction('snapshot', items, { role: 'viewer', roleResolved: true });
		expect(viewer.eligible).toHaveLength(0);
		expect(viewer.skipped[0]?.reason).toBe('Requires operator or admin role');

		const unresolved = preflightBulkVmAction('snapshot', items, {
			role: 'admin',
			roleResolved: false
		});
		expect(unresolved.eligible).toHaveLength(0);
		expect(unresolved.skipped[0]?.reason).toBe('Checking permissions...');

		const unknown = preflightBulkVmAction('snapshot', items, {
			role: 'guest',
			roleResolved: true
		});
		expect(unknown.eligible).toHaveLength(0);
		expect(unknown.skipped[0]?.reason).toBe('Role not confirmed; sign in again');

		const managedOff = preflightBulkVmAction('snapshot', items, {
			role: 'admin',
			roleResolved: true,
			capabilities: { manage: false }
		});
		expect(managedOff.eligible).toHaveLength(0);
		expect(managedOff.skipped[0]?.reason).toBe(
			'Lifecycle actions are unavailable for this session'
		);
	});

	it('validates the shared explicit snapshot name and trims only the sent name', () => {
		expect(validateBulkSnapshotName('')).toBe('Snapshot name is required');
		expect(validateBulkSnapshotName('   ')).toBe('Snapshot name is required');
		expect(validateBulkSnapshotName(null)).toBe('Snapshot name is required');
		expect(validateBulkSnapshotName(undefined)).toBe('Snapshot name is required');
		expect(validateBulkSnapshotName('nightly-1')).toBeNull();
		expect(normalizeBulkSnapshotName('  nightly-1  ')).toBe('nightly-1');
	});

	it('keeps warnings truthful for delete, migrate, and snapshot', () => {
		const del = bulkActionMeta('delete').warning;
		expect(del).toMatch(/cannot be undone/i);
		expect(del).toMatch(/does not delete its volumes or their data/i);
		expect(del).toMatch(/unselected instances/i);

		const migrate = bulkActionMeta('migrate').warning;
		expect(migrate).toMatch(/stop-the-world/i);
		expect(migrate).toMatch(/paused first/i);
		expect(migrate).toMatch(/live migration is not available/i);
		expect(migrate).toMatch(/no fallback to another host/i);
		expect(migrate).toMatch(/already on the target host are skipped/i);

		const snapshot = bulkActionMeta('snapshot').warning;
		expect(snapshot).toMatch(/same explicit snapshot name/i);
		expect(snapshot).toMatch(/not available until its task completes/i);
		expect(snapshot).toMatch(/include guest memory and device state/i);
		expect(snapshot).not.toMatch(/crash-consistent/i);
		expect(snapshot).toMatch(/unselected instances/i);
	});

	it('filters migration target options to schedulable hosts and deduplicates ids', () => {
		const options = bulkMigrateTargetOptions([
			node({ node_id: 'node-1', name: 'host-1', schedulable: true }),
			node({ node_id: 'node-2', name: 'host-2', schedulable: false }),
			node({ node_id: 'node-3', name: '  ', schedulable: true }),
			node({ node_id: 'node-1', name: 'host-1 duplicate', schedulable: true }),
			node({ node_id: 'node-4', name: 'host-4', schedulable: undefined }),
			node({ node_id: 'node-5', name: 'host-5', schedulable: true })
		]);
		expect(options).toEqual([
			{ nodeId: 'node-1', name: 'host-1', label: 'host-1 (node-1)' },
			{ nodeId: 'node-3', name: 'node-3', label: 'node-3 (node-3)' },
			{ nodeId: 'node-5', name: 'host-5', label: 'host-5 (node-5)' }
		]);
	});

	it('builds the existing CreateSnapshot operation context without inventing extra fields', () => {
		const snapshot = bulkVmOperationContext('snapshot', { id: 'vm-1', name: 'web' });
		expect(snapshot).toMatchObject({
			action: 'CreateSnapshot',
			actionLabel: 'Create snapshot',
			targetKind: 'vm',
			targetId: 'vm-1',
			targetLabel: 'web',
			pendingNote: 'The snapshot is not available until the task completes.',
			expectOperationReference: true
		});
		const del = bulkVmOperationContext('delete', { id: 'vm-1', name: 'web' });
		expect(del).toMatchObject({ action: 'DeleteVm', actionLabel: 'Delete instance', targetKind: 'vm' });
	});
});

describe('bulk instance action outcomes', () => {
	it('keeps accepted work pending and reflects terminal updates from the outcome store', () => {
		const accepted = result();
		const pending = resolveBulkTargetView(accepted, [
			{
				key: 'request:1',
				operationId: 'task-1',
				phase: 'accepted-running',
				message: 'Start instance accepted for name-vm-1 — task task-1 is pending.'
			}
		]);
		expect(pending.phase).toBe('accepted');
		expect(BULK_PHASE_LABELS[pending.phase]).toBe('Accepted — pending');
		expect(pending.taskHref).toBe('/tasks/task-1');
		expect(pending.retryable).toBe(false);

		const completed = resolveBulkTargetView(accepted, [
			{ key: 'op:task-1', operationId: 'task-1', phase: 'terminal-success', message: 'Completed' }
		]);
		expect(completed.phase).toBe('terminal-success');
		expect(completed.taskHref).toBe('/tasks/task-1');

		const failed = resolveBulkTargetView(accepted, [
			{
				key: 'op:task-1',
				operationId: 'task-1',
				phase: 'terminal-failure',
				message: 'Failed',
				errorCode: 'AGENT_REJECTED'
			}
		]);
		expect(failed.phase).toBe('terminal-failure');
		expect(failed.errorCode).toBe('AGENT_REJECTED');
		expect(failed.retryable).toBe(false);
	});

	it('allows retry only for deliberate rejected requests without an operation id', () => {
		const rejected = resolveBulkTargetView(
			result({
				phase: 'rejected',
				operationId: null,
				message: 'Rejected',
				errorCode: 'BUSY'
			}),
			[]
		);
		expect(rejected.retryable).toBe(true);
		expect(rejected.taskHref).toBeNull();
		expect(bulkTaskInvestigationHref('vm-1')).toBe('/tasks?query=vm-1');

		const ambiguous = resolveBulkTargetView(
			result({ phase: 'ambiguous', operationId: null }),
			[]
		);
		expect(ambiguous.retryable).toBe(false);
		const terminalRejected = resolveBulkTargetView(
			result({ phase: 'rejected', operationId: 'task-9' }),
			[]
		);
		expect(terminalRejected.retryable).toBe(false);
	});

	it('never reports an all-success summary while work is pending and marks mixed results', () => {
		const pending = summarizeBulkPhases(['accepted', 'accepted']);
		expect(pending.headline).toBe('Accepted — pending completion');
		expect(pending.mixed).toBe(false);
		expect(pending.detail).not.toMatch(/0 pending/);

		const mixed = summarizeBulkPhases(['terminal-success', 'accepted', 'rejected']);
		expect(mixed.mixed).toBe(true);
		expect(mixed.headline).toBe('Mixed outcomes — some requested work is still pending');
		expect(mixed.counts.completed).toBe(1);
		expect(mixed.counts.accepted).toBe(1);
		expect(mixed.counts.rejected).toBe(1);
		expect(mixed.pendingCount).toBe(1);

		const allDone = summarizeBulkPhases(['terminal-success', 'terminal-success']);
		expect(allDone.headline).toBe('All requests completed');
		expect(allDone.tone).toBe('success');

		const stopped = summarizeBulkPhases(['not-submitted', 'not-submitted']);
		expect(stopped.headline).toBe('Submissions stopped — no requests sent');
	});
});
