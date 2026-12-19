import {
	canonicalPageHref,
	type ListPageMeta,
	type ListQueryUrl
} from './list-query.ts';
import { replaceCurrentUrl } from './url-navigation.ts';

export type PageCanonicalizationState = 'ready' | 'empty' | 'error';

/**
 * Keep the browser's `page` query parameter aligned with the page rendered by
 * a list loader. The returned sync function is safe to call from both
 * navigation callbacks and reactive effects: it skips error states, coalesces
 * work through replaceCurrentUrl, and tracks the latest rendered page so a
 * follow-up clamping change during an in-flight replace is not dropped.
 */
export function createPageCanonicalizer() {
	let targetPage: number | null = null;

	return function syncCanonicalPage(
		url: ListQueryUrl,
		state: PageCanonicalizationState,
		pagination: ListPageMeta | null | undefined
	): void {
		if (state === 'error' || !pagination) return;
		targetPage = Number.isFinite(pagination.page)
			? Math.max(1, Math.trunc(pagination.page))
			: 1;
		if (!canonicalPageHref(url, targetPage)) return;
		void replaceCurrentUrl((current) => {
			if (targetPage === null) return null;
			return canonicalPageHref(current, targetPage);
		}).catch(() => {});
	};
}
