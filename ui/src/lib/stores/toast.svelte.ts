export type ToastType = 'success' | 'error' | 'info';

export interface ToastAction {
	label: string;
	href: string;
	ariaLabel?: string;
}

export interface ToastOptions {
	/** Stable key for updating an existing notification in place. */
	key?: string;
	/** Optional accessible link shown below the message. */
	action?: ToastAction;
	/** Override the default auto-dismiss duration (undefined = no auto-dismiss). */
	duration?: number;
}

export interface Toast {
	id: string;
	type: ToastType;
	message: string;
	duration?: number; // ms, undefined = no auto-dismiss
	key?: string;
	action?: ToastAction;
}

// Generate a simple unique ID (works in all browsers)
function generateId(): string {
	return `${Date.now().toString(36)}-${Math.random().toString(36).substring(2, 9)}`;
}

let toasts = $state<Toast[]>([]);
const timeouts = new Map<string, ReturnType<typeof setTimeout>>();

function scheduleDismiss(id: string, duration?: number): void {
	const existingTimeout = timeouts.get(id);
	if (existingTimeout) {
		clearTimeout(existingTimeout);
		timeouts.delete(id);
	}
	if (duration !== undefined && duration > 0) {
		const timeout = setTimeout(() => {
			dismiss(id);
		}, duration);
		timeouts.set(id, timeout);
	}
}

function showToast(
	message: string,
	type: ToastType,
	duration?: number,
	options: ToastOptions = {}
): void {
	const key = options.key;
	if (key) {
		const existing = toasts.find((t) => t.key === key);
		if (existing) {
			toasts = toasts.map((t) =>
				t.id === existing.id
					? { ...t, type, message, duration, action: options.action }
					: t
			);
			scheduleDismiss(existing.id, duration);
			return;
		}
	}

	const id = generateId();
	const newToast: Toast = {
		id,
		type,
		message,
		duration,
		...(key ? { key } : {}),
		...(options.action ? { action: options.action } : {})
	};

	toasts = [...toasts, newToast];
	scheduleDismiss(id, duration);
}

function dismiss(id: string): void {
	// Clear any pending timeout for this toast
	const timeout = timeouts.get(id);
	if (timeout) {
		clearTimeout(timeout);
		timeouts.delete(id);
	}

	toasts = toasts.filter((t) => t.id !== id);
}

function dismissByKey(key: string): void {
	const existing = toasts.find((t) => t.key === key);
	if (existing) dismiss(existing.id);
}

function success(message: string, options?: ToastOptions): void {
	showToast(message, 'success', options?.duration ?? 5000, options);
}

function error(message: string, options?: ToastOptions): void {
	showToast(message, 'error', options?.duration, options);
}

function info(message: string, options?: ToastOptions): void {
	showToast(message, 'info', options?.duration ?? 5000, options);
}

export const toast = {
	get toasts() {
		return toasts;
	},
	showToast,
	success,
	error,
	info,
	dismiss,
	dismissByKey,
	clear() {
		for (const timeout of timeouts.values()) clearTimeout(timeout);
		timeouts.clear();
		toasts = [];
	}
};
