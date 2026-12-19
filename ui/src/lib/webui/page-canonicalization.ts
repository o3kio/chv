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

function routeViewKey(url: ListQueryUrl): string {
	const params = new URLSearchParams(url.searchParams.toString());
	params.delete('page');
	params.sort();
	const query = params.toString();
	return `${normalizePathname(url.pathname)}${query ? `?${query}` : ''}`;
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
 * work through replaceCurrentUrl, and lets a follow-up sync supersede earlier
 * work so a clamping change during an in-flight replace is not dropped.
 *
 * Queued transforms are generation-, pathname-, query-, and page-scoped so
 * stale work cannot rewrite or supersede a later navigation to another route,
 * query, or rendered page. Every sync supersedes earlier queued work; error
 * states cancel it outright.
 */
export function createPageCanonicalizer(): PageCanonicalizer {
	let generation = 0;

	function cancel(): void {
		generation += 1;
	}

	function sync(
		url: ListQueryUrl,
		state: PageCanonicalizationState,
		pagination: ListPageMeta | null | undefined
	): void {
		// A newer load (including an error) always supersedes previously queued
		// canonicalizations; stale targets must not leak into the new state.
		cancel();
		if (state === 'error' || !pagination) return;
		const requestPathname = normalizePathname(url.pathname);
		const requestTargetPage = Number.isFinite(pagination.page)
			? Math.max(1, Math.trunc(pagination.page))
			: 1;
		if (!canonicalPageHref(url, requestTargetPage)) return;
		const requestGeneration = generation;
		const requestViewKey = routeViewKey(url);
		const originPageParam = url.searchParams.get('page');
		const targetPageParam = requestTargetPage <= 1 ? null : String(requestTargetPage);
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
			if (routeViewKey(appPage.url) !== requestViewKey) return null;
			if (
				typeof window !== 'undefined' &&
				routeViewKey(new URL(window.location.href)) !== requestViewKey
			) {
				return null;
			}
			if (normalizePathname(current.pathname) !== requestPathname) return null;
			const currentPageParam = current.searchParams.get('page');
			if (currentPageParam !== originPageParam && currentPageParam !== targetPageParam) {
				return null;
			}
			return canonicalPageHref(current, requestTargetPage);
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
