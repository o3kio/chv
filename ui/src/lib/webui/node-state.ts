import type { ShellTone } from '#lib/shell/app-shell.ts';
import type { NodeWithResources } from '#lib/api/types.ts';
import {
	describeNodeObservation,
	formatAgeSeconds,
	type NodeObservationFreshness
} from '#lib/webui/freshness.ts';

type NodePlacementAges = {
	evidence_age_seconds?: number | null;
	inventory_age_seconds?: number | null;
	derived_health?: string | null;
};

const FAILED_HEALTH = new Set(['failed', 'error', 'critical']);
const UNREACHABLE_HEALTH = new Set(['unreachable']);
const DEGRADED_HEALTH = new Set(['suspect', 'degraded', 'warning']);
const HEALTHY_HEALTH = new Set(['healthy', 'ok']);

/**
 * Ready states reported by the control plane (HostReady, StorageReady,
 * NetworkReady, TenantReady). Matching stays case-insensitive so the UI
 * accepts both the domain vocabulary and legacy lowercase values.
 */
export function isNodeReady(state: string): boolean {
	const normalized = state.trim().toLowerCase();
	return normalized.endsWith('ready') || normalized === 'online';
}

/** Map an observed node state plus health signal to a display tone. */
export function nodeStateTone(
	state: string,
	health?: string | null,
	placement?: NodePlacementAges | null,
	nowMs?: number,
	receivedAtMs?: number | null,
	maintenance = false
): ShellTone {
	const normalized = state.trim().toLowerCase();
	const healthTone = (health ?? '').trim().toLowerCase();
	const placementHealth = (placement?.derived_health ?? '').trim().toLowerCase();

	if (
		normalized === 'failed' ||
		normalized === 'unreachable' ||
		normalized === 'error'
	) {
		return 'failed';
	}
	if (
		FAILED_HEALTH.has(healthTone) ||
		UNREACHABLE_HEALTH.has(healthTone) ||
		FAILED_HEALTH.has(placementHealth) ||
		UNREACHABLE_HEALTH.has(placementHealth)
	) {
		return 'failed';
	}

	if (
		normalized === 'degraded' ||
		DEGRADED_HEALTH.has(healthTone) ||
		DEGRADED_HEALTH.has(placementHealth)
	) {
		return 'degraded';
	}

	if (
		maintenance ||
		normalized === 'maintenance' ||
		normalized === 'draining' ||
		normalized === 'discovered' ||
		normalized === 'bootstrapping'
	) {
		return 'warning';
	}

	if (placement) {
		const observation = nodeObservationFromPlacement(placement, nowMs, receivedAtMs);
		if (observation.level === 'unknown') return 'unknown';
		if (observation.stale || observation.level === 'aging') return 'warning';
	}

	if (isNodeReady(normalized)) {
		// A ready lifecycle state is not proof of health; require explicit
		// healthy health signals (unknown/unreachable/missing stays non-healthy).
		return healthyNodeHealth(healthTone, placementHealth) ? 'healthy' : 'unknown';
	}

	return 'unknown';
}

function healthyNodeHealth(healthTone: string, placementHealth: string): boolean {
	if (!HEALTHY_HEALTH.has(healthTone)) return false;
	return placementHealth === '' || HEALTHY_HEALTH.has(placementHealth);
}

/**
 * Collapse lifecycle state, health projection and supplied observation ages
 * into the shell's node status vocabulary. Ready states are only `online`
 * when health is healthy and the observation metadata is fresh.
 */
export function normalizeNodeStatus(
	state?: string | null,
	health?: string | null,
	placement?: NodePlacementAges | null,
	maintenance?: boolean,
	nowMs?: number,
	receivedAtMs?: number | null
): NodeWithResources['status'] {
	const normalized = (state ?? '').trim().toLowerCase();
	const healthTone = (health ?? '').trim().toLowerCase();
	const placementHealth = (placement?.derived_health ?? '').trim().toLowerCase();

	if (
		normalized.includes('error') ||
		normalized.includes('fail') ||
		FAILED_HEALTH.has(healthTone) ||
		FAILED_HEALTH.has(placementHealth)
	) {
		return 'error';
	}
	if (
		normalized.includes('offline') ||
		normalized.includes('unreachable') ||
		normalized.includes('disconnected') ||
		normalized.includes('degraded') ||
		UNREACHABLE_HEALTH.has(healthTone) ||
		UNREACHABLE_HEALTH.has(placementHealth) ||
		DEGRADED_HEALTH.has(healthTone) ||
		DEGRADED_HEALTH.has(placementHealth)
	) {
		return 'offline';
	}
	if (maintenance || normalized.includes('maint')) return 'maintenance';
	if (isNodeReady(normalized) || normalized === 'active') {
		if (!healthyNodeHealth(healthTone, placementHealth)) return 'unknown';
		if (placement) {
			const observation = nodeObservationFromPlacement(placement, nowMs, receivedAtMs);
			if (observation.level !== 'fresh') return 'unknown';
		}
		return 'online';
	}
	// Missing/unrecognized observations stay Unknown — never healthy or offline.
	return 'unknown';
}

