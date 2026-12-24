import { describe, expect, it } from 'vitest';

import {
	buildMaintenanceHosts,
	buildMaintenanceView,
	formatMaintenanceTimestamp,
	normalizeMaintenanceDateTimeInput,
	shouldShowMaintenanceEmptyState,
	validateMaintenanceWindowForm
} from './maintenance';

const host = (node_id: string, name: string, maintenance = false) => ({
	node_id,
	name,
	cluster: 'default',
	state: maintenance ? 'Maintenance' : 'TenantReady',
	health: 'healthy',
	cpu: '16',
	memory: '64 GB',
	storage: '1 TB',
	network: '10 Gbps',
	version: 'v1.0.0',
	maintenance,
	active_tasks: 0,
	alerts: 0
});

describe('maintenance view model', () => {
	it('maps truthful window fields, derived statuses, scope, and requester data', () => {
		const view = buildMaintenanceView(
			{
				windows: [
					{
						window_id: 'win-1',
						name: 'kernel upgrade',
						reason: 'kernel upgrade',
						cluster: '',
						status: 'scheduled',
						scope_kind: 'node',
						scope_id: 'node-1',
						start_time: '2026-11-27T10:00:00Z',
						end_time: '2026-11-27T12:00:00Z',
						affected_nodes: 1,
						affected_nodes_known: true,
						requested_by: 'u-ops',
						updated_by: 'u-admin',
						created_at: '2026-11-26T10:00:00Z',
						updated_at: '2026-11-26T11:00:00Z'
					},
					{
						window_id: 'win-terminal',
						name: 'legacy window',
						reason: 'legacy window',
						cluster: '',
						status: 'cancelled',
						scope_kind: 'cluster',
						scope_id: 'cluster-legacy',
						start_time: '2026-11-27T10:00:00Z',
						end_time: '2026-11-27T12:00:00Z',
						affected_nodes: null,
						affected_nodes_known: false,
						ended_at: '2026-11-26T12:00:00Z'
					}
				],
				nodes: [
					{
						node_id: 'node-1',
						name: 'node-one',
						cluster: '',
						state: 'draining',
						task_id: 'task-1'
					}
				],
				pending_actions: 1
			},
			[host('node-1', 'node-one')]
		);

		expect(view.windows).toHaveLength(2);
		expect(view.windows[0]).toMatchObject({
			window_id: 'win-1',
			reason: 'kernel upgrade',
			status: 'scheduled',
			scopeKind: 'node',
			scopeId: 'node-1',
			scopeLabel: 'node-one (node-1)',
			hostName: 'node-one',
			affectedNodes: 1,
			affectedNodesKnown: true,
			affectedNodesLabel: '1 host',
			requestedBy: 'u-ops',
			updatedBy: 'u-admin',
			cancellable: true
		});
		expect(view.windows[1]).toMatchObject({
			window_id: 'win-terminal',
			status: 'cancelled',
			scopeKind: 'cluster',
			scopeId: 'cluster-legacy',
			scopeLabel: 'cluster cluster-legacy',
			affectedNodes: null,
			affectedNodesKnown: false,
			affectedNodesLabel: 'Unknown',
			cancellable: false
		});
		expect(view.nodes[0]).toEqual({
			node_id: 'node-1',
			name: 'node-one',
			state: 'draining'
		});
		expect(view.hosts[0]).toMatchObject({
			node_id: 'node-1',
			name: 'node-one',
			state: 'Draining'
		});
		expect(view.pendingActions).toBe(1);
		expect(view.empty).toBe(false);
	});

	it('does not fabricate an affected-host count when the known flag is absent', () => {
		const view = buildMaintenanceView({
			windows: [
				{
					window_id: 'win-legacy',
					name: 'old',
					status: 'active',
					start_time: '2026-11-27T10:00:00Z',
					end_time: '2026-11-27T12:00:00Z',
					affected_nodes: 0
				}
			],
			nodes: [],
			pending_actions: 0
		});
		expect(view.windows[0].affectedNodes).toBeNull();
		expect(view.windows[0].affectedNodesKnown).toBe(false);
		expect(view.windows[0].affectedNodesLabel).toBe('Unknown');
	});

	it('treats an all-empty response as empty', () => {
		const view = buildMaintenanceView({ windows: [], nodes: [], pending_actions: 0 });
		expect(view.empty).toBe(true);
	});

	it('never invents a timestamp for missing or invalid values', () => {
		expect(formatMaintenanceTimestamp(undefined)).toBe('—');
		expect(formatMaintenanceTimestamp(null)).toBe('—');
		expect(formatMaintenanceTimestamp('not-a-date')).toBe('not-a-date');
		expect(formatMaintenanceTimestamp('2026-11-27T10:00:00Z')).not.toBe('—');
	});

	it('maps real hosts with maintenance/draining state truthfully', () => {
		const hosts = buildMaintenanceHosts(
			[host('node-1', 'node-one'), host('node-2', 'node-two', true)],
			[{ node_id: 'node-1', name: 'node-one', state: 'draining' }]
		);
		expect(hosts).toEqual([
			{ node_id: 'node-1', name: 'node-one', state: 'Draining', maintenance: false },
			{ node_id: 'node-2', name: 'node-two', state: 'In maintenance', maintenance: true }
		]);
	});
});

