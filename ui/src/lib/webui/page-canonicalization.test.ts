import { beforeEach, describe, expect, it, vi } from 'vitest';

const appState = vi.hoisted(() => ({
	page: {
		url: new URL('http://localhost/vms'),
		state: { from: 'test' }
	}
}));

vi.mock('$app/state', () => appState);
vi.mock('$app/navigation', () => ({
	goto: vi.fn()
}));

import { goto } from '$app/navigation';
import { createPageCanonicalizer } from './page-canonicalization.ts';

function calledPaths(): string[] {
	return vi.mocked(goto).mock.calls.map(([url]) => {
		const target = new URL(String(url));
		return target.pathname + target.search;
	});
}

describe('createPageCanonicalizer', () => {
	beforeEach(() => {
		vi.clearAllMocks();
		window.history.replaceState({}, '', '/vms');
		vi.mocked(goto).mockImplementation(async (url) => {
			window.history.replaceState({}, '', String(url));
		});
	});

	it('skips error states and canonicalizes once a successful load renders a page', async () => {
		const sync = createPageCanonicalizer();
		const errorUrl = new URL('http://localhost/vms?page=999');
		window.history.replaceState({}, '', '/vms?page=999');

		sync(errorUrl, 'error', { page: 1, pageSize: 50, totalItems: 0, totalPages: 1 });
		expect(goto).not.toHaveBeenCalled();
		expect(window.location.pathname + window.location.search).toBe('/vms?page=999');

		sync(errorUrl, 'ready', { page: 3, pageSize: 50, totalItems: 120, totalPages: 3 });
		await vi.waitFor(() => expect(goto).toHaveBeenCalledTimes(1));
		expect(calledPaths()).toEqual(['/vms?page=3']);
		expect(window.location.pathname + window.location.search).toBe('/vms?page=3');
	});

	it('queues a follow-up rewrite when clamping changes during a pending replacement', async () => {
		let release!: () => void;
		const pending = new Promise<void>((resolve) => {
			release = resolve;
		});
		vi.mocked(goto)
			.mockImplementationOnce(async (url) => {
				await pending;
				window.history.replaceState({}, '', String(url));
			})
			.mockImplementation(async (url) => {
				window.history.replaceState({}, '', String(url));
			});

		const sync = createPageCanonicalizer();
		window.history.replaceState({}, '', '/tasks?page=999');
		sync(new URL('http://localhost/tasks?page=999'), 'ready', {
			page: 3,
			pageSize: 50,
			totalItems: 120,
			totalPages: 3
		});
		await vi.waitFor(() => expect(goto).toHaveBeenCalledTimes(1));

		// The replacement loader resolved an out-of-range page again after the
		// dataset shrank. This is a new rendered page, not a duplicate request.
		sync(new URL('http://localhost/tasks?page=3'), 'ready', {
			page: 2,
			pageSize: 50,
			totalItems: 100,
			totalPages: 2
		});
		release();

		await vi.waitFor(() => expect(goto).toHaveBeenCalledTimes(2));
		await vi.waitFor(() =>
			expect(window.location.pathname + window.location.search).toBe('/tasks?page=2')
		);
		expect(calledPaths()).toEqual(['/tasks?page=3', '/tasks?page=2']);
	});

	it('coalesces duplicate syncs for the same target without extra navigation', async () => {
		let release!: () => void;
		const pending = new Promise<void>((resolve) => {
			release = resolve;
		});
		vi.mocked(goto).mockImplementationOnce(async (url) => {
			await pending;
			window.history.replaceState({}, '', String(url));
		});

		const sync = createPageCanonicalizer();
		const url = new URL('http://localhost/vms?page=999');
		window.history.replaceState({}, '', '/vms?page=999');
		const pagination = { page: 3, pageSize: 50, totalItems: 120, totalPages: 3 };

		sync(url, 'ready', pagination);
		await vi.waitFor(() => expect(goto).toHaveBeenCalledTimes(1));
		// A stale URL snapshot while the replace is in flight must not cause a
		// second navigation once the first target is already canonical.
		sync(url, 'ready', pagination);
		release();

		await vi.waitFor(() =>
			expect(window.location.pathname + window.location.search).toBe('/vms?page=3')
		);
		expect(goto).toHaveBeenCalledTimes(1);
	});
});
