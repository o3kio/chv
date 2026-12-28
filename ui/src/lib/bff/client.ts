import { notifySessionReset } from '#lib/stores/session-reset.ts';

export class BFFError extends Error {
	public readonly status: number;
	public readonly code: string;

	constructor(message: string, status: number, code: string) {
		super(message);
		this.name = 'BFFError';
		this.status = status;
		this.code = code;
	}
}

function getBaseUrl(): string {
	const g = globalThis as typeof globalThis & { process?: { env?: Record<string, string> } };
	if (typeof window !== 'undefined') {
		return '';
	}
	return g.process?.env?.BFF_BASE_URL || g.process?.env?.CHV_BFF_BASE_URL || 'http://localhost:8080';
}

function getHeader(response: Response, name: string): string | null {
	return response.headers?.get?.(name) ?? null;
}

function isJsonResponse(response: Response): boolean {
	const contentType = getHeader(response, 'content-type');
	return contentType?.toLowerCase().includes('application/json') ?? false;
}

async function parseSuccessPayload<T>(response: Response): Promise<T> {
	if (response.status === 204 || getHeader(response, 'content-length') === '0') {
		return undefined as T;
	}

	if (!isJsonResponse(response)) {
		let bodyPrefix = '';
		try {
			bodyPrefix = (await response.text()).trim().slice(0, 64);
		} catch {
			bodyPrefix = '';
		}

		const contentType = getHeader(response, 'content-type') ?? 'unknown content-type';
		const suffix = bodyPrefix ? ` (response starts with "${bodyPrefix}")` : '';
		throw new BFFError(
			`Expected JSON response but received ${contentType}${suffix}`,
			response.status,
			'INVALID_RESPONSE'
		);
	}

	try {
		return (await response.json()) as T;
	} catch {
		throw new BFFError('Failed to parse JSON response', response.status, 'INVALID_RESPONSE');
	}
}

export async function bffFetch<T>(
	path: string,
	init?: RequestInit & { token?: string }
): Promise<T> {
	const baseUrl = getBaseUrl();
	const headers = new Headers(init?.headers ?? {});

	headers.set('Content-Type', 'application/json');
	if (init?.token) {
		headers.set('Authorization', `Bearer ${init.token}`);
	}

	let response: Response;
	const controller = new AbortController();
	const timeoutId = setTimeout(() => controller.abort(), 30000);

	// If the caller passed an `init.signal`, abort our internal controller
	// when it fires so the upstream fetch is cancelled too. This is what
	// lets the dashboard fan-out drop superseded drift requests.
	const externalSignal = init?.signal ?? null;
	const onExternalAbort = () => controller.abort();
	if (externalSignal) {
		if (externalSignal.aborted) {
			controller.abort();
		} else {
			externalSignal.addEventListener('abort', onExternalAbort, { once: true });
		}
	}

	try {
		response = await fetch(`${baseUrl}${path}`, {
			...init,
			headers,
			credentials: 'include',
			signal: controller.signal
		});
	} catch (networkError) {
		if (networkError instanceof Error && networkError.name === 'AbortError') {
			throw new BFFError('Request timed out', 0, 'TIMEOUT');
		}
		const message = networkError instanceof Error ? networkError.message : 'Network error';
		throw new BFFError(message, 0, 'NETWORK_ERROR');
	} finally {
		clearTimeout(timeoutId);
		if (externalSignal) {
			externalSignal.removeEventListener('abort', onExternalAbort);
		}
	}

	if (!response.ok) {
		let payload: { message?: string; code?: string } | undefined;
		try {
			if (!isJsonResponse(response)) {
				throw new Error('non-json response');
			}
			payload = (await response.json()) as { message?: string; code?: string };
		} catch {
			payload = undefined;
		}

		const message = payload?.message ?? `Request failed with status ${response.status}`;
		const code = payload?.code ?? 'UNKNOWN_ERROR';
		
		const passwordChangeRequired =
			response.status === 403 && code === 'PASSWORD_CHANGE_REQUIRED';

		// Clear stale tokens and session-scoped UI state so the user can
		// re-authenticate without seeing prior task/outcome data. Only 401 and
		// PASSWORD_CHANGE_REQUIRED terminate the session; an ordinary per-action
		// 403 must not permanently stop mounted live streams/inventory polling.
		if (response.status === 401 || response.status === 403) {
			notifySessionReset({
				reason: 'auth',
				sessionTerminated: response.status === 401 || passwordChangeRequired
			});
		}
		if (response.status === 401) {
			try {
				const { clearToken } = await import('#lib/api/client.ts');
				clearToken();
				const { clearSessionScopedState } = await import('#lib/shell/session-scope.ts');
				await clearSessionScopedState();
			} catch {
				// ignore import failure
			}
			if (typeof window !== 'undefined') {
				window.location.href = '/login';
			}
		}

		// Force password rotation when the backend signals it
		if (passwordChangeRequired) {
			if (typeof window !== 'undefined') {
				window.location.href = '/change-password';
			}
		}
		
		throw new BFFError(message, response.status, code);
	}

	return parseSuccessPayload<T>(response);
}

export type BffUploadOptions = {
	token?: string;
	signal?: AbortSignal;
	onProgress?: (progress: { loaded: number; total: number; percent: number }) => void;
	/** Abort the request when no progress event arrives for this long. */
	idleTimeoutMs?: number;
	/** Optional extra request headers (for example Idempotency-Key). */
	headers?: Record<string, string>;
};

