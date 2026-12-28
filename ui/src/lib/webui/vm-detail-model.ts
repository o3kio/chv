import type {
	AttachedNic,
	AttachedVolume,
	MediaAttachment,
	MediaBootGate,
	RelatedTask,
	VmSummary
} from '#lib/bff/types.ts';
import { powerPresentation } from '#lib/webui/vm-detail-power.ts';
import { valueOrNotAvailable, valueOrNotObserved } from '#lib/webui/detail-presentation.ts';
import { formatVmLabels } from '#lib/webui/vm-metadata.ts';

export type VmDetailErrorKind = 'transient' | 'not-found' | 'definitive';

export type VmDetailModel = {
	state: 'ready' | 'empty' | 'error';
	currentTab: string;
	errorMessage?: string;
	/** Failure classification used to retain stale ready data only for refresh-transient errors. */
	errorKind?: VmDetailErrorKind;
	errorStatus?: number | null;
	summary: {
		vm_id: string;
		name: string;
		node_id: string;
		power_state: string;
		/** #799: the control-plane desired power state (projection). */
		desired_power_state?: string;
		/** P5-L4: control-plane desired-state generation; 0 when absent. */
		desired_generation?: number;
		/** #1250: read-only stable SMBIOS platform UUID; null/undefined when unassigned. */
		platform_uuid?: string | null;
		/** #799: the observed power state; null when unobserved. */
		observed_power_state?: string | null;
		/** #799: where `power_state` came from. */
		power_state_source?: 'observed' | 'authority' | 'desired' | 'unknown';
		/** Raw node runtime status used by stopped-VM admission fallback. */
		runtime_status?: string | null;
		/** Raw explicit observed power used by stopped-VM admission. */
		explicit_observed_power_state?: string | null;
		health: string;
		cpu: string;
		memory: string;
		attached_volumes?: AttachedVolume[];
		attached_nics?: AttachedNic[];
		/** #1213: additive read-only ISO media attachments. */
		media_attachments?: MediaAttachment[];
		/** #1213: additive next-boot ordering hint. */
		boot_order?: string[];
		/** #1213: additive capability/stopped/boot-mode gate. */
		media_boot_gate?: MediaBootGate | null;
		snapshot_count?: number;
		/** #1202: operator metadata projected from Core/CP. */
		description?: string | null;
		labels?: Record<string, string>;
	};
	sections: { id: string; label: string; count?: number }[];
	recent_tasks: RelatedTask[];
	configuration: Array<{ label: string; value: string; subtext?: string }>;
	consoleUrl?: string;
};

function readErrorStatus(error: unknown): number | null {
	if (typeof error !== 'object' || error === null || !('status' in error)) return null;
	const status = (error as { status?: unknown }).status;
	return typeof status === 'number' && Number.isFinite(status) ? status : null;
}

function readErrorCode(error: unknown): string | null {
	if (typeof error !== 'object' || error === null || !('code' in error)) return null;
	const code = (error as { code?: unknown }).code;
	return typeof code === 'string' && code.trim() ? code.trim() : null;
}

/**
 * Classify a detail-loader failure so the refresh controller can retain the
 * last ready model only for transient refresh failures (network/timeout,
 * cache invalidation/supersession, 408/429, 5xx, and non-4xx
 * invalid/truncated responses), while definitive failures (404/other 4xx)
 * replace it with an error state.
 */
export function classifyVmDetailLoadError(error: unknown): {
	kind: VmDetailErrorKind;
	status: number | null;
} {
	const status = readErrorStatus(error);
	const code = readErrorCode(error);
	if (status === 404) return { kind: 'not-found', status };
	if (status === 0 || status === 408 || status === 429) {
		return { kind: 'transient', status };
	}
	if (status !== null && status >= 500) return { kind: 'transient', status };
	if (
		code === 'NETWORK_ERROR' ||
		code === 'TIMEOUT' ||
		code === 'CACHE_INVALIDATED' ||
		code === 'CACHE_SUPERSEDED'
	) {
		return { kind: 'transient', status };
	}
	const is4xx = status !== null && status >= 400 && status < 500;
	if (code === 'INVALID_RESPONSE' && !is4xx) {
		return { kind: 'transient', status };
	}
	return { kind: 'definitive', status };
}

export function buildSections(
	summary: VmSummary | null
): { id: string; label: string; count?: number }[] {
	const taskCount = summary?.recent_tasks?.length ?? 0;
	return [
		{ id: 'summary', label: 'Summary' },
		{ id: 'hardware', label: 'Hardware' },
		{ id: 'console', label: 'Console' },
		{ id: 'boot-log', label: 'Boot log' },
		{ id: 'metrics', label: 'Monitoring' },
		{ id: 'tasks', label: 'Tasks', count: taskCount },
		{ id: 'events', label: 'Events' },
		{ id: 'snapshots', label: 'Snapshots', count: summary?.snapshot_count ?? 0 }
	];
}

