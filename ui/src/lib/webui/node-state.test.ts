import { describe, expect, it } from 'vitest';

import {
	isNodeReady,
	matchesNodeStateFilter,
	nodeObservationLabel,
	nodeObservationStateLabel,
	nodeObservationTone,
	nodeStateLabel,
	nodeStateTone,
	nodeStatusFromResource,
	normalizeNodeStatus
} from './node-state';

describe('node state vocabulary', () => {
	it('treats ready states as operational, case-insensitively', () => {
		expect(isNodeReady('HostReady')).toBe(true);
		expect(isNodeReady('storageready')).toBe(true);
		expect(isNodeReady('TenantReady')).toBe(true);
		expect(isNodeReady('Degraded')).toBe(false);
		expect(isNodeReady('Draining')).toBe(false);
	});

	it('maps observed states to display tones without promoting unknown health', () => {
		expect(nodeStateTone('TenantReady', 'healthy')).toBe('healthy');
		expect(nodeStateTone('HostReady', 'unknown')).toBe('unknown');
		expect(nodeStateTone('HostReady', 'unreachable')).toBe('failed');
		expect(nodeStateTone('HostReady', 'healthy', undefined, undefined, undefined, true)).toBe(
			'warning'
		);
		expect(nodeStateTone('Degraded', 'warning')).toBe('degraded');
		expect(nodeStateTone('Draining', 'healthy')).toBe('warning');
		expect(nodeStateTone('Maintenance', 'healthy')).toBe('warning');
		expect(nodeStateTone('Failed', 'critical')).toBe('failed');
		expect(nodeStateTone('Unreachable', 'unknown')).toBe('failed');
		expect(nodeStateTone('Unknown', 'healthy')).toBe('unknown');
	});

	it('keeps stale, aging and unknown placement metadata out of healthy tones', () => {
		const nowMs = 100_000;
		const receivedAtMs = 99_000;
		expect(
			nodeStateTone(
				'TenantReady',
				'healthy',
				{ evidence_age_seconds: 10, inventory_age_seconds: 10, derived_health: 'healthy' },
				nowMs,
				receivedAtMs
			)
		).toBe('healthy');
		expect(
			nodeStateTone(
				'TenantReady',
				'healthy',
				{ evidence_age_seconds: 14, inventory_age_seconds: 10, derived_health: 'healthy' },
				nowMs + 2_000,
				receivedAtMs
			)
		).toBe('warning');
		expect(
			nodeStateTone(
				'TenantReady',
				'healthy',
				{ evidence_age_seconds: 30, inventory_age_seconds: 10, derived_health: 'healthy' },
				nowMs + 2_000,
				receivedAtMs
			)
		).toBe('warning');
		expect(
			nodeStateTone(
				'TenantReady',
				'healthy',
				{ evidence_age_seconds: null, inventory_age_seconds: null, derived_health: 'unknown' },
				nowMs,
				receivedAtMs
			)
		).toBe('unknown');
		expect(
			nodeStateTone(
				'TenantReady',
				'healthy',
				{ evidence_age_seconds: 0, inventory_age_seconds: 0, derived_health: 'unreachable' },
				nowMs,
				receivedAtMs
			)
		).toBe('failed');
	});

	it('normalizes node status fail-closed across health, maintenance and observation ages', () => {
		expect(normalizeNodeStatus('TenantReady', 'healthy')).toBe('online');
		expect(normalizeNodeStatus('HostReady', 'unknown')).toBe('unknown');
		expect(normalizeNodeStatus('TenantReady', 'unreachable')).toBe('offline');
		expect(normalizeNodeStatus('TenantReady', 'suspect')).toBe('offline');
		expect(normalizeNodeStatus('TenantReady', 'healthy', undefined, true)).toBe('maintenance');
		expect(normalizeNodeStatus('Maintenance', 'unreachable')).toBe('offline');
		expect(normalizeNodeStatus('Maintenance', 'failed')).toBe('error');
		expect(normalizeNodeStatus('TenantReady', 'healthy', { derived_health: 'unknown' })).toBe(
			'unknown'
		);
		expect(
			normalizeNodeStatus('TenantReady', 'healthy', {
				derived_health: 'healthy',
				evidence_age_seconds: 31,
				inventory_age_seconds: 0
			})
		).toBe('unknown');
		expect(
			normalizeNodeStatus(
				'TenantReady',
				'healthy',
				{
					derived_health: 'healthy',
					evidence_age_seconds: 14,
					inventory_age_seconds: 0
				},
				false,
				1_000_000,
				1_000_000 - 17_000
			)
		).toBe('unknown');
		expect(normalizeNodeStatus('Unknown', 'unknown')).toBe('unknown');
	});

	it('projects mapped resources fail-closed for nav and topology', () => {
		const baseNode = {
			id: 'node-1',
			name: 'hv-01',
			hostname: 'hv-01',
			ip_address: '',
			status: 'online' as const,
			is_local: false,
			resources: { vms: 0, images: 0, storage_pools: 0, networks: 0 }
		};
		const nowMs = 200_000;
		expect(
			nodeStatusFromResource({ ...baseNode, state: 'TenantReady', health: 'healthy' }, nowMs)
		).toBe('online');
		expect(
			nodeStatusFromResource(
				{
					...baseNode,
					state: 'TenantReady',
					health: 'healthy',
					placement: { derived_health: 'healthy' },
					observation_age_seconds: 31,
					inventory_age_seconds: 0,
					metadata_received_at_ms: nowMs
				},
				nowMs
			)
		).toBe('unknown');
		expect(
			nodeStatusFromResource(
				{
					...baseNode,
					state: 'TenantReady',
					health: 'healthy',
					placement: { derived_health: 'unreachable' }
				},
				nowMs
			)
		).toBe('offline');
		expect(
			nodeStatusFromResource(
				{
					...baseNode,
					state: 'TenantReady',
					health: 'unknown'
				},
				nowMs
			)
		).toBe('unknown');
		expect(
			nodeStatusFromResource(
				{
					...baseNode,
					state: 'TenantReady',
					health: 'healthy',
					maintenance: true
				},
				nowMs
			)
		).toBe('maintenance');
		// Never promote a stored fail-closed status back to online.
		expect(
			nodeStatusFromResource(
				{
					...baseNode,
					status: 'offline',
					state: 'TenantReady',
					health: 'healthy',
					observation_age_seconds: 0,
					inventory_age_seconds: 0
				},
				nowMs
			)
		).toBe('offline');
	});

	it('matches exact states and legacy filter aliases', () => {
		expect(matchesNodeStateFilter('TenantReady', 'tenantready')).toBe(true);
		expect(matchesNodeStateFilter('HostReady', 'Degraded')).toBe(false);
		expect(matchesNodeStateFilter('StorageReady', 'online')).toBe(true);
		expect(matchesNodeStateFilter('Unreachable', 'offline')).toBe(true);
		expect(matchesNodeStateFilter('Failed', 'error')).toBe(true);
	});
	it('keeps unknown observations distinct and surfaces supplied observation staleness', () => {
		expect(nodeStateTone('Unknown', 'unknown')).toBe('unknown');
		expect(nodeStateTone('', '')).toBe('unknown');
		expect(nodeStateLabel('Unknown', null)).toBe('Unknown');
		expect(nodeObservationLabel(null)).toBe('Not observed');
		expect(nodeObservationStateLabel(null)).toBe('Not reported');
		expect(nodeObservationTone(null)).toBe('unknown');

		const stalePlacement = { evidence_age_seconds: 120, inventory_age_seconds: 10 };
		expect(nodeObservationLabel(stalePlacement)).toBe('2m ago (stale)');
		expect(nodeObservationStateLabel(stalePlacement)).toBe('Stale');
		expect(nodeObservationTone(stalePlacement)).toBe('warning');
		expect(nodeStateLabel('TenantReady', stalePlacement)).toContain('stale observation');
		expect(
			nodeObservationLabel({ evidence_age_seconds: null, inventory_age_seconds: 10 })
		).toBe('Not observed');
	});

	it('keeps stale inventory-only observations visibly stale without an evidence age', () => {
		const placement = { evidence_age_seconds: null, inventory_age_seconds: 50 };
		const label = nodeObservationLabel(placement);
		expect(label).toContain('Not observed');
		expect(label.toLowerCase()).toContain('stale');
		expect(nodeObservationTone(placement)).toBe('warning');
		expect(nodeObservationStateLabel(placement)).toBe('Stale');
		expect(nodeStateLabel('TenantReady', placement)).toContain('stale observation');

		// Aging via receipt time also surfaces the stale marker.
		const agedLabel = nodeObservationLabel(
			{ evidence_age_seconds: null, inventory_age_seconds: 40 },
			10_000,
			0
		);
		expect(agedLabel).toContain('Not observed');
		expect(agedLabel.toLowerCase()).toContain('stale');
	});

});