describe('maintenance partial load state', () => {
	it('does not present a hosts load failure as an empty maintenance state', () => {
		const view = buildMaintenanceView({ windows: [], nodes: [], pending_actions: 0 }, []);
		expect(view.empty).toBe(true);
		expect(shouldShowMaintenanceEmptyState(view, false)).toBe(true);
		expect(shouldShowMaintenanceEmptyState(view, true)).toBe(false);
	});
});

describe('maintenance window datetime and form validation', () => {
	it('interprets datetime-local as explicit UTC and normalizes offset inputs', () => {
		expect(normalizeMaintenanceDateTimeInput('2026-12-24T11:30')).toBe(
			'2026-12-24T11:30:00Z'
		);
		expect(normalizeMaintenanceDateTimeInput('2026-12-24T11:30:05')).toBe(
			'2026-12-24T11:30:05Z'
		);
		expect(normalizeMaintenanceDateTimeInput('2026-12-24T13:30:00+02:00')).toBe(
			'2026-12-24T11:30:00Z'
		);
		expect(normalizeMaintenanceDateTimeInput('2026-02-30T10:00')).toBeNull();
		expect(normalizeMaintenanceDateTimeInput('not-a-time')).toBeNull();
	});

	it('validates required reason, host, range, and future end time', () => {
		const now = Date.parse('2026-12-24T10:00:00Z');
		const valid = validateMaintenanceWindowForm(
			{
				reason: '  kernel upgrade  ',
				scopeId: 'node-1',
				startsAt: '2026-12-24T11:00',
				endsAt: '2026-12-24T12:00'
			},
			now
		);
		expect(valid).toMatchObject({
			ok: true,
			errors: {},
			startsAt: '2026-12-24T11:00:00Z',
			endsAt: '2026-12-24T12:00:00Z'
		});

		const empty = validateMaintenanceWindowForm(
			{ reason: '   ', scopeId: '', startsAt: '', endsAt: '' },
			now
		);
		expect(empty.ok).toBe(false);
		expect(empty.errors.reason).toBeTruthy();
		expect(empty.errors.scopeId).toBeTruthy();
		expect(empty.errors.startsAt).toBeTruthy();
		expect(empty.errors.endsAt).toBeTruthy();

		const reversed = validateMaintenanceWindowForm(
			{
				reason: 'x',
				scopeId: 'node-1',
				startsAt: '2026-12-24T12:00',
				endsAt: '2026-12-24T12:00'
			},
			now
		);
		expect(reversed.ok).toBe(false);
		expect(reversed.errors.endsAt).toContain('after start');

		const past = validateMaintenanceWindowForm(
			{
				reason: 'x',
				scopeId: 'node-1',
				startsAt: '2026-12-24T08:00',
				endsAt: '2026-12-24T09:00'
			},
			now
		);
		expect(past.ok).toBe(false);
		expect(past.errors.endsAt).toContain('future');
	});
});
