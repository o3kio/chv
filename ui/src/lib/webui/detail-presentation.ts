import type { ShellTone } from '#lib/shell/app-shell.ts';

/**
 * Shared presentation helpers for resource detail pages (P4-UX12 / #1130).
 *
 * These helpers keep two rules consistent across hosts, instances, networks
 * and volumes:
 *
 * 1. Missing evidence is never coerced into a healthy or neutral-sounding
 *    value. It is labelled "Not observed" (an observation was not made) or
 *    "Not available" (the control plane did not supply the field), with the
 *    source explanation kept alongside the value.
 * 2. Health is only derived from an explicit health signal, never from power,
 *    lifecycle state, exposure or attachment state.
 */

export function resolveDetailTab(
	requested: string | null | undefined,
	validTabs: readonly string[],
	fallback = 'summary'
): string {
	const trimmed = requested?.trim();
	return trimmed && validTabs.includes(trimmed) ? trimmed : fallback;
}

export function notObserved(reason: string): { value: string; subtext: string } {
	return { value: 'Not observed', subtext: reason };
}

export function notAvailable(reason: string): { value: string; subtext: string } {
	return { value: 'Not available', subtext: reason };
}

/** Text for a supplied field; missing values use the honest fallback + source. */
export function valueOrNotAvailable(
	value: string | null | undefined,
	reason = 'Not supplied by the control plane.'
): { value: string; subtext?: string } {
	const trimmed = value?.trim();
	return trimmed ? { value: trimmed } : notAvailable(reason);
}

export function valueOrNotObserved(
	value: string | null | undefined,
	reason = 'No observation was reported.'
): { value: string; subtext?: string } {
	const trimmed = value?.trim();
	return trimmed ? { value: trimmed } : notObserved(reason);
}

export function healthPresentation(
	health: string | null | undefined,
	emptyReason = 'No health signal was supplied; health is not inferred from power or lifecycle state.'
): { value: string; tone: ShellTone; rowTone: 'healthy' | 'warning' | 'failed' | 'neutral'; subtext?: string } {
	const normalized = health?.trim().toLowerCase() ?? '';
	if (!normalized) {
		return {
			value: 'Not observed',
			tone: 'unknown',
			rowTone: 'neutral',
			subtext: emptyReason
		};
	}
	if (['healthy', 'ok', 'ready', 'active', 'attached', 'online'].includes(normalized)) {
		return { value: health!.trim(), tone: 'healthy', rowTone: 'healthy' };
	}
	if (['warning', 'degraded', 'suspect'].includes(normalized)) {
		return {
			value: health!.trim(),
			tone: normalized === 'warning' ? 'warning' : 'degraded',
			rowTone: normalized === 'warning' ? 'warning' : 'failed'
		};
	}
	if (['failed', 'error', 'critical', 'unreachable', 'offline'].includes(normalized)) {
		return { value: health!.trim(), tone: 'failed', rowTone: 'failed' };
	}
	return { value: health!.trim(), tone: 'unknown', rowTone: 'neutral' };
}

/** Optional booleans stay explicit; only a real boolean renders On/Off or Yes/No. */
export function maintenancePresentation(
	maintenance: boolean | null | undefined
): { value: string; subtext: string } {
	if (maintenance === true) {
		return { value: 'On', subtext: 'Host maintenance state reported by the control plane.' };
	}
	if (maintenance === false) {
		return { value: 'Off', subtext: 'Host maintenance state reported by the control plane.' };
	}
	return notAvailable('The host detail endpoint did not report a maintenance state.');
}

export function readOnlyPresentation(
	readOnly: boolean | null | undefined
): { value: string; subtext?: string } {
	if (readOnly === true) return { value: 'Yes' };
	if (readOnly === false) return { value: 'No' };
	return notAvailable('Read-only flag was not supplied by the control plane.');
}

function normalizeStatusToken(status: string | null | undefined): string {
	return (status ?? '').trim().toLowerCase().replace(/[\s_-]+/g, '');
}

