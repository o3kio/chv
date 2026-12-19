import {
	canonicalPageHref,
	type ListPageMeta,
	type ListQueryUrl
} from './list-query.ts';
import { navigating, page as appPage } from '$app/state';
import { isReplaceCurrentUrlNavigation, replaceCurrentUrl } from './url-navigation.ts';

export type PageCanonicalizationState = 'ready' | 'empty' | 'error';

function normalizePathname(pathname: string): string {
	if (pathname === '/') return '/';
	return pathname.replace(/\/+$/, '') || '/';
}

function isSamePageUrl(
	left: { pathname: string; search: string },
	right: { pathname: string; search: string }
): boolean {
	return (
		normalizePathname(left.pathname) === normalizePathname(right.pathname) &&
		left.search === right.search
	);
}

export interface PageCanonicalizer {
	sync(
		url: ListQueryUrl,
		state: PageCanonicalizationState,
		pagination: ListPageMeta | null | undefined
	): void;
	/** Invalidate any queued rewrite, for example on route change or teardown. */
	cancel(): void;
	/** Invalidate pending rewrites when a non-canonical navigation starts. */
	onBeforeNavigate(destination: URL | null | undefined): void;
}

/**
 * Keep the browser's `page` query parameter aligned with the page rendered by
 * a list loader. The returned sync function is safe to call from both
 * navigation callbacks and reactive effects: it skips error states, coalesces
 * work through replaceCurrentUrl, and tracks the latest rendered page so a
 * follow-up clamping change during an in-flight replace is not dropped.
 *
 * Queued transforms are generation- and pathname-scoped so stale work cannot
 * rewrite or supersede a later navigation to another route or query.
 */
export function createPageCanonicalizer(): PageCanonicalizer {
	let targetPage: number | null = null;
	let activePathname: string | null = null;
	let generation = 0;

	function cancel(): void {
		generation += 1;
		targetPage = null;
		activePathname = null;
	}

	function sync(
		url: ListQueryUrl,
		state: PageCanonicalizationState,
		pagination: ListPageMeta | null | undefined
	): void {
		if (state === 'error' || !pagination) return;
		const nextPathname = normalizePathname(url.pathname);
		const nextPage = Number.isFinite(pagination.page)
			? Math.max(1, Math.trunc(pagination.page))
			: 1;
		targetPage = nextPage;
		activePathname = nextPathname;
		if (!canonicalPageHref(url, nextPage)) return;
		const requestGeneration = generation;
		const requestPathname = nextPathname;
		void replaceCurrentUrl((current) => {
			if (requestGeneration !== generation) return null;
			const navigationTarget = navigating.to;
			if (
				navigationTarget &&
				!isReplaceCurrentUrlNavigation(navigationTarget.url) &&
				!isSamePageUrl(navigationTarget.url, appPage.url)
			) {
				cancel();
				return null;
			}
			if (targetPage === null || activePathname !== requestPathname) return null;
			if (normalizePathname(current.pathname) !== requestPathname) return null;
			if (normalizePathname(appPage.url.pathname) !== requestPathname) return null;
			return canonicalPageHref(current, targetPage);
		}).catch(() => {});
	}

	function onBeforeNavigate(destination: URL | null | undefined): void {
		if (!destination) {
			cancel();
			return;
		}
		if (isReplaceCurrentUrlNavigation(destination)) return;
		cancel();
	}

	return { sync, cancel, onBeforeNavigate };
}
