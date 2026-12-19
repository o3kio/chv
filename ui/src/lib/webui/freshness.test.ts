import { describe, expect, it, vi } from 'vitest';
import {
	FRESHNESS_POLICY,
	classifyFetchFreshness,
	classifyInventoryAge,
	classifyObservationAge,
	describeNodeObservation,
	formatAgeSeconds,
	observationAgeSecondsAt,
	summarizeNodeObservations
} from './freshness.ts';

describe('freshness policy', () => {
	it('grounds acquisition and observation thresholds in poll/heartbeat cadence', () => {
		expect(FRESHNESS_POLICY.poll.inventoryMs).toBe(10_000);
		expect(FRESHNESS_POLICY.fetch.staleAfterMs).toBe(30_000);
		expect(FRESHNESS_POLICY.fetch.monitoringHealthStaleAfterMs).toBe(90_000);
		expect(FRESHNESS_POLICY.observation.heartbeatMs).toBe(5_000);
		expect(FRESHNESS_POLICY.observation.suspectAfterSeconds).toBe(15);
		expect(FRESHNESS_POLICY.observation.unreachableAfterSeconds).toBe(30);
		expect(FRESHNESS_POLICY.observation.inventoryStaleAfterSeconds).toBe(45);
	});

	it('classifies fetch freshness with strict stale boundary and failure fallback', () => {
		const t0 = 1_000_000;
		expect(
			classifyFetchFreshness({ lastSuccessAt: null, nowMs: t0, failed: true }).level
		).toBe('unknown');
		expect(classifyFetchFreshness({ lastSuccessAt: t0, nowMs: t0 + 30_000 })).toMatchObject({
			level: 'fresh',
			stale: false,
			ageMs: 30_000
		});
		expect(classifyFetchFreshness({ lastSuccessAt: t0, nowMs: t0 + 30_001 })).toMatchObject({
			level: 'stale',
			stale: true,
			ageMs: 30_001
		});
		expect(
			classifyFetchFreshness({ lastSuccessAt: t0, nowMs: t0 + 1_000, failed: true })
		).toMatchObject({ level: 'stale', stale: true, failed: true, ageMs: 1_000 });
		expect(
			classifyFetchFreshness({ lastSuccessAt: t0, nowMs: t0 + 1_000, fallback: true })
		).toMatchObject({ level: 'stale', stale: true, fallback: true });
	});

	it('classifies observation age using D-CL3 strict boundaries and preserves source', () => {
		expect(classifyObservationAge(undefined, 'node_os')).toEqual({
			level: 'unknown',
			stale: false,
			ageSeconds: null,
			source: 'node_os'
		});
		expect(classifyObservationAge(15)).toMatchObject({ level: 'fresh', stale: false });
		expect(classifyObservationAge(15.1)).toMatchObject({ level: 'aging', stale: false });
		expect(classifyObservationAge(30, 'vmm')).toMatchObject({
			level: 'aging',
			stale: false,
			source: 'vmm'
		});
		expect(classifyObservationAge(30.1)).toMatchObject({ level: 'stale', stale: true });
		expect(classifyInventoryAge(45)).toMatchObject({ level: 'fresh', stale: false });
		expect(classifyInventoryAge(45.1)).toMatchObject({ level: 'stale', stale: true });
	});

	it('ages supplied observation metadata without fabricating a missing observation time', () => {
		expect(observationAgeSecondsAt(null, 1_000, 61_000)).toBeNull();
		expect(observationAgeSecondsAt(10, 1_000, 61_000)).toBe(70);
		const nowMs = 61_000;
		const metadata = { evidence_age_seconds: 10, inventory_age_seconds: 12, source: 'agent' };
		const aged = describeNodeObservation(metadata, nowMs, 1_000);
		expect(aged.ageSeconds).toBe(70);
		expect(aged.level).toBe('stale');
		expect(aged.source).toBe('agent');
		expect(aged.label).toContain('stale');
		const unknown = describeNodeObservation(null, nowMs, 1_000);
		expect(unknown.level).toBe('unknown');
		expect(unknown.ageSeconds).toBeNull();
		expect(unknown.label).toBe('Not observed');
	});

	it('surfaces stale inventory even when no evidence age was reported', () => {
		const inventoryOnly = describeNodeObservation({
			evidence_age_seconds: null,
			inventory_age_seconds: 50
		});
		expect(inventoryOnly.level).toBe('stale');
		expect(inventoryOnly.stale).toBe(true);
		expect(inventoryOnly.ageSeconds).toBeNull();
		expect(inventoryOnly.inventory).toMatchObject({ level: 'stale', stale: true });
		expect(inventoryOnly.label).toContain('Not observed');
		expect(inventoryOnly.label.toLowerCase()).toContain('stale');

		// Inventory age also ages with the metadata receipt clock.
		const aged = describeNodeObservation(
			{ evidence_age_seconds: null, inventory_age_seconds: 40 },
			10_000,
			0
		);
		expect(aged.evidence.ageSeconds).toBeNull();
		expect(aged.stale).toBe(true);
		expect(aged.label.toLowerCase()).toContain('stale');
	});

	it('summarizes fleet observation age, unknown hosts and staleness', () => {
		const nowMs = 100_000;
		expect(summarizeNodeObservations([], nowMs)).toEqual({
			level: 'unknown',
			stale: false,
			ageSeconds: null,
			knownCount: 0,
			unknownCount: 0
		});
		const summary = summarizeNodeObservations(
			[
				{
					observation_age_seconds: 5,
					inventory_age_seconds: 10,
					metadata_received_at_ms: nowMs
				},
				{
					observation_age_seconds: 20,
					inventory_age_seconds: 10,
					metadata_received_at_ms: nowMs
				},
				{
					observation_age_seconds: null,
					inventory_age_seconds: null,
					metadata_received_at_ms: nowMs
				}
			],
			nowMs
		);
		expect(summary.knownCount).toBe(2);
		expect(summary.unknownCount).toBe(1);
		expect(summary.ageSeconds).toBe(20);
		expect(summary.level).toBe('aging');
		expect(summary.stale).toBe(false);

		const stale = summarizeNodeObservations(
			[
				{
					observation_age_seconds: 120,
					inventory_age_seconds: 10,
					metadata_received_at_ms: nowMs
				}
			],
			nowMs
		);
		expect(stale).toMatchObject({ level: 'stale', stale: true, ageSeconds: 120 });
		expect(formatAgeSeconds(120)).toBe('2m ago');
	});

	it('advances node observation classification with system time', () => {
		vi.useFakeTimers();
		try {
			vi.setSystemTime(500_000);
			const node = {
				observation_age_seconds: 10,
				inventory_age_seconds: 10,
				metadata_received_at_ms: Date.now()
			};
			expect(summarizeNodeObservations([node], Date.now()).level).toBe('fresh');
			vi.advanceTimersByTime(25_000);
			expect(summarizeNodeObservations([node], Date.now()).level).toBe('stale');
		} finally {
			vi.useRealTimers();
		}
	});
});
