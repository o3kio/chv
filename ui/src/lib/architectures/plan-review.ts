import type { PlanChange, PlanMode, PlanResult } from '#lib/bff/architectures.ts';
import type { SchemaEvidence } from './finding-diagnosis.ts';

export interface ReviewedPlanChange {
	change: PlanChange;
	/** 1-based deterministic apply sequence from the server-ordered wire list. */
	sequence: number;
	/** Resource refs from earlier changes this change depends on. */
	dependsOn: string[];
	/** Human-readable dependency note (never invents hidden graph edges). */
	dependencyNote: string;
	requiresConfirmation: boolean;
}

const TYPE_ALIASES: Record<string, string> = {
	instances: 'instance',
	servers: 'server',
	hosts: 'server',
	networks: 'network',
	datastores: 'datastore',
	images: 'image',
	templates: 'template',
	users: 'user',
	roles: 'role',
	volumes: 'volume',
	projects: 'project',
	ssh_keys: 'ssh_key',
	instance_users: 'instance_user',
	backup_targets: 'backup_target',
	backup_policies: 'backup_policy'
};

const PREREQUISITES: Record<string, string[]> = {
	role: ['project'],
	user: ['role', 'ssh_key', 'project'],
	server: ['project'],
	datastore: ['server'],
	network: ['server'],
	volume: ['server', 'datastore'],
	image: ['datastore'],
	template: ['image', 'datastore'],
	instance: ['template', 'image', 'network', 'datastore', 'server'],
	instance_user: ['instance', 'user'],
	backup_policy: ['backup_target']
};

function normalizeType(resourceType: string): string {
	const key = resourceType.trim().toLowerCase();
	return TYPE_ALIASES[key] ?? key;
}

export function reviewPlanChanges(changes: ReadonlyArray<PlanChange>): ReviewedPlanChange[] {
	const seen: PlanChange[] = [];
	return changes.map((change, index) => {
		const type = normalizeType(change.resource_type);
		const prereqs = PREREQUISITES[type] ?? [];
		const dependsOn = seen
			.filter((prior) => prereqs.includes(normalizeType(prior.resource_type)))
			.map((prior) => prior.resource_ref);
		const isRemoval = change.action === 'delete';
		const dependencyNote = isRemoval
			? dependsOn.length
				? `Server orders this removal after ${dependsOn.join(', ')} in the displayed sequence`
				: prereqs.length
					? `Removal in the server sequence; no earlier ${prereqs.join(', ')} change in this plan`
					: 'No prerequisite dependency in this plan'
			: dependsOn.length
				? `Depends on ${dependsOn.join(', ')} (applied earlier in sequence)`
				: prereqs.length
					? `Requires ${prereqs.join(', ')} (no earlier change in this plan)`
					: 'No prerequisite dependency in this plan';
		seen.push(change);
		return {
			change,
			sequence: index + 1,
			dependsOn,
			dependencyNote,
			requiresConfirmation: change.requires_confirmation || change.risk === 'destructive'
		};
	});
}

export function planDependencySummary(
	changes: ReadonlyArray<PlanChange>,
	mode: PlanMode = 'apply'
): string {
	if (changes.length === 0) return 'No changes to order.';
	const orderedTypes: string[] = [];
	for (const change of changes) {
		const type = change.resource_type;
		if (!orderedTypes.includes(type)) orderedTypes.push(type);
	}
	const sequence = orderedTypes.join(' → ');
	if (mode === 'destroy') {
		return `Server destroy order (${sequence}): removals are listed before replacements, updates, and creates within each resource type; dependencies are never reordered in the browser.`;
	}
	return `Server apply order (${sequence}): resource types follow server priority, and deletes are listed after creates, updates, and replacements within the same resource type; dependencies are never reordered in the browser.`;
}

export function planSchemaEvidence(
	planResult: PlanResult,
	apiVersion = 'chv.kubedo.io/v1alpha1',
	kind = 'CHVArchitecture'
): SchemaEvidence {
	return {
		apiVersion,
		kind,
		architectureVersion: planResult.architecture_version
	};
}

export type PlanApplicability =
	| { applicable: true }
	| {
			applicable: false;
			reason: 'blocked' | 'expired' | 'stale' | 'status' | 'destructive' | 'mismatch';
			message: string;
	  };

export function evaluatePlanApplicability(
	planResult: PlanResult,
	architectureVersion: number,
	nowMs: number = Date.now(),
	architectureId?: string | null
): PlanApplicability {
	const planArchitectureId =
		typeof planResult.architecture_id === 'string' ? planResult.architecture_id.trim() : '';
	const currentArchitectureId =
		typeof architectureId === 'string' ? architectureId.trim() : '';
	if (
		planArchitectureId &&
		currentArchitectureId &&
		planArchitectureId !== currentArchitectureId
	) {
		return {
			applicable: false,
			reason: 'mismatch',
			message: `Plan belongs to architecture ${planArchitectureId}, not ${currentArchitectureId}. Generate a new plan for this architecture.`
		};
	}
	if (planResult.status === 'failed_validation') {
		return {
			applicable: false,
			reason: 'blocked',
			message: 'Plan blocked by validation findings — resolve them and regenerate.'
		};
	}
	if (planResult.architecture_version !== architectureVersion) {
		return {
			applicable: false,
			reason: 'stale',
			message: `Plan targets architecture v${planResult.architecture_version}, but the architecture is now v${architectureVersion}. Regenerate before applying.`
		};
	}
	const expiresMs = new Date(planResult.expires_at).getTime();
	if (
		planResult.status === 'expired' ||
		!Number.isFinite(expiresMs) ||
		expiresMs <= nowMs
	) {
		return {
			applicable: false,
			reason: 'expired',
			message: Number.isFinite(expiresMs)
				? 'Plan expired — generate a new plan before applying.'
				: 'Plan has an invalid expiry — generate a new plan before applying.'
		};
	}
	if (
		planResult.status !== 'ready_to_apply' &&
		planResult.status !== 'requires_confirmation'
	) {
		return {
			applicable: false,
			reason: 'status',
			message: `Plan status is ${planResult.status}; generate a new plan before applying.`
		};
	}
	return { applicable: true };
}
