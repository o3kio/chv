/**
 * Single freshness policy for the WebUI (#1124 / P4-UX07).
 *
 * Two clocks are deliberately kept separate:
 *
 * 1. **Fetch freshness** describes the UI's own acquisition of data from the
 *    BFF. Inventory and overview poll every 10 s, task polling falls back to
 *    10 s, list caches live for 30 s, and monitoring health polls every 30 s.
 *    A fetch is stale after three missed 10 s polls (30 s) or, for the 30 s
 *    monitoring-health poll, after 90 s. Any failed refresh / cached fallback
 *    is immediately stale even if the last success was recent.
 * 2. **Observation freshness** describes evidence reported by an agent. It is
 *    grounded in the backend cluster heartbeat cadence (D-CL3): a heartbeat
 *    every 5 s, `suspect` after > 15 s, `unreachable` after > 30 s, and
 *    inventory stale after > 45 s (strict `>` boundaries matching
 *    `crates/chv-controlplane-types/src/cluster.rs`). The UI must never
 *    substitute a fetch timestamp for an agent observation timestamp.
 */

import type { NodeWithResources } from '#lib/api/types.ts';

export const FRESHNESS_POLICY = Object.freeze({
	poll: {
		inventoryMs: 10_000,
		dashboardMs: 10_000,
		taskFallbackMs: 10_000,
		monitoringHealthMs: 30_000,
		listCacheTtlMs: 30_000,
		detailCacheTtlMs: 60_000
	},
	fetch: {
		/** Three missed 10 s polls (also the list cache TTL). */
		staleAfterMs: 30_000,
		/** Three missed 30 s monitoring-health polls. */
		monitoringHealthStaleAfterMs: 90_000
	},
	observation: {
		heartbeatMs: 5_000,
		suspectAfterSeconds: 15,
		unreachableAfterSeconds: 30,
		staleAfterSeconds: 30,
		inventoryStaleAfterSeconds: 45
	}
});

export type FreshnessLevel = 'fresh' | 'aging' | 'stale' | 'unknown';

export interface FetchFreshness {
	level: FreshnessLevel;
	stale: boolean;
	ageMs: number | null;
	lastSuccessAt: number | null;
	failed: boolean;
	fallback: boolean;
}

export interface FetchFreshnessInput {
	lastSuccessAt: number | null;
	nowMs: number;
	/** A refresh attempt failed (even if a prior success exists). */
	failed?: boolean;
	/** Data was served from cache after a failed/expired refresh. */
	fallback?: boolean;
	staleAfterMs?: number;
}

/**
 * Classify acquisition freshness from the last successful fetch timestamp.
 * Failure/fallback only marks data stale when the UI actually has a prior
 * success to retain; a first load that failed remains `unknown` (there is no
 * last-known data to call stale).
 */
export function classifyFetchFreshness({
	lastSuccessAt,
	nowMs,
	failed = false,
	fallback = false,
	staleAfterMs = FRESHNESS_POLICY.fetch.staleAfterMs
}: FetchFreshnessInput): FetchFreshness {
	if (lastSuccessAt === null || !Number.isFinite(lastSuccessAt)) {
		return {
			level: 'unknown',
			stale: false,
			ageMs: null,
			lastSuccessAt: null,
			failed,
			fallback
		};
	}

	const ageMs = Math.max(0, nowMs - lastSuccessAt);
	if (failed || fallback) {
		return { level: 'stale', stale: true, ageMs, lastSuccessAt, failed, fallback };
	}
	if (ageMs > staleAfterMs) {
		return { level: 'stale', stale: true, ageMs, lastSuccessAt, failed, fallback };
	}
	return { level: 'fresh', stale: false, ageMs, lastSuccessAt, failed, fallback };
}

export interface ObservationFreshness {
	level: FreshnessLevel;
	stale: boolean;
	ageSeconds: number | null;
	source: string | null;
}

/**
 * Classify supplied agent evidence age. Null/missing age is `unknown` — never
 * coerced to fresh or zero. Thresholds use strict `>` to match D-CL3.
 */
export function classifyObservationAge(
	ageSeconds: number | null | undefined,
	source: string | null | undefined = null
): ObservationFreshness {
	const normalizedSource = source?.trim() ? source.trim() : null;
	if (ageSeconds === null || ageSeconds === undefined || !Number.isFinite(ageSeconds)) {
		return { level: 'unknown', stale: false, ageSeconds: null, source: normalizedSource };
	}
	const age = Math.max(0, ageSeconds);
	if (age > FRESHNESS_POLICY.observation.staleAfterSeconds) {
		return { level: 'stale', stale: true, ageSeconds: age, source: normalizedSource };
	}
	if (age > FRESHNESS_POLICY.observation.suspectAfterSeconds) {
		return { level: 'aging', stale: false, ageSeconds: age, source: normalizedSource };
	}
	return { level: 'fresh', stale: false, ageSeconds: age, source: normalizedSource };
}

export function classifyInventoryAge(
	ageSeconds: number | null | undefined
): ObservationFreshness {
	if (ageSeconds === null || ageSeconds === undefined || !Number.isFinite(ageSeconds)) {
		return { level: 'unknown', stale: false, ageSeconds: null, source: null };
	}
	const age = Math.max(0, ageSeconds);
	if (age > FRESHNESS_POLICY.observation.inventoryStaleAfterSeconds) {
		return { level: 'stale', stale: true, ageSeconds: age, source: null };
	}
	return { level: 'fresh', stale: false, ageSeconds: age, source: null };
}

