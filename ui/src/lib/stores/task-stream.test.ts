import { beforeEach, describe, expect, it, vi } from 'vitest';

// task-stream now imports isLoggedIn from #lib/api/client, which transitively
// pulls in SvelteKit's $app/env/public and $app/navigation. Mock both so this
// suite can run under jsdom without a SvelteKit runtime.
vi.mock('$app/env/public', () => ({
	PUBLIC_CHV_API_BASE_URL: ''
}));

vi.mock('$app/navigation', () => ({
	goto: vi.fn(),
	refreshAll: vi.fn()
}));

import { TaskStreamStore, taskStream, type TaskUpdate } from './task-stream.svelte';
import { operationOutcomes } from './operation-outcome.svelte';
import { notifySessionReset } from './session-reset.ts';
import { toast } from './toast.svelte';

function makeMockReader(chunks: Uint8Array[], hang = false) {
	let idx = 0;
	return {
		read: vi.fn(() => {
			if (hang) {
				return new Promise(() => {}); // Never resolves
			}
			if (idx < chunks.length) {
				return Promise.resolve({ done: false, value: chunks[idx++] });
			}
			return Promise.resolve({ done: true });
		}),
		releaseLock: vi.fn(),
	};
}

function mockFetchWithStream(chunks: Uint8Array[], status = 200, hang = false) {
	const reader = makeMockReader(chunks, hang);
	globalThis.fetch = vi.fn(() =>
		Promise.resolve({
			ok: status >= 200 && status < 300,
			status,
			body: { getReader: () => reader },
		} as unknown as Response)
	);
	return reader;
}

function makeControlledReader() {
	const pending: Array<(result: { done: boolean; value?: Uint8Array }) => void> = [];
	const queued: Array<{ done: boolean; value?: Uint8Array }> = [];
	const reader = {
		read: vi.fn(() => {
			if (queued.length > 0) {
				return Promise.resolve(queued.shift()!);
			}
			return new Promise<{ done: boolean; value?: Uint8Array }>((resolve) => {
				pending.push(resolve);
			});
		}),
		releaseLock: vi.fn()
	};
	return {
		reader,
		push(value: Uint8Array) {
			const result = { done: false, value };
			const resolve = pending.shift();
			if (resolve) resolve(result);
			else queued.push(result);
		},
		end() {
			const result = { done: true };
			const resolve = pending.shift();
			if (resolve) resolve(result);
			else queued.push(result);
		}
	};
}

async function flushAsync(ms = 20): Promise<void> {
	await new Promise((resolve) => setTimeout(resolve, ms));
}

function setLoggedIn(loggedIn: boolean): void {
	document.cookie = loggedIn
		? 'chv_logged_in=1; Path=/'
		: 'chv_logged_in=; Max-Age=0; Path=/';
}

