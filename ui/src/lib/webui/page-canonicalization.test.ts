import { beforeEach, describe, expect, it, vi } from 'vitest';

const appState = vi.hoisted(() => ({
	page: {
		url: new URL('http://localhost/vms'),
		state: { from: 'test' }
	},
	navigating: {
		to: null as { url: URL } | null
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

function currentPath(): string {
	return window.location.pathname + window.location.search;
}

function setCurrentPage(href: string): void {
	const url = new URL(href, 'http://localhost');
	window.history.replaceState({}, '', href);
	appState.page.url = url;
}

describe('createPageCanonicalizer', () => {
	beforeEach(() => {
		vi.mocked(goto).mockReset();
		appState.navigating.to = null;
		setCurrentPage('/vms');
		vi.mocked(goto).mockImplementation(async (url) => {
			const target = new URL(String(url));
			setCurrentPage(target.pathname + target.search);
		});
	});

	it('skips error states and canonicalizes once a successful load renders a page', async () => {
		const canonicalizer = createPageCanonicalizer();
		const errorUrl = new URL('http://localhost/vms?page=999');
		setCurrentPage('/vms?page=999');

		canonicalizer.sync(errorUrl, 'error', {
			page: 1,
			pageSize: 50,
			totalItems: 0,
			totalPages: 1
		});
		expect(goto).not.toHaveBeenCalled();
		expect(currentPath()).toBe('/vms?page=999');

		canonicalizer.sync(errorUrl, 'ready', {
			page: 3,
			pageSize: 50,
			totalItems: 120,
			totalPages: 3
		});
		await vi.waitFor(() => expect(goto).toHaveBeenCalledTimes(1));
		expect(calledPaths()).toEqual(['/vms?page=3']);
		expect(currentPath()).toBe('/vms?page=3');
	});

	it('allows canonicalization while the triggering navigation is still marked current', async () => {
		const canonicalizer = createPageCanonicalizer();
		const url = new URL('http://localhost/vms?page=999');
		setCurrentPage('/vms?page=999');
		appState.navigating.to = { url: new URL(url.href) };

		canonicalizer.sync(url, 'ready', {
			page: 3,
			pageSize: 50,
			totalItems: 120,
			totalPages: 3
		});
		await vi.waitFor(() => expect(goto).toHaveBeenCalledTimes(1));
		expect(calledPaths()).toEqual(['/vms?page=3']);
		expect(currentPath()).toBe('/vms?page=3');
	});

	it('queues a follow-up rewrite when clamping changes during a pending replacement', async () => {
		let release!: () => void;
		const pending = new Promise<void>((resolve) => {
			release = resolve;
		});
		vi.mocked(goto)
			.mockImplementationOnce(async (url) => {
				await pending;
				const target = new URL(String(url));
				setCurrentPage(target.pathname + target.search);
			})
			.mockImplementation(async (url) => {
				const target = new URL(String(url));
				setCurrentPage(target.pathname + target.search);
			});

		const canonicalizer = createPageCanonicalizer();
		setCurrentPage('/tasks?page=999');
		canonicalizer.sync(new URL('http://localhost/tasks?page=999'), 'ready', {
			page: 3,
			pageSize: 50,
			totalItems: 120,
			totalPages: 3
		});
		await vi.waitFor(() => expect(goto).toHaveBeenCalledTimes(1));

		// The replacement loader resolved an out-of-range page again after the
		// dataset shrank. This is a new rendered page, not a duplicate request.
		canonicalizer.sync(new URL('http://localhost/tasks?page=3'), 'ready', {
			page: 2,
			pageSize: 50,
			totalItems: 100,
			totalPages: 2
		});
		release();

		await vi.waitFor(() => expect(goto).toHaveBeenCalledTimes(2));
		await vi.waitFor(() => expect(currentPath()).toBe('/tasks?page=2'));
		expect(calledPaths()).toEqual(['/tasks?page=3', '/tasks?page=2']);
	});

	it('coalesces duplicate syncs for the same target without extra navigation', async () => {
		let release!: () => void;
		const pending = new Promise<void>((resolve) => {
			release = resolve;
		});
		vi.mocked(goto).mockImplementationOnce(async (url) => {
			await pending;
			const target = new URL(String(url));
			setCurrentPage(target.pathname + target.search);
		});

		const canonicalizer = createPageCanonicalizer();
		const url = new URL('http://localhost/vms?page=999');
		setCurrentPage('/vms?page=999');
		const pagination = { page: 3, pageSize: 50, totalItems: 120, totalPages: 3 };

		canonicalizer.sync(url, 'ready', pagination);
		await vi.waitFor(() => expect(goto).toHaveBeenCalledTimes(1));
		// A stale URL snapshot while the replace is in flight must not cause a
		// second navigation once the first target is already canonical.
		canonicalizer.sync(url, 'ready', pagination);
		release();

		await vi.waitFor(() => expect(currentPath()).toBe('/vms?page=3'));
		expect(goto).toHaveBeenCalledTimes(1);
	});

	it('does not rewrite another route when a queued transform drains after a route change', async () => {
		let rejectFirst!: (error: Error) => void;
		const firstNavigation = new Promise<void>((_resolve, reject) => {
			rejectFirst = reject;
		});
		vi.mocked(goto).mockImplementationOnce(async () => {
			await firstNavigation;
		});

		const canonicalizer = createPageCanonicalizer();
		const url = new URL('http://localhost/vms?page=999');
		setCurrentPage('/vms?page=999');
		const pagination = { page: 3, pageSize: 50, totalItems: 120, totalPages: 3 };
		canonicalizer.sync(url, 'ready', pagination);
		await vi.waitFor(() => expect(goto).toHaveBeenCalledTimes(1));

		// Queue a second transform behind the pending replacement, then let a
		// user navigation to another route complete first.
		canonicalizer.sync(url, 'ready', pagination);
		setCurrentPage('/nodes');
		rejectFirst(new Error('navigation aborted'));
		await new Promise((resolve) => setTimeout(resolve, 0));

		expect(goto).toHaveBeenCalledTimes(1);
		expect(currentPath()).toBe('/nodes');
	});

	it('cancels queued rewrites when a newer sync settles in error', async () => {
		let rejectFirst!: (error: Error) => void;
		const firstNavigation = new Promise<void>((_resolve, reject) => {
			rejectFirst = reject;
		});
		vi.mocked(goto).mockImplementationOnce(async () => {
			await firstNavigation;
		});

		const canonicalizer = createPageCanonicalizer();
		const url = new URL('http://localhost/tasks?page=999');
		setCurrentPage('/tasks?page=999');
		const pagination = { page: 3, pageSize: 50, totalItems: 120, totalPages: 3 };
		canonicalizer.sync(url, 'ready', pagination);
		await vi.waitFor(() => expect(goto).toHaveBeenCalledTimes(1));

		canonicalizer.sync(url, 'ready', pagination);
		canonicalizer.sync(url, 'error', pagination);
		rejectFirst(new Error('navigation aborted'));
		await new Promise((resolve) => setTimeout(resolve, 0));

		expect(goto).toHaveBeenCalledTimes(1);
		expect(currentPath()).toBe('/tasks?page=999');
	});

	it('drops queued rewrites when a same-route query navigation settles in error', async () => {
		let rejectFirst!: (error: Error) => void;
		const firstNavigation = new Promise<void>((_resolve, reject) => {
			rejectFirst = reject;
		});
		vi.mocked(goto).mockImplementationOnce(async () => {
			await firstNavigation;
		});

		const canonicalizer = createPageCanonicalizer();
		const url = new URL('http://localhost/tasks?query=task&window=all&page=999');
		setCurrentPage('/tasks?query=task&window=all&page=999');
		const pagination = { page: 3, pageSize: 50, totalItems: 120, totalPages: 3 };
		canonicalizer.sync(url, 'ready', pagination);
		await vi.waitFor(() => expect(goto).toHaveBeenCalledTimes(1));

		// A duplicate transform waits behind the canonical replacement.
		canonicalizer.sync(url, 'ready', pagination);
		const errorUrl = new URL('http://localhost/tasks?query=missing&window=all');
		setCurrentPage('/tasks?query=missing&window=all');
		canonicalizer.sync(errorUrl, 'error', {
			page: 1,
			pageSize: 50,
			totalItems: 0,
			totalPages: 0
		});
		rejectFirst(new Error('navigation aborted'));
		await new Promise((resolve) => setTimeout(resolve, 0));

		expect(goto).toHaveBeenCalledTimes(1);
		expect(currentPath()).toBe('/tasks?query=missing&window=all');
	});

	it('drops queued rewrites when a same-route page navigation settles in error', async () => {
		let rejectFirst!: (error: Error) => void;
		const firstNavigation = new Promise<void>((_resolve, reject) => {
			rejectFirst = reject;
		});
		vi.mocked(goto).mockImplementationOnce(async () => {
			await firstNavigation;
		});

		const canonicalizer = createPageCanonicalizer();
		const url = new URL('http://localhost/tasks?query=task&window=all&page=999');
		setCurrentPage('/tasks?query=task&window=all&page=999');
		const pagination = { page: 3, pageSize: 50, totalItems: 120, totalPages: 3 };
		canonicalizer.sync(url, 'ready', pagination);
		await vi.waitFor(() => expect(goto).toHaveBeenCalledTimes(1));

		canonicalizer.sync(url, 'ready', pagination);
		const errorUrl = new URL('http://localhost/tasks?query=task&window=all&page=2');
		setCurrentPage('/tasks?query=task&window=all&page=2');
		canonicalizer.sync(errorUrl, 'error', {
			page: 2,
			pageSize: 50,
			totalItems: 0,
			totalPages: 0
		});
		rejectFirst(new Error('navigation aborted'));
		await new Promise((resolve) => setTimeout(resolve, 0));

		expect(goto).toHaveBeenCalledTimes(1);
		expect(currentPath()).toBe('/tasks?query=task&window=all&page=2');
	});

	it('ignores a different same-route page even without a settling error sync', async () => {
		let rejectFirst!: (error: Error) => void;
		const firstNavigation = new Promise<void>((_resolve, reject) => {
			rejectFirst = reject;
		});
		vi.mocked(goto).mockImplementationOnce(async () => {
			await firstNavigation;
		});

		const canonicalizer = createPageCanonicalizer();
		const url = new URL('http://localhost/tasks?query=task&window=all&page=999');
		setCurrentPage('/tasks?query=task&window=all&page=999');
		const pagination = { page: 3, pageSize: 50, totalItems: 120, totalPages: 3 };
		canonicalizer.sync(url, 'ready', pagination);
		await vi.waitFor(() => expect(goto).toHaveBeenCalledTimes(1));

		canonicalizer.sync(url, 'ready', pagination);
		setCurrentPage('/tasks?query=task&window=all&page=2');
		rejectFirst(new Error('navigation aborted'));
		await new Promise((resolve) => setTimeout(resolve, 0));

		expect(goto).toHaveBeenCalledTimes(1);
		expect(currentPath()).toBe('/tasks?query=task&window=all&page=2');
	});

	it('drops queued rewrites when a route navigation starts', async () => {
		let rejectFirst!: (error: Error) => void;
		const firstNavigation = new Promise<void>((_resolve, reject) => {
			rejectFirst = reject;
		});
		vi.mocked(goto).mockImplementationOnce(async () => {
			await firstNavigation;
		});

		const canonicalizer = createPageCanonicalizer();
		const url = new URL('http://localhost/vms?page=999');
		setCurrentPage('/vms?page=999');
		const pagination = { page: 3, pageSize: 50, totalItems: 120, totalPages: 3 };
		canonicalizer.sync(url, 'ready', pagination);
		await vi.waitFor(() => expect(goto).toHaveBeenCalledTimes(1));

		canonicalizer.sync(url, 'ready', pagination);
		canonicalizer.onBeforeNavigate(new URL('http://localhost/nodes'));
		rejectFirst(new Error('navigation aborted'));
		await new Promise((resolve) => setTimeout(resolve, 0));

		expect(goto).toHaveBeenCalledTimes(1);
		expect(currentPath()).toBe('/vms?page=999');
	});

	it('drops queued rewrites when the component is torn down', async () => {
		let rejectFirst!: (error: Error) => void;
		const firstNavigation = new Promise<void>((_resolve, reject) => {
			rejectFirst = reject;
		});
		vi.mocked(goto).mockImplementationOnce(async () => {
			await firstNavigation;
		});

		const canonicalizer = createPageCanonicalizer();
		const url = new URL('http://localhost/vms?page=999');
		setCurrentPage('/vms?page=999');
		const pagination = { page: 3, pageSize: 50, totalItems: 120, totalPages: 3 };
		canonicalizer.sync(url, 'ready', pagination);
		await vi.waitFor(() => expect(goto).toHaveBeenCalledTimes(1));

		canonicalizer.sync(url, 'ready', pagination);
		canonicalizer.cancel();
		rejectFirst(new Error('navigation aborted'));
		await new Promise((resolve) => setTimeout(resolve, 0));

		expect(goto).toHaveBeenCalledTimes(1);
		expect(currentPath()).toBe('/vms?page=999');
	});

	it('does not supersede a competing navigation while the old URL is still current', async () => {
		let rejectFirst!: (error: Error) => void;
		const firstNavigation = new Promise<void>((_resolve, reject) => {
			rejectFirst = reject;
		});
		vi.mocked(goto).mockImplementationOnce(async () => {
			await firstNavigation;
		});

		const canonicalizer = createPageCanonicalizer();
		const url = new URL('http://localhost/tasks?page=999');
		setCurrentPage('/tasks?page=999');
		const pagination = { page: 3, pageSize: 50, totalItems: 120, totalPages: 3 };
		canonicalizer.sync(url, 'ready', pagination);
		await vi.waitFor(() => expect(goto).toHaveBeenCalledTimes(1));

		// A duplicate transform is waiting behind the canonical replacement.
		canonicalizer.sync(url, 'ready', pagination);
		// The user navigation has started, but SvelteKit has not committed the
		// new URL yet and beforeNavigate callbacks are skipped while navigating.
		appState.navigating.to = { url: new URL('http://localhost/nodes') };
		rejectFirst(new Error('navigation aborted'));
		await new Promise((resolve) => setTimeout(resolve, 0));

		expect(goto).toHaveBeenCalledTimes(1);
		expect(currentPath()).toBe('/tasks?page=999');

		// Once the competing navigation settles, a fresh sync can still work.
		appState.navigating.to = null;
		setCurrentPage('/tasks?page=999');
		vi.mocked(goto).mockImplementation(async (targetUrl) => {
			const target = new URL(String(targetUrl));
			setCurrentPage(target.pathname + target.search);
		});
		canonicalizer.sync(url, 'ready', pagination);
		await vi.waitFor(() => expect(goto).toHaveBeenCalledTimes(2));
		expect(currentPath()).toBe('/tasks?page=3');
	});
});