export interface NodeObservationFreshness {
	level: FreshnessLevel;
	stale: boolean;
	evidence: ObservationFreshness;
	inventory: ObservationFreshness;
	ageSeconds: number | null;
	source: string | null;
	label: string;
}

export interface NodeObservationMetadata {
	evidence_age_seconds?: number | null;
	inventory_age_seconds?: number | null;
	source?: string | null;
}

/**
 * Extend a server-supplied evidence age by the time elapsed since the UI
 * received that metadata. This preserves the supplied observation age (and
 * never invents an observation time); if no age was supplied the result stays
 * null/unknown even when the fetch timestamp is known.
 */
export function observationAgeSecondsAt(
	suppliedAgeSeconds: number | null | undefined,
	metadataReceivedAtMs: number | null | undefined,
	nowMs: number
): number | null {
	if (suppliedAgeSeconds === null || suppliedAgeSeconds === undefined || !Number.isFinite(suppliedAgeSeconds)) {
		return null;
	}
	if (
		metadataReceivedAtMs === null ||
		metadataReceivedAtMs === undefined ||
		!Number.isFinite(metadataReceivedAtMs)
	) {
		return Math.max(0, suppliedAgeSeconds);
	}
	return Math.max(0, suppliedAgeSeconds) + Math.max(0, (nowMs - metadataReceivedAtMs) / 1000);
}

export function formatAgeSeconds(ageSeconds: number | null | undefined): string {
	if (ageSeconds === null || ageSeconds === undefined || !Number.isFinite(ageSeconds)) {
		return 'unknown';
	}
	const seconds = Math.max(0, Math.floor(ageSeconds));
	if (seconds < 60) return `${seconds}s ago`;
	const minutes = Math.floor(seconds / 60);
	if (minutes < 60) return `${minutes}m ago`;
	const hours = Math.floor(minutes / 60);
	if (hours < 24) return `${hours}h ago`;
	return `${Math.floor(hours / 24)}d ago`;
}

/** Presentation for host observation metadata supplied by the BFF. */
export function describeNodeObservation(
	metadata: NodeObservationMetadata | null | undefined,
	nowMs?: number,
	receivedAtMs?: number | null
): NodeObservationFreshness {
	const effectiveEvidenceAge =
		nowMs !== undefined
			? observationAgeSecondsAt(metadata?.evidence_age_seconds, receivedAtMs, nowMs)
			: (metadata?.evidence_age_seconds ?? null);
	const effectiveInventoryAge =
		nowMs !== undefined
			? observationAgeSecondsAt(metadata?.inventory_age_seconds, receivedAtMs, nowMs)
			: (metadata?.inventory_age_seconds ?? null);
	const evidence = classifyObservationAge(effectiveEvidenceAge, metadata?.source ?? null);
	const inventory = classifyInventoryAge(effectiveInventoryAge);

	const stale = evidence.stale || inventory.stale;
	let level: FreshnessLevel;
	if (stale) {
		level = 'stale';
	} else if (evidence.level === 'unknown') {
		level = 'unknown';
	} else if (evidence.level === 'aging') {
		level = 'aging';
	} else {
		level = 'fresh';
	}
	let label: string;
	if (evidence.ageSeconds === null) {
		label = stale ? 'Not observed · stale' : 'Not observed';
	} else {
		label = formatAgeSeconds(evidence.ageSeconds);
		if (stale) label = `${label} · stale`;
	}

	return {
		level,
		stale,
		evidence,
		inventory,
		ageSeconds: evidence.ageSeconds,
		source: evidence.source,
		label
	};
}

export interface FleetObservationSummary {
	level: FreshnessLevel;
	stale: boolean;
	ageSeconds: number | null;
	knownCount: number;
	unknownCount: number;
}

export function summarizeNodeObservations(
	nodes: Array<
		Pick<
			NodeWithResources,
			'observation_age_seconds' | 'inventory_age_seconds' | 'metadata_received_at_ms'
		>
	>,
	nowMs: number
): FleetObservationSummary {
	let knownCount = 0;
	let unknownCount = 0;
	let oldestAge: number | null = null;
	let anyStale = false;
	let anyAging = false;

	for (const node of nodes) {
		const evidenceAge = observationAgeSecondsAt(
			node.observation_age_seconds,
			node.metadata_received_at_ms,
			nowMs
		);
		const evidence = classifyObservationAge(evidenceAge);
		const inventory = classifyInventoryAge(
			observationAgeSecondsAt(
				node.inventory_age_seconds,
				node.metadata_received_at_ms,
				nowMs
			)
		);
		if (evidence.stale || inventory.stale) anyStale = true;
		if (evidenceAge === null) {
			unknownCount += 1;
			continue;
		}
		knownCount += 1;
		oldestAge = oldestAge === null ? evidenceAge : Math.max(oldestAge, evidenceAge);
		if (evidence.level === 'aging') anyAging = true;
	}

	if (knownCount === 0) {
		return {
			level: anyStale ? 'stale' : 'unknown',
			stale: anyStale,
			ageSeconds: null,
			knownCount,
			unknownCount
		};
	}

	const level: FreshnessLevel = anyStale ? 'stale' : anyAging ? 'aging' : 'fresh';
	return {
		level,
		stale: anyStale,
		ageSeconds: oldestAge,
		knownCount,
		unknownCount
	};
}

/** True when an error is an HTTP 401 from either the BFF or legacy API client. */
export function isAuthExpiryError(error: unknown): boolean {
	return (
		typeof error === 'object' &&
		error !== null &&
		'status' in error &&
		(error as { status?: unknown }).status === 401
	);
}
