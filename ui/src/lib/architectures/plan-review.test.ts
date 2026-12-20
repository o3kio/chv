import { describe, expect, it } from 'vitest';
import {
	evaluatePlanApplicability,
	planDependencySummary,
	planSchemaEvidence,
	reviewPlanChanges
} from './plan-review.ts';
import type { PlanChange, PlanResult } from '#lib/bff/architectures.ts';

function change(overrides: Partial<PlanChange>): PlanChange {
	return {
		action: 'create',
		resource_type: 'instance',
		resource_name: 'web',
		resource_ref: 'instance/web',
		description: 'Create instance web',
		risk: 'low',
		requires_confirmation: false,
		...overrides
	};
}

function plan(overrides: Partial<PlanResult> = {}): PlanResult {
	return {
		plan_id: 'plan-1',
		architecture_id: 'arch-1',
		architecture_version: 1,
		architecture_version_id: 'ver-1',
		status: 'ready_to_apply',
		mode: 'apply',
		summary: { create: 2, update: 0, delete: 0, replace: 0, no_op: 0, warnings: 0 },
		changes: [],
		warnings: [],
		expires_at: new Date(Date.now() + 60_000).toISOString(),
		created_at: new Date().toISOString(),
		...overrides
	};
}

describe('plan review helpers', () => {
	it('numbers changes in server order and derives visible dependencies', () => {
		const reviewed = reviewPlanChanges([
			change({ resource_type: 'network', resource_ref: 'network/lan' }),
			change({ resource_type: 'instance', resource_ref: 'instance/web' }),
			change({
				action: 'delete',
				resource_type: 'instance',
				resource_ref: 'instance/old',
				risk: 'destructive',
				requires_confirmation: true
			})
		]);

		expect(reviewed.map((r) => r.sequence)).toEqual([1, 2, 3]);
		expect(reviewed[1]!.dependsOn).toEqual(['network/lan']);
		expect(reviewed[1]!.dependencyNote).toContain('Depends on network/lan');
		expect(reviewed[2]!.requiresConfirmation).toBe(true);
		expect(reviewed[2]!.dependencyNote).toMatch(/removal/i);
		expect(reviewed[2]!.dependencyNote).not.toMatch(/applied earlier/i);
	});

	it('uses delete-aware dependency wording for destroy plans', () => {
		const reviewed = reviewPlanChanges([
			change({ action: 'delete', resource_type: 'project', resource_ref: 'project/prod' }),
			change({ action: 'delete', resource_type: 'role', resource_ref: 'role/admin' })
		]);
		expect(reviewed[1]!.dependsOn).toEqual(['project/prod']);
		expect(reviewed[1]!.dependencyNote).toMatch(/server orders this removal after project\/prod/i);
		expect(reviewed[1]!.dependencyNote).not.toMatch(/applied earlier/i);
	});

	it('explains missing prerequisites without inventing dependency edges', () => {
		const reviewed = reviewPlanChanges([
			change({ resource_type: 'volume', resource_ref: 'volume/data' })
		]);
		expect(reviewed[0]!.dependsOn).toEqual([]);
		expect(reviewed[0]!.dependencyNote).toMatch(/Requires server, datastore/);
	});

	it('summarises server apply ordering without browser reordering', () => {
		const summary = planDependencySummary([
			change({ resource_type: 'network' }),
			change({ resource_type: 'instance' }),
			change({ resource_type: 'instance', resource_ref: 'instance/db' })
		]);
		expect(summary).toContain('Server apply order');
		expect(summary).toContain('network → instance');
		expect(summary).toMatch(/within the same resource type/i);
		expect(summary).not.toMatch(/deletes last/i);
		expect(summary).toMatch(/never reordered/i);
	});

	it('handles mixed apply plans without claiming deletes are globally last', () => {
		const summary = planDependencySummary(
			[
				change({ action: 'delete', resource_type: 'role', resource_ref: 'role/old' }),
				change({ action: 'create', resource_type: 'network', resource_ref: 'network/lan' }),
				change({ action: 'create', resource_type: 'instance', resource_ref: 'instance/web' })
			],
			'apply'
		);
		expect(summary).toContain('Server apply order');
		expect(summary).toContain('role → network → instance');
		expect(summary).toMatch(/within the same resource type/i);
		expect(summary).not.toMatch(/deletes last/i);
		expect(summary).toMatch(/never reordered/i);
	});

	it('uses destroy mode order copy (removals first within a resource type)', () => {
		const summary = planDependencySummary(
			[
				change({ action: 'delete', resource_type: 'network', resource_ref: 'network/lan' }),
				change({ action: 'delete', resource_type: 'instance', resource_ref: 'instance/web' })
			],
			'destroy'
		);
		expect(summary).toContain('Server destroy order');
		expect(summary).toContain('network → instance');
		expect(summary).toMatch(/removals are listed before/i);
		expect(summary).not.toMatch(/deletes last/i);
		expect(summary).toMatch(/never reordered/i);
	});

	it('reports schema and plan/architecture version evidence', () => {
		const evidence = planSchemaEvidence(plan({ architecture_version: 3 }));
		expect(evidence).toEqual({
			apiVersion: 'chv.kubedo.io/v1alpha1',
			kind: 'CHVArchitecture',
			architectureVersion: 3
		});
	});

	it('rejects blocked, stale, expired and non-ready plans', () => {
		expect(evaluatePlanApplicability(plan({ status: 'failed_validation' }), 1)).toMatchObject({
			applicable: false,
			reason: 'blocked'
		});
		expect(evaluatePlanApplicability(plan({ architecture_version: 1 }), 2)).toMatchObject({
			applicable: false,
			reason: 'stale'
		});
		expect(evaluatePlanApplicability(plan({ status: 'expired' }), 1)).toMatchObject({
			applicable: false,
			reason: 'expired'
		});
		expect(
			evaluatePlanApplicability(plan({ expires_at: new Date(Date.now() - 1000).toISOString() }), 1)
		).toMatchObject({ applicable: false, reason: 'expired' });
		expect(
			evaluatePlanApplicability(plan({ expires_at: 'not-a-timestamp' }), 1)
		).toMatchObject({ applicable: false, reason: 'expired' });
		expect(evaluatePlanApplicability(plan({ status: 'discarded' }), 1)).toMatchObject({
			applicable: false,
			reason: 'status'
		});
		expect(evaluatePlanApplicability(plan({ status: 'draft' }), 1)).toMatchObject({
			applicable: false,
			reason: 'status'
		});
		expect(evaluatePlanApplicability(plan({ status: 'applying' }), 1)).toMatchObject({
			applicable: false,
			reason: 'status'
		});
		expect(evaluatePlanApplicability(plan({ status: 'applied' }), 1)).toMatchObject({
			applicable: false,
			reason: 'status'
		});
		expect(evaluatePlanApplicability(plan(), 1)).toEqual({ applicable: true });
	});

	it('rejects a plan belonging to another architecture when ids are present', () => {
		expect(
			evaluatePlanApplicability(plan({ architecture_id: 'arch-other' }), 1, Date.now(), 'arch-1')
		).toMatchObject({
			applicable: false,
			reason: 'mismatch'
		});
		expect(
			evaluatePlanApplicability(plan({ architecture_id: 'arch-other' }), 1, Date.now(), 'arch-1')
		).toMatchObject({
			message: expect.stringMatching(/another architecture|belongs to architecture/i)
		});
		// Older payloads without an architecture_id remain compatible.
		expect(
			evaluatePlanApplicability(
				plan({ architecture_id: undefined as unknown as string }),
				1,
				Date.now(),
				'arch-1'
			)
		).toEqual({ applicable: true });
		expect(evaluatePlanApplicability(plan({ architecture_id: '' }), 1, Date.now(), 'arch-1')).toEqual({
			applicable: true
		});
	});
});
