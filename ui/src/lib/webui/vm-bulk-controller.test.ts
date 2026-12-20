import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/env/public', () => ({ PUBLIC_CHV_API_BASE_URL: '' }));
vi.mock('$app/navigation', () => ({ goto: vi.fn(), refreshAll: vi.fn() }));
vi.mock('#lib/bff/tasks.ts', () => ({ getTask: vi.fn() }));
vi.mock('#lib/api/client.ts', () => ({ getStoredToken: vi.fn(() => 'token') }));
vi.mock('#lib/bff/vms.ts', () => ({ mutateVm: vi.fn() }));
vi.mock('#lib/stores/mutation.svelte.ts', () => ({
	mutateWithRefresh: vi.fn(),
	isMutationOutcomeError: (err: unknown) =>
		Boolean(err && typeof err === 'object' && 'outcomePhase' in err)
}));

import type { VmListItem } from '#lib/bff/types.ts';
import { mutateVm } from '#lib/bff/vms.ts';
import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
import { preflightBulkVmAction, type BulkVmAction } from './vm-bulk-actions.ts';
import { VmBulkController } from './vm-bulk-controller.svelte.ts';

function vm(vmId: string, observed = 'Stopped'): VmListItem {
	return {
		vm_id: vmId,
		name: `name-${vmId}`,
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

function preflight(action: BulkVmAction, items: VmListItem[]) {
	return preflightBulkVmAction(action, items, { role: 'admin', roleResolved: true });
}

const tick = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

function acceptForRequest() {
	vi.mocked(mutateVm).mockImplementation(async (req) => ({
		accepted: true,
		task_id: `task-${req.vm_id}-${req.action}`,
		vm_id: req.vm_id,
		summary: 'accepted'
	}));
}

describe('VmBulkController', () => {
	beforeEach(() => {
		vi.clearAllMocks();
		operationOutcomes.clear();
	});

	afterEach(() => {
		vi.restoreAllMocks();
		operationOutcomes.clear();
	});

	it('sends at most one deliberate request per eligible resource with bounded concurrency', async () => {
		acceptForRequest();
		const gates: Array<() => void> = [];
		let active = 0;
		let maxActive = 0;
		vi.mocked(mutateWithRefresh).mockImplementation(async (fn) => {
			active += 1;
			maxActive = Math.max(maxActive, active);
			const raw = await fn();
			await new Promise<void>((resolve) => gates.push(resolve));
			active -= 1;
			return raw;
		});

		const items = ['vm-1', 'vm-2', 'vm-3', 'vm-4', 'vm-5', 'vm-6'].map((id) => vm(id));
		const controller = new VmBulkController();
		expect(controller.start('start', preflight('start', items))).toBe(true);

		expect(mutateWithRefresh).toHaveBeenCalledTimes(3);
		expect(maxActive).toBe(3);
		expect(controller.results.filter((r) => r.phase === 'queued')).toHaveLength(3);
		expect(controller.results.filter((r) => r.phase === 'submitting')).toHaveLength(3);

		for (let guard = 0; guard < 30 && controller.isSubmitting; guard += 1) {
			while (gates.length > 0) gates.shift()?.();
			await tick();
		}

		expect(controller.isSubmitting).toBe(false);
		expect(maxActive).toBeLessThanOrEqual(3);
		expect(mutateVm).toHaveBeenCalledTimes(6);
		const targets = vi.mocked(mutateVm).mock.calls.map(([req]) => req.vm_id).sort();
		expect(targets).toEqual(items.map((item) => item.vm_id));
		for (const [req, token] of vi.mocked(mutateVm).mock.calls) {
			expect(req).toMatchObject({ action: 'start', force: false });
			expect(token).toBe('token');
		}
		const opts = vi.mocked(mutateWithRefresh).mock.calls[0]?.[1];
		expect(opts).toMatchObject({
			patterns: ['vms:'],
			operation: expect.objectContaining({
				action: 'StartVm',
				actionLabel: 'Start instance',
				targetKind: 'vm',
				expectOperationReference: true
			})
		});
		expect(controller.results.every((r) => r.phase === 'accepted')).toBe(true);
		expect(controller.results.every((r) => r.operationId?.startsWith('task-'))).toBe(true);
	});

	it('maps graceful shutdown to stop with force:false and never force power-off', async () => {
		acceptForRequest();
		vi.mocked(mutateWithRefresh).mockImplementation(async (fn) => fn());
		const controller = new VmBulkController();
		const items = [vm('vm-run-1', 'Running'), vm('vm-run-2', 'Running')];
		expect(controller.start('shutdown', preflight('shutdown', items))).toBe(true);
		for (let i = 0; i < 5; i += 1) await tick();
		expect(mutateVm).toHaveBeenCalledTimes(2);
		for (const [req] of vi.mocked(mutateVm).mock.calls) {
			expect(req).toMatchObject({ action: 'stop', force: false });
		}
		const opts = vi.mocked(mutateWithRefresh).mock.calls[0]?.[1];
		expect(opts?.operation).toMatchObject({ action: 'StopVm', actionLabel: 'Shutdown instance' });
	});

	it('stops queued submissions without cancelling accepted or in-flight work', async () => {
		acceptForRequest();
		const gates: Array<() => void> = [];
		vi.mocked(mutateWithRefresh).mockImplementation(async (fn) => {
			const raw = await fn();
			await new Promise<void>((resolve) => gates.push(resolve));
			return raw;
		});
		const controller = new VmBulkController();
		const items = ['vm-1', 'vm-2', 'vm-3', 'vm-4', 'vm-5'].map((id) => vm(id));
		expect(controller.start('start', preflight('start', items))).toBe(true);
		expect(mutateVm).toHaveBeenCalledTimes(3);
		expect(controller.hasQueued).toBe(true);

		expect(controller.stopSubmissions()).toBe(true);
		expect(controller.run?.stopped).toBe(true);
		expect(controller.results.filter((r) => r.phase === 'not-submitted')).toHaveLength(2);
		expect(controller.hasQueued).toBe(false);

		await tick();
		while (gates.length > 0) gates.shift()?.();
		for (let i = 0; i < 10; i += 1) await tick();

		expect(mutateVm).toHaveBeenCalledTimes(3);
		expect(controller.results.filter((r) => r.phase === 'accepted')).toHaveLength(3);
		expect(controller.results.filter((r) => r.phase === 'not-submitted')).toHaveLength(2);
		expect(controller.results.find((r) => r.phase === 'not-submitted')?.message).toMatch(
			 /no request was sent/i
		);
		expect(controller.results.find((r) => r.phase === 'not-submitted')?.message).toMatch(
			/accepted work continues/i
		);
	});

	it('retries only deliberate rejected failures that are still eligible', async () => {
		let attempt = 0;
		acceptForRequest();
		vi.mocked(mutateWithRefresh).mockImplementation(async (fn) => {
			const raw = await fn();
			attempt += 1;
			if (attempt <= 2) {
				throw Object.assign(new Error('instance busy'), { code: 'VM_BUSY' });
			}
			return raw;
		});
		const controller = new VmBulkController();
		const items = [vm('vm-1'), vm('vm-2')];
		expect(controller.start('start', preflight('start', items))).toBe(true);
		for (let i = 0; i < 10; i += 1) await tick();
		expect(controller.results.every((r) => r.phase === 'rejected')).toBe(true);
		expect(controller.results.every((r) => r.operationId === null)).toBe(true);
		expect(mutateVm).toHaveBeenCalledTimes(2);

		const retryPreflight = preflight('start', [vm('vm-1')]);
		expect(controller.retryRejected(retryPreflight.eligible)).toBe(true);
		for (let i = 0; i < 10; i += 1) await tick();

		expect(mutateVm).toHaveBeenCalledTimes(3);
		const retried = controller.results.find((r) => r.vmId === 'vm-1');
		const untouched = controller.results.find((r) => r.vmId === 'vm-2');
		expect(retried).toMatchObject({ phase: 'accepted', attempt: 2 });
		expect(untouched).toMatchObject({ phase: 'rejected', attempt: 1 });
		expect(controller.run?.retryCount).toBe(1);
	});

	it('never retries an ineligible item and maps ambiguous failures as unknown', async () => {
		vi.mocked(mutateWithRefresh).mockRejectedValue({
			message: 'Outcome unknown',
			outcomePhase: 'ambiguous',
			outcomeKey: 'request:9',
			operationId: null,
			code: 'TIMEOUT'
		});
		const controller = new VmBulkController();
		expect(controller.start('start', preflight('start', [vm('vm-1')]))).toBe(true);
		for (let i = 0; i < 5; i += 1) await tick();
		expect(controller.results[0]).toMatchObject({
			phase: 'ambiguous',
			operationId: null,
			errorCode: 'TIMEOUT'
		});
		const notEligible = preflightBulkVmAction('start', [vm('vm-1', 'Running')], {
			role: 'admin',
			roleResolved: true
		});
		expect(controller.retryRejected(notEligible.eligible)).toBe(false);
		expect(mutateWithRefresh).toHaveBeenCalledTimes(1);
	});

	it('discards late results after a session reset and ignores duplicate starts', async () => {
		acceptForRequest();
		const gates: Array<() => void> = [];
		vi.mocked(mutateWithRefresh).mockImplementation(async (fn) => {
			const raw = await fn();
			await new Promise<void>((resolve) => gates.push(resolve));
			return raw;
		});
		const controller = new VmBulkController();
		const pf = preflight('start', [vm('vm-1')]);
		expect(controller.start('start', pf)).toBe(true);
		expect(controller.start('start', pf)).toBe(false);
		expect(mutateVm).toHaveBeenCalledTimes(1);

		operationOutcomes.clear();
		await tick();
		while (gates.length > 0) gates.shift()?.();
		for (let i = 0; i < 5; i += 1) await tick();

		expect(controller.results).toEqual([]);
		expect(controller.run).toBeNull();
		expect(controller.isSubmitting).toBe(false);
	});
});