/**
 * Active operation statuses mirror `OperationStatus::is_active` in
 * crates/chv-controlplane-types/src/domain.rs (Pending, Accepted, Running,
 * RetryPending, AwaitingOperatorInput), plus existing UI task aliases
 * (queued, in_progress, starting/stopping/cancelling).
 */
const ACTIVE_TASK_STATUS_TOKENS = new Set([
	'pending',
	'accepted',
	'running',
	'retrypending',
	'awaitingoperatorinput',
	'queued',
	'inprogress',
	'starting',
	'stopping',
	'cancelling'
]);

export function isActiveTaskStatus(status: string | null | undefined): boolean {
	return ACTIVE_TASK_STATUS_TOKENS.has(normalizeStatusToken(status));
}

export function activeOperationFromTasks(
	tasks: Array<{ status: string; summary?: string; operation?: string }>
): { value: string; subtext: string } {
	const active = tasks.find((task) => isActiveTaskStatus(task.status));
	if (active) {
		const label = active.summary || active.operation || active.status;
		return {
			value: `${label} (${active.status})`,
			subtext: 'Active operation from the recent task list supplied for this resource.'
		};
	}
	return {
		value: 'None reported',
		subtext: 'No active operation appears in the recent tasks supplied for this resource.'
	};
}

export function recordedFailures<T extends { status?: string; error_code?: string | null; error_message?: string | null }>(
	tasks: T[]
): T[] {
	return tasks.filter(
		(task) =>
			Boolean(task.error_code?.trim()) ||
			Boolean(task.error_message?.trim()) ||
			/fail|error|reject/i.test(task.status ?? '')
	);
}

export function sourceExplanation(source: string | null | undefined): string {
	const normalized = source?.trim().toLowerCase();
	if (!normalized) return 'Not available — the control plane did not report a state source.';
	if (normalized === 'observed') return 'Observed state reported by the agent.';
	if (normalized === 'desired') return 'Control-plane desired projection; not an observation.';
	if (normalized === 'authority') return 'Lifecycle authority signal; not a live agent observation.';
	return `Reported by source "${normalized}".`;
}

export function formatBytes(bytes: number | null | undefined): string {
	if (bytes === null || bytes === undefined || !Number.isFinite(bytes) || bytes < 0) {
		return 'Not available';
	}
	const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB'];
	let value = bytes;
	let unit = 0;
	while (value >= 1024 && unit < units.length - 1) {
		value /= 1024;
		unit += 1;
	}
	const rounded = value >= 10 || Number.isInteger(value) ? Math.round(value) : Number(value.toFixed(1));
	return `${rounded} ${units[unit]}`;
}

export function formatInterfaceAddresses(nic: {
	mac_address?: string | null;
	ip_address?: string | null;
	nic_model?: string | null;
}): { value: string; subtext?: string } {
	const parts = [
		nic.mac_address?.trim() ? `MAC ${nic.mac_address.trim()}` : null,
		nic.ip_address?.trim() ? `IP ${nic.ip_address.trim()}` : null,
		nic.nic_model?.trim() ? `Interface ${nic.nic_model.trim()}` : null
	].filter(Boolean) as string[];
	if (parts.length === 0) {
		return notObserved('No interface address or model was supplied for this NIC.');
	}
	return { value: parts.join(' · ') };
}

export function taskStatusTone(
	status: string | null | undefined
): 'healthy' | 'warning' | 'failed' | 'unknown' {
	const s = normalizeStatusToken(status);
	if (['running', 'healthy', 'ready', 'active', 'online', 'succeeded', 'completed'].includes(s)) {
		return 'healthy';
	}
	if (
		[
			'warning',
			'maintenance',
			'starting',
			'stopping',
			'paused',
			'rebooting',
			'pending',
			'queued',
			'accepted',
			'inprogress',
			'retrypending',
			'awaitingoperatorinput',
			'cancelling'
		].includes(s)
	) {
		return 'warning';
	}
	if (['failed', 'error', 'critical', 'crashed', 'deleting', 'rejected', 'conflict'].includes(s)) {
		return 'failed';
	}
	return 'unknown';
}
