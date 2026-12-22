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
		releaseLock: vi.fn()
	};
}

function mockFetchWithStream(chunks: Uint8Array[], status = 200, hang = false) {
	const reader = makeMockReader(chunks, hang);
	globalThis.fetch = vi.fn(() =>
		Promise.resolve({
			ok: status >= 200 && status < 300,
			status,
			body: { getReader: () => reader }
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
				signal: expect.any(AbortSignal)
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
			event_unix_ms: Date.now()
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
			event_unix_ms: Date.now()
		};
		const payload = JSON.stringify({ items: [task] });
		const encoder = new TextEncoder();
		const reader = mockFetchWithStream([
			encoder.encode(`data: ${payload}\n\n`),
			encoder.encode(`data: ${payload}\n\n`)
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
			event_unix_ms: Date.now()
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
		const eventTime = Date.now();
		const task: TaskUpdate = {
			task_id: 'op-sse-poll',
			status: 'Completed',
			summary: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-123',
			event_unix_ms: eventTime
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
								event_unix_ms: eventTime,
								finished_unix_ms: eventTime,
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
			const taskPollCalls = fetchMock.mock.calls.filter(([url]) =>
				String(url).endsWith('/v1/tasks')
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

	it('runs a 30s safety poll while SSE is open, delivers missed terminal events without changing transport, and stops on disconnect', async () => {
		vi.useFakeTimers();
		try {
			setLoggedIn(true);
			const stream = makeControlledReader();
			const fetchMock = vi.fn((url: RequestInfo | URL, _init?: RequestInit) => {
				if (String(url).includes('/v1/tasks/stream')) {
					return Promise.resolve({
						ok: true,
						status: 200,
						body: { getReader: () => stream.reader }
					} as unknown as Response);
				}
				return Promise.resolve({
					ok: true,
					status: 200,
					json: () =>
						Promise.resolve({
							items: [
								{
									task_id: 'op-missed-by-sse',
									status: 'Succeeded',
									operation: 'CreateVm',
									resource_kind: 'vm',
									resource_id: 'vm-1',
									finished_unix_ms: Date.now(),
									error_code: null,
									error_message: null
								}
							]
						})
				} as unknown as Response);
			});
			globalThis.fetch = fetchMock as unknown as typeof fetch;

			const handler = vi.fn();
			const store = new TaskStreamStore();
			store.onTaskCompleted = handler;
			void store.connect(['vm']);
			await vi.advanceTimersByTimeAsync(0);

			expect(store.status).toBe('open');
			expect(store.transport).toBe('sse');
			expect((store as any).safetyPollTimer).not.toBeNull();
			expect((store as any).pollTimer).toBeNull();

			const taskPollCalls = () =>
				fetchMock.mock.calls.filter(([url]) => String(url).endsWith('/v1/tasks'));
			await vi.advanceTimersByTimeAsync(29_999);
			expect(taskPollCalls()).toHaveLength(0);
			expect(handler).not.toHaveBeenCalled();

			await vi.advanceTimersByTimeAsync(1);
			await vi.advanceTimersByTimeAsync(0);
			expect(taskPollCalls()).toHaveLength(1);
			const [, pollInit] = taskPollCalls()[0];
			expect(JSON.parse(String(pollInit?.body))).toEqual({
				page: 1,
				page_size: 50,
				sort: { field: 'finished_unix_ms', direction: 'desc' },
				filters: { terminal_within: '60s', resource_kind: 'vm' }
			});
			expect(handler).toHaveBeenCalledWith(
				expect.objectContaining({
					task_id: 'op-missed-by-sse',
					status: 'Succeeded'
				})
			);
			// The safety poll must not misreport the active transport.
			expect(store.transport).toBe('sse');
			expect(store.status).toBe('open');

			store.disconnect();
			expect((store as any).safetyPollTimer).toBeNull();
			await vi.advanceTimersByTimeAsync(60_000);
			expect(taskPollCalls()).toHaveLength(1);
		} finally {
			vi.useRealTimers();
		}
	});

	it('non-terminating resetSession stops the old safety timer and starts a fresh one on reconnect', async () => {
		vi.useFakeTimers();
		try {
			setLoggedIn(true);
			const firstStream = makeControlledReader();
			const secondStream = makeControlledReader();
			let streamCount = 0;
			const pollItems = [
				{
					task_id: 'op-safety-restart',
					status: 'Succeeded',
					operation: 'CreateVm',
					resource_kind: 'vm',
					resource_id: 'vm-1',
					finished_unix_ms: Date.now(),
					error_code: null,
					error_message: null
				}
			];
			const fetchMock = vi.fn((url: RequestInfo | URL, _init?: RequestInit) => {
				if (String(url).includes('/v1/tasks/stream')) {
					const reader = streamCount === 0 ? firstStream.reader : secondStream.reader;
					streamCount += 1;
					return Promise.resolve({
						ok: true,
						status: 200,
						body: { getReader: () => reader }
					} as unknown as Response);
				}
				return Promise.resolve({
					ok: true,
					status: 200,
					json: () => Promise.resolve({ items: pollItems })
				} as unknown as Response);
			});
			globalThis.fetch = fetchMock as unknown as typeof fetch;

			const handler = vi.fn();
			const store = new TaskStreamStore();
			store.onTaskCompleted = handler;
			void store.connect(['vm']);
			await vi.advanceTimersByTimeAsync(0);
			expect(store.status).toBe('open');
			const oldSafetyTimer = (store as any).safetyPollTimer;
			expect(oldSafetyTimer).not.toBeNull();

			const taskPollCalls = () =>
				fetchMock.mock.calls.filter(([url]) => String(url).endsWith('/v1/tasks'));

			// A 403-style non-terminating reset reconnects immediately with a
			// fresh safety timer; the old timer must not fire at its t=30s mark.
			await vi.advanceTimersByTimeAsync(10_000);
			store.resetSession({ sessionTerminated: false });
			await vi.advanceTimersByTimeAsync(0);
			expect(store.status).toBe('open');
			expect(streamCount).toBe(2);
			const newSafetyTimer = (store as any).safetyPollTimer;
			expect(newSafetyTimer).not.toBeNull();
			expect(newSafetyTimer).not.toBe(oldSafetyTimer);

			await vi.advanceTimersByTimeAsync(20_000);
			expect(taskPollCalls()).toHaveLength(0);
			expect(handler).not.toHaveBeenCalled();

			await vi.advanceTimersByTimeAsync(10_000);
			expect(taskPollCalls()).toHaveLength(1);
			expect(handler).toHaveBeenCalledWith(
				expect.objectContaining({
					task_id: 'op-safety-restart',
					status: 'Succeeded'
				})
			);
			expect(store.transport).toBe('sse');

			store.disconnect();
			expect((store as any).safetyPollTimer).toBeNull();
		} finally {
			vi.useRealTimers();
		}
	});

	it('terminating resetSession ignores an in-flight safety poll and reconnect starts safety polling', async () => {
		vi.useFakeTimers();
		try {
			setLoggedIn(true);
			const oldStream = makeControlledReader();
			const newStream = makeControlledReader();
			let streamCount = 0;
			let resolveOldPoll!: (value: Response) => void;
			let oldPollStarted = false;
			const fetchMock = vi.fn((url: RequestInfo | URL, _init?: RequestInit) => {
				if (String(url).includes('/v1/tasks/stream')) {
					const reader = streamCount === 0 ? oldStream.reader : newStream.reader;
					streamCount += 1;
					return Promise.resolve({
						ok: true,
						status: 200,
						body: { getReader: () => reader }
					} as unknown as Response);
				}
				if (!oldPollStarted) {
					oldPollStarted = true;
					return new Promise<Response>((resolve) => {
						resolveOldPoll = resolve;
					});
				}
				return Promise.resolve({
					ok: true,
					status: 200,
					json: () =>
						Promise.resolve({
							items: [
								{
									task_id: 'op-new-session-safety',
									status: 'Succeeded',
									operation: 'CreateVm',
									resource_kind: 'vm',
									resource_id: 'vm-new',
									finished_unix_ms: Date.now(),
									error_code: null,
									error_message: null
								}
							]
						})
				} as unknown as Response);
			});
			globalThis.fetch = fetchMock as unknown as typeof fetch;

			const handler = vi.fn();
			const store = new TaskStreamStore();
			store.onTaskCompleted = handler;
			void store.connect(['vm']);
			await vi.advanceTimersByTimeAsync(0);
			expect(store.status).toBe('open');
			expect((store as any).safetyPollTimer).not.toBeNull();

			// Fire the old safety poll, then terminate the session while its
			// request is still in flight.
			await vi.advanceTimersByTimeAsync(30_000);
			expect(oldPollStarted).toBe(true);
			store.resetSession();
			expect((store as any).safetyPollTimer).toBeNull();

			resolveOldPoll({
				ok: true,
				status: 200,
				json: () =>
					Promise.resolve({
						items: [
							{
								task_id: 'op-old-session-safety',
								status: 'Succeeded',
								operation: 'CreateVm',
								resource_kind: 'vm',
								resource_id: 'vm-old',
								finished_unix_ms: Date.now()
							}
						]
					})
			} as unknown as Response);
			await vi.advanceTimersByTimeAsync(0);
			expect(handler).not.toHaveBeenCalled();

			// No safety timer runs until a new connection is established.
			await vi.advanceTimersByTimeAsync(60_000);
			const taskPollCalls = () =>
				fetchMock.mock.calls.filter(([url]) => String(url).endsWith('/v1/tasks'));
			expect(taskPollCalls()).toHaveLength(1);

			// Reconnecting starts a fresh safety poll that delivers new-session
			// terminal events.
			void store.connect(['vm']);
			await vi.advanceTimersByTimeAsync(0);
			expect(store.status).toBe('open');
			expect(streamCount).toBe(2);
			expect((store as any).safetyPollTimer).not.toBeNull();

			await vi.advanceTimersByTimeAsync(30_000);
			expect(taskPollCalls()).toHaveLength(2);
			expect(handler).toHaveBeenCalledTimes(1);
			expect(handler).toHaveBeenCalledWith(
				expect.objectContaining({
					task_id: 'op-new-session-safety',
					status: 'Succeeded'
				})
			);

			store.disconnect();
			expect((store as any).safetyPollTimer).toBeNull();
		} finally {
			vi.useRealTimers();
		}
	});

	it('markAuthExpired stops the safety poll timer', async () => {
		vi.useFakeTimers();
		try {
			setLoggedIn(true);
			const stream = makeControlledReader();
			const fetchMock = vi.fn((url: RequestInfo | URL, _init?: RequestInit) => {
				if (String(url).includes('/v1/tasks/stream')) {
					return Promise.resolve({
						ok: true,
						status: 200,
						body: { getReader: () => stream.reader }
					} as unknown as Response);
				}
				return Promise.resolve({
					ok: true,
					status: 200,
					json: () => Promise.resolve({ items: [] })
				} as unknown as Response);
			});
			globalThis.fetch = fetchMock as unknown as typeof fetch;

			const store = new TaskStreamStore();
			void store.connect();
			await vi.advanceTimersByTimeAsync(0);
			expect(store.status).toBe('open');
			expect((store as any).safetyPollTimer).not.toBeNull();

			store.markAuthExpired();
			expect(store.authExpired).toBe(true);
			expect(store.status).toBe('error');
			expect(store.transport).toBe('none');
			expect((store as any).safetyPollTimer).toBeNull();

			await vi.advanceTimersByTimeAsync(60_000);
			const taskPollCalls = fetchMock.mock.calls.filter(([url]) =>
				String(url).endsWith('/v1/tasks')
			);
			expect(taskPollCalls).toHaveLength(0);
			store.disconnect();
		} finally {
			vi.useRealTimers();
		}
	});

	it('safety poll 401 stops the safety poll timer', async () => {
		vi.useFakeTimers();
		try {
			setLoggedIn(true);
			const stream = makeControlledReader();
			const fetchMock = vi.fn((url: RequestInfo | URL, _init?: RequestInit) => {
				if (String(url).includes('/v1/tasks/stream')) {
					return Promise.resolve({
						ok: true,
						status: 200,
						body: { getReader: () => stream.reader }
					} as unknown as Response);
				}
				return Promise.resolve({
					ok: false,
					status: 401
				} as unknown as Response);
			});
			globalThis.fetch = fetchMock as unknown as typeof fetch;

			const store = new TaskStreamStore();
			const expired = vi.fn();
			store.onAuthExpired = expired;
			void store.connect();
			await vi.advanceTimersByTimeAsync(0);
			expect(store.status).toBe('open');
			expect((store as any).safetyPollTimer).not.toBeNull();

			await vi.advanceTimersByTimeAsync(30_000);
			expect(store.authExpired).toBe(true);
			expect(store.status).toBe('error');
			expect(store.transport).toBe('none');
			expect(expired).toHaveBeenCalledTimes(1);
			expect((store as any).safetyPollTimer).toBeNull();

			await vi.advanceTimersByTimeAsync(60_000);
			const taskPollCalls = fetchMock.mock.calls.filter(([url]) =>
				String(url).endsWith('/v1/tasks')
			);
			expect(taskPollCalls).toHaveLength(1);
			store.disconnect();
		} finally {
			vi.useRealTimers();
		}
	});

	it('SSE stream ending hands off to fallback polling and clears the safety timer', async () => {
		vi.useFakeTimers();
		try {
			setLoggedIn(true);
			const stream = makeControlledReader();
			const fetchMock = vi.fn((url: RequestInfo | URL, _init?: RequestInit) => {
				if (String(url).includes('/v1/tasks/stream')) {
					return Promise.resolve({
						ok: true,
						status: 200,
						body: { getReader: () => stream.reader }
					} as unknown as Response);
				}
				return Promise.resolve({
					ok: true,
					status: 200,
					json: () => Promise.resolve({ items: [] })
				} as unknown as Response);
			});
			globalThis.fetch = fetchMock as unknown as typeof fetch;

			const store = new TaskStreamStore();
			void store.connect();
			await vi.advanceTimersByTimeAsync(0);
			expect(store.status).toBe('open');
			expect(store.transport).toBe('sse');
			expect((store as any).safetyPollTimer).not.toBeNull();
			expect((store as any).pollTimer).toBeNull();

			stream.end();
			await vi.advanceTimersByTimeAsync(0);

			expect(store.status).toBe('idle');
			expect(store.transport).toBe('polling');
			expect((store as any).safetyPollTimer).toBeNull();
			expect((store as any).pollTimer).not.toBeNull();

			store.disconnect();
			expect((store as any).pollTimer).toBeNull();
			expect((store as any).safetyPollTimer).toBeNull();
		} finally {
			vi.useRealTimers();
		}
	});

	it('safety poll persists dedupe across repeated polls and stops on disconnect', async () => {
		vi.useFakeTimers();
		try {
			setLoggedIn(true);
			const stream = makeControlledReader();
			const repeatedItems = [
				{
					task_id: 'op-repeated-safety',
					status: 'Succeeded',
					operation: 'CreateVm',
					resource_kind: 'vm',
					resource_id: 'vm-1',
					finished_unix_ms: Date.now(),
					error_code: null,
					error_message: null
				},
				{
					task_id: 'op-nonterminal-ignored',
					status: 'Running',
					operation: 'MigrateVm',
					resource_kind: 'vm',
					resource_id: 'vm-1',
					finished_unix_ms: null,
					error_code: null,
					error_message: null
				}
			];
			const fetchMock = vi.fn((url: RequestInfo | URL, _init?: RequestInit) => {
				if (String(url).includes('/v1/tasks/stream')) {
					return Promise.resolve({
						ok: true,
						status: 200,
						body: { getReader: () => stream.reader }
					} as unknown as Response);
				}
				return Promise.resolve({
					ok: true,
					status: 200,
					json: () => Promise.resolve({ items: repeatedItems })
				} as unknown as Response);
			});
			globalThis.fetch = fetchMock as unknown as typeof fetch;

			const handler = vi.fn();
			const store = new TaskStreamStore();
			store.onTaskCompleted = handler;
			void store.connect(['vm']);
			await vi.advanceTimersByTimeAsync(0);

			const taskPollCalls = () =>
				fetchMock.mock.calls.filter(([url]) => String(url).endsWith('/v1/tasks'));

			// Four safety polls over 120s: the persistent fingerprint dedupe must
			// prevent re-notification even beyond the old TTL window.
			for (let poll = 1; poll <= 4; poll += 1) {
				await vi.advanceTimersByTimeAsync(30_000);
				await vi.advanceTimersByTimeAsync(0);
				expect(taskPollCalls()).toHaveLength(poll);
				const [, init] = taskPollCalls()[poll - 1];
				const body = JSON.parse(String(init?.body));
				expect(body.filters.terminal_within).toBe('60s');
			}
			expect(handler).toHaveBeenCalledTimes(1);
			expect(handler).toHaveBeenCalledWith(
				expect.objectContaining({
					task_id: 'op-repeated-safety',
					status: 'Succeeded'
				})
			);

			store.disconnect();
			expect((store as any).safetyPollTimer).toBeNull();
			await vi.advanceTimersByTimeAsync(60_000);
			expect(taskPollCalls()).toHaveLength(4);
			expect(handler).toHaveBeenCalledTimes(1);
		} finally {
			vi.useRealTimers();
		}
	});

	it('single-kind safety poll sends resource_kind vm and ignores out-of-scope node tasks', async () => {
		vi.useFakeTimers();
		try {
			setLoggedIn(true);
			const stream = makeControlledReader();
			const fetchMock = vi.fn((url: RequestInfo | URL, _init?: RequestInit) => {
				if (String(url).includes('/v1/tasks/stream')) {
					return Promise.resolve({
						ok: true,
						status: 200,
						body: { getReader: () => stream.reader }
					} as unknown as Response);
				}
				return Promise.resolve({
					ok: true,
					status: 200,
					json: () =>
						Promise.resolve({
							items: [
								{
									task_id: 'op-node-out-of-scope',
									status: 'Succeeded',
									operation: 'DrainNode',
									resource_kind: 'node',
									resource_id: 'n-1',
									finished_unix_ms: Date.now()
								},
								{
									task_id: 'op-vm-in-scope',
									status: 'Succeeded',
									operation: 'CreateVm',
									resource_kind: 'vm',
									resource_id: 'vm-1',
									finished_unix_ms: Date.now()
								}
							]
						})
				} as unknown as Response);
			});
			globalThis.fetch = fetchMock as unknown as typeof fetch;

			const handler = vi.fn();
			const store = new TaskStreamStore();
			store.onTaskCompleted = handler;
			void store.connect(['vm']);
			await vi.advanceTimersByTimeAsync(0);
			await vi.advanceTimersByTimeAsync(30_000);
			await vi.advanceTimersByTimeAsync(0);

			const taskPollCalls = fetchMock.mock.calls.filter(([url]) =>
				String(url).endsWith('/v1/tasks')
			);
			expect(taskPollCalls).toHaveLength(1);
			const [, init] = taskPollCalls[0];
			expect(JSON.parse(String(init?.body))).toEqual({
				page: 1,
				page_size: 50,
				sort: { field: 'finished_unix_ms', direction: 'desc' },
				filters: { terminal_within: '60s', resource_kind: 'vm' }
			});
			expect(handler).toHaveBeenCalledTimes(1);
			expect(handler).toHaveBeenCalledWith(
				expect.objectContaining({
					task_id: 'op-vm-in-scope',
					resource_kind: 'vm'
				})
			);
			expect(
				handler.mock.calls.some(([task]) => task.task_id === 'op-node-out-of-scope')
			).toBe(false);

			store.disconnect();
		} finally {
			vi.useRealTimers();
		}
	});

	it('mixed watched kinds omit server kind filters and include image while ignoring unwatched/unknown tasks', async () => {
		vi.useFakeTimers();
		try {
			setLoggedIn(true);
			const stream = makeControlledReader();
			const fetchMock = vi.fn((url: RequestInfo | URL, _init?: RequestInit) => {
				if (String(url).includes('/v1/tasks/stream')) {
					return Promise.resolve({
						ok: true,
						status: 200,
						body: { getReader: () => stream.reader }
					} as unknown as Response);
				}
				return Promise.resolve({
					ok: true,
					status: 200,
					json: () =>
						Promise.resolve({
							items: [
								{
									task_id: 'op-network-out-of-scope',
									status: 'Succeeded',
									operation: 'CreateNetwork',
									resource_kind: 'network',
									resource_id: 'net-1',
									finished_unix_ms: Date.now()
								},
								{
									task_id: 'op-image-scoped',
									status: 'Succeeded',
									operation: 'ImportImage',
									resource_kind: 'image',
									resource_id: 'img-1',
									finished_unix_ms: Date.now()
								},
								{
									task_id: 'op-unknown-kind-ignored',
									status: 'Succeeded',
									operation: 'ApplyArchitecture',
									resource_kind: 'Cluster',
									resource_id: 'cluster-1',
									finished_unix_ms: Date.now()
								},
								{
									task_id: 'op-missing-kind',
									status: 'Succeeded',
									operation: 'CreateVm',
									resource_id: 'vm-missing',
									finished_unix_ms: Date.now()
								},
								{
									task_id: 'op-vm-scoped',
									status: 'Succeeded',
									operation: 'CreateVm',
									resource_kind: 'vm',
									resource_id: 'vm-1',
									finished_unix_ms: Date.now()
								},
								{
									task_id: 'op-node-scoped',
									status: 'Failed',
									operation: 'DrainNode',
									resource_kind: 'node',
									resource_id: 'n-1',
									finished_unix_ms: Date.now()
								},
								{
									task_id: 'op-volume-scoped',
									status: 'Succeeded',
									operation: 'CreateVolume',
									resource_kind: 'volume',
									resource_id: 'vol-1',
									finished_unix_ms: Date.now()
								}
							]
						})
				} as unknown as Response);
			});
			globalThis.fetch = fetchMock as unknown as typeof fetch;

			const handler = vi.fn();
			const store = new TaskStreamStore();
			store.onTaskCompleted = handler;
			void store.connect(['vm', 'node', 'volume', 'image']);
			await vi.advanceTimersByTimeAsync(0);
			await vi.advanceTimersByTimeAsync(30_000);
			await vi.advanceTimersByTimeAsync(0);

			const taskPollCalls = fetchMock.mock.calls.filter(([url]) =>
				String(url).endsWith('/v1/tasks')
			);
			expect(taskPollCalls).toHaveLength(1);
			const [, init] = taskPollCalls[0];
			expect(JSON.parse(String(init?.body))).toEqual({
				page: 1,
				page_size: 50,
				sort: { field: 'finished_unix_ms', direction: 'desc' },
				filters: { terminal_within: '60s' }
			});
			expect(handler).toHaveBeenCalledTimes(4);
			const deliveredIds = handler.mock.calls.map(([task]) => task.task_id).sort();
			expect(deliveredIds).toEqual([
				'op-image-scoped',
				'op-node-scoped',
				'op-vm-scoped',
				'op-volume-scoped'
			]);

			store.disconnect();
		} finally {
			vi.useRealTimers();
		}
	});

	it('all-supported multi-kind safety poll sends resource_kinds and filters other kinds client-side', async () => {
		vi.useFakeTimers();
		try {
			setLoggedIn(true);
			const stream = makeControlledReader();
			const fetchMock = vi.fn((url: RequestInfo | URL, _init?: RequestInit) => {
				if (String(url).includes('/v1/tasks/stream')) {
					return Promise.resolve({
						ok: true,
						status: 200,
						body: { getReader: () => stream.reader }
					} as unknown as Response);
				}
				return Promise.resolve({
					ok: true,
					status: 200,
					json: () =>
						Promise.resolve({
							items: [
								{
									task_id: 'op-supported-network-out-of-scope',
									status: 'Succeeded',
									operation: 'CreateNetwork',
									resource_kind: 'network',
									resource_id: 'net-1',
									finished_unix_ms: Date.now()
								},
								{
									task_id: 'op-supported-vm-scoped',
									status: 'Succeeded',
									operation: 'CreateVm',
									resource_kind: 'vm',
									resource_id: 'vm-1',
									finished_unix_ms: Date.now()
								},
								{
									task_id: 'op-supported-node-scoped',
									status: 'Failed',
									operation: 'DrainNode',
									resource_kind: 'node',
									resource_id: 'n-1',
									finished_unix_ms: Date.now()
								},
								{
									task_id: 'op-supported-volume-scoped',
									status: 'Succeeded',
									operation: 'CreateVolume',
									resource_kind: 'volume',
									resource_id: 'vol-1',
									finished_unix_ms: Date.now()
								}
							]
						})
				} as unknown as Response);
			});
			globalThis.fetch = fetchMock as unknown as typeof fetch;

			const handler = vi.fn();
			const store = new TaskStreamStore();
			store.onTaskCompleted = handler;
			void store.connect(['vm', 'node', 'volume']);
			await vi.advanceTimersByTimeAsync(0);
			await vi.advanceTimersByTimeAsync(30_000);
			await vi.advanceTimersByTimeAsync(0);

			const taskPollCalls = fetchMock.mock.calls.filter(([url]) =>
				String(url).endsWith('/v1/tasks')
			);
			expect(taskPollCalls).toHaveLength(1);
			const [, init] = taskPollCalls[0];
			expect(JSON.parse(String(init?.body))).toEqual({
				page: 1,
				page_size: 50,
				sort: { field: 'finished_unix_ms', direction: 'desc' },
				filters: { terminal_within: '60s', resource_kinds: 'vm,node,volume' }
			});
			expect(handler).toHaveBeenCalledTimes(3);
			const deliveredIds = handler.mock.calls.map(([task]) => task.task_id).sort();
			expect(deliveredIds).toEqual([
				'op-supported-node-scoped',
				'op-supported-vm-scoped',
				'op-supported-volume-scoped'
			]);

			store.disconnect();
		} finally {
			vi.useRealTimers();
		}
	});

	it('mixed supported+unsupported watched kinds omit server kind filters and still filter client-side', async () => {
		vi.useFakeTimers();
		try {
			setLoggedIn(true);
			const stream = makeControlledReader();
			const fetchMock = vi.fn((url: RequestInfo | URL, _init?: RequestInit) => {
				if (String(url).includes('/v1/tasks/stream')) {
					return Promise.resolve({
						ok: true,
						status: 200,
						body: { getReader: () => stream.reader }
					} as unknown as Response);
				}
				return Promise.resolve({
					ok: true,
					status: 200,
					json: () =>
						Promise.resolve({
							items: [
								{
									task_id: 'op-mixed-node-out-of-scope',
									status: 'Succeeded',
									operation: 'DrainNode',
									resource_kind: 'node',
									resource_id: 'n-1',
									finished_unix_ms: Date.now()
								},
								{
									task_id: 'op-mixed-vm-scoped',
									status: 'Succeeded',
									operation: 'CreateVm',
									resource_kind: 'vm',
									resource_id: 'vm-1',
									finished_unix_ms: Date.now()
								},
								{
									task_id: 'op-mixed-image-scoped',
									status: 'Succeeded',
									operation: 'ImportImage',
									resource_kind: 'image',
									resource_id: 'img-1',
									finished_unix_ms: Date.now()
								}
							]
						})
				} as unknown as Response);
			});
			globalThis.fetch = fetchMock as unknown as typeof fetch;

			const handler = vi.fn();
			const store = new TaskStreamStore();
			store.onTaskCompleted = handler;
			void store.connect(['vm', 'image']);
			await vi.advanceTimersByTimeAsync(0);
			await vi.advanceTimersByTimeAsync(30_000);
			await vi.advanceTimersByTimeAsync(0);

			const taskPollCalls = fetchMock.mock.calls.filter(([url]) =>
				String(url).endsWith('/v1/tasks')
			);
			expect(taskPollCalls).toHaveLength(1);
			const [, init] = taskPollCalls[0];
			expect(JSON.parse(String(init?.body))).toEqual({
				page: 1,
				page_size: 50,
				sort: { field: 'finished_unix_ms', direction: 'desc' },
				filters: { terminal_within: '60s' }
			});
			expect(handler).toHaveBeenCalledTimes(2);
			const deliveredIds = handler.mock.calls.map(([task]) => task.task_id).sort();
			expect(deliveredIds).toEqual(['op-mixed-image-scoped', 'op-mixed-vm-scoped']);

			store.disconnect();
		} finally {
			vi.useRealTimers();
		}
	});

	it('unsupported single watched kind omits resource_kind and still filters client-side', async () => {
		vi.useFakeTimers();
		try {
			setLoggedIn(true);
			const stream = makeControlledReader();
			const fetchMock = vi.fn((url: RequestInfo | URL, _init?: RequestInit) => {
				if (String(url).includes('/v1/tasks/stream')) {
					return Promise.resolve({
						ok: true,
						status: 200,
						body: { getReader: () => stream.reader }
					} as unknown as Response);
				}
				return Promise.resolve({
					ok: true,
					status: 200,
					json: () =>
						Promise.resolve({
							items: [
								{
									task_id: 'op-unsupported-out-of-scope',
									status: 'Succeeded',
									operation: 'CreateVm',
									resource_kind: 'vm',
									resource_id: 'vm-1',
									finished_unix_ms: Date.now()
								},
								{
									task_id: 'op-unsupported-in-scope',
									status: 'Succeeded',
									operation: 'ApplyArchitecture',
									resource_kind: 'Cluster',
									resource_id: 'cluster-1',
									finished_unix_ms: Date.now()
								}
							]
						})
				} as unknown as Response);
			});
			globalThis.fetch = fetchMock as unknown as typeof fetch;

			const handler = vi.fn();
			const store = new TaskStreamStore();
			store.onTaskCompleted = handler;
			void store.connect(['Cluster']);
			await vi.advanceTimersByTimeAsync(0);
			await vi.advanceTimersByTimeAsync(30_000);
			await vi.advanceTimersByTimeAsync(0);

			const taskPollCalls = fetchMock.mock.calls.filter(([url]) =>
				String(url).endsWith('/v1/tasks')
			);
			expect(taskPollCalls).toHaveLength(1);
			const [, init] = taskPollCalls[0];
			expect(JSON.parse(String(init?.body))).toEqual({
				page: 1,
				page_size: 50,
				sort: { field: 'finished_unix_ms', direction: 'desc' },
				filters: { terminal_within: '60s' }
			});
			expect(handler).toHaveBeenCalledTimes(1);
			expect(handler).toHaveBeenCalledWith(
				expect.objectContaining({
					task_id: 'op-unsupported-in-scope',
					resource_kind: 'Cluster'
				})
			);

			store.disconnect();
		} finally {
			vi.useRealTimers();
		}
	});

	it('fallback poll respects watched resource scope in request and client-side filtering', async () => {
		vi.useFakeTimers();
		try {
			setLoggedIn(true);
			const stream = makeControlledReader();
			const fetchMock = vi.fn((url: RequestInfo | URL, _init?: RequestInit) => {
				if (String(url).includes('/v1/tasks/stream')) {
					return Promise.resolve({
						ok: true,
						status: 200,
						body: { getReader: () => stream.reader }
					} as unknown as Response);
				}
				return Promise.resolve({
					ok: true,
					status: 200,
					json: () =>
						Promise.resolve({
							items: [
								{
									task_id: 'op-fallback-node-outsider',
									status: 'Succeeded',
									operation: 'DrainNode',
									resource_kind: 'node',
									resource_id: 'n-1',
									finished_unix_ms: Date.now()
								},
								{
									task_id: 'op-fallback-vm-scoped',
									status: 'Succeeded',
									operation: 'CreateVm',
									resource_kind: 'vm',
									resource_id: 'vm-1',
									finished_unix_ms: Date.now()
								}
							]
						})
				} as unknown as Response);
			});
			globalThis.fetch = fetchMock as unknown as typeof fetch;

			const handler = vi.fn();
			const store = new TaskStreamStore();
			store.onTaskCompleted = handler;
			void store.connect(['vm']);
			await vi.advanceTimersByTimeAsync(0);
			expect(store.status).toBe('open');

			// Switch to fallback polling; the fallback request must keep the
			// watched resource_kind filter but must not add terminal_within.
			store.startPollingFallback(1_000);
			await vi.advanceTimersByTimeAsync(1_000);
			await vi.advanceTimersByTimeAsync(0);

			const taskPollCalls = fetchMock.mock.calls.filter(([url]) =>
				String(url).endsWith('/v1/tasks')
			);
			expect(taskPollCalls).toHaveLength(1);
			const [, init] = taskPollCalls[0];
			expect(JSON.parse(String(init?.body))).toEqual({
				page: 1,
				page_size: 50,
				sort: { field: 'finished_unix_ms', direction: 'desc' },
				filters: { resource_kind: 'vm' }
			});
			expect(handler).toHaveBeenCalledTimes(1);
			expect(handler).toHaveBeenCalledWith(
				expect.objectContaining({
					task_id: 'op-fallback-vm-scoped',
					resource_kind: 'vm'
				})
			);

			store.disconnect();
		} finally {
			vi.useRealTimers();
		}
	});

	it('safety poll delivers a later terminal transition for a reused operation id', async () => {
		vi.useFakeTimers();
		try {
			setLoggedIn(true);
			const stream = makeControlledReader();
			const firstTime = Date.now();
			const secondTime = firstTime + 45_000;
			let pollResponse: Array<Record<string, unknown>> = [
				{
					task_id: 'op-reused-id',
					status: 'Failed',
					operation: 'StartVm',
					resource_kind: 'vm',
					resource_id: 'vm-1',
					finished_unix_ms: firstTime,
					error_code: 'DISPATCH_FAILED',
					error_message: 'agent unavailable'
				}
			];
			const fetchMock = vi.fn((url: RequestInfo | URL, _init?: RequestInit) => {
				if (String(url).includes('/v1/tasks/stream')) {
					return Promise.resolve({
						ok: true,
						status: 200,
						body: { getReader: () => stream.reader }
					} as unknown as Response);
				}
				return Promise.resolve({
					ok: true,
					status: 200,
					json: () => Promise.resolve({ items: pollResponse })
				} as unknown as Response);
			});
			globalThis.fetch = fetchMock as unknown as typeof fetch;

			const handler = vi.fn();
			const store = new TaskStreamStore();
			store.onTaskCompleted = handler;
			void store.connect(['vm']);
			await vi.advanceTimersByTimeAsync(0);

			// First poll: Failed at T1 delivered.
			await vi.advanceTimersByTimeAsync(30_000);
			await vi.advanceTimersByTimeAsync(0);
			expect(handler).toHaveBeenCalledTimes(1);

			// Same terminal row at second poll is suppressed.
			await vi.advanceTimersByTimeAsync(30_000);
			await vi.advanceTimersByTimeAsync(0);
			expect(handler).toHaveBeenCalledTimes(1);

			// Reused operation_id transitions again: Succeeded at T2 must be
			// delivered despite the persistent occurrence dedupe set.
			pollResponse = [
				{
					task_id: 'op-reused-id',
					status: 'Succeeded',
					operation: 'StartVm',
					resource_kind: 'vm',
					resource_id: 'vm-1',
					finished_unix_ms: secondTime,
					error_code: null,
					error_message: null
				}
			];
			await vi.advanceTimersByTimeAsync(30_000);
			await vi.advanceTimersByTimeAsync(0);
			expect(handler).toHaveBeenCalledTimes(2);
			expect(handler.mock.calls[0][0]).toEqual(
				expect.objectContaining({
					task_id: 'op-reused-id',
					status: 'Failed',
					event_unix_ms: firstTime
				})
			);
			expect(handler.mock.calls[1][0]).toEqual(
				expect.objectContaining({
					task_id: 'op-reused-id',
					status: 'Succeeded',
					event_unix_ms: secondTime
				})
			);

			// resetDeduplication clears the occurrence dedupe set, so the same row may
			// notify once more when explicitly requested.
			store.resetDeduplication();
			await vi.advanceTimersByTimeAsync(30_000);
			await vi.advanceTimersByTimeAsync(0);
			expect(handler).toHaveBeenCalledTimes(3);

			store.disconnect();
		} finally {
			vi.useRealTimers();
		}
	});

	it('disconnect invalidates an in-flight safety poll and reconnect uses a fresh generation', async () => {
		vi.useFakeTimers();
		try {
			setLoggedIn(true);
			const firstStream = makeControlledReader();
			const secondStream = makeControlledReader();
			let streamCount = 0;
			let resolveOldPoll!: (value: Response) => void;
			let oldPollStarted = false;
			const fetchMock = vi.fn((url: RequestInfo | URL, _init?: RequestInit) => {
				if (String(url).includes('/v1/tasks/stream')) {
					const reader = streamCount === 0 ? firstStream.reader : secondStream.reader;
					streamCount += 1;
					return Promise.resolve({
						ok: true,
						status: 200,
						body: { getReader: () => reader }
					} as unknown as Response);
				}
				if (!oldPollStarted) {
					oldPollStarted = true;
					return new Promise<Response>((resolve) => {
						resolveOldPoll = resolve;
					});
				}
				return Promise.resolve({
					ok: true,
					status: 200,
					json: () =>
						Promise.resolve({
							items: [
								{
									task_id: 'op-after-disconnect-safety',
									status: 'Succeeded',
									operation: 'CreateVm',
									resource_kind: 'vm',
									resource_id: 'vm-new',
									finished_unix_ms: Date.now(),
									error_code: null,
									error_message: null
								}
							]
						})
				} as unknown as Response);
			});
			globalThis.fetch = fetchMock as unknown as typeof fetch;

			const handler = vi.fn();
			const store = new TaskStreamStore();
			store.onTaskCompleted = handler;
			void store.connect(['vm']);
			await vi.advanceTimersByTimeAsync(0);
			expect(store.status).toBe('open');
			expect((store as any).safetyPollTimer).not.toBeNull();

			// Start a safety poll, then disconnect while it is in flight.
			await vi.advanceTimersByTimeAsync(30_000);
			expect(oldPollStarted).toBe(true);
			store.disconnect();
			expect((store as any).safetyPollTimer).toBeNull();

			resolveOldPoll({
				ok: true,
				status: 200,
				json: () =>
					Promise.resolve({
						items: [
							{
								task_id: 'op-disconnected-safety',
								status: 'Succeeded',
								operation: 'CreateVm',
								resource_kind: 'vm',
								resource_id: 'vm-old',
								finished_unix_ms: Date.now()
							}
						]
					})
			} as unknown as Response);
			await vi.advanceTimersByTimeAsync(0);
			expect(handler).not.toHaveBeenCalled();

			// Reconnecting uses a fresh generation and safety polling works.
			void store.connect(['vm']);
			await vi.advanceTimersByTimeAsync(0);
			expect(store.status).toBe('open');
			expect(streamCount).toBe(2);
			expect((store as any).safetyPollTimer).not.toBeNull();

			await vi.advanceTimersByTimeAsync(30_000);
			await vi.advanceTimersByTimeAsync(0);
			expect(handler).toHaveBeenCalledTimes(1);
			expect(handler).toHaveBeenCalledWith(
				expect.objectContaining({
					task_id: 'op-after-disconnect-safety',
					status: 'Succeeded'
				})
			);

			store.disconnect();
		} finally {
			vi.useRealTimers();
		}
	});

	it('image-only watched kind omits server scope filter and matches image client-side', async () => {
		vi.useFakeTimers();
		try {
			setLoggedIn(true);
			const stream = makeControlledReader();
			const fetchMock = vi.fn((url: RequestInfo | URL, _init?: RequestInit) => {
				if (String(url).includes('/v1/tasks/stream')) {
					return Promise.resolve({
						ok: true,
						status: 200,
						body: { getReader: () => stream.reader }
					} as unknown as Response);
				}
				return Promise.resolve({
					ok: true,
					status: 200,
					json: () =>
						Promise.resolve({
							items: [
								{
									task_id: 'op-image-in-scope',
									status: 'Succeeded',
									operation: 'ImportImage',
									resource_kind: 'image',
									resource_id: 'img-1',
									finished_unix_ms: Date.now()
								},
								{
									task_id: 'op-vm-out-of-scope',
									status: 'Succeeded',
									operation: 'CreateVm',
									resource_kind: 'vm',
									resource_id: 'vm-1',
									finished_unix_ms: Date.now()
								}
							]
						})
				} as unknown as Response);
			});
			globalThis.fetch = fetchMock as unknown as typeof fetch;

			const handler = vi.fn();
			const store = new TaskStreamStore();
			store.onTaskCompleted = handler;
			void store.connect(['image']);
			await vi.advanceTimersByTimeAsync(0);
			await vi.advanceTimersByTimeAsync(30_000);
			await vi.advanceTimersByTimeAsync(0);

			const taskPollCalls = fetchMock.mock.calls.filter(([url]) =>
				String(url).endsWith('/v1/tasks')
			);
			expect(taskPollCalls).toHaveLength(1);
			const [, init] = taskPollCalls[0];
			expect(JSON.parse(String(init?.body))).toEqual({
				page: 1,
				page_size: 50,
				sort: { field: 'finished_unix_ms', direction: 'desc' },
				filters: { terminal_within: '60s' }
			});
			expect(handler).toHaveBeenCalledTimes(1);
			expect(handler).toHaveBeenCalledWith(
				expect.objectContaining({
					task_id: 'op-image-in-scope',
					resource_kind: 'image'
				})
			);

			store.disconnect();
		} finally {
			vi.useRealTimers();
		}
	});

	it('normalizes watched kinds once for the SSE URL and list body', async () => {
		vi.useFakeTimers();
		try {
			setLoggedIn(true);
			const stream = makeControlledReader();
			const fetchMock = vi.fn((url: RequestInfo | URL, _init?: RequestInit) => {
				if (String(url).includes('/v1/tasks/stream')) {
					return Promise.resolve({
						ok: true,
						status: 200,
						body: { getReader: () => stream.reader }
					} as unknown as Response);
				}
				return Promise.resolve({
					ok: true,
					status: 200,
					json: () =>
						Promise.resolve({
							items: [
								{
									task_id: 'op-normalized-vm',
									status: 'Succeeded',
									operation: 'CreateVm',
									resource_kind: 'VM',
									resource_id: 'vm-1',
									finished_unix_ms: 777
								}
							]
						})
				} as unknown as Response);
			});
			globalThis.fetch = fetchMock as unknown as typeof fetch;

			const handler = vi.fn();
			const store = new TaskStreamStore();
			store.onTaskCompleted = handler;
			void store.connect([' VM ', 'vm']);
			await vi.advanceTimersByTimeAsync(0);
			const streamCall = fetchMock.mock.calls.find(([url]) =>
				String(url).includes('/v1/tasks/stream')
			);
			expect(String(streamCall?.[0])).toContain('/v1/tasks/stream?resource_kinds=vm');
			expect(String(streamCall?.[0])).not.toContain('VM');

			await vi.advanceTimersByTimeAsync(30_000);
			await vi.advanceTimersByTimeAsync(0);
			const taskPollCalls = fetchMock.mock.calls.filter(([url]) =>
				String(url).endsWith('/v1/tasks')
			);
			expect(taskPollCalls).toHaveLength(1);
			const [, init] = taskPollCalls[0];
			expect(JSON.parse(String(init?.body))).toEqual({
				page: 1,
				page_size: 50,
				sort: { field: 'finished_unix_ms', direction: 'desc' },
				filters: { terminal_within: '60s', resource_kind: 'vm' }
			});
			expect(handler).toHaveBeenCalledTimes(1);
			expect(handler).toHaveBeenCalledWith(
				expect.objectContaining({
					task_id: 'op-normalized-vm',
					resource_kind: 'VM'
				})
			);

			store.disconnect();
		} finally {
			vi.useRealTimers();
		}
	});

	it('fallback polling suppresses unchanged terminal rows beyond 60s even when timestamps are missing', async () => {
		vi.useFakeTimers();
		try {
			setLoggedIn(true);
			const unchangedRow = {
				task_id: 'op-fallback-ttl',
				status: 'Succeeded',
				operation: 'CreateVm',
				resource_kind: 'vm',
				resource_id: 'vm-1',
				event_unix_ms: null,
				finished_unix_ms: null,
				started_unix_ms: null,
				error_code: null,
				error_message: null
			};
			const fetchMock = vi.fn((_url: RequestInfo | URL, _init?: RequestInit) =>
				Promise.resolve({
					ok: true,
					status: 200,
					json: () => Promise.resolve({ items: [unchangedRow] })
				} as unknown as Response)
			);
			globalThis.fetch = fetchMock as unknown as typeof fetch;

			const handler = vi.fn();
			const store = new TaskStreamStore();
			store.onTaskCompleted = handler;
			store.startPollingFallback(30_000);
			for (let poll = 1; poll <= 4; poll += 1) {
				await vi.advanceTimersByTimeAsync(30_000);
				await vi.advanceTimersByTimeAsync(0);
				expect(fetchMock).toHaveBeenCalledTimes(poll);
			}

			expect(handler).toHaveBeenCalledTimes(1);
			expect(handler.mock.calls[0][0].event_unix_ms).toBeUndefined();
			store.disconnect();
		} finally {
			vi.useRealTimers();
		}
	});

	it('delivers reused operation_id transitions via SSE within 60s', async () => {
		const failed = {
			task_id: 'op-reused-sse',
			status: 'Failed',
			summary: 'StartVm',
			resource_kind: 'vm',
			resource_id: 'vm-1',
			event_unix_ms: 1000,
			error_code: 'DISPATCH_FAILED',
			error_message: 'agent unavailable'
		};
		const succeeded = {
			task_id: 'op-reused-sse',
			status: 'Succeeded',
			summary: 'StartVm',
			resource_kind: 'vm',
			resource_id: 'vm-1',
			event_unix_ms: 1500,
			error_code: null,
			error_message: null
		};
		const encoder = new TextEncoder();
		const payload = (item: unknown) =>
			encoder.encode(`data: ${JSON.stringify({ items: [item] })}\n\n`);
		mockFetchWithStream([payload(failed), payload(failed), payload(succeeded)]);

		const handler = vi.fn();
		const store = new TaskStreamStore();
		store.onTaskCompleted = handler;
		store.connect();
		await new Promise((r) => setTimeout(r, 40));

		expect(handler).toHaveBeenCalledTimes(2);
		expect(handler.mock.calls[0][0]).toEqual(
			expect.objectContaining({ task_id: 'op-reused-sse', status: 'Failed' })
		);
		expect(handler.mock.calls[1][0]).toEqual(
			expect.objectContaining({
				task_id: 'op-reused-sse',
				status: 'Succeeded'
			})
		);
		store.disconnect();
	});

	it('delivers reused operation_id transitions via fallback polling within 60s', async () => {
		let responseItems: Array<{
			task_id: string;
			status: string;
			operation: string;
			resource_kind: string;
			resource_id: string;
			finished_unix_ms: number;
			error_code: string | null;
			error_message: string | null;
		}> = [
			{
				task_id: 'op-reused-poll',
				status: 'Failed',
				operation: 'StartVm',
				resource_kind: 'vm',
				resource_id: 'vm-1',
				finished_unix_ms: 1000,
				error_code: 'DISPATCH_FAILED',
				error_message: 'agent unavailable'
			}
		];
		globalThis.fetch = vi.fn((_url: RequestInfo | URL, _init?: RequestInit) =>
			Promise.resolve({
				ok: true,
				status: 200,
				json: () => Promise.resolve({ items: responseItems })
			} as unknown as Response)
		) as unknown as typeof fetch;

		const handler = vi.fn();
		const store = new TaskStreamStore();
		store.onTaskCompleted = handler;
		await store.pollOnce();
		expect(handler).toHaveBeenCalledTimes(1);

		responseItems = [
			{
				task_id: 'op-reused-poll',
				status: 'Succeeded',
				operation: 'StartVm',
				resource_kind: 'vm',
				resource_id: 'vm-1',
				finished_unix_ms: 1500,
				error_code: null,
				error_message: null
			}
		];
		await store.pollOnce();
		expect(handler).toHaveBeenCalledTimes(2);
		expect(handler.mock.calls[0][0]).toEqual(
			expect.objectContaining({ task_id: 'op-reused-poll', status: 'Failed' })
		);
		expect(handler.mock.calls[1][0]).toEqual(
			expect.objectContaining({
				task_id: 'op-reused-poll',
				status: 'Succeeded'
			})
		);
		store.disconnect();
	});

	it('delivers reused task A then B, suppresses delayed A, and clears on reset', async () => {
		const occurrenceA = {
			task_id: 'op-reused-aba',
			status: 'Failed',
			operation: 'StartVm',
			resource_kind: 'vm',
			resource_id: 'vm-1',
			finished_unix_ms: 1000,
			error_code: 'DISPATCH_FAILED',
			error_message: 'agent unavailable'
		};
		const occurrenceB = {
			task_id: 'op-reused-aba',
			status: 'Succeeded',
			operation: 'StartVm',
			resource_kind: 'vm',
			resource_id: 'vm-1',
			finished_unix_ms: 1500,
			error_code: null,
			error_message: null
		};
		let responseItems: Array<typeof occurrenceA | typeof occurrenceB> = [occurrenceA];
		globalThis.fetch = vi.fn((_url: RequestInfo | URL, _init?: RequestInit) =>
			Promise.resolve({
				ok: true,
				status: 200,
				json: () => Promise.resolve({ items: responseItems })
			} as unknown as Response)
		) as unknown as typeof fetch;

		const handler = vi.fn();
		const store = new TaskStreamStore();
		store.onTaskCompleted = handler;
		await store.pollOnce();
		expect(handler).toHaveBeenCalledTimes(1);

		// Reused operation_id advances from occurrence A to occurrence B.
		responseItems = [occurrenceB];
		await store.pollOnce();
		expect(handler).toHaveBeenCalledTimes(2);
		expect(handler.mock.calls[1][0]).toEqual(
			expect.objectContaining({
				task_id: 'op-reused-aba',
				status: 'Succeeded'
			})
		);

		// Delayed/overlapping poll still carrying occurrence A must not
		// regress status or re-notify, even though B was the last delivered row.
		responseItems = [occurrenceA];
		await store.pollOnce();
		expect(handler).toHaveBeenCalledTimes(2);

		// Replaying both known occurrences is also suppressed.
		responseItems = [occurrenceA, occurrenceB];
		await store.pollOnce();
		expect(handler).toHaveBeenCalledTimes(2);

		store.resetDeduplication();
		responseItems = [occurrenceA];
		await store.pollOnce();
		expect(handler).toHaveBeenCalledTimes(3);
		expect(handler.mock.calls[2][0]).toEqual(
			expect.objectContaining({
				task_id: 'op-reused-aba',
				status: 'Failed'
			})
		);
		store.disconnect();
	});

	it('suppresses an older out-of-order terminal occurrence for the same task_id', async () => {
		const newer = {
			task_id: 'op-out-of-order',
			status: 'Succeeded',
			operation: 'StartVm',
			resource_kind: 'vm',
			resource_id: 'vm-1',
			finished_unix_ms: 2000,
			error_code: null,
			error_message: null
		};
		const older = {
			task_id: 'op-out-of-order',
			status: 'Failed',
			operation: 'StartVm',
			resource_kind: 'vm',
			resource_id: 'vm-1',
			finished_unix_ms: 1000,
			error_code: 'DISPATCH_FAILED',
			error_message: 'agent unavailable'
		};
		let responseItems: Array<typeof newer | typeof older> = [newer];
		globalThis.fetch = vi.fn((_url: RequestInfo | URL, _init?: RequestInit) =>
			Promise.resolve({
				ok: true,
				status: 200,
				json: () => Promise.resolve({ items: responseItems })
			} as unknown as Response)
		) as unknown as typeof fetch;

		const handler = vi.fn();
		const store = new TaskStreamStore();
		store.onTaskCompleted = handler;
		await store.pollOnce();
		expect(handler).toHaveBeenCalledTimes(1);
		expect(handler.mock.calls[0][0]).toEqual(
			expect.objectContaining({ task_id: 'op-out-of-order', status: 'Succeeded' })
		);

		// Older timestamp is suppressed even though its occurrence key was never
		// seen before, so stale overlapping delivery cannot regress status.
		responseItems = [older];
		await store.pollOnce();
		expect(handler).toHaveBeenCalledTimes(1);

		// Equal/newer occurrences continue to use occurrence-key dedupe.
		responseItems = [newer];
		await store.pollOnce();
		expect(handler).toHaveBeenCalledTimes(1);

		store.resetDeduplication();
		responseItems = [older];
		await store.pollOnce();
		expect(handler).toHaveBeenCalledTimes(2);
		store.disconnect();
	});

	it('fingerprints same-status same-timestamp terminal rows by failure cause', async () => {
		let responseItems = [
			{
				task_id: 'op-same-second-cause',
				status: 'Failed',
				operation: 'StartVm',
				resource_kind: 'vm',
				resource_id: 'vm-1',
				finished_unix_ms: 1000,
				error_code: 'DISPATCH_FAILED',
				error_message: 'agent unavailable'
			}
		];
		globalThis.fetch = vi.fn((_url: RequestInfo | URL, _init?: RequestInit) =>
			Promise.resolve({
				ok: true,
				status: 200,
				json: () => Promise.resolve({ items: responseItems })
			} as unknown as Response)
		) as unknown as typeof fetch;

		const handler = vi.fn();
		const store = new TaskStreamStore();
		store.onTaskCompleted = handler;
		await store.pollOnce();
		expect(handler).toHaveBeenCalledTimes(1);

		// Same operation_id, status, and second-resolution timestamp but a
		// different terminal cause must not collapse onto one fingerprint.
		responseItems = [
			{
				task_id: 'op-same-second-cause',
				status: 'Failed',
				operation: 'StartVm',
				resource_kind: 'vm',
				resource_id: 'vm-1',
				finished_unix_ms: 1000,
				error_code: 'TIMEOUT',
				error_message: 'agent request timed out'
			}
		];
		await store.pollOnce();
		expect(handler).toHaveBeenCalledTimes(2);
		expect(handler.mock.calls[1][0]).toEqual(
			expect.objectContaining({
				task_id: 'op-same-second-cause',
				error_code: 'TIMEOUT',
				error_message: 'agent request timed out'
			})
		);

		// Replaying the second occurrence unchanged is still suppressed.
		await store.pollOnce();
		expect(handler).toHaveBeenCalledTimes(2);
		store.disconnect();
	});

	it('bounds delivered fingerprints at 500 FIFO entries and allows oldest row redelivery after eviction', async () => {
		const makeRow = (index: number) => ({
			task_id: `op-evict-${index}`,
			status: 'Succeeded',
			operation: 'CreateVm',
			resource_kind: 'vm',
			resource_id: `vm-${index}`,
			finished_unix_ms: 1000,
			error_code: null,
			error_message: null
		});
		let responseItems = Array.from({ length: 501 }, (_, index) => makeRow(index));
		globalThis.fetch = vi.fn((_url: RequestInfo | URL, _init?: RequestInit) =>
			Promise.resolve({
				ok: true,
				status: 200,
				json: () => Promise.resolve({ items: responseItems })
			} as unknown as Response)
		) as unknown as typeof fetch;

		const handler = vi.fn();
		const store = new TaskStreamStore();
		store.onTaskCompleted = handler;
		await store.pollOnce();
		expect(handler).toHaveBeenCalledTimes(501);
		const occurrences = () => (store as any).deliveredOccurrences as Set<string>;
		const hasTask = (index: number) =>
			[...occurrences()].some((key) => key.startsWith(`op-evict-${index}\u0000`));
		expect(occurrences().size).toBeLessThanOrEqual(500);
		expect(hasTask(0)).toBe(false);
		expect(hasTask(1)).toBe(true);

		// Process retained task first, then evicted oldest: retained stays
		// suppressed; oldest is delivered again and eviction remains bounded.
		responseItems = [makeRow(2), makeRow(0)];
		await store.pollOnce();
		expect(handler).toHaveBeenCalledTimes(502);
		expect(occurrences().size).toBeLessThanOrEqual(500);
		const task0Calls = handler.mock.calls.filter(
			([task]) => task.task_id === 'op-evict-0'
		);
		const task2Calls = handler.mock.calls.filter(
			([task]) => task.task_id === 'op-evict-2'
		);
		expect(task0Calls).toHaveLength(2);
		expect(task2Calls).toHaveLength(1);
		store.disconnect();
	});
});
