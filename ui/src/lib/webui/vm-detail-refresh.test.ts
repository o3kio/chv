import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/env/public', () => ({ PUBLIC_CHV_API_BASE_URL: '' }));
vi.mock('$app/navigation', () => ({ goto: vi.fn(), refreshAll: vi.fn() }));
vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn(() => 'token')
}));
vi.mock('#lib/bff/vms.ts', () => ({
	getVm: vi.fn()
}));
vi.mock('#lib/bff/tasks.ts', () => ({
	getTask: vi.fn()
}));
vi.mock('#lib/stores/api-cache.svelte.ts', () => ({
	cachedFetch: vi.fn(),
	DETAIL_TTL: 60_000
}));

import type { VmSummary } from '#lib/bff/types.ts';
import { getVm } from '#lib/bff/vms.ts';
import { cachedFetch, DETAIL_TTL } from '#lib/stores/api-cache.svelte.ts';
import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
import { toast } from '#lib/stores/toast.svelte.ts';
import {
	buildDetailModel,
	classifyVmDetailLoadError,
	type VmDetailModel
} from './vm-detail-model.ts';
import {
	DETAIL_IDLE_POLL_MS,
	DETAIL_PENDING_TIMEOUT_MS,
	DETAIL_TIMEOUT_NOTICE,
	DETAIL_TRANSITION_POLL_MS,
	VmDetailRefreshController
} from './vm-detail-refresh.svelte.ts';

function vmResponse(overrides: Partial<VmSummary> = {}): { summary: VmSummary } {
	return {
		summary: {
			vm_id: 'vm-1',
			name: 'web-server',
			node_id: 'node-1',
			power_state: 'stopped',
			desired_power_state: 'stopped',
			desired_generation: 1,
			observed_power_state: 'stopped',
			power_state_source: 'observed',
			health: 'healthy',
			cpu: '2',
			memory: '4 GiB',
			recent_tasks: [],
			attached_volumes: [],
			attached_nics: [],
			snapshot_count: 0,
			...overrides
		}
	};
}

function detailFrom(overrides: Partial<VmSummary> = {}) {
	return buildDetailModel(vmResponse(overrides).summary, 'summary');
}

function detailError(overrides: Partial<VmDetailModel> = {}): VmDetailModel {
	return {
		...buildDetailModel(null, 'summary'),
		state: 'error',
		errorMessage: 'load failed',
		errorKind: 'transient',
		errorStatus: 503,
		...overrides
	};
}

function createVisibilityDocument(initialHidden = false) {
	let hidden = initialHidden;
	const listeners = new Set<EventListener>();
	const doc = {
		get hidden() {
			return hidden;
		},
		addEventListener: vi.fn((type: string, listener: EventListener) => {
			if (type === 'visibilitychange') listeners.add(listener);
		}),
		removeEventListener: vi.fn((type: string, listener: EventListener) => {
			if (type === 'visibilitychange') listeners.delete(listener);
		}),
		setHidden(next: boolean) {
			hidden = next;
			const event = new Event('visibilitychange');
			for (const listener of listeners) listener(event);
		}
	};
	return doc as typeof doc & Pick<Document, 'hidden' | 'addEventListener' | 'removeEventListener'>;
}

function createController(
	initial = detailFrom(),
	visibilityDocument: ReturnType<typeof createVisibilityDocument> | null = null,
	getVmId: () => string = () => 'vm-1'
) {
	return new VmDetailRefreshController({
		getVmId,
		getCurrentTab: () => 'summary',
		initialDetail: initial,
		visibilityDocument
	});
}

function flushMicrotasks() {
	return Promise.resolve()
		.then(() => Promise.resolve())
		.then(() => Promise.resolve());
}

