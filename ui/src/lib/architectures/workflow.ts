import type {
	Architecture,
	DriftStatus,
	FleetCheckResult,
	PlanResult,
	ValidationResult,
	ValidationStatus
} from '#lib/bff/architectures.ts';
import type { ArchitectureTab } from '#lib/components/architectures/detail/tabs.ts';
import { evaluatePlanApplicability } from './plan-review.ts';

export type WorkflowStepId = 'create' | 'validate' | 'fleet' | 'plan' | 'review' | 'apply' | 'drift';
export type WorkflowStepState = 'complete' | 'current' | 'pending' | 'blocked' | 'attention';
export type WorkflowAction = 'open' | 'validate' | 'fleet' | 'plan';

export interface WorkflowStep {
	id: WorkflowStepId;
	label: string;
	summary: string;
	state: WorkflowStepState;
	tab: ArchitectureTab;
	actionLabel: string;
}

export interface WorkflowNextAction {
	stepId: WorkflowStepId;
	label: string;
	tab: ArchitectureTab;
	action: WorkflowAction;
	href?: string;
}

export interface WorkflowGuidance {
	steps: WorkflowStep[];
	next: WorkflowNextAction;
	summary: string;
	readOnly: boolean;
}

export interface WorkflowInput {
	architecture: Architecture;
	validationResult: ValidationResult | null;
	fleetResult: FleetCheckResult | null;
	planResult: PlanResult | null;
	driftStatus: DriftStatus;
	canvasEnabled?: boolean;
	/** Reactive clock for time-based plan expiry (defaults to Date.now()). */
	nowMs?: number;
}

function effectiveStatus(
	local: ValidationResult | FleetCheckResult | null,
	persisted: Architecture['last_validation_status']
): ValidationStatus | null {
	if (local) return local.status;
	if (persisted === 'passed') return 'valid';
	if (persisted === 'failed') return 'invalid';
	return null;
}

