import { describe, expect, it } from 'vitest';
import {
	deriveWorkflowGuidance,
	findNodeForFindingPath,
	findNodeForResourceRef
} from './workflow.ts';
import type {
	Architecture,
	FleetCheckResult,
	PlanResult,
	ValidationResult
} from '#lib/bff/architectures.ts';

const BASE_ARCH: Architecture = {
	id: 'arch-1',
	name: 'test',
	display_name: null,
	description: null,
	environment: 'development',
	status: 'draft',
	owner_user_id: null,
	last_validation_status: null,
	last_fleet_check_status: null,
	version_number: 1,
	created_at: '2026-01-01T00:00:00Z',
	updated_at: '2026-01-01T00:00:00Z',
	archived_at: null
};

const VALID: ValidationResult = {
	status: 'valid',
	summary: { errors: 0, warnings: 0, info: 0 },
	findings: []
};

const FLEET_VALID: FleetCheckResult = {
	status: 'valid',
	inventory_snapshot_id: 'snap-1',
	checked_at: '2026-01-01T00:00:00Z',
	findings: []
};

function makePlan(overrides: Partial<PlanResult> = {}): PlanResult {
	return {
		plan_id: 'plan-1',
		architecture_id: 'arch-1',
		architecture_version: 1,
		architecture_version_id: 'ver-1',
		status: 'ready_to_apply',
		mode: 'apply',
		summary: { create: 1, update: 0, delete: 0, replace: 0, no_op: 0, warnings: 0 },
		changes: [
			{
				action: 'create',
				resource_type: 'instance',
				resource_name: 'web',
				resource_ref: 'instance/web',
				description: 'Create instance web',
				risk: 'low',
				requires_confirmation: false
			}
		],
		warnings: [],
		expires_at: new Date(Date.now() + 15 * 60 * 1000).toISOString(),
		created_at: new Date().toISOString(),
		...overrides
	};
}

function derive(overrides: Partial<Parameters<typeof deriveWorkflowGuidance>[0]> = {}) {
	return deriveWorkflowGuidance({
		architecture: BASE_ARCH,
		validationResult: null,
		fleetResult: null,
		planResult: null,
		driftStatus: 'unknown',
		...overrides
	});
}