describe('VmDetailRefreshController', () => {
	beforeEach(() => {
		vi.useFakeTimers();
		vi.clearAllMocks();
		operationOutcomes.clear();
		toast.clear();
		vi.mocked(cachedFetch).mockImplementation(
			((_key: string, fetcher: () => Promise<unknown>) => fetcher()) as typeof cachedFetch
		);
		vi.mocked(getVm).mockResolvedValue(vmResponse());
	});

	afterEach(() => {
		vi.clearAllTimers();
		vi.useRealTimers();
		operationOutcomes.clear();
		toast.clear();
	});

	it('polls every 10s while idle and every 2s while transitioning', async () => {
		expect(DETAIL_IDLE_POLL_MS).toBe(10_000);
		expect(DETAIL_TRANSITION_POLL_MS).toBe(2_000);

		const controller = createController();
		controller.start();

		await vi.advanceTimersByTimeAsync(DETAIL_IDLE_POLL_MS - 1);
		expect(getVm).not.toHaveBeenCalled();
		await vi.advanceTimersByTimeAsync(1);
		expect(getVm).toHaveBeenCalledTimes(1);
		expect(cachedFetch).toHaveBeenCalledWith(
			'vms:detail:vm-1',
			expect.any(Function),
			DETAIL_TTL,
			{ force: true }
		);

		await vi.advanceTimersByTimeAsync(DETAIL_IDLE_POLL_MS - 1);
		expect(getVm).toHaveBeenCalledTimes(1);
		await vi.advanceTimersByTimeAsync(1);
		expect(getVm).toHaveBeenCalledTimes(2);

		vi.mocked(getVm).mockResolvedValue(
			vmResponse({
				power_state: 'running',
				desired_power_state: 'running',
				observed_power_state: 'running'
			})
		);
		expect(controller.beginAction('start')).toBe(true);
		await vi.advanceTimersByTimeAsync(DETAIL_TRANSITION_POLL_MS - 1);
		expect(getVm).toHaveBeenCalledTimes(2);
		await vi.advanceTimersByTimeAsync(1);
		expect(getVm).toHaveBeenCalledTimes(3);
		expect(controller.pendingAction).toBeNull();
		expect(controller.detail.summary.observed_power_state).toBe('running');

		await vi.advanceTimersByTimeAsync(DETAIL_IDLE_POLL_MS - 1);
		expect(getVm).toHaveBeenCalledTimes(3);
		await vi.advanceTimersByTimeAsync(1);
		expect(getVm).toHaveBeenCalledTimes(4);
		controller.destroy();
	});

	it('pauses polling while the document is hidden and resumes when visible', async () => {
		const doc = createVisibilityDocument();
		const controller = createController(detailFrom(), doc);
		controller.start();
		expect(controller.beginAction('start')).toBe(true);

		await vi.advanceTimersByTimeAsync(DETAIL_TRANSITION_POLL_MS);
		expect(getVm).toHaveBeenCalledTimes(1);
		expect(controller.pendingAction).toBe('start');

		doc.setHidden(true);
		await vi.advanceTimersByTimeAsync(20_000);
		expect(getVm).toHaveBeenCalledTimes(1);

		doc.setHidden(false);
		await vi.advanceTimersByTimeAsync(DETAIL_TRANSITION_POLL_MS - 1);
		expect(getVm).toHaveBeenCalledTimes(1);
		await vi.advanceTimersByTimeAsync(1);
		expect(getVm).toHaveBeenCalledTimes(2);

		controller.destroy();
		expect(doc.removeEventListener).toHaveBeenCalledWith(
			'visibilitychange',
			expect.any(Function)
		);
		await vi.advanceTimersByTimeAsync(20_000);
		expect(getVm).toHaveBeenCalledTimes(2);
	});

	it('clears pending start only once the observed running target arrives', async () => {
		vi.mocked(getVm).mockResolvedValue(vmResponse());
		const controller = createController();
		controller.start();
		expect(controller.beginAction('start')).toBe(true);
		expect(controller.pendingAction).toBe('start');

		await vi.advanceTimersByTimeAsync(DETAIL_TRANSITION_POLL_MS);
		expect(controller.pendingAction).toBe('start');

		vi.mocked(getVm).mockResolvedValue(
			vmResponse({
				power_state: 'running',
				desired_power_state: 'running',
				observed_power_state: 'running'
			})
		);
		await vi.advanceTimersByTimeAsync(DETAIL_TRANSITION_POLL_MS);
		expect(controller.pendingAction).toBeNull();
		expect(controller.notice).toBeNull();
		expect(controller.detail.summary.observed_power_state).toBe('running');
		controller.destroy();
	});

	it('clears pending pause on observed Paused and pending resume on observed Running', async () => {
		const running = {
			power_state: 'running',
			desired_power_state: 'running',
			observed_power_state: 'running'
		};
		const paused = {
			power_state: 'paused',
			desired_power_state: 'paused',
			observed_power_state: 'paused'
		};
		vi.mocked(getVm).mockResolvedValue(vmResponse(running));
		const controller = createController(detailFrom(running));
		controller.start();
		expect(controller.beginAction('pause')).toBe(true);
		await vi.advanceTimersByTimeAsync(DETAIL_TRANSITION_POLL_MS);
		expect(controller.pendingAction).toBe('pause');

		vi.mocked(getVm).mockResolvedValue(vmResponse(paused));
		await vi.advanceTimersByTimeAsync(DETAIL_TRANSITION_POLL_MS);
		expect(controller.pendingAction).toBeNull();
		expect(controller.detail.summary.observed_power_state).toBe('paused');

		expect(controller.beginAction('resume')).toBe(true);
		await vi.advanceTimersByTimeAsync(DETAIL_TRANSITION_POLL_MS);
		expect(controller.pendingAction).toBe('resume');

		vi.mocked(getVm).mockResolvedValue(vmResponse(running));
		await vi.advanceTimersByTimeAsync(DETAIL_TRANSITION_POLL_MS);
		expect(controller.pendingAction).toBeNull();
		expect(controller.detail.summary.observed_power_state).toBe('running');
		controller.destroy();
	});

	it('clears pending on a correlated terminal task without waiting for the observation', async () => {
		vi.mocked(getVm).mockResolvedValue(
			vmResponse({
				power_state: 'running',
				desired_power_state: 'running',
				observed_power_state: 'running'
			})
		);
		const controller = createController(
			detailFrom({
				power_state: 'running',
				desired_power_state: 'running',
				observed_power_state: 'running'
			})
		);
		controller.start();
		await expect(
			controller.runPendingAction('restart', async () => ({
				ok: true,
				taskId: 'task-restart-1',
				outcomePhase: null
			}))
		).resolves.toBe(true);
		expect(controller.pendingAction).toBe('restart');

		await vi.advanceTimersByTimeAsync(DETAIL_TRANSITION_POLL_MS);
		expect(controller.pendingAction).toBe('restart');

		operationOutcomes.recordTerminalTask({
			task_id: 'task-restart-1',
			status: 'Succeeded',
			summary: 'RebootVm',
			resource_kind: 'vm',
			resource_id: 'vm-1'
		});
		controller.reconcilePending();
		expect(controller.pendingAction).toBeNull();
		expect(controller.notice).toBeNull();
		controller.destroy();
	});

	it('clears pending after the 60s timeout and shows the non-blocking notice', async () => {
		vi.mocked(getVm).mockResolvedValue(
			vmResponse({
				power_state: 'running',
				desired_power_state: 'running',
				observed_power_state: 'running'
			})
		);
		const controller = createController(
			detailFrom({
				power_state: 'running',
				desired_power_state: 'running',
				observed_power_state: 'running'
			})
		);
		controller.start();
		expect(controller.beginAction('restart')).toBe(true);

		await vi.advanceTimersByTimeAsync(DETAIL_PENDING_TIMEOUT_MS - 1);
		expect(controller.pendingAction).toBe('restart');
		expect(controller.notice).toBeNull();

		await vi.advanceTimersByTimeAsync(1);
		expect(controller.pendingAction).toBeNull();
		expect(controller.notice).toBe('State not yet observed; still refreshing');
		expect(controller.notice).toBe(DETAIL_TIMEOUT_NOTICE);
		expect(controller.detail.state).toBe('ready');
		controller.destroy();
	});

	it('keeps the last good detail when a poll fails', async () => {
		const controller = createController();
		controller.start();
		vi.mocked(getVm).mockRejectedValueOnce(new Error('detail unavailable'));

		await vi.advanceTimersByTimeAsync(DETAIL_IDLE_POLL_MS);
		expect(controller.detail.state).toBe('ready');
		expect(controller.detail.summary.vm_id).toBe('vm-1');
		expect(controller.detail.summary.observed_power_state).toBe('stopped');
		controller.destroy();
	});

	it('ignores late responses after destroy or a VM change', async () => {
		let resolveFirst!: (value: { summary: VmSummary }) => void;
		vi.mocked(getVm).mockImplementationOnce(
			() =>
				new Promise<{ summary: VmSummary }>((resolve) => {
					resolveFirst = resolve;
				})
		);
		const controller = createController();
		controller.start();
		expect(controller.beginAction('start')).toBe(true);
		await vi.advanceTimersByTimeAsync(DETAIL_TRANSITION_POLL_MS);
		expect(getVm).toHaveBeenCalledTimes(1);

		controller.destroy();
		resolveFirst(
			vmResponse({
				power_state: 'running',
				desired_power_state: 'running',
				observed_power_state: 'running'
			})
		);
		await flushMicrotasks();
		expect(controller.detail.summary.observed_power_state).toBe('stopped');

		let currentVmId = 'vm-1';
		let resolveSecond!: (value: { summary: VmSummary }) => void;
		const changing = createController(detailFrom(), null, () => currentVmId);
		changing.start();
		expect(changing.beginAction('start')).toBe(true);
		vi.mocked(getVm).mockImplementationOnce(
			() =>
				new Promise<{ summary: VmSummary }>((resolve) => {
					resolveSecond = resolve;
				})
		);
		await vi.advanceTimersByTimeAsync(DETAIL_TRANSITION_POLL_MS);
		expect(getVm).toHaveBeenCalledTimes(2);

		currentVmId = 'vm-2';
		const nextDetail = buildDetailModel(
			vmResponse({
				vm_id: 'vm-2',
				name: 'other-vm',
				power_state: 'stopped',
				desired_power_state: 'stopped',
				observed_power_state: 'stopped'
			}).summary,
			'summary'
		);
		changing.syncIncomingDetail(nextDetail, 'vm-2');
		resolveSecond(
			vmResponse({
				power_state: 'running',
				desired_power_state: 'running',
				observed_power_state: 'running'
			})
		);
		await flushMicrotasks();
		expect(changing.detail.summary.vm_id).toBe('vm-2');
		expect(changing.detail.summary.observed_power_state).toBe('stopped');
		expect(changing.pendingAction).toBeNull();
		changing.destroy();
	});

	it('keeps restart pending through stopping and clears only when running returns', async () => {
		const running = {
			power_state: 'running',
			desired_power_state: 'running',
			observed_power_state: 'running'
		};
		vi.mocked(getVm).mockResolvedValue(vmResponse(running));
		const controller = createController(detailFrom(running));
		controller.start();
		await expect(
			controller.runPendingAction('restart', async () => ({
				ok: true,
				taskId: 'task-restart-pass',
				outcomePhase: null
			}))
		).resolves.toBe(true);
		expect(controller.pendingAction).toBe('restart');

		// An unchanged first poll must not clear an already-running restart.
		await vi.advanceTimersByTimeAsync(DETAIL_TRANSITION_POLL_MS);
		expect(controller.pendingAction).toBe('restart');

		vi.mocked(getVm).mockResolvedValue(
			vmResponse({
				power_state: 'stopping',
				desired_power_state: 'running',
				observed_power_state: 'stopping'
			})
		);
		await vi.advanceTimersByTimeAsync(DETAIL_TRANSITION_POLL_MS);
		expect(controller.detail.summary.observed_power_state).toBe('stopping');
		expect(controller.pendingAction).toBe('restart');

		vi.mocked(getVm).mockResolvedValue(vmResponse(running));
		await vi.advanceTimersByTimeAsync(DETAIL_TRANSITION_POLL_MS);
		expect(controller.detail.summary.observed_power_state).toBe('running');
		expect(controller.pendingAction).toBeNull();
		expect(controller.notice).toBeNull();
		controller.destroy();
	});

	it('pauses the pending timeout while hidden and resumes remaining time when visible', async () => {
		const doc = createVisibilityDocument();
		const controller = createController(detailFrom(), doc);
		controller.start();
		expect(controller.beginAction('start')).toBe(true);

		await vi.advanceTimersByTimeAsync(10_000);
		const callsBeforeHide = vi.mocked(getVm).mock.calls.length;
		expect(callsBeforeHide).toBeGreaterThan(0);
		doc.setHidden(true);

		// More than the full timeout elapses while hidden; polling and timeout stay paused.
		await vi.advanceTimersByTimeAsync(90_000);
		expect(controller.pendingAction).toBe('start');
		expect(controller.notice).toBeNull();
		expect(controller.detail.state).toBe('ready');
		expect(vi.mocked(getVm).mock.calls.length).toBe(callsBeforeHide);

		doc.setHidden(false);
		await vi.advanceTimersByTimeAsync(DETAIL_PENDING_TIMEOUT_MS - 10_000 - 1);
		expect(controller.pendingAction).toBe('start');
		expect(controller.notice).toBeNull();
		await vi.advanceTimersByTimeAsync(1);
		expect(controller.pendingAction).toBeNull();
		expect(controller.notice).toBe(DETAIL_TIMEOUT_NOTICE);
		controller.destroy();
	});

	it('clears the timeout notice when the target observation later arrives', async () => {
		const controller = createController(detailFrom());
		controller.start();
		expect(controller.beginAction('start')).toBe(true);

		await vi.advanceTimersByTimeAsync(DETAIL_PENDING_TIMEOUT_MS);
		expect(controller.pendingAction).toBeNull();
		expect(controller.notice).toBe(DETAIL_TIMEOUT_NOTICE);

		await vi.advanceTimersByTimeAsync(DETAIL_IDLE_POLL_MS);
		expect(controller.notice).toBe(DETAIL_TIMEOUT_NOTICE);

		vi.mocked(getVm).mockResolvedValue(
			vmResponse({
				power_state: 'running',
				desired_power_state: 'running',
				observed_power_state: 'running'
			})
		);
		await vi.advanceTimersByTimeAsync(DETAIL_IDLE_POLL_MS);
		expect(controller.detail.summary.observed_power_state).toBe('running');
		expect(controller.notice).toBeNull();
		controller.destroy();
	});

	it('retains the last ready detail only for transient refresh failures while adopting tab changes', () => {
		const controller = createController(detailFrom());
		controller.start();
		const readySummary = controller.detail.summary;
		controller.syncIncomingDetail(
			detailError({
				currentTab: 'metrics',
				errorKind: 'transient',
				errorStatus: 503,
				errorMessage: 'temporarily unavailable'
			}),
			'vm-1'
		);
		expect(controller.detail.state).toBe('ready');
		expect(controller.detail.summary).toBe(readySummary);
		expect(controller.detail.currentTab).toBe('metrics');
		expect(controller.detail.errorMessage).toBeUndefined();
		controller.destroy();
	});

	it('retains ready detail and adopts tab changes for cache invalidation and supersession load errors', () => {
		const controller = createController(detailFrom());
		controller.start();
		const readySummary = controller.detail.summary;
		const cases = [
			{
				code: 'CACHE_INVALIDATED',
				message: 'Request was invalidated before it settled',
				tab: 'metrics'
			},
			{
				code: 'CACHE_SUPERSEDED',
				message: 'Request was superseded by a newer fetch for this key',
				tab: 'tasks'
			}
		];
		for (const { code, message, tab } of cases) {
			const failure = classifyVmDetailLoadError(Object.assign(new Error(message), { code }));
			expect(failure).toEqual({ kind: 'transient', status: null });
			controller.syncIncomingDetail(
				detailError({
					currentTab: tab,
					errorKind: failure.kind,
					errorStatus: failure.status,
					errorMessage: message
				}),
				'vm-1'
			);
			expect(controller.detail.state).toBe('ready');
			expect(controller.detail.summary).toBe(readySummary);
			expect(controller.detail.currentTab).toBe(tab);
			expect(controller.detail.errorKind).toBeUndefined();
		}

		controller.syncIncomingDetail(
			detailError({
				currentTab: 'console',
				errorKind: 'definitive',
				errorStatus: 400,
				errorMessage: 'invalid request'
			}),
			'vm-1'
		);
		expect(controller.detail.state).toBe('error');
		expect(controller.detail.currentTab).toBe('console');
		expect(controller.detail.errorKind).toBe('definitive');
		expect(controller.detail.errorStatus).toBe(400);
		controller.destroy();
	});

	it('replaces a ready detail with an error state for 404 and other definitive failures', () => {
		const controller = createController(detailFrom());
		controller.start();
		controller.syncIncomingDetail(
			detailError({
				currentTab: 'console',
				errorKind: 'not-found',
				errorStatus: 404,
				errorMessage: 'instance not found'
			}),
			'vm-1'
		);
		expect(controller.detail.state).toBe('error');
		expect(controller.detail.currentTab).toBe('console');
		expect(controller.detail.errorKind).toBe('not-found');
		expect(controller.detail.errorStatus).toBe(404);
		expect(controller.detail.errorMessage).toBe('instance not found');

		controller.syncIncomingDetail(detailFrom(), 'vm-1');
		expect(controller.detail.state).toBe('ready');

		controller.syncIncomingDetail(
			detailError({
				currentTab: 'tasks',
				errorKind: 'definitive',
				errorStatus: 400,
				errorMessage: 'invalid request'
			}),
			'vm-1'
		);
		expect(controller.detail.state).toBe('error');
		expect(controller.detail.currentTab).toBe('tasks');
		expect(controller.detail.errorKind).toBe('definitive');
		expect(controller.detail.errorStatus).toBe(400);
		controller.destroy();
	});

	it('clears the timeout notice when its correlated task reaches a terminal phase', async () => {
		const cases = [
			{ taskId: 'task-timeout-success', status: 'Succeeded' },
			{ taskId: 'task-timeout-failure', status: 'Failed' },
			{ taskId: 'task-timeout-cancelled', status: 'Cancelled' }
		];
		for (const { taskId, status } of cases) {
			operationOutcomes.clear();
			const controller = createController();
			controller.start();
			await expect(
				controller.runPendingAction('start', async () => ({
					ok: true,
					taskId,
					outcomePhase: null
				}))
			).resolves.toBe(true);
			await vi.advanceTimersByTimeAsync(DETAIL_PENDING_TIMEOUT_MS);
			expect(controller.pendingAction).toBeNull();
			expect(controller.notice).toBe(DETAIL_TIMEOUT_NOTICE);

			operationOutcomes.recordTerminalTask({
				task_id: taskId,
				status,
				summary: 'StartVm',
				resource_kind: 'vm',
				resource_id: 'vm-1'
			});
			controller.reconcilePending();
			expect(controller.notice).toBeNull();
			controller.destroy();
		}
	});

	it('keeps the timeout notice when an unrelated task terminates', async () => {
		const controller = createController();
		controller.start();
		await expect(
			controller.runPendingAction('start', async () => ({
				ok: true,
				taskId: 'task-timeout-target',
				outcomePhase: null
			}))
		).resolves.toBe(true);
		await vi.advanceTimersByTimeAsync(DETAIL_PENDING_TIMEOUT_MS);
		expect(controller.notice).toBe(DETAIL_TIMEOUT_NOTICE);

		operationOutcomes.recordTerminalTask({
			task_id: 'task-unrelated',
			status: 'Succeeded',
			summary: 'StopVm',
			resource_kind: 'vm',
			resource_id: 'vm-1'
		});
		controller.reconcilePending();
		controller.correlateTask('task-unrelated');
		expect(controller.notice).toBe(DETAIL_TIMEOUT_NOTICE);

		operationOutcomes.recordTerminalTask({
			task_id: 'task-timeout-target',
			status: 'Succeeded',
			summary: 'StartVm',
			resource_kind: 'vm',
			resource_id: 'vm-1'
		});
		controller.reconcilePending();
		expect(controller.notice).toBeNull();
		controller.destroy();
	});

	it('drops the timeout notice task correlation after a VM switch', async () => {
		const controller = createController(
			detailFrom(),
			null,
			() => 'vm-1'
		);
		controller.start();
		await expect(
			controller.runPendingAction('start', async () => ({
				ok: true,
				taskId: 'task-vm1-timeout',
				outcomePhase: null
			}))
		).resolves.toBe(true);
		await vi.advanceTimersByTimeAsync(DETAIL_PENDING_TIMEOUT_MS);
		expect(controller.notice).toBe(DETAIL_TIMEOUT_NOTICE);

		const nextDetail = buildDetailModel(
			vmResponse({
				vm_id: 'vm-2',
				name: 'other-vm',
				power_state: 'stopped',
				desired_power_state: 'stopped',
				observed_power_state: 'stopped'
			}).summary,
			'summary'
		);
		controller.syncIncomingDetail(nextDetail, 'vm-2');
		expect(controller.notice).toBeNull();
		operationOutcomes.recordTerminalTask({
			task_id: 'task-vm1-timeout',
			status: 'Succeeded',
			summary: 'StartVm',
			resource_kind: 'vm',
			resource_id: 'vm-1'
		});
		controller.reconcilePending();
		expect(controller.notice).toBeNull();
		expect(controller.detail.summary.vm_id).toBe('vm-2');
		controller.destroy();
	});

	it('requires a transition away and back when the baseline already matches the target', async () => {
		vi.mocked(getVm).mockResolvedValue(vmResponse());
		const controller = createController(detailFrom());
		controller.start();
		expect(controller.beginAction('shutdown')).toBe(true);

		await vi.advanceTimersByTimeAsync(DETAIL_TRANSITION_POLL_MS);
		expect(controller.pendingAction).toBe('shutdown');

		vi.mocked(getVm).mockResolvedValue(
			vmResponse({
				power_state: 'stopping',
				desired_power_state: 'stopped',
				observed_power_state: 'stopping'
			})
		);
		await vi.advanceTimersByTimeAsync(DETAIL_TRANSITION_POLL_MS);
		expect(controller.pendingAction).toBe('shutdown');

		vi.mocked(getVm).mockResolvedValue(vmResponse());
		await vi.advanceTimersByTimeAsync(DETAIL_TRANSITION_POLL_MS);
		expect(controller.detail.summary.observed_power_state).toBe('stopped');
		expect(controller.pendingAction).toBeNull();
		controller.destroy();
	});

	it('keeps pending for ambiguous and refresh-unknown outcomes and clears on rejected or terminal failure', async () => {
		const controller = createController();
		controller.start();

		await expect(
			controller.runPendingAction('start', async () => ({
				ok: false,
				taskId: null,
				outcomePhase: 'ambiguous'
			}))
		).resolves.toBe(false);
		expect(controller.pendingAction).toBe('start');
		controller.clearPendingAction();

		await expect(
			controller.runPendingAction('start', async () => ({
				ok: false,
				taskId: 'task-refresh-unknown',
				outcomePhase: 'refresh-unknown'
			}))
		).resolves.toBe(false);
		expect(controller.pendingAction).toBe('start');
		expect(controller.pendingTaskId).toBe('task-refresh-unknown');
		controller.clearPendingAction();

		await expect(
			controller.runPendingAction('start', async () => ({
				ok: false,
				taskId: null,
				outcomePhase: 'rejected'
			}))
		).resolves.toBe(false);
		expect(controller.pendingAction).toBeNull();

		await expect(
			controller.runPendingAction('start', async () => ({
				ok: false,
				taskId: null,
				outcomePhase: 'terminal-failure'
			}))
		).resolves.toBe(false);
		expect(controller.pendingAction).toBeNull();
		controller.destroy();
	});

	it('clears transient delete and migrate pending transitions on completion or failure', async () => {
		const controller = createController();
		controller.start();

		let observedDuring: string | null = null;
		await expect(
			controller.runTransientAction('delete', async () => {
				observedDuring = controller.pendingAction;
				return true;
			})
		).resolves.toBe(true);
		expect(observedDuring).toBe('delete');
		expect(controller.pendingAction).toBeNull();

		await expect(controller.runTransientAction('migrate', async () => false)).resolves.toBe(false);
		expect(controller.pendingAction).toBeNull();

		await expect(
			controller.runTransientAction('delete', async () => {
				throw new Error('delete failed');
			})
		).rejects.toThrow('delete failed');
		expect(controller.pendingAction).toBeNull();
		controller.destroy();
	});

	it('ignores a late lifecycle result after timeout and a new pending action', async () => {
		const controller = createController();
		controller.start();
		let resolveOld!: (value: {
			ok: boolean;
			taskId: string | null;
			outcomePhase: string | null;
		}) => void;
		const oldPromise = controller.runPendingAction(
			'start',
			() =>
				new Promise<{ ok: boolean; taskId: string | null; outcomePhase: string | null }>(
					(resolve) => {
						resolveOld = resolve;
					}
				)
		);
		await vi.advanceTimersByTimeAsync(DETAIL_PENDING_TIMEOUT_MS);
		expect(controller.pendingAction).toBeNull();
		expect(controller.notice).toBe(DETAIL_TIMEOUT_NOTICE);
		expect(controller.beginAction('shutdown')).toBe(true);

		resolveOld({ ok: true, taskId: 'task-old-start', outcomePhase: null });
		await expect(oldPromise).resolves.toBe(true);
		expect(controller.pendingAction).toBe('shutdown');
		expect(controller.pendingTaskId).toBeNull();
		// The newer action owns the notice clearing and task correlation.
		expect(controller.notice).toBeNull();
		controller.destroy();
	});

	it('correlates a late accepted result to the timeout notice and clears on terminal task', async () => {
		const controller = createController();
		controller.start();
		let resolveOld!: (value: {
			ok: boolean;
			taskId: string | null;
			outcomePhase: string | null;
		}) => void;
		const oldPromise = controller.runPendingAction(
			'restart',
			() =>
				new Promise<{ ok: boolean; taskId: string | null; outcomePhase: string | null }>(
					(resolve) => {
						resolveOld = resolve;
					}
				)
		);
		await vi.advanceTimersByTimeAsync(DETAIL_PENDING_TIMEOUT_MS);
		expect(controller.notice).toBe(DETAIL_TIMEOUT_NOTICE);

		resolveOld({ ok: true, taskId: 'task-late-accepted', outcomePhase: null });
		await expect(oldPromise).resolves.toBe(true);
		expect(controller.notice).toBe(DETAIL_TIMEOUT_NOTICE);

		operationOutcomes.recordTerminalTask({
			task_id: 'task-late-accepted',
			status: 'Succeeded',
			summary: 'RestartVm',
			resource_kind: 'vm',
			resource_id: 'vm-1'
		});
		controller.reconcilePending();
		expect(controller.notice).toBeNull();
		controller.destroy();
	});

	it('reconciles a late accepted result whose task already reached a terminal phase', async () => {
		const controller = createController();
		controller.start();
		let resolveOld!: (value: {
			ok: boolean;
			taskId: string | null;
			outcomePhase: string | null;
		}) => void;
		const oldPromise = controller.runPendingAction(
			'restart',
			() =>
				new Promise<{ ok: boolean; taskId: string | null; outcomePhase: string | null }>(
					(resolve) => {
						resolveOld = resolve;
					}
				)
		);
		await vi.advanceTimersByTimeAsync(DETAIL_PENDING_TIMEOUT_MS);
		expect(controller.notice).toBe(DETAIL_TIMEOUT_NOTICE);

		operationOutcomes.recordTerminalTask({
			task_id: 'task-late-already-terminal',
			status: 'Succeeded',
			summary: 'RestartVm',
			resource_kind: 'vm',
			resource_id: 'vm-1'
		});
		resolveOld({ ok: true, taskId: 'task-late-already-terminal', outcomePhase: null });
		await expect(oldPromise).resolves.toBe(true);
		expect(controller.notice).toBeNull();
		controller.destroy();
	});

	it('correlates late ambiguous and refresh-unknown results to the timeout notice', async () => {
		for (const [phase, taskId] of [
			['ambiguous', 'task-late-ambiguous'],
			['refresh-unknown', 'task-late-refresh-unknown']
		] as const) {
			operationOutcomes.clear();
			const controller = createController();
			controller.start();
			let resolveOld!: (value: {
				ok: boolean;
				taskId: string | null;
				outcomePhase: string | null;
			}) => void;
			const oldPromise = controller.runPendingAction(
				'restart',
				() =>
					new Promise<{ ok: boolean; taskId: string | null; outcomePhase: string | null }>(
						(resolve) => {
							resolveOld = resolve;
						}
					)
			);
			await vi.advanceTimersByTimeAsync(DETAIL_PENDING_TIMEOUT_MS);
			expect(controller.notice).toBe(DETAIL_TIMEOUT_NOTICE);

			resolveOld({ ok: false, taskId, outcomePhase: phase });
			await expect(oldPromise).resolves.toBe(false);
			expect(controller.notice).toBe(DETAIL_TIMEOUT_NOTICE);

			operationOutcomes.recordTerminalTask({
				task_id: taskId,
				status: 'Failed',
				summary: 'RestartVm',
				resource_kind: 'vm',
				resource_id: 'vm-1'
			});
			controller.reconcilePending();
			expect(controller.notice).toBeNull();
			controller.destroy();
		}
	});

	it('does not let a late result from an older timeout clobber a newer timeout notice', async () => {
		const controller = createController();
		controller.start();
		let resolveOld!: (value: {
			ok: boolean;
			taskId: string | null;
			outcomePhase: string | null;
		}) => void;
		const oldPromise = controller.runPendingAction(
			'start',
			() =>
				new Promise<{ ok: boolean; taskId: string | null; outcomePhase: string | null }>(
					(resolve) => {
						resolveOld = resolve;
					}
				)
		);
		await vi.advanceTimersByTimeAsync(DETAIL_PENDING_TIMEOUT_MS);
		expect(controller.notice).toBe(DETAIL_TIMEOUT_NOTICE);

		await expect(
			controller.runPendingAction('shutdown', async () => ({
				ok: true,
				taskId: null,
				outcomePhase: null
			}))
		).resolves.toBe(true);
		await vi.advanceTimersByTimeAsync(DETAIL_PENDING_TIMEOUT_MS);
		expect(controller.pendingAction).toBeNull();
		expect(controller.notice).toBe(DETAIL_TIMEOUT_NOTICE);

		resolveOld({ ok: true, taskId: 'task-old-timeout', outcomePhase: null });
		await expect(oldPromise).resolves.toBe(true);
		operationOutcomes.recordTerminalTask({
			task_id: 'task-old-timeout',
			status: 'Succeeded',
			summary: 'StartVm',
			resource_kind: 'vm',
			resource_id: 'vm-1'
		});
		controller.reconcilePending();
		expect(controller.notice).toBe(DETAIL_TIMEOUT_NOTICE);
		controller.destroy();
	});

	it('does not let a late rejected result clear a newer transient action', async () => {
		const controller = createController();
		controller.start();
		let resolveOld!: (value: {
			ok: boolean;
			taskId: string | null;
			outcomePhase: string | null;
		}) => void;
		const oldPromise = controller.runPendingAction(
			'start',
			() =>
				new Promise<{ ok: boolean; taskId: string | null; outcomePhase: string | null }>(
					(resolve) => {
						resolveOld = resolve;
					}
				)
		);
		await vi.advanceTimersByTimeAsync(DETAIL_PENDING_TIMEOUT_MS);
		expect(controller.pendingAction).toBeNull();

		let resolveTransient!: (value: boolean) => void;
		const transient = controller.runTransientAction(
			'delete',
			() =>
				new Promise<boolean>((resolve) => {
					resolveTransient = resolve;
				})
		);
		expect(controller.pendingAction).toBe('delete');

		resolveOld({ ok: false, taskId: null, outcomePhase: 'rejected' });
		await expect(oldPromise).resolves.toBe(false);
		expect(controller.pendingAction).toBe('delete');

		resolveTransient(true);
		await expect(transient).resolves.toBe(true);
		expect(controller.pendingAction).toBeNull();
		controller.destroy();
	});

	it('does not let a slow prior transient action clear a newer action after a VM switch', async () => {
		const controller = createController();
		controller.start();
		let resolveOld!: (value: boolean) => void;
		const oldPromise = controller.runTransientAction(
			'delete',
			() =>
				new Promise<boolean>((resolve) => {
					resolveOld = resolve;
				})
		);
		expect(controller.pendingAction).toBe('delete');

		const nextDetail = buildDetailModel(
			vmResponse({
				vm_id: 'vm-2',
				name: 'other-vm',
				power_state: 'stopped',
				desired_power_state: 'stopped',
				observed_power_state: 'stopped'
			}).summary,
			'summary'
		);
		controller.syncIncomingDetail(nextDetail, 'vm-2');
		expect(controller.pendingAction).toBeNull();
		expect(controller.beginTransientAction('migrate')).toBe(true);

		resolveOld(true);
		await expect(oldPromise).resolves.toBe(true);
		expect(controller.pendingAction).toBe('migrate');
		controller.destroy();
	});
});
