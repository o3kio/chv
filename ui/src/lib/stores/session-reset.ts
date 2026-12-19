/**
 * Leaf session-reset notification registry.
 *
 * Kept dependency-free so authentication clients can request a synchronous
 * clear of session-scoped UI state without importing stores (and creating an
 * ESM cycle through the API client). Stores register their own reset callback
 * when their module is loaded.
 */
export interface SessionResetOptions {
	/** `auth` marks a reset triggered by the current request's auth failure. */
	reason?: 'auth';
	/**
	 * Whether the authenticated session itself ended (logout/account switch,
	 * 401, or PASSWORD_CHANGE_REQUIRED). Defaults to true. An ordinary
	 * per-action 403 clears account-scoped UI state but passes false so mounted
	 * background polling and live streams keep running.
	 */
	sessionTerminated?: boolean;
}

export function isSessionTerminatingReset(options?: SessionResetOptions): boolean {
	return options?.sessionTerminated !== false;
}

export type SessionResetListener = (options?: SessionResetOptions) => void;

const listeners = new Set<SessionResetListener>();

export function registerSessionResetListener(listener: SessionResetListener): () => void {
	listeners.add(listener);
	return () => {
		listeners.delete(listener);
	};
}

export function notifySessionReset(options?: SessionResetOptions): void {
	for (const listener of Array.from(listeners)) {
		try {
			listener(options);
		} catch {
			// One failing store reset must not leave other session state behind.
		}
	}
}