export function deriveWorkflowGuidance(input: WorkflowInput): WorkflowGuidance {
	const { architecture, validationResult, fleetResult, planResult, driftStatus } = input;
	const nowMs = input.nowMs ?? Date.now();
	const archived = architecture.status === 'archived';
	const validation = effectiveStatus(validationResult, architecture.last_validation_status);
	const fleet = effectiveStatus(fleetResult, architecture.last_fleet_check_status);
	const planStatus = planResult?.status ?? null;
	const planApplicability = planResult
		? evaluatePlanApplicability(planResult, architecture.version_number, nowMs, architecture.id)
		: null;
	const planReady = planApplicability?.applicable === true;
	const planBlocked =
		planApplicability?.applicable === false && planApplicability.reason === 'blocked';
	const planUnusable =
		planApplicability?.applicable === false && planApplicability.reason !== 'blocked';
	const planStale =
		planApplicability?.applicable === false && planApplicability.reason === 'stale';
	const planExpired =
		planApplicability?.applicable === false && planApplicability.reason === 'expired';
	const planMismatch =
		planApplicability?.applicable === false && planApplicability.reason === 'mismatch';
	const planExpiryValid = !!planResult && Number.isFinite(Date.parse(planResult.expires_at));
	const applied = architecture.status === 'applied' || architecture.status === 'drifted';
	const applying = architecture.status === 'applying';
	const validationOk =
		validation === 'valid' || validation === 'warning' || (validation === null && applied);
	const fleetOk = fleet === 'valid' || fleet === 'warning' || (fleet === null && applied);

	const steps: WorkflowStep[] = [
		{
			id: 'create',
			label: 'Create / Import',
			summary: 'Topology and desired configuration exist.',
			state: 'complete',
			tab: 'overview',
			actionLabel: 'Open canvas'
		},
		{
			id: 'validate',
			label: 'Validate',
			summary:
				validation === 'invalid'
					? 'Blocking validation findings need correction.'
					: validationOk
						? 'Schema and policy validation passed.'
						: 'Check the topology against schema and policy rules.',
			state:
				validation === 'invalid'
					? 'blocked'
					: validationOk
						? 'complete'
						: 'current',
			tab: 'validation',
			actionLabel: validationResult ? 'Review validation' : 'Run validation'
		},
		{
			id: 'fleet',
			label: 'Fleet check',
			summary:
				fleet === 'invalid'
					? 'Fleet inventory blocks this topology.'
					: fleetOk
						? 'Topology fits the observed fleet snapshot.'
						: 'Check capacity and availability against live inventory.',
			state:
				fleet === 'invalid'
					? 'blocked'
					: fleetOk
						? 'complete'
						: validationOk
							? 'current'
							: 'pending',
			tab: 'fleet',
			actionLabel: fleetResult ? 'Review fleet check' : 'Run fleet check'
		},
		{
			id: 'plan',
			label: 'Plan',
			summary: applying
				? 'Change plan is being applied — follow run progress.'
				: applied
					? 'Applied configuration is recorded in run history.'
					: planBlocked
						? 'Plan is blocked by validation findings.'
						: planMismatch
							? 'Plan belongs to another architecture — generate a new plan.'
							: planExpired
								? planExpiryValid
									? 'Plan expired — generate a fresh plan.'
									: 'Plan expiry is invalid — generate a fresh plan.'
								: planStale
									? 'Plan targets an older architecture version — regenerate.'
									: planUnusable
										? 'Plan is not applicable — generate a new plan.'
										: planReady
											? 'Change plan is available and current.'
											: 'Compute desired changes against inventory.',
			state: applying || applied
				? 'complete'
				: planBlocked
					? 'blocked'
					: planUnusable
						? 'attention'
						: planReady
							? 'complete'
							: validationOk && fleetOk
								? 'current'
								: 'pending',
			tab: 'plan',
			actionLabel: 'Open Plan'
		},
		{
			id: 'review',
			label: 'Review',
			summary: applying
				? 'Reviewed plan is being applied — follow run operations.'
				: applied
					? 'Reviewed plan was applied.'
					: planReady
						? 'Review actions, risk, dependencies, warnings, and expiry.'
						: planBlocked || planUnusable
							? 'Resolve the plan blocker, then review the regenerated plan.'
							: 'Inspect create/update/delete changes before applying.',
			state: applying || applied
				? 'complete'
				: planReady
					? 'current'
					: planBlocked
						? 'blocked'
						: planUnusable
							? 'attention'
							: 'pending',
			tab: 'plan',
			actionLabel: 'Review plan'
		},
		{
			id: 'apply',
			label: 'Apply',
			summary: applying
				? 'Apply run is in progress — follow per-operation state.'
				: applied
					? 'Applied configuration is recorded in run history.'
					: 'Apply the reviewed plan with confirmation.',
			state: applying ? 'current' : applied ? 'complete' : planReady ? 'pending' : 'pending',
			tab: 'plan',
			actionLabel: applying ? 'View run progress' : 'Open Plan'
		},
		{
			id: 'drift',
			label: 'Observe drift',
			summary:
				driftStatus === 'drifted'
					? 'Observed runtime diverges from applied desired configuration.'
					: driftStatus === 'no_drift'
						? 'Observed runtime matches applied desired configuration.'
						: driftStatus === 'check_failed'
							? 'Drift snapshot or computation failed.'
							: 'Compare applied desired configuration with observed runtime.',
			state:
				driftStatus === 'drifted'
					? 'attention'
					: driftStatus === 'no_drift'
						? 'complete'
						: driftStatus === 'check_failed'
							? 'attention'
							: applied || architecture.status === 'drifted'
								? 'current'
								: 'pending',
			tab: 'drift',
			actionLabel: 'Observe drift'
		}
	];

	if (archived) {
		return {
			steps: steps.map((step) => ({ ...step, state: step.state === 'blocked' ? 'blocked' : 'complete' })),
			next: {
				stepId: 'create',
				label: 'Inspect YAML',
				tab: 'yaml',
				action: 'open'
			},
			summary: 'Archived architecture is read-only. Inspect YAML, runs, or clone a starter.',
			readOnly: true
		};
	}

	let next: WorkflowNextAction;
	let summary: string;

	if (applying) {
		next = {
			stepId: 'apply',
			label: 'View run progress',
			tab: 'plan',
			action: 'open',
			href: `/architectures/${architecture.id}/runs`
		};
		summary = 'A run is in progress. Open run history to follow live operation state.';
	} else if (applied) {
		if (driftStatus === 'drifted' || architecture.status === 'drifted') {
			next = { stepId: 'drift', label: 'Review drift', tab: 'drift', action: 'open' };
			summary = 'Observed runtime differs from applied desired configuration. Review safely.';
		} else {
			next = { stepId: 'drift', label: 'Observe drift', tab: 'drift', action: 'open' };
			summary = 'Applied desired state is recorded. Compare it with observed runtime inventory.';
		}
	} else if (validation === 'invalid') {
		next = validationResult
			? { stepId: 'validate', label: 'Fix validation findings', tab: 'validation', action: 'open' }
			: { stepId: 'validate', label: 'Run validation', tab: 'validation', action: 'validate' };
		summary = 'Resolve blocking validation findings before planning or applying.';
	} else if (fleet === 'invalid') {
		next = fleetResult
			? { stepId: 'fleet', label: 'Review fleet findings', tab: 'fleet', action: 'open' }
			: { stepId: 'fleet', label: 'Run fleet check', tab: 'fleet', action: 'fleet' };
		summary = 'Fleet check is blocking deployment — resolve findings before planning.';
	} else if (planBlocked) {
		next = { stepId: 'plan', label: 'Fix validation findings', tab: 'validation', action: 'open' };
		summary = 'Plan was blocked by validation findings; fix and regenerate.';
	} else if (planUnusable) {
		next = { stepId: 'plan', label: 'Generate new plan', tab: 'plan', action: 'plan' };
		summary = planMismatch
			? 'This plan belongs to another architecture. Generate a fresh plan before applying.'
			: planExpired
				? planExpiryValid
					? 'This plan expired. Generate a fresh plan before applying.'
					: 'This plan has an invalid expiry. Generate a fresh plan before applying.'
				: planStale
					? 'A newer architecture version exists. Regenerate the plan before applying.'
					: `Plan status is ${planStatus ?? 'not applicable'}. Generate a fresh plan before applying.`;
	} else if (!validationOk) {
		next = { stepId: 'validate', label: 'Run validation', tab: 'validation', action: 'validate' };
		summary = 'Start by validating the desired topology.';
	} else if (!fleetOk) {
		next = { stepId: 'fleet', label: 'Run fleet check', tab: 'fleet', action: 'fleet' };
		summary = 'Validation passed. Check the topology against live fleet inventory.';
	} else if (planReady) {
		next = { stepId: 'review', label: 'Review and apply plan', tab: 'plan', action: 'open' };
		summary = 'Review actions, warnings, dependencies, and expiry, then apply with confirmation.';
	} else if (!planResult) {
		next = { stepId: 'plan', label: 'Generate plan', tab: 'plan', action: 'plan' };
		summary = 'Validation and fleet checks passed. Generate a plan to review changes.';
	} else {
		// Defensive fallback: never present a non-applicable plan as current.
		next = { stepId: 'plan', label: 'Generate new plan', tab: 'plan', action: 'plan' };
		summary = 'This plan cannot be applied. Generate a fresh plan before applying.';
	}

	return { steps, next, summary, readOnly: false };
}