describe('TaskStreamStore', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
		setLoggedIn(true);
	});

	it('connects to SSE endpoint with the session cookie and resource_kinds filter', async () => {
		const reader = mockFetchWithStream([], 200, true);
		const store = new TaskStreamStore();
		store.connect(['vm', 'node']);

		expect(globalThis.fetch).toHaveBeenCalledWith(
			expect.stringContaining('/v1/tasks/stream?resource_kinds=vm%2Cnode'),
			expect.objectContaining({
				credentials: 'include',
				signal: expect.any(AbortSignal),
			})
		);
		// #660: no bearer token is assembled in the browser.
		const init = (globalThis.fetch as ReturnType<typeof vi.fn>).mock
			.calls[0][1] as RequestInit;
		expect((init.headers as Record<string, string>).Authorization).toBeUndefined();
		expect(store.status).toBe('connecting');

		// Wait for async connect
		await new Promise((r) => setTimeout(r, 10));
		expect(store.status).toBe('open');
		store.disconnect();
	});

	it('falls back to polling when no session hint is present', () => {
		setLoggedIn(false);

		const store = new TaskStreamStore();
		const pollSpy = vi.spyOn(store, 'startPollingFallback');
		store.connect();

		expect(pollSpy).toHaveBeenCalled();
		store.disconnect();
	});

	it('handles task completion and calls handler', async () => {
		const task: TaskUpdate = {
			task_id: 'op-1',
			status: 'Completed',
			summary: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-123',
			event_unix_ms: Date.now(),
		};
		const payload = JSON.stringify({ items: [task] });
		const encoder = new TextEncoder();
		const reader = mockFetchWithStream([encoder.encode(`data: ${payload}\n\n`)]);

		const handler = vi.fn();
		const store = new TaskStreamStore();
		store.onTaskCompleted = handler;
		store.connect();

		// Wait for async read loop
		await new Promise((r) => setTimeout(r, 50));

		expect(handler).toHaveBeenCalledWith(task);
		store.disconnect();
	});

	it('deduplicates by task_id', async () => {
		const task: TaskUpdate = {
			task_id: 'op-1',
			status: 'Completed',
			summary: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-123',
			event_unix_ms: Date.now(),
		};
		const payload = JSON.stringify({ items: [task] });
		const encoder = new TextEncoder();
		const reader = mockFetchWithStream([
			encoder.encode(`data: ${payload}\n\n`),
			encoder.encode(`data: ${payload}\n\n`),
		]);

		const handler = vi.fn();
		const store = new TaskStreamStore();
		store.onTaskCompleted = handler;
		store.connect();

		await new Promise((r) => setTimeout(r, 50));

		expect(handler).toHaveBeenCalledTimes(1);
		store.disconnect();
	});

	it('deduplicates a terminal event across reconnect', async () => {
		const task: TaskUpdate = {
			task_id: 'op-reconnect',
			status: 'Succeeded',
			summary: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-123',
			event_unix_ms: Date.now(),
		};
		const encoder = new TextEncoder();
		const payload = encoder.encode(`data: ${JSON.stringify({ items: [task] })}\n\n`);
		const handler = vi.fn();
		const store = new TaskStreamStore();
		store.onTaskCompleted = handler;

		mockFetchWithStream([payload]);
		store.connect();
		await new Promise((r) => setTimeout(r, 30));
		store.disconnect();

		mockFetchWithStream([payload]);
		store.connect();
		await new Promise((r) => setTimeout(r, 30));

		expect(handler).toHaveBeenCalledTimes(1);
		store.disconnect();
	});

	it('deduplicates the same terminal event between SSE and polling fallback', async () => {
		const task: TaskUpdate = {
			task_id: 'op-sse-poll',
			status: 'Completed',
			summary: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-123',
			event_unix_ms: Date.now(),
		};
		const encoder = new TextEncoder();
		const ssePayload = encoder.encode(`data: ${JSON.stringify({ items: [task] })}\n\n`);
		const handler = vi.fn();
		const store = new TaskStreamStore();
		store.onTaskCompleted = handler;

		mockFetchWithStream([ssePayload]);
		store.connect();
		await new Promise((r) => setTimeout(r, 30));
		expect(handler).toHaveBeenCalledTimes(1);

		globalThis.fetch = vi.fn(() =>
			Promise.resolve({
				ok: true,
				status: 200,
				json: () =>
					Promise.resolve({
						items: [
							{
								task_id: 'op-sse-poll',
								status: 'Completed',
								operation: 'CreateVm',
								resource_kind: 'vm',
								resource_id: 'vm-123',
								finished_unix_ms: Date.now(),
								error_code: null,
								error_message: null
							}
						]
					})
			} as unknown as Response)
		);
		store.startPollingFallback(10);
		await new Promise((r) => setTimeout(r, 35));

		expect(handler).toHaveBeenCalledTimes(1);
		store.disconnect();
	});

	it('recognizes polling Succeeded rows with operation mapped to summary', async () => {
		const handler = vi.fn();
		const store = new TaskStreamStore();
		store.onTaskCompleted = handler;
		globalThis.fetch = vi.fn(() =>
			Promise.resolve({
				ok: true,
				status: 200,
				json: () =>
					Promise.resolve({
						items: [
							{
								task_id: 'op-poll-success',
								status: 'Succeeded',
								operation: 'DeleteVm',
								resource_kind: 'vm',
								resource_id: 'vm-1',
								finished_unix_ms: 123,
								error_code: null,
								error_message: null
							}
						]
					})
			} as unknown as Response)
		);
		store.startPollingFallback(10);
		await new Promise((r) => setTimeout(r, 30));

		expect(handler).toHaveBeenCalledWith(
			expect.objectContaining({
				task_id: 'op-poll-success',
				status: 'Succeeded',
				summary: 'DeleteVm',
				resource_kind: 'vm',
				resource_id: 'vm-1',
				event_unix_ms: 123
			})
		);
		store.disconnect();
	});

	it('sets error status on 401 and does not reconnect', async () => {
		mockFetchWithStream([], 401);
		const store = new TaskStreamStore();
		const reconnectSpy = vi.spyOn(store as any, 'scheduleReconnect');
		store.connect();

		await new Promise((r) => setTimeout(r, 10));

		expect(store.status).toBe('error');
		expect(reconnectSpy).not.toHaveBeenCalled();
		store.disconnect();
	});

	it('reconnects on non-401 errors with backoff', async () => {
		mockFetchWithStream([], 500);
		const store = new TaskStreamStore();
		const reconnectSpy = vi.spyOn(store as any, 'scheduleReconnect');
		store.connect();

		await new Promise((r) => setTimeout(r, 10));

		expect(store.status).toBe('error');
		expect(reconnectSpy).toHaveBeenCalled();
		store.disconnect();
	});
	it('falls back to polling after an SSE failure, records poll success and recovers without duplicate polling', async () => {
		mockFetchWithStream([], 500);
		const store = new TaskStreamStore();
		const handler = vi.fn();
		store.onTaskCompleted = handler;
		store.connect();
		await new Promise((r) => setTimeout(r, 10));

		expect(store.status).toBe('error');
		expect(store.transport).toBe('polling');
		expect((store as any).pollTimer).not.toBeNull();

		globalThis.fetch = vi.fn(() =>
			Promise.resolve({
				ok: true,
				status: 200,
				json: () =>
					Promise.resolve({
						items: [
							{
								task_id: 'op-poll-ok',
								status: 'Succeeded',
								operation: 'CreateVm',
								resource_kind: 'vm',
								resource_id: 'vm-1',
								finished_unix_ms: 123,
								error_code: null,
								error_message: null
							}
						]
					})
			} as unknown as Response)
		);
		await store.pollOnce();
		expect(store.lastPollSuccessAt).not.toBeNull();
		expect(store.pollError).toBeNull();
		expect(handler).toHaveBeenCalledTimes(1);
		await store.pollOnce();
		expect(handler).toHaveBeenCalledTimes(1);

		// Recovery over SSE clears the polling fallback and does not keep a second stream.
		mockFetchWithStream([], 200, true);
		void store.connect();
		await new Promise((r) => setTimeout(r, 10));
		expect(store.status).toBe('open');
		expect(store.transport).toBe('sse');
		expect((store as any).pollTimer).toBeNull();
		expect((globalThis.fetch as ReturnType<typeof vi.fn>).mock.calls.length).toBe(1);
		store.disconnect();
	});

	it('keeps a single polling timer when fallback starts repeatedly with the same cadence', async () => {
		vi.useFakeTimers();
		try {
			setLoggedIn(true);
			globalThis.fetch = vi.fn(() =>
				Promise.resolve({
					ok: true,
					status: 200,
					json: () => Promise.resolve({ items: [] })
				} as unknown as Response)
			);
			const store = new TaskStreamStore();
			store.startPollingFallback(1_000);
			store.startPollingFallback(1_000);
			await vi.advanceTimersByTimeAsync(1_000);
			expect(globalThis.fetch).toHaveBeenCalledTimes(1);
			await vi.advanceTimersByTimeAsync(1_000);
			expect(globalThis.fetch).toHaveBeenCalledTimes(2);
			store.disconnect();
		} finally {
			vi.useRealTimers();
		}
	});

	it('keeps the fallback polling cadence while SSE reconnect attempts fail', async () => {
		vi.useFakeTimers();
		try {
			const fetchMock = vi.fn().mockResolvedValue({ ok: false, status: 503 });
			globalThis.fetch = fetchMock;
			const store = new TaskStreamStore();
			void store.connect();
			await vi.advanceTimersByTimeAsync(0);
			expect(fetchMock).toHaveBeenCalledTimes(1);
			expect(store.transport).toBe('polling');

			// Reconnect attempt at 1 s fails, but must not cancel/reset the 10 s poll timer.
			await vi.advanceTimersByTimeAsync(1_000);
			expect(fetchMock).toHaveBeenCalledTimes(2);
			expect(store.transport).toBe('polling');

			await vi.advanceTimersByTimeAsync(9_000);
			const taskPollCalls = fetchMock.mock.calls.filter(
				([url]) => String(url).endsWith('/v1/tasks')
			);
			expect(taskPollCalls).toHaveLength(1);
			store.disconnect();
		} finally {
			vi.useRealTimers();
		}
	});

	it('stops polling and notifies auth expiry on polling 401', async () => {
		vi.useFakeTimers();
		try {
			setLoggedIn(true);
			globalThis.fetch = vi.fn(() =>
				Promise.resolve({ ok: false, status: 401 } as unknown as Response)
			);
			const store = new TaskStreamStore();
			const expired = vi.fn();
			store.onAuthExpired = expired;
			store.startPollingFallback(100);
			await vi.advanceTimersByTimeAsync(100);
			expect(store.authExpired).toBe(true);
			expect(store.status).toBe('error');
			expect(store.transport).toBe('none');
			expect(expired).toHaveBeenCalledTimes(1);
			await vi.advanceTimersByTimeAsync(500);
			expect(globalThis.fetch).toHaveBeenCalledTimes(1);
			expect((store as any).pollTimer).toBeNull();
		} finally {
			vi.useRealTimers();
		}
	});

	it('ignores a poll response that settles after auth expiry', async () => {
		const store = new TaskStreamStore();
		const handler = vi.fn();
		store.onTaskCompleted = handler;
		let resolveFetch: (value: Response) => void = () => {};
		globalThis.fetch = vi.fn(
			() =>
				new Promise<Response>((resolve) => {
					resolveFetch = resolve;
				})
		);
		const pollPromise = store.pollOnce();
		await Promise.resolve();
		store.markAuthExpired();
		resolveFetch({
			ok: true,
			status: 200,
			json: () =>
				Promise.resolve({
					items: [
						{
							task_id: 'op-late-fetch',
							status: 'Succeeded',
							operation: 'CreateVm',
							resource_kind: 'vm',
							resource_id: 'vm-1',
							finished_unix_ms: 1
						}
					]
				})
		} as unknown as Response);
		await pollPromise;
		expect(handler).not.toHaveBeenCalled();
		expect(store.lastPollSuccessAt).toBeNull();
		expect(store.lastPollFailureAt).toBeNull();
		expect(store.pollError).toBeNull();
	});

	it('ignores a poll body that resolves after auth expiry', async () => {
		const store = new TaskStreamStore();
		const handler = vi.fn();
		store.onTaskCompleted = handler;
		let resolveJson: (value: unknown) => void = () => {};
		let jsonRequested = false;
		globalThis.fetch = vi.fn(() =>
			Promise.resolve({
				ok: true,
				status: 200,
				json: () => {
					jsonRequested = true;
					return new Promise((resolve) => {
						resolveJson = resolve;
					});
				}
			} as unknown as Response)
		);
		const pollPromise = store.pollOnce();
		while (!jsonRequested) await Promise.resolve();
		store.markAuthExpired();
		resolveJson({
			items: [
				{
					task_id: 'op-late-json',
					status: 'Succeeded',
					operation: 'CreateVm',
					resource_kind: 'vm',
					resource_id: 'vm-1',
					finished_unix_ms: 1
				}
			]
		});
		await pollPromise;
		expect(handler).not.toHaveBeenCalled();
		expect(store.lastPollSuccessAt).toBeNull();
		expect(store.pollError).toBeNull();
	});

	it('ignores a poll rejection that settles after auth expiry', async () => {
		const store = new TaskStreamStore();
		let rejectFetch: (reason: unknown) => void = () => {};
		globalThis.fetch = vi.fn(
			() =>
				new Promise<Response>((_resolve, reject) => {
					rejectFetch = reject;
				})
		);
		const pollPromise = store.pollOnce();
		await Promise.resolve();
		store.markAuthExpired();
		rejectFetch(new Error('network down'));
		await pollPromise;
		expect(store.lastPollFailureAt).toBeNull();
		expect(store.pollError).toBeNull();
	});

	it('does not stack duplicate stream connections while already open', async () => {
		const fetchMock = mockFetchWithStream([], 200, true);
		const store = new TaskStreamStore();
		void store.connect();
		await new Promise((r) => setTimeout(r, 10));
		expect(store.status).toBe('open');
		expect(store.transport).toBe('sse');
		await store.connect();
		expect(fetchMock.read).toHaveBeenCalledTimes(1);
		expect(fetchMock.read).toHaveBeenCalled();
		expect((globalThis.fetch as ReturnType<typeof vi.fn>).mock.calls.length).toBe(1);
		store.disconnect();
	});

	it('ignores in-flight SSE events after session clear, even after a new login reconnects', async () => {
		const oldStream = makeControlledReader();
		const newStream = makeControlledReader();
		let fetchCount = 0;
		globalThis.fetch = vi.fn(() => {
			fetchCount += 1;
			const reader = fetchCount === 1 ? oldStream.reader : newStream.reader;
			return Promise.resolve({
				ok: true,
				status: 200,
				body: { getReader: () => reader }
			} as unknown as Response);
		});

		const task: TaskUpdate = {
			task_id: 'op-old-session',
			status: 'Succeeded',
			summary: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-old',
			event_unix_ms: Date.now()
		};
		const encoder = new TextEncoder();
		const payload = encoder.encode(`data: ${JSON.stringify({ items: [task] })}\n\n`);
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const outcomeSpy = vi.spyOn(operationOutcomes, 'recordTerminalTask');

		taskStream.onTaskCompleted = (event) => operationOutcomes.recordTerminalTask(event);
		taskStream.resetSession();
		operationOutcomes.clear();
		toast.clear();
		successSpy.mockClear();
		outcomeSpy.mockClear();

		// Old authenticated connection is open and waiting for terminal events.
		void taskStream.connect();
		await flushAsync();
		expect(taskStream.status).toBe('open');

		// A 403 reset clears session state and invalidates the old stream.
		notifySessionReset();
		expect(taskStream.status).toBe('idle');
		expect(operationOutcomes.entries).toEqual([]);

		// A new login clears state again and opens a new stream/connection.
		notifySessionReset();
		void taskStream.connect();
		await flushAsync();
		expect(fetchCount).toBe(2);

		// The old task finishes and arrives on the stale SSE reader after login.
		oldStream.push(payload);
		await flushAsync();
		expect(outcomeSpy).not.toHaveBeenCalled();
		expect(successSpy).not.toHaveBeenCalled();
		expect(operationOutcomes.entries).toEqual([]);

		// The same task id can still be delivered by the new session stream
		// because dedupe state was reset with the session.
		newStream.push(payload);
		await flushAsync();
		expect(outcomeSpy).toHaveBeenCalledTimes(1);
		expect(successSpy).toHaveBeenCalledTimes(1);
		expect(operationOutcomes.byOperationId('op-old-session')).toMatchObject({
			phase: 'terminal-success'
		});

		taskStream.disconnect();
		taskStream.onTaskCompleted = null;
		taskStream.resetSession();
		operationOutcomes.clear();
		toast.clear();
	});

	it('ignores an in-flight polling fallback response after session reset', async () => {
		let resolveFetch!: (value: Response) => void;
		globalThis.fetch = vi.fn(
			() =>
				new Promise<Response>((resolve) => {
					resolveFetch = resolve;
				})
		);
		const handler = vi.fn();
		const store = new TaskStreamStore();
		store.onTaskCompleted = handler;
		store.startPollingFallback(10);
		await flushAsync(15);
		expect(globalThis.fetch).toHaveBeenCalledTimes(1);

		store.resetSession();
		resolveFetch({
			ok: true,
			status: 200,
			json: async () => ({
				items: [
					{
						task_id: 'op-old-poll',
						status: 'Failed',
						operation: 'StartVm',
						resource_kind: 'vm',
						resource_id: 'vm-old',
						finished_unix_ms: Date.now()
					}
				]
			})
		} as unknown as Response);
		await flushAsync();
		expect(handler).not.toHaveBeenCalled();
		store.disconnect();
	});

	it('clears dedupe state on session reset while retaining dedupe within a session', async () => {
		const task: TaskUpdate = {
			task_id: 'op-reset-dedupe',
			status: 'Completed',
			summary: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-123',
			event_unix_ms: Date.now()
		};
		const encoder = new TextEncoder();
		const payload = encoder.encode(`data: ${JSON.stringify({ items: [task] })}\n\n`);
		const handler = vi.fn();
		const store = new TaskStreamStore();
		store.onTaskCompleted = handler;

		mockFetchWithStream([payload]);
		store.connect();
		await flushAsync(30);
		store.disconnect();
		mockFetchWithStream([payload]);
		store.connect();
		await flushAsync(30);
		expect(handler).toHaveBeenCalledTimes(1);

		store.disconnect();
		store.resetSession();
		mockFetchWithStream([payload]);
		store.connect();
		await flushAsync(30);
		expect(handler).toHaveBeenCalledTimes(2);
		store.disconnect();
	});

});
