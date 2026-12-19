import { goto } from '$app/navigation';
import { page as appPage } from '$app/state';

export type CurrentUrlTransform = (current: URL) => string | null;

interface PendingRewrite {
	transform: CurrentUrlTransform;
	resolve: () => void;
	reject: (reason?: unknown) => void;
}

let pending: PendingRewrite[] = [];
let flushing = false;
const activeReplaceNavigations = new Set<string>();

/** True while a replace navigation initiated by replaceCurrentUrl is in flight. */
export function isReplaceCurrentUrlNavigation(url: URL): boolean {
	return activeReplaceNavigations.has(url.href);
}

/**
 * Serialize same-route URL rewrites against the latest browser URL and use a
 * non-shallow replace navigation so `page.url` and SvelteKit history metadata
 * stay synchronized. Rewrites queued in the same turn are composed in order
 * against the current URL so independent effects (for example page recovery
 * and route-intent consumption) produce one canonical navigation instead of
 * overwriting each other with stale `page.url` snapshots.
 */
export function replaceCurrentUrl(transform: CurrentUrlTransform): Promise<void> {
	return new Promise<void>((resolve, reject) => {
		pending.push({ transform, resolve, reject });
		if (!flushing) {
			flushing = true;
			queueMicrotask(() => {
				void flush();
			});
		}
	});
}

async function flush(): Promise<void> {
	try {
		while (pending.length > 0) {
			const batch = pending.splice(0);
			if (typeof window === 'undefined') {
				for (const item of batch) item.resolve();
				continue;
			}

			const current = new URL(window.location.href);
			let nextHref = current.href;
			const ready: PendingRewrite[] = [];

			for (const item of batch) {
				try {
					const next = item.transform(new URL(nextHref));
					if (next) nextHref = new URL(next, nextHref).href;
					ready.push(item);
				} catch (error) {
					item.reject(error);
				}
			}

			try {
				if (nextHref !== current.href) {
					const target = new URL(nextHref);
					activeReplaceNavigations.add(target.href);
					try {
						await goto(target, {
							replace: true,
							reset: false,
							state: appPage.state
						});
					} finally {
						activeReplaceNavigations.delete(target.href);
					}
				}
				for (const item of ready) item.resolve();
			} catch (error) {
				for (const item of ready) item.reject(error);
			}
		}
	} finally {
		flushing = false;
		if (pending.length > 0) {
			flushing = true;
			queueMicrotask(() => {
				void flush();
			});
		}
	}
}