/// #799: qualify the reported power state so the CP projection is never
/// presented as an observation, matching the header/metrics/summary labels.
function qualifyPowerState(summary: VmSummary): string | undefined {
	const power = powerPresentation(summary);
	if (power.source === 'unknown' || power.value === null) return undefined;
	return power.label;
}

function buildConfiguration(
	summary: VmSummary
): Array<{ label: string; value: string; subtext?: string }> {
	return [
		{ label: 'Instance ID', ...valueOrNotAvailable(summary.vm_id, 'Instance ID was not supplied.') },
		{
			label: 'Guest platform UUID',
			...valueOrNotAvailable(
				summary.platform_uuid ?? undefined,
				'No guest platform UUID was reported by the control plane.'
			)
		},
		{ label: 'Name', ...valueOrNotAvailable(summary.name, 'Instance name was not supplied.') },
		{
			label: 'Description',
			...valueOrNotAvailable(
				summary.description ?? undefined,
				'No description was supplied by the control plane.'
			)
		},
		{
			label: 'Labels',
			value: formatVmLabels(summary.labels) || 'None',
			...(formatVmLabels(summary.labels)
				? {}
				: { subtext: 'No labels are assigned to this instance.' })
		},
		{
			label: 'Host ID',
			...valueOrNotAvailable(summary.node_id, 'Host placement was not supplied for this instance.')
		},
		{
			label: 'Power state',
			...valueOrNotObserved(
				qualifyPowerState(summary),
				'No agent observation of runtime power state was recorded.'
			)
		},
		{
			label: 'Desired power state',
			...valueOrNotAvailable(
				summary.desired_power_state,
				'No desired power state was supplied by the control plane.'
			)
		},
		{
			label: 'Desired generation',
			...valueOrNotAvailable(
				summary.desired_generation === undefined || summary.desired_generation === null
					? undefined
					: String(summary.desired_generation),
				'No desired-state generation was reported by the control plane.'
			)
		},
		{
			label: 'Observed power state',
			...valueOrNotObserved(
				summary.observed_power_state,
				'No agent observation of runtime power state was recorded.'
			)
		},
		{
			label: 'State source',
			...valueOrNotAvailable(
				summary.power_state_source,
				'The control plane did not report a state source.'
			)
		},
		{
			label: 'Health',
			...valueOrNotObserved(
				summary.health,
				'No health signal was supplied; health is not inferred from power state.'
			)
		},
		{ label: 'vCPUs', ...valueOrNotAvailable(summary.cpu, 'Configured vCPU allocation was not supplied.') },
		{
			label: 'Allocated memory',
			...valueOrNotAvailable(summary.memory, 'Configured memory allocation was not supplied.')
		}
	];
}

export function buildDetailModel(
	summary: VmSummary | null,
	currentTab: string,
	consoleUrl?: string
): VmDetailModel {
	if (!summary) {
		return {
			state: 'empty',
			currentTab,
			summary: {
				vm_id: '',
				name: '',
				node_id: '',
				power_state: '',
				desired_power_state: '',
				platform_uuid: null,
				observed_power_state: null,
				power_state_source: 'unknown',
				runtime_status: null,
				explicit_observed_power_state: null,
				health: '',
				cpu: '',
				memory: '',
				attached_volumes: [],
				attached_nics: [],
				description: null,
				labels: {}
			},
			sections: buildSections(null),
			recent_tasks: [],
			configuration: []
		};
	}

	return {
		state: 'ready',
		currentTab,
		summary: {
			vm_id: summary.vm_id,
			name: summary.name,
			node_id: summary.node_id,
			power_state: summary.power_state,
			desired_power_state: summary.desired_power_state,
			desired_generation: summary.desired_generation,
			platform_uuid: summary.platform_uuid ?? null,
			observed_power_state: summary.observed_power_state,
			power_state_source: summary.power_state_source,
			runtime_status: summary.runtime_status,
			explicit_observed_power_state: summary.explicit_observed_power_state,
			health: summary.health,
			cpu: summary.cpu,
			memory: summary.memory,
			attached_volumes: summary.attached_volumes ?? [],
			attached_nics: summary.attached_nics ?? [],
			...(summary.media_attachments !== undefined
				? { media_attachments: summary.media_attachments }
				: {}),
			...(summary.boot_order !== undefined ? { boot_order: summary.boot_order } : {}),
			...(summary.media_boot_gate !== undefined
				? { media_boot_gate: summary.media_boot_gate }
				: {}),
			snapshot_count: summary.snapshot_count ?? 0,
			description: summary.description ?? null,
			labels: { ...(summary.labels ?? {}) }
		},
		sections: buildSections(summary),
		recent_tasks: summary.recent_tasks ?? [],
		configuration: buildConfiguration(summary),
		consoleUrl
	};
}
