import type {
	GetMaintenanceResponse,
	MaintenanceWindow,
	NodeListItem
} from '#lib/bff/types.ts';

export type MaintenanceWindowView = {
	window_id: string;
	reason: string;
	status: string;
	scopeKind: string;
	scopeId: string;
	scopeLabel: string;
	hostName: string | null;
	startsAt: string;
	endsAt: string;
	requestedBy: string | null;
	updatedBy: string | null;
	startedAt: string;
	endedAt: string;
	createdAt: string;
	updatedAt: string;
	affectedNodes: number | null;
	affectedNodesKnown: boolean;
	affectedNodesLabel: string;
	cancellable: boolean;
};

export type MaintenanceNodeView = {
	node_id: string;
	name: string;
	state: string;
};

export type MaintenanceHostView = {
	node_id: string;
	name: string;
	state: string;
	maintenance: boolean;
};

export type MaintenanceView = {
	windows: MaintenanceWindowView[];
	nodes: MaintenanceNodeView[];
	hosts: MaintenanceHostView[];
	pendingActions: number;
	empty: boolean;
};

/**
 * Format a BFF timestamp without inventing one. An absent/invalid value is
 * returned verbatim (or as an em dash) rather than "now" or a relative time.
 */
export function formatMaintenanceTimestamp(value: string | null | undefined): string {
	if (!value) return '—';
	const parsed = new Date(value);
	if (Number.isNaN(parsed.getTime())) return value;
	return parsed.toLocaleString();
}

function isValidCalendarDate(year: number, month: number, day: number): boolean {
	if (month < 1 || month > 12 || day < 1) return false;
	const days = new Date(Date.UTC(year, month, 0)).getUTCDate();
	return day <= days;
}

/**
 * Normalize operator datetime input to canonical UTC RFC3339 seconds.
 *
 * `datetime-local` values are interpreted explicitly as UTC (the form labels
 * them "(UTC)"). Explicit RFC3339 inputs with `Z` or an offset are converted
 * to UTC. Invalid or rolled-over dates are rejected instead of coerced.
 */
export function normalizeMaintenanceDateTimeInput(value: string): string | null {
	const trimmed = value.trim();
	if (!trimmed) return null;

	const naive = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})(?::(\d{2}))?$/.exec(trimmed);
	if (naive) {
		const [, y, mo, d, h, mi, s] = naive;
		const year = Number(y);
		const month = Number(mo);
		const day = Number(d);
		const hour = Number(h);
		const minute = Number(mi);
		const second = Number(s ?? '00');
		if (!isValidCalendarDate(year, month, day)) return null;
		if (hour > 23 || minute > 59 || second > 59) return null;
		return `${y}-${mo}-${d}T${h}:${mi}:${String(second).padStart(2, '0')}Z`;
	}

	const zoned =
		/^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})(?::(\d{2})(?:\.\d+)?)?(Z|[+-]\d{2}:\d{2})$/.exec(
			trimmed
		);
	if (!zoned) return null;
	const [, y, mo, d, h, mi, s, zone] = zoned;
	const year = Number(y);
	const month = Number(mo);
	const day = Number(d);
	const hour = Number(h);
	const minute = Number(mi);
	const second = Number(s ?? '00');
	if (!isValidCalendarDate(year, month, day)) return null;
	if (hour > 23 || minute > 59 || second > 59) return null;
	if (zone !== 'Z') {
		const offsetHours = Number(zone.slice(1, 3));
		const offsetMinutes = Number(zone.slice(4, 6));
		if (offsetHours > 23 || offsetMinutes > 59) return null;
	}
	const parsed = new Date(trimmed);
	if (Number.isNaN(parsed.getTime())) return null;
	return parsed.toISOString().replace(/\.\d{3}Z$/, 'Z');
}

export type MaintenanceWindowFormErrors = {
	reason?: string;
	scopeId?: string;
	startsAt?: string;
	endsAt?: string;
};

export type MaintenanceWindowFormValidation = {
	ok: boolean;
	errors: MaintenanceWindowFormErrors;
	startsAt: string | null;
	endsAt: string | null;
};

