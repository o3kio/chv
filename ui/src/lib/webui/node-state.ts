import type { ShellTone } from '#lib/shell/app-shell.ts';
import type { NodePlacementProjection } from '#lib/bff/types.ts';
import {
	describeNodeObservation,
	formatAgeSeconds,
	type NodeObservationFreshness
} from '#lib/webui/freshness.ts';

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
export function nodeStateTone(state: string, health?: string): ShellTone {
	const normalized = state.trim().toLowerCase();
	const healthTone = (health ?? '').trim().toLowerCase();

	if (
		normalized === 'failed' ||
		normalized === 'unreachable' ||
		normalized === 'error'
	) {
		return 'failed';
	}
	if (healthTone === 'critical' || healthTone === 'failed') return 'failed';

	if (normalized === 'degraded' || healthTone === 'warning' || healthTone === 'degraded') {
		return 'degraded';
	}

	if (
		normalized === 'maintenance' ||
		normalized === 'draining' ||
		normalized === 'discovered' ||
		normalized === 'bootstrapping'
	) {
		return 'warning';
	}

	if (isNodeReady(normalized)) return 'healthy';

	return 'unknown';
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
	placement: Pick<NodePlacementProjection, 'evidence_age_seconds' | 'inventory_age_seconds'> | null | undefined
): NodeObservationFreshness {
	return describeNodeObservation({
		evidence_age_seconds: placement?.evidence_age_seconds ?? null,
		inventory_age_seconds: placement?.inventory_age_seconds ?? null,
		source: null
	});
}

export function nodeObservationLabel(
	placement: Pick<NodePlacementProjection, 'evidence_age_seconds' | 'inventory_age_seconds'> | null | undefined
): string {
	const observation = nodeObservationFromPlacement(placement);
	if (observation.ageSeconds === null) return 'Not observed';
	const age = formatAgeSeconds(observation.ageSeconds);
	return observation.stale ? `${age} (stale)` : age;
}

export function nodeObservationTone(
	placement: Pick<NodePlacementProjection, 'evidence_age_seconds' | 'inventory_age_seconds'> | null | undefined
): ShellTone {
	const observation = nodeObservationFromPlacement(placement);
	if (observation.level === 'unknown') return 'unknown';
	if (observation.stale) return 'warning';
	if (observation.level === 'aging') return 'warning';
	return 'healthy';
}

/** Display label that keeps unknown/stale observations distinct from state. */
export function nodeStateLabel(
	state: string,
	placement?: Pick<NodePlacementProjection, 'evidence_age_seconds' | 'inventory_age_seconds'> | null
): string {
	const base = state.trim() || 'Unknown';
	const observation = nodeObservationFromPlacement(placement ?? null);
	if (observation.stale) return `${base} · stale observation`;
	return base;
}


export function nodeObservationStateLabel(
	placement: Pick<NodePlacementProjection, 'evidence_age_seconds' | 'inventory_age_seconds'> | null | undefined
): string {
	const observation = nodeObservationFromPlacement(placement);
	if (observation.level === 'unknown') return 'Not reported';
	if (observation.stale) return 'Stale';
	if (observation.level === 'aging') return 'Aging';
	return 'Fresh';
}
