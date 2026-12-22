import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
	BOOT_LOG_FAILURE_TEXT,
	BOOT_LOG_POLL_INTERVAL_MS,
	BOOT_LOG_VACUUM_TEXT,
	VmBootLogController,
	type VmBootLogControllerOptions
} from './vm-boot-log.svelte.ts';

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

function flushMicrotasks() {
	return Promise.resolve()
		.then(() => Promise.resolve())
		.then(() => Promise.resolve());
}

function createController(
	overrides: Partial<VmBootLogControllerOptions> & {
		fetchBootLog?: VmBootLogControllerOptions['fetchBootLog'];
	} = {}
) {
	const fetchBootLog =
		overrides.fetchBootLog ?? vi.fn().mockResolvedValue({ content: 'boot line 1' });
	const controller = new VmBootLogController({
		getVmId: overrides.getVmId ?? (() => 'vm-1'),
		getCurrentTab: overrides.getCurrentTab ?? (() => 'boot-log'),
		isVmStarting: overrides.isVmStarting ?? (() => true),
		fetchBootLog,
		visibilityDocument: overrides.visibilityDocument ?? null,
		pollIntervalMs: overrides.pollIntervalMs
	});
	return { controller, fetchBootLog };
}

describe('VmBootLogController', () => {
	beforeEach(() => {
		vi.useFakeTimers();
		vi.clearAllMocks();
	});

	afterEach(() => {
		vi.clearAllTimers();
		vi.useRealTimers();
	});

	it('fetches on activation and polls every 3s only while the VM is starting', async () => {
		expect(BOOT_LOG_POLL_INTERVAL_MS).toBe(3_000);
		let starting = true;
		const { controller, fetchBootLog } = createController({
			isVmStarting: () => starting
		});

		controller.start();
		await flushMicrotasks();
		expect(fetchBootLog).toHaveBeenCalledTimes(1);
		expect(controller.content).toBe('boot line 1');
		expect(controller.loading).toBe(false);

		await vi.advanceTimersByTimeAsync(BOOT_LOG_POLL_INTERVAL_MS - 1);
		expect(fetchBootLog).toHaveBeenCalledTimes(1);
		await vi.advanceTimersByTimeAsync(1);
		expect(fetchBootLog).toHaveBeenCalledTimes(2);

		starting = false;
		controller.sync();
		await vi.advanceTimersByTimeAsync(BOOT_LOG_POLL_INTERVAL_MS * 3);
		expect(fetchBootLog).toHaveBeenCalledTimes(2);
		controller.destroy();
	});

	it('pauses polling while hidden, resumes when visible, and cleans up on destroy', async () => {
		const doc = createVisibilityDocument();
		const { controller, fetchBootLog } = createController({ visibilityDocument: doc });

		controller.start();
		await flushMicrotasks();
		expect(fetchBootLog).toHaveBeenCalledTimes(1);

		doc.setHidden(true);
		await vi.advanceTimersByTimeAsync(BOOT_LOG_POLL_INTERVAL_MS * 4);
		expect(fetchBootLog).toHaveBeenCalledTimes(1);

		doc.setHidden(false);
		await vi.advanceTimersByTimeAsync(BOOT_LOG_POLL_INTERVAL_MS);
		expect(fetchBootLog).toHaveBeenCalledTimes(2);

		controller.destroy();
		expect(doc.removeEventListener).toHaveBeenCalledWith(
			'visibilitychange',
			expect.any(Function)
		);
		await vi.advanceTimersByTimeAsync(BOOT_LOG_POLL_INTERVAL_MS * 4);
		expect(fetchBootLog).toHaveBeenCalledTimes(2);
	});

	it('defers the initial fetch until the tab is active and the document is visible', async () => {
		const doc = createVisibilityDocument(true);
		let tab = 'summary';
		const { controller, fetchBootLog } = createController({
			visibilityDocument: doc,
			getCurrentTab: () => tab
		});

		controller.start();
		await flushMicrotasks();
		expect(fetchBootLog).not.toHaveBeenCalled();

		tab = 'boot-log';
		controller.sync();
		await flushMicrotasks();
		expect(fetchBootLog).not.toHaveBeenCalled();

		doc.setHidden(false);
		await flushMicrotasks();
		expect(fetchBootLog).toHaveBeenCalledTimes(1);
		expect(controller.content).toBe('boot line 1');
		controller.destroy();
	});

	it('retains the last successful content across transient poll failures', async () => {
		let fail = false;
		let content = 'boot line 1';
		const fetchBootLog = vi.fn(async () => {
			if (fail) throw new Error('console log temporarily unavailable');
			return { content };
		});
		const { controller } = createController({ fetchBootLog });

		controller.start();
		await flushMicrotasks();
		expect(controller.content).toBe('boot line 1');

		fail = true;
		await vi.advanceTimersByTimeAsync(BOOT_LOG_POLL_INTERVAL_MS);
		expect(fetchBootLog).toHaveBeenCalledTimes(2);
		expect(controller.content).toBe('boot line 1');
		expect(controller.loading).toBe(false);

		fail = false;
		content = 'boot line 2';
		await vi.advanceTimersByTimeAsync(BOOT_LOG_POLL_INTERVAL_MS);
		expect(fetchBootLog).toHaveBeenCalledTimes(3);
		expect(controller.content).toBe('boot line 2');
		controller.destroy();
	});

	it('reports empty and failed initial loads truthfully', async () => {
		const { controller: emptyController } = createController({
			fetchBootLog: vi.fn().mockResolvedValueOnce({ content: '' })
		});
		emptyController.start();
		await flushMicrotasks();
		expect(emptyController.content).toBe(BOOT_LOG_VACUUM_TEXT);
		emptyController.destroy();

		const { controller: failedController } = createController({
			fetchBootLog: vi.fn().mockRejectedValueOnce(new Error('offline'))
		});
		failedController.start();
		await flushMicrotasks();
		expect(failedController.content).toBe(BOOT_LOG_FAILURE_TEXT);
		failedController.destroy();
	});

	it('stops polling when the tab is left and ignores late responses after destroy', async () => {
		let tab = 'boot-log';
		let resolveRequest!: (value: { content: string }) => void;
		const fetchBootLog = vi.fn(
			() =>
				new Promise<{ content: string }>((resolve) => {
					resolveRequest = resolve;
				})
		);
		const { controller } = createController({
			getCurrentTab: () => tab,
			fetchBootLog
		});

		controller.start();
		await flushMicrotasks();
		expect(fetchBootLog).toHaveBeenCalledTimes(1);
		resolveRequest({ content: 'boot line 1' });
		await flushMicrotasks();
		expect(controller.content).toBe('boot line 1');

		tab = 'summary';
		controller.sync();
		await vi.advanceTimersByTimeAsync(BOOT_LOG_POLL_INTERVAL_MS * 2);
		expect(fetchBootLog).toHaveBeenCalledTimes(1);

		tab = 'boot-log';
		controller.sync();
		await flushMicrotasks();
		expect(fetchBootLog).toHaveBeenCalledTimes(2);
		controller.destroy();
		resolveRequest({ content: 'stale after destroy' });
		await flushMicrotasks();
		expect(controller.content).toBe('');
		await vi.advanceTimersByTimeAsync(BOOT_LOG_POLL_INTERVAL_MS * 2);
		expect(fetchBootLog).toHaveBeenCalledTimes(2);
	});
});