export function validateMaintenanceWindowForm(
	input: {
		reason: string;
		scopeId: string;
		startsAt: string;
		endsAt: string;
	},
	nowMs: number = Date.now()
): MaintenanceWindowFormValidation {
	const errors: MaintenanceWindowFormErrors = {};
	const reason = input.reason.trim();
	if (!reason) {
		errors.reason = 'Reason is required.';
	} else if (new TextEncoder().encode(reason).length > 1024) {
		errors.reason = 'Reason must not exceed 1024 bytes.';
	}
	const scopeId = input.scopeId.trim();
	if (!scopeId) errors.scopeId = 'Select a host.';

	const startsAt = normalizeMaintenanceDateTimeInput(input.startsAt);
	if (!startsAt) {
		errors.startsAt = 'Enter a valid start time (UTC).';
	}
	const endsAt = normalizeMaintenanceDateTimeInput(input.endsAt);
	if (!endsAt) {
		errors.endsAt = 'Enter a valid end time (UTC).';
	}
	if (startsAt && endsAt) {
		const startMs = Date.parse(startsAt);
		const endMs = Date.parse(endsAt);
		if (endMs <= startMs) {
			errors.endsAt = 'End time must be after start time.';
		} else if (endMs <= nowMs) {
			errors.endsAt = 'End time must be in the future.';
		}
	}

	return {
		ok: Object.keys(errors).length === 0,
		errors,
		startsAt,
		endsAt
	};
}

function windowView(window: MaintenanceWindow, hostNames: Map<string, string>): MaintenanceWindowView {
	const reason = window.reason ?? window.name ?? '';
	const scopeKind = window.scope_kind ?? '';
	const scopeId = window.scope_id ?? '';
	const hostName = scopeKind === 'node' ? hostNames.get(scopeId) ?? null : null;
	const scopeLabel =
		scopeKind === 'node'
			? hostName
				? `${hostName} (${scopeId})`
				: scopeId || 'Unknown host'
			: `${scopeKind || 'unknown'} ${scopeId || '—'}`.trim();
	const affectedNodesKnown = window.affected_nodes_known === true;
	const affectedNodes =
		affectedNodesKnown && typeof window.affected_nodes === 'number'
			? window.affected_nodes
			: null;
	const affectedNodesLabel =
		affectedNodes === null
			? 'Unknown'
			: `${affectedNodes} host${affectedNodes === 1 ? '' : 's'}`;
	const status = window.status;

	return {
		window_id: window.window_id,
		reason,
		status,
		scopeKind,
		scopeId,
		scopeLabel,
		hostName,
		startsAt: formatMaintenanceTimestamp(window.start_time),
		endsAt: formatMaintenanceTimestamp(window.end_time),
		requestedBy: window.requested_by?.trim() || null,
		updatedBy: window.updated_by?.trim() || null,
		startedAt: formatMaintenanceTimestamp(window.started_at),
		endedAt: formatMaintenanceTimestamp(window.ended_at),
		createdAt: formatMaintenanceTimestamp(window.created_at),
		updatedAt: formatMaintenanceTimestamp(window.updated_at),
		affectedNodes,
		affectedNodesKnown,
		affectedNodesLabel,
		cancellable: status !== 'cancelled' && status !== 'completed'
	};
}

/**
 * An empty maintenance payload is only a truthful empty state when the live
 * hosts load also succeeded; a hosts failure must stay visible as an error.
 */
export function shouldShowMaintenanceEmptyState(
	view: MaintenanceView,
	hostsError: boolean
): boolean {
	return view.empty && !hostsError;
}

/**
 * Map the maintenance read contract to the view model. Missing fields stay
 * absent/Unknown; the mapper never invents a cluster label or affected count.
 */
export function buildMaintenanceView(
	res: GetMaintenanceResponse,
	hosts: NodeListItem[] = []
): MaintenanceView {
	const hostNames = new Map(hosts.map((host) => [host.node_id, host.name]));
	for (const node of res.nodes ?? []) {
		if (!hostNames.has(node.node_id)) hostNames.set(node.node_id, node.name);
	}
	const windows = (res.windows ?? []).map((window) => windowView(window, hostNames));
	const nodes = (res.nodes ?? []).map((node) => ({
		node_id: node.node_id,
		name: node.name,
		state: node.state
	}));
	const hostViews = buildMaintenanceHosts(hosts, nodes);
	const pendingActions = res.pending_actions ?? 0;

	return {
		windows,
		nodes,
		hosts: hostViews,
		pendingActions,
		empty:
			windows.length === 0 &&
			nodes.length === 0 &&
			hostViews.length === 0 &&
			pendingActions === 0
	};
}

export function buildMaintenanceHosts(
	hosts: NodeListItem[],
	nodes: MaintenanceNodeView[] = []
): MaintenanceHostView[] {
	const fromMaintenance = new Map(nodes.map((node) => [node.node_id, node]));
	return hosts.map((host) => {
		const maintenanceNode = fromMaintenance.get(host.node_id);
		const maintenance = host.maintenance || maintenanceNode?.state === 'in_maintenance';
		const state =
			maintenanceNode?.state === 'draining' || host.state === 'Draining'
				? 'Draining'
				: maintenance
					? 'In maintenance'
					: host.state || 'Unknown';
		return {
			node_id: host.node_id,
			name: host.name,
			state,
			maintenance
		};
	});
}