/**
 * #1208 multipart streaming upload transport. Uses XMLHttpRequest so the
 * browser reports upload progress and can cancel an in-flight stream. The
 * multipart body carries the CSRF marker header required by the BFF middleware.
 */
export function bffUpload<T>(
	path: string,
	form: FormData,
	options: BffUploadOptions = {}
): Promise<T> {
	const baseUrl = getBaseUrl();
	const idleTimeoutMs = options.idleTimeoutMs ?? 60_000;
	const XHR = (globalThis as typeof globalThis & { XMLHttpRequest?: typeof XMLHttpRequest })
		.XMLHttpRequest;
	if (!XHR) {
		return Promise.reject(
			new BFFError('Uploads require a browser environment', 0, 'UNSUPPORTED')
		);
	}

	return new Promise<T>((resolve, reject) => {
		const xhr = new XHR();
		let settled = false;
		let cancelledByUser = false;
		let timedOut = false;
		let idleTimer: ReturnType<typeof setTimeout> | null = null;

		const cleanup = () => {
			if (idleTimer !== null) {
				clearTimeout(idleTimer);
				idleTimer = null;
			}
			options.signal?.removeEventListener('abort', onExternalAbort);
		};
		const finishReject = (error: BFFError) => {
			if (settled) return;
			settled = true;
			cleanup();
			reject(error);
		};
		const finishResolve = (value: T) => {
			if (settled) return;
			settled = true;
			cleanup();
			resolve(value);
		};
		const armIdleTimer = () => {
			if (idleTimer !== null) clearTimeout(idleTimer);
			idleTimer = setTimeout(() => {
				if (settled) return;
				timedOut = true;
				xhr.abort();
			}, idleTimeoutMs);
		};
		const onExternalAbort = () => {
			if (settled) return;
			cancelledByUser = true;
			xhr.abort();
		};

		xhr.open('POST', `${baseUrl}${path}`);
		xhr.withCredentials = true;
		xhr.setRequestHeader('x-csrf-token', 'upload');
		if (options.token) {
			xhr.setRequestHeader('Authorization', `Bearer ${options.token}`);
		}
		if (options.headers) {
			for (const [name, value] of Object.entries(options.headers)) {
				xhr.setRequestHeader(name, value);
			}
		}
		xhr.upload.onprogress = (event: ProgressEvent) => {
			armIdleTimer();
			const total = event.lengthComputable && event.total > 0 ? event.total : 0;
			const percent = total > 0 ? Math.min(100, Math.round((event.loaded / total) * 100)) : 0;
			options.onProgress?.({ loaded: event.loaded, total, percent });
		};
		xhr.onload = () => {
			if (settled) return;
			if (xhr.status >= 200 && xhr.status < 300) {
				const contentType = xhr.getResponseHeader('content-type')?.toLowerCase() ?? '';
				if (xhr.status === 204 || xhr.responseText.length === 0) {
					finishResolve(undefined as T);
					return;
				}
				if (!contentType.includes('application/json')) {
					finishReject(
						new BFFError(
							`Expected JSON response but received ${contentType || 'unknown content-type'}`,
							xhr.status,
							'INVALID_RESPONSE'
						)
					);
					return;
				}
				try {
					finishResolve(JSON.parse(xhr.responseText) as T);
				} catch {
					finishReject(
						new BFFError('Failed to parse JSON response', xhr.status, 'INVALID_RESPONSE')
					);
				}
				return;
			}

			let payload: { message?: string; code?: string } | undefined;
			try {
				payload = JSON.parse(xhr.responseText) as { message?: string; code?: string };
			} catch {
				payload = undefined;
			}
			const message = payload?.message ?? `Request failed with status ${xhr.status}`;
			const code = payload?.code ?? 'UNKNOWN_ERROR';
			const passwordChangeRequired =
				xhr.status === 403 && code === 'PASSWORD_CHANGE_REQUIRED';
			if (xhr.status === 401 || xhr.status === 403) {
				notifySessionReset({
					reason: 'auth',
					sessionTerminated: xhr.status === 401 || passwordChangeRequired
				});
			}
			if (xhr.status === 401) {
				void (async () => {
					try {
						const { clearToken } = await import('#lib/api/client.ts');
						clearToken();
						const { clearSessionScopedState } = await import('#lib/shell/session-scope.ts');
						await clearSessionScopedState();
					} catch {
						// ignore import failure
					}
					if (typeof window !== 'undefined') {
						window.location.href = '/login';
					}
				})();
			}
			if (passwordChangeRequired && typeof window !== 'undefined') {
				window.location.href = '/change-password';
			}
			finishReject(new BFFError(message, xhr.status, code));
		};
		xhr.onerror = () => {
			finishReject(new BFFError('Network error', 0, 'NETWORK_ERROR'));
		};
		xhr.onabort = () => {
			if (timedOut) {
				finishReject(
					new BFFError('Upload timed out waiting for progress', 408, 'UPLOAD_TIMEOUT')
				);
			} else {
				finishReject(
					new BFFError(
						cancelledByUser ? 'Upload cancelled' : 'Upload aborted',
						408,
						'UPLOAD_CANCELLED'
					)
				);
			}
		};

		if (options.signal) {
			if (options.signal.aborted) {
				cancelledByUser = true;
				finishReject(new BFFError('Upload cancelled', 408, 'UPLOAD_CANCELLED'));
				return;
			}
			options.signal.addEventListener('abort', onExternalAbort, { once: true });
		}

		armIdleTimer();
		xhr.send(form);
	});
}