export interface ResourceNodeLike {
	id: string;
	data: { kind: string; name?: unknown };
}

const RESOURCE_ALIASES: Record<string, string> = {
	instances: 'instance',
	instance: 'instance',
	servers: 'host',
	server: 'host',
	hosts: 'host',
	host: 'host',
	networks: 'network',
	network: 'network',
	datastores: 'datastore',
	datastore: 'datastore',
	images: 'image',
	image: 'image',
	templates: 'template',
	template: 'template',
	users: 'user',
	user: 'user',
	roles: 'role',
	role: 'role'
};

/**
 * Resolve a validator/fleet `resource_ref` (e.g. `instances/app-01` or
 * `instance/web`) to a canvas node without changing the wire contract.
 */
export function findNodeForResourceRef<T extends ResourceNodeLike>(
	nodes: ReadonlyArray<T>,
	resourceRef: string | null | undefined
): T | null {
	if (!resourceRef) return null;
	const trimmed = resourceRef.trim();
	if (!trimmed) return null;
	const slash = trimmed.indexOf('/');
	const rawPrefix = slash >= 0 ? trimmed.slice(0, slash) : '';
	const rawName = slash >= 0 ? trimmed.slice(slash + 1) : trimmed;
	const kind = RESOURCE_ALIASES[rawPrefix.toLowerCase()] ?? rawPrefix.toLowerCase();
	const name = rawName.split('/').filter(Boolean).pop() ?? rawName;
	if (!name) return null;
	if (rawPrefix) {
		const byKindAndName = nodes.find(
			(n) => n.data.kind === kind && typeof n.data.name === 'string' && n.data.name === name
		);
		if (byKindAndName) return byKindAndName;
		// Known/declared resource kinds must never fall through to a
		// same-named node of another kind (e.g. network/web vs instance/web).
		return nodes.find((n) => n.id === `node-${kind}-${name}`) ?? null;
	}
	return (
		nodes.find((n) => typeof n.data.name === 'string' && n.data.name === name) ??
		nodes.find((n) => n.id === `node-${kind}-${name}`) ??
		null
	);
}

const PATH_SECTION_ALIASES: Record<string, string> = {
	instances: 'instance',
	instance: 'instance',
	servers: 'host',
	server: 'host',
	hosts: 'host',
	host: 'host',
	networks: 'network',
	network: 'network',
	datastores: 'datastore',
	datastore: 'datastore',
	images: 'image',
	image: 'image',
	templates: 'template',
	template: 'template',
	users: 'user',
	user: 'user',
	roles: 'role',
	role: 'role'
};

/**
 * Best-effort field-path locator used when a finding has no `resource_ref`.
 * A path only identifies a node when the topology contains a single resource
 * of that kind — we never guess between multiple same-kind nodes.
 */
export function findNodeForFindingPath<T extends ResourceNodeLike>(
	nodes: ReadonlyArray<T>,
	path: string | null | undefined
): T | null {
	if (!path) return null;
	const section = path.trim().split(/[.\[]/)[0]?.toLowerCase() ?? '';
	const kind = PATH_SECTION_ALIASES[section];
	if (!kind) return null;
	const matches = nodes.filter((n) => n.data.kind === kind);
	return matches.length === 1 ? matches[0]! : null;
}
