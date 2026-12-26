import { describe, expect, it } from 'vitest';

import {
	buildMaintenanceHosts,
	buildMaintenanceRehomeView,
	buildMaintenanceView,
	formatMaintenanceTimestamp,
	maintenanceEntryBlockReasons,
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

describe('maintenance re-home status view model', () => {
	it('maps persisted plan, entry, refusal, proof, and truncation fields truthfully', () => {
		const view = buildMaintenanceRehomeView({
			node_id: 'node-1',
			summary: {
				unresolved_plan: true,
				unresolved_plan_id: 'plan-1',
				unresolved_plan_state: 'Blocked',
				blocks_maintenance_entry: true,
				plan_count: 3,
				returned_plan_count: 1,
				blocked_entry_count: 1,
				needs_attention_entry_count: 0,
				in_flight_entry_count: 1,
				non_terminal_migration_count: 1
			},
			limit: 1,
			truncated: true,
			plans: [
				{
					plan_id: 'plan-1',
					node_id: 'node-1',
					target_node_id: 'node-2',
					state: 'Blocked',
					allow_workload_stop: false,
					requested_by: 'u-ops',
					requested_at: '2026-12-26T10:00:00Z',
					reason: 'kernel upgrade',
					operation_id: 'op-1',
					refusal_code: 'MIGRATION_DEST_CAPACITY',
					refusal_reason: 'destination lacks memory headroom',
					error_message: null,
					generation: 2,
					node_empty_proof: {
						present: false,
						observed_at_ms: null,
						recorded_at: null,
						fresh_until_ms: null,
						evidence: null,
						evidence_truncated: false
					},
					cancel_requested_at: null,
					cancel_requested_by: null,
					cancel_reason: null,
					cancelled_at: null,
					cancelled_by: null,
					resolved_at: null,
					resolved_by: null,
					resolution_reason: null,
					resumed_at: null,
					resumed_by: null,
					resume_reason: null,
					updated_by: 'u-ops',
					created_at: '2026-12-26T10:00:00Z',
					updated_at: '2026-12-26T10:01:00Z',
					completed_at: null,
					entry_count: 2,
					returned_entry_count: 1,
					entries_truncated: true,
					entries: [
						{
							plan_id: 'plan-1',
							vm_id: 'vm-1',
							state: 'Blocked',
							destination_node_id: null,
							migration_id: null,
							operation_id: null,
							placement_generation: null,
							source_expected_vm_version: null,
							destination_expected_vm_version: null,
							handoff_epoch: null,
							preflight_report: { present: true, report: { eligible: false }, truncated: false },
							refusal_code: 'MIGRATION_CPU_INCOMPATIBLE',
							refusal_reason: 'cpu_baseline mismatch',
							error_message: null,
							requested_by: 'u-ops',
							updated_by: 'u-ops',
							resolved_at: null,
							resolved_by: null,
							resolution_reason: null,
							cancelled_at: null,
							cancelled_by: null,
							cancel_reason: null,
							started_at: '2026-12-26T10:00:10Z',
							completed_at: null,
							created_at: '2026-12-26T10:00:00Z',
							updated_at: '2026-12-26T10:00:10Z',
							generation: 1
						}
					]
				}
			]
		});

		expect(view.summary).toMatchObject({
			unresolvedPlan: true,
			unresolvedPlanId: 'plan-1',
			unresolvedPlanState: 'Blocked',
			blocksMaintenanceEntry: true,
			planCount: 3,
			blockedEntryCount: 1,
			inFlightEntryCount: 1,
			nonTerminalMigrationCount: 1
		});
		expect(view.truncated).toBe(true);
		expect(view.limit).toBe(1);
		expect(view.plans).toHaveLength(1);
		expect(view.plans[0]).toMatchObject({
			planId: 'plan-1',
			state: 'Blocked',
			targetNodeId: 'node-2',
			reason: 'kernel upgrade',
			requestedBy: 'u-ops',
			operationId: 'op-1',
			refusalCode: 'MIGRATION_DEST_CAPACITY',
			refusalReason: 'destination lacks memory headroom',
			nodeEmptyProofPresent: false,
			nodeEmptyProofRecordedAt: '—',
			entryCount: 2,
			entriesTruncated: true
		});
		expect(view.plans[0].entries[0]).toMatchObject({
			vmId: 'vm-1',
			state: 'Blocked',
			destinationNodeId: null,
			migrationId: null,
			refusalCode: 'MIGRATION_CPU_INCOMPATIBLE',
			refusalReason: 'cpu_baseline mismatch',
			preflightReportPresent: true,
			preflightTruncated: false
		});
	});

	it('maps node-empty proof evidence truncation without fabricating evidence', () => {
		const view = buildMaintenanceRehomeView({
			node_id: 'node-1',
			summary: {
				unresolved_plan: false,
				unresolved_plan_id: null,
				unresolved_plan_state: null,
				blocks_maintenance_entry: false,
				plan_count: 1,
				returned_plan_count: 1,
				blocked_entry_count: 0,
				needs_attention_entry_count: 0,
				in_flight_entry_count: 0,
				non_terminal_migration_count: 0
			},
			limit: 20,
			truncated: false,
			plans: [
				{
					plan_id: 'plan-completed',
					node_id: 'node-1',
					target_node_id: null,
					state: 'Completed',
					allow_workload_stop: false,
					requested_by: 'u-ops',
					requested_at: '2026-12-26T10:00:00Z',
					reason: 'kernel upgrade',
					operation_id: 'op-1',
					refusal_code: null,
					refusal_reason: null,
					error_message: null,
					generation: 2,
					node_empty_proof: {
						present: true,
						observed_at_ms: 1798279200000,
						recorded_at: '2026-12-26T10:05:00Z',
						fresh_until_ms: 1798282800000,
						evidence: { available: false, reason: 'evidence_not_valid_json' },
						evidence_truncated: true
					},
					cancel_requested_at: null,
					cancel_requested_by: null,
					cancel_reason: null,
					cancelled_at: null,
					cancelled_by: null,
					resolved_at: null,
					resolved_by: null,
					resolution_reason: null,
					resumed_at: null,
					resumed_by: null,
					resume_reason: null,
					updated_by: 'u-ops',
					created_at: '2026-12-26T10:00:00Z',
					updated_at: '2026-12-26T10:05:00Z',
					completed_at: '2026-12-26T10:05:00Z',
					entry_count: 0,
					returned_entry_count: 0,
					entries_truncated: false,
					entries: []
				}
			]
		});
		expect(view.plans[0].nodeEmptyProofPresent).toBe(true);
		expect(view.plans[0].nodeEmptyProofRecordedAt).not.toBe('—');
		expect(view.plans[0].nodeEmptyProofFreshUntil).not.toBe('—');
		expect(view.plans[0].nodeEmptyProofEvidenceTruncated).toBe(true);
	});

	it('maps an empty summary without inventing plans or blocked flags', () => {
		const view = buildMaintenanceRehomeView({
			node_id: 'node-1',
			summary: {
				unresolved_plan: false,
				unresolved_plan_id: null,
				unresolved_plan_state: null,
				blocks_maintenance_entry: false,
				plan_count: 0,
				returned_plan_count: 0,
				blocked_entry_count: 0,
				needs_attention_entry_count: 0,
				in_flight_entry_count: 0,
				non_terminal_migration_count: 0
			},
			limit: 20,
			truncated: false,
			plans: []
		});
		expect(view.summary.unresolvedPlan).toBe(false);
		expect(view.summary.blocksMaintenanceEntry).toBe(false);
		expect(view.plans).toEqual([]);
	});
});

describe('maintenance re-home block reasons', () => {
	it('names only the persisted summary fields that block entry', () => {
		const base = {
			unresolvedPlan: false,
			unresolvedPlanId: null,
			unresolvedPlanState: null,
			blocksMaintenanceEntry: true,
			planCount: 0,
			returnedPlanCount: 0,
			blockedEntryCount: 0,
			needsAttentionEntryCount: 1,
			inFlightEntryCount: 0,
			nonTerminalMigrationCount: 0
		};
		expect(maintenanceEntryBlockReasons(base)).toEqual(['plan entries needing attention (1)']);
		expect(
			maintenanceEntryBlockReasons({
				...base,
				needsAttentionEntryCount: 0,
				inFlightEntryCount: 2,
				nonTerminalMigrationCount: 1
			})
		).toEqual(['in-flight plan entries (2)', 'non-terminal migrations (1)']);
		expect(
			maintenanceEntryBlockReasons({
				...base,
				unresolvedPlan: true,
				unresolvedPlanId: 'plan-1',
				unresolvedPlanState: 'Blocked'
			})
		).toEqual([
			'unresolved plan (plan-1 · Blocked)',
			'plan entries needing attention (1)'
		]);
		expect(
			maintenanceEntryBlockReasons({ ...base, blocksMaintenanceEntry: false })
		).toEqual([]);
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
