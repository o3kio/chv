import { describe, expect, it } from 'vitest';
import type { NodeWithResources } from '#lib/api/types.ts';
import { buildFleetBriefing, createOverview } from './dashboard.ts';

const overview = {
	...createOverview('ready'),
	nodes_total: 1,
	vms_total: 0
};

function node(overrides: Record<string, unknown> = {}): NodeWithResources {
	return {
		id: 'node-1',
		name: 'hv-01',
		hostname: 'hv-01',
		ip_address: '',
		status: 'online',
		is_local: false,
		resources: { vms: 0, images: 0, storage_pools: 0, networks: 0 },
		...overrides
	} as NodeWithResources;
}

function hostNote(result: ReturnType<typeof buildFleetBriefing>): string {
	return result.find((item) => item.label === 'Host reporting')?.note ?? '';
}

describe('buildFleetBriefing observation freshness', () => {
	const receivedAt = 1_000_000;

	it('ages supplied observation ages forward across 15/30/45s boundaries', () => {
		const fresh = node({
			observation_age_seconds: 0,
			inventory_age_seconds: 0,
			metadata_received_at_ms: receivedAt
		});
		expect(hostNote(buildFleetBriefing(overview, [fresh], [], receivedAt + 15_000))).toBe(
			'Host observations are fresh'
		);
		expect(hostNote(buildFleetBriefing(overview, [fresh], [], receivedAt + 15_001))).toContain(
			'aging observations'
		);
		expect(hostNote(buildFleetBriefing(overview, [fresh], [], receivedAt + 30_000))).toContain(
			'aging observations'
		);
		expect(hostNote(buildFleetBriefing(overview, [fresh], [], receivedAt + 30_001))).toContain(
			'stale observations'
		);
		expect(hostNote(buildFleetBriefing(overview, [fresh], [], receivedAt + 30_001))).not.toContain(
			'fresh'
		);

		const inventoryOnly = node({
			observation_age_seconds: null,
			inventory_age_seconds: 0,
			metadata_received_at_ms: receivedAt
		});
		expect(hostNote(buildFleetBriefing(overview, [inventoryOnly], [], receivedAt + 45_000))).toBe(
			'1 hosts have no observation age'
		);
		expect(hostNote(buildFleetBriefing(overview, [inventoryOnly], [], receivedAt + 45_001))).toBe(
			'1 hosts have stale observations'
		);
	});

	it('never claims fresh observations during acquisition stale/outage', () => {
		const fresh = node({
			observation_age_seconds: 0,
			inventory_age_seconds: 0,
			metadata_received_at_ms: receivedAt
		});
		const staleAging = node({
			observation_age_seconds: 16,
			inventory_age_seconds: 0,
			metadata_received_at_ms: receivedAt
		});
		const staleObservation = node({
			observation_age_seconds: 31,
			inventory_age_seconds: 0,
			metadata_received_at_ms: receivedAt
		});

		const freshOutage = hostNote(
			buildFleetBriefing(overview, [fresh], [], receivedAt, true)
		);
		expect(freshOutage).toBe('Host observations may be stale while refresh is unavailable');
		expect(freshOutage).not.toBe('Host observations are fresh');

		expect(hostNote(buildFleetBriefing(overview, [], [], receivedAt, true))).toBe(
			'Host observations unavailable while refresh is unavailable'
		);
		expect(hostNote(buildFleetBriefing(overview, [staleAging], [], receivedAt, true))).toBe(
			'1 hosts have aging observations while refresh is unavailable'
		);
		expect(hostNote(buildFleetBriefing(overview, [staleObservation], [], receivedAt, true))).toBe(
			'1 hosts have stale observations while refresh is unavailable'
		);
	});

	it('keeps missing observation ages distinct and never fabricates freshness', () => {
		const unobserved = node({
			observation_age_seconds: null,
			inventory_age_seconds: null,
			metadata_received_at_ms: receivedAt
		});
		expect(hostNote(buildFleetBriefing(overview, [unobserved], [], receivedAt + 120_000))).toBe(
			'1 hosts have no observation age'
		);
		expect(hostNote(buildFleetBriefing(overview, [], [], receivedAt))).toBe('No hosts reported');
	});
});
