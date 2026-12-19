import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ROUTE_INTENTS, pathWithoutRouteIntent } from '#lib/shell/route-intent.ts';
import { canonicalPageHref } from './list-query.ts';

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
import { isReplaceCurrentUrlNavigation, replaceCurrentUrl } from './url-navigation.ts';

function calledPaths(): string[] {
	return vi.mocked(goto).mock.calls.map(([url]) => {
		const target = new URL(String(url));
		return target.pathname + target.search;
	});
}

describe('replaceCurrentUrl', () => {
	beforeEach(() => {
		vi.clearAllMocks();
		window.history.replaceState({}, '', '/vms');
		vi.mocked(goto).mockImplementation(async (url) => {
			window.history.replaceState({}, '', String(url));
		});
	});

	it('uses non-shallow SvelteKit replace navigation and preserves page state', async () => {
		await replaceCurrentUrl(() => '/vms?page=2');
		expect(goto).toHaveBeenCalledTimes(1);
		const [url, options] = vi.mocked(goto).mock.calls[0];
		const target = new URL(String(url));
		expect(target.pathname + target.search).toBe('/vms?page=2');
		expect(options).toMatchObject({
			replace: true,
			reset: false,
			state: { from: 'test' }
		});
		expect(options?.shallow).toBeUndefined();
	});

	it('skips navigation when the transform produces no change', async () => {
		await replaceCurrentUrl((current) => current.href);
		expect(goto).not.toHaveBeenCalled();
	});

	it('composes canonicalization and route-intent consumption into one rewrite in either order', async () => {
		const canonicalize = (current: URL) => canonicalPageHref(current, 3);
		const consumeIntent = (current: URL) =>
			pathWithoutRouteIntent(current, ROUTE_INTENTS.createInstance);

		window.history.replaceState({}, '', '/vms?create=1&page=999');
		await Promise.all([
			replaceCurrentUrl(canonicalize),
			replaceCurrentUrl(consumeIntent)
		]);
		expect(calledPaths()).toEqual(['/vms?page=3']);
		expect(window.location.pathname + window.location.search).toBe('/vms?page=3');

		vi.clearAllMocks();
		vi.mocked(goto).mockImplementation(async (url) => {
			window.history.replaceState({}, '', String(url));
		});
		window.history.replaceState({}, '', '/vms?create=1&page=999');
		await Promise.all([
			replaceCurrentUrl(consumeIntent),
			replaceCurrentUrl(canonicalize)
		]);
		expect(calledPaths()).toEqual(['/vms?page=3']);
		expect(window.location.pathname + window.location.search).toBe('/vms?page=3');

		vi.clearAllMocks();
		vi.mocked(goto).mockImplementation(async (url) => {
			window.history.replaceState({}, '', String(url));
		});
		window.history.replaceState({}, '', '/vms?create=1&page=1');
		await Promise.all([
			replaceCurrentUrl(consumeIntent),
			replaceCurrentUrl((current) => canonicalPageHref(current, 1))
		]);
		expect(calledPaths()).toEqual(['/vms']);
		expect(window.location.pathname + window.location.search).toBe('/vms');
	});

	it('identifies only its own in-flight replace destination', async () => {
		let release!: () => void;
		const pending = new Promise<void>((resolve) => {
			release = resolve;
		});
		vi.mocked(goto).mockImplementationOnce(async () => {
			await pending;
		});

		window.history.replaceState({}, '', '/vms?page=999');
		const target = new URL('/vms?page=3', window.location.href);
		const rewrite = replaceCurrentUrl(() => '/vms?page=3');
		await vi.waitFor(() => expect(goto).toHaveBeenCalledTimes(1));
		expect(isReplaceCurrentUrlNavigation(target)).toBe(true);
		expect(isReplaceCurrentUrlNavigation(new URL('/nodes', window.location.href))).toBe(false);

		release();
		await rewrite;
		expect(isReplaceCurrentUrlNavigation(target)).toBe(false);
	});

	it('runs rewrites queued during a navigation against the updated browser URL', async () => {
		let release!: () => void;
		const firstNavigation = new Promise<void>((resolve) => {
			release = resolve;
		});
		vi.mocked(goto)
			.mockImplementationOnce(async (url) => {
				await firstNavigation;
				window.history.replaceState({}, '', String(url));
			})
			.mockImplementation(async (url) => {
				window.history.replaceState({}, '', String(url));
			});

		const first = replaceCurrentUrl(() => '/vms?page=2');
		await vi.waitFor(() => expect(goto).toHaveBeenCalledTimes(1));
		const second = replaceCurrentUrl((current) =>
			current.searchParams.get('page') === '2' ? '/vms?page=3' : '/vms?wrong'
		);
		release();
		await Promise.all([first, second]);

		expect(calledPaths()).toEqual(['/vms?page=2', '/vms?page=3']);
		expect(window.location.pathname + window.location.search).toBe('/vms?page=3');
	});
});
