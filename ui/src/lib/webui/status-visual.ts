import { getTaskStatusMeta, normalizeTaskStatus, type TaskStatusKey } from './tasks.ts';

export type StatusDomain = 'power' | 'health' | 'task';
export type StatusIconName =
	| 'play'
	| 'square'
	| 'pause'
	| 'alert'
	| 'help'
	| 'pending'
	| 'progress'
	| 'complete'
	| 'cancelled';
export type StatusTone = 'healthy' | 'warning' | 'degraded' | 'failed' | 'unknown';

export interface StatusVisual {
	domain: StatusDomain;
	value: string;
	label: string;
	icon: StatusIconName;
	tone: StatusTone;
}

function humanize(value: string): string {
	const text = value.trim().replace(/([a-z0-9])([A-Z])/g, '$1 $2').replaceAll('_', ' ').replaceAll('-', ' ').toLowerCase().replace(/\s+/g, ' ');
	if (!text) return 'Not observed';
	return text.charAt(0).toUpperCase() + text.slice(1);
}

function normalize(value: string): string {
	return value.trim().replace(/([a-z0-9])([A-Z])/g, '$1-$2').toLowerCase().replaceAll('_', '-').replace(/\s+/g, '-');
}

function powerVisual(value: string, source: string): StatusVisual {
	const normalized = normalize(value);
	const authorityFailure = source === 'authority' && ['failed', 'error', 'crashed'].includes(normalized);
	if (source !== 'observed' && !authorityFailure) {
		const label = value.trim() ? humanize(value) + ' (' + (source || 'unverified') + ')' : 'Not observed';
		return { domain: 'power', value, label, icon: 'help', tone: 'unknown' };
	}
	if (normalized === 'running') return { domain: 'power', value, label: 'Running', icon: 'play', tone: 'healthy' };
	if (normalized === 'stopped') return { domain: 'power', value, label: 'Stopped', icon: 'square', tone: 'unknown' };
	if (normalized === 'paused') return { domain: 'power', value, label: 'Paused', icon: 'pause', tone: 'warning' };
	if (['starting', 'stopping', 'rebooting', 'restarting', 'deleting'].includes(normalized)) {
		return { domain: 'power', value, label: humanize(value), icon: 'progress', tone: 'warning' };
	}
	if (['failed', 'error', 'crashed'].includes(normalized)) {
		return { domain: 'power', value, label: humanize(value), icon: 'alert', tone: 'failed' };
	}
	return { domain: 'power', value, label: humanize(value), icon: 'help', tone: 'unknown' };
}

function healthVisual(value: string): StatusVisual {
	const normalized = normalize(value);
	if (['healthy', 'ok', 'ready', 'active', 'online', 'attached'].includes(normalized)) {
		return { domain: 'health', value, label: humanize(value), icon: 'complete', tone: 'healthy' };
	}
	if (['warning', 'degraded', 'suspect'].includes(normalized)) {
		return { domain: 'health', value, label: humanize(value), icon: 'alert', tone: normalized === 'warning' ? 'warning' : 'degraded' };
	}
	if (['failed', 'error', 'critical', 'unreachable', 'offline'].includes(normalized)) {
		return { domain: 'health', value, label: humanize(value), icon: 'alert', tone: 'failed' };
	}
	return { domain: 'health', value, label: humanize(value), icon: 'help', tone: 'unknown' };
}

const TASK_ICONS: Record<TaskStatusKey, StatusIconName> = {
	queued: 'pending',
	pending: 'pending',
	accepted: 'pending',
	running: 'progress',
	'retry-pending': 'pending',
	succeeded: 'complete',
	failed: 'alert',
	rejected: 'alert',
	cancelled: 'cancelled',
	superseded: 'cancelled',
	conflict: 'alert',
	'awaiting-operator-input': 'pending',
	unknown: 'help'
};

function taskVisual(value: string): StatusVisual {
	const normalized = normalize(value);
	if (['partially-failed', 'partial-failure'].includes(normalized)) {
		return { domain: 'task', value, label: humanize(value), icon: 'alert', tone: 'warning' };
	}
	// Canonicalize aliases (for example `error` -> failed, `stale` ->
	// superseded) through the same task metadata used by task surfaces so the
	// icon and tone never contradict the displayed label.
	const meta = getTaskStatusMeta(value);
	return {
		domain: 'task',
		value,
		label: humanize(value),
		icon: TASK_ICONS[normalizeTaskStatus(value)],
		tone: meta.tone
	};
}

/** Resolve status presentation while keeping resource power, health, and tasks separate. */
export function resolveStatusVisual(
	domain: StatusDomain,
	value: string | null | undefined,
	source = 'observed'
): StatusVisual {
	const raw = value ?? '';
	if (domain === 'power') return powerVisual(raw, source.trim().toLowerCase());
	if (domain === 'health') return healthVisual(raw);
	return taskVisual(raw);
}