/**
 * Derive the fail-closed shell status for a mapped node resource. Raw
 * state/health/observation metadata always takes precedence over a stale
 * precomputed status so nav/topology cannot promote degraded evidence.
 */
export function nodeStatusFromResource(
	node: Pick<
		NodeWithResources,
		| 'status'
		| 'state'
		| 'health'
		| 'observation_age_seconds'
		| 'inventory_age_seconds'
		| 'metadata_received_at_ms'
		| 'maintenance'
	> & { placement?: NodePlacementAges | null },
	nowMs?: number
): NodeWithResources['status'] {
	const hasRawEvidence =
		Boolean(node.state || node.health || node.placement) ||
		node.observation_age_seconds !== undefined ||
		node.inventory_age_seconds !== undefined;
	if (!hasRawEvidence) {
		return node.status ?? 'unknown';
	}
	const placement =
		node.placement ??
		(node.observation_age_seconds !== undefined ||
		node.inventory_age_seconds !== undefined
			? {
					evidence_age_seconds: node.observation_age_seconds ?? null,
					inventory_age_seconds: node.inventory_age_seconds ?? null
				}
			: null);
	const rawStatus = normalizeNodeStatus(
		node.state,
		node.health,
		placement,
		Boolean(node.maintenance),
		nowMs,
		node.metadata_received_at_ms
	);
	const storedStatus = node.status;
	// Keep a stored maintenance lifecycle state while the raw evidence is still
	// maintenance/unknown, but never mask a hard failure or unreachable host.
	if (storedStatus === 'maintenance' && (rawStatus === 'maintenance' || rawStatus === 'unknown')) {
		return 'maintenance';
	}
	// Fail closed: never promote a host whose mapped projection was not
	// online back to online from incomplete raw metadata (for example a
	// placement-only derived_health downgrade that is not carried onward).
	if (rawStatus === 'online' && storedStatus && storedStatus !== 'online') {
		return storedStatus;
	}
	return rawStatus;
}

/**
 * Match a node against a state filter. Exact (case-insensitive) state names
 * win; the legacy online/offline/error aliases still work for old bookmarks.
 */
export function matchesNodeStateFilter(state: string, filter: string): boolean {
	const normalized = state.trim().toLowerCase();
	const wanted = filter.trim().toLowerCase();

	if (normalized === wanted) return true;
	if (wanted === 'online' || wanted === 'ready') return isNodeReady(normalized);
	if (wanted === 'offline') return normalized === 'unreachable';
	if (wanted === 'error') return normalized === 'failed';
	return false;
}

/** Observation presentation derived strictly from supplied BFF metadata. */
export function nodeObservationFromPlacement(
	placement: NodePlacementAges | null | undefined,
	nowMs?: number,
	receivedAtMs?: number | null
): NodeObservationFreshness {
	return describeNodeObservation(
		{
			evidence_age_seconds: placement?.evidence_age_seconds ?? null,
			inventory_age_seconds: placement?.inventory_age_seconds ?? null,
			source: null
		},
		nowMs,
		receivedAtMs
	);
}

export function nodeObservationLabel(
	placement: NodePlacementAges | null | undefined,
	nowMs?: number,
	receivedAtMs?: number | null
): string {
	const observation = nodeObservationFromPlacement(placement, nowMs, receivedAtMs);
	if (observation.ageSeconds === null) {
		return observation.stale ? 'Not observed (stale)' : 'Not observed';
	}
	const age = formatAgeSeconds(observation.ageSeconds);
	return observation.stale ? `${age} (stale)` : age;
}

export function nodeObservationTone(
	placement: NodePlacementAges | null | undefined,
	nowMs?: number,
	receivedAtMs?: number | null
): ShellTone {
	const observation = nodeObservationFromPlacement(placement, nowMs, receivedAtMs);
	if (observation.level === 'unknown') return 'unknown';
	if (observation.stale) return 'warning';
	if (observation.level === 'aging') return 'warning';
	return 'healthy';
}

/** Display label that keeps unknown/stale observations distinct from state. */
export function nodeStateLabel(
	state: string,
	placement?: NodePlacementAges | null,
	nowMs?: number,
	receivedAtMs?: number | null
): string {
	const base = state.trim() || 'Unknown';
	const observation = nodeObservationFromPlacement(placement ?? null, nowMs, receivedAtMs);
	if (observation.stale) return `${base} · stale observation`;
	return base;
}

export function nodeObservationStateLabel(
	placement: NodePlacementAges | null | undefined,
	nowMs?: number,
	receivedAtMs?: number | null
): string {
	const observation = nodeObservationFromPlacement(placement, nowMs, receivedAtMs);
	if (observation.level === 'unknown') return 'Not reported';
	if (observation.stale) return 'Stale';
	if (observation.level === 'aging') return 'Aging';
	return 'Fresh';
}
