import { describe, expect, it } from 'vitest';
import type { VmListItem } from '#lib/bff/types.ts';
import {
	BULK_PHASE_LABELS,
	bulkActionMeta,
	bulkTaskInvestigationHref,
	preflightBulkVmAction,
	resolveBulkTargetView,
	summarizeBulkPhases,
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