describe('deriveWorkflowGuidance', () => {
	it('exposes the full lifecycle sequence in state-aware order', () => {
		const guidance = derive();
		expect(guidance.steps.map((s) => s.id)).toEqual([
			'create',
			'validate',
			'fleet',
			'plan',
			'review',
			'apply',
			'drift'
		]);
		expect(guidance.steps[0]!.state).toBe('complete');
		expect(guidance.steps[1]!.state).toBe('current');
		expect(guidance.next).toMatchObject({
			stepId: 'validate',
			action: 'validate',
			tab: 'validation'
		});
	});

	it('moves to fleet check after validation passes', () => {
		const guidance = derive({ validationResult: VALID });
		expect(guidance.next).toMatchObject({ stepId: 'fleet', action: 'fleet', tab: 'fleet' });
		expect(guidance.steps.find((s) => s.id === 'validate')?.state).toBe('complete');
		expect(guidance.steps.find((s) => s.id === 'fleet')?.state).toBe('current');
	});

	it('moves to plan generation after validation + fleet check pass', () => {
		const guidance = derive({ validationResult: VALID, fleetResult: FLEET_VALID });
		expect(guidance.next).toMatchObject({ stepId: 'plan', action: 'plan', tab: 'plan' });
	});

	it('asks for plan review when a current plan is ready', () => {
		const guidance = derive({
			validationResult: VALID,
			fleetResult: FLEET_VALID,
			planResult: makePlan()
		});
		expect(guidance.next).toMatchObject({ stepId: 'review', action: 'open', tab: 'plan' });
		expect(guidance.steps.find((s) => s.id === 'review')?.state).toBe('current');
	});

	it('blocks on validation findings before planning', () => {
		const guidance = derive({
			validationResult: {
				status: 'invalid',
				summary: { errors: 1, warnings: 0, info: 0 },
				findings: [
					{
						severity: 'error',
						code: 'INVALID_CIDR',
						message: 'bad cidr',
						path: 'networks[0].cidr',
						resource_ref: 'networks/lan',
						blocking: true,
						suggestion: null
					}
				]
			}
		});
		expect(guidance.next).toMatchObject({ stepId: 'validate', action: 'open' });
		expect(guidance.steps.find((s) => s.id === 'validate')?.state).toBe('blocked');
	});

	it('surfaces expired, stale and failed plans with a regenerate action', () => {
		const expired = derive({
			validationResult: VALID,
			fleetResult: FLEET_VALID,
			planResult: makePlan({ status: 'expired' })
		});
		expect(expired.next).toMatchObject({ stepId: 'plan', action: 'plan', label: 'Generate new plan' });
		expect(expired.summary).toMatch(/expired/i);

		const stale = derive({
			architecture: { ...BASE_ARCH, version_number: 2 },
			validationResult: VALID,
			fleetResult: FLEET_VALID,
			planResult: makePlan({ architecture_version: 1 })
		});
		expect(stale.next).toMatchObject({ action: 'plan' });
		expect(stale.summary).toMatch(/newer architecture version/i);

		const failed = derive({
			validationResult: VALID,
			fleetResult: FLEET_VALID,
			planResult: makePlan({
				status: 'failed_validation',
				changes: [],
				warnings: ['IMAGE_NOT_FOUND']
			})
		});
		expect(failed.next).toMatchObject({ stepId: 'plan', action: 'open', tab: 'validation' });
		expect(failed.steps.find((s) => s.id === 'plan')?.state).toBe('blocked');
	});

	it('moves to drift guidance after apply and distinguishes drifted state', () => {
		const applied = derive({
			architecture: { ...BASE_ARCH, status: 'applied' },
			validationResult: VALID,
			fleetResult: FLEET_VALID
		});
		expect(applied.next).toMatchObject({ stepId: 'drift', tab: 'drift' });
		expect(applied.summary).toMatch(/observed runtime/i);

		const drifted = derive({
			architecture: { ...BASE_ARCH, status: 'applied' },
			driftStatus: 'drifted'
		});
		expect(drifted.next).toMatchObject({ stepId: 'drift', label: 'Review drift' });
		expect(drifted.steps.find((s) => s.id === 'drift')?.state).toBe('attention');
	});

	it('marks archived architectures read-only', () => {
		const guidance = derive({ architecture: { ...BASE_ARCH, status: 'archived' } });
		expect(guidance.readOnly).toBe(true);
		expect(guidance.next).toMatchObject({ tab: 'yaml', action: 'open' });
		expect(guidance.summary).toMatch(/archived .* read-only/i);
	});
});

describe('node matchers', () => {
	const nodes = [
		{ id: 'node-host-hv-01', data: { kind: 'host', name: 'hv-01' } },
		{ id: 'node-instance-web', data: { kind: 'instance', name: 'web' } },
		{ id: 'node-instance-db', data: { kind: 'instance', name: 'db' } }
	];

	it('resolves validator resource refs to canvas nodes', () => {
		expect(findNodeForResourceRef(nodes, 'instances/web')?.id).toBe('node-instance-web');
		expect(findNodeForResourceRef(nodes, 'instance/db')?.id).toBe('node-instance-db');
		expect(findNodeForResourceRef(nodes, 'unknown/missing')).toBeNull();
	});

	it('resolves field paths only when the kind is unambiguous', () => {
		expect(findNodeForFindingPath(nodes, 'hosts[0].cpu_cores')?.id).toBe('node-host-hv-01');
		expect(findNodeForFindingPath(nodes, 'instances[0].memory_mb')).toBeNull();
	});
});
