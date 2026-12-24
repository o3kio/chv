/**
 * Bounded-concurrency bulk instance action controller (#1129, #1211).
 *
 * Each eligible target gets at most one deliberate request per attempt through
 * the existing mutateWithRefresh + per-resource BFF contract (mutateVm for
 * start/shutdown/migrate, deleteVm for delete, createSnapshot for snapshot).
 * Stopping submissions prevents queued work from being sent; it never cancels
 * accepted work. Migration always sends the explicit selected target with
 * pause_first=true and never falls back to another host.
 */
import { getStoredToken } from '#lib/api/client.ts';
import { createSnapshot } from '#lib/bff/snapshots.ts';
import { deleteVm, mutateVm } from '#lib/bff/vms.ts';
import { isMutationOutcomeError, mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
import { formatRejectedMessage, normalizeMutationResponse } from '#lib/webui/operation-outcome.ts';
import {
	BULK_VM_CONCURRENCY,
	bulkActionMeta,
	bulkVmOperationContext,
	normalizeBulkSnapshotName,
	validateBulkSnapshotName,
	type BulkVmAction,
	type BulkVmTargetPhase,
	type BulkVmTargetResult,
	type VmBulkPreflight,
	type VmBulkPreflightItem
} from './vm-bulk-actions.ts';

export interface BulkVmRunInfo {
	action: BulkVmAction;
	selectedCount: number;
	skipped: VmBulkPreflightItem[];
	startedAt: number;
	stopped: boolean;
	retryCount: number;
	/** Explicit target host captured for a migrate run (reused on retry). */
	targetNodeId?: string;
	/** Shared explicit name captured for a snapshot run (reused on retry). */
	snapshotName?: string;
}

export interface BulkVmStartOptions {
	targetNodeId?: string;
	snapshotName?: string;
}

function errorCodeOf(err: unknown): string | null {
	if (err && typeof err === 'object' && 'code' in err) {
		const code = (err as { code?: unknown }).code;
		if (typeof code === 'string' && code.trim()) return code;
	}
	return null;
}

function errorMessageOf(err: unknown): string {
	if (err instanceof Error && err.message) return err.message;
	if (typeof err === 'string' && err.trim()) return err;
	return 'Request failed';
}

export class VmBulkController {
	results = $state<BulkVmTargetResult[]>([]);
	run = $state<BulkVmRunInfo | null>(null);
	private generation = 0;

	get hasQueued(): boolean {
		return this.results.some((result) => result.phase === 'queued');
	}

	get queuedCount(): number {
		return this.results.filter((result) => result.phase === 'queued').length;
	}

	get isSubmitting(): boolean {
		return this.results.some(
			(result) => result.phase === 'queued' || result.phase === 'submitting'
		);
	}

	get submittingCount(): number {
		return this.results.filter((result) => result.phase === 'submitting').length;
	}

	private isCurrent(generation: number, epoch: number): boolean {
		return this.generation === generation && operationOutcomes.epoch === epoch;
	}

	private resetIfStale(generation: number, epoch: number): void {
		if (this.generation !== generation) return;
		if (operationOutcomes.epoch !== epoch) this.resetSession();
	}

	private patch(
		vmId: string,
		action: BulkVmAction,
		patch: Partial<BulkVmTargetResult>
	): void {
		const updatedAt = Date.now();
		this.results = this.results.map((result) =>
			result.vmId === vmId && result.action === action
				? { ...result, ...patch, updatedAt }
				: result
		);
	}

	start(
		action: BulkVmAction,
		preflight: VmBulkPreflight,
		options: BulkVmStartOptions = {}
	): boolean {
		if (this.isSubmitting) return false;
		if (preflight.action !== action) return false;
		const meta = bulkActionMeta(action);
		let targetNodeId: string | undefined;
		let snapshotName: string | undefined;
		if (action === 'migrate') {
			targetNodeId = options.targetNodeId?.trim();
			if (!targetNodeId) return false;
		}
		if (action === 'snapshot') {
			if (validateBulkSnapshotName(options.snapshotName)) return false;
			snapshotName = normalizeBulkSnapshotName(options.snapshotName ?? '');
		}
		const seen = new Set<string>();
		const targets = preflight.eligible.filter((item) => {
			if (!item.eligible || item.action !== action || seen.has(item.vmId)) return false;
			seen.add(item.vmId);
			return true;
		});
		if (targets.length === 0) return false;

		const generation = ++this.generation;
		const epoch = operationOutcomes.epoch;
		const now = Date.now();
		this.run = {
			action,
			selectedCount: preflight.selectedCount,
			skipped: preflight.skipped.map((item) => ({ ...item })),
			startedAt: now,
			stopped: false,
			retryCount: 0,
			...(targetNodeId ? { targetNodeId } : {}),
			...(snapshotName ? { snapshotName } : {})
		};
		this.results = targets.map((item) => ({
			vmId: item.vmId,
			name: item.name,
			action,
			apiAction: item.apiAction,
			phase: 'queued' as const,
			operationId: null,
			outcomeKey: null,
			message: `Queued for ${meta.actionLabel}…`,
			errorCode: null,
			errorMessage: null,
			attempt: 1,
			updatedAt: now
		}));
		this.launchWorkers(generation, epoch);
		return true;
	}

	retryRejected(eligibleItems: VmBulkPreflightItem[]): boolean {
		if (!this.run || this.isSubmitting) return false;
		const action = this.run.action;
		if (action === 'migrate' && !this.run.targetNodeId) return false;
		if (action === 'snapshot' && !this.run.snapshotName) return false;
		const allowed = new Map(
			eligibleItems
				.filter((item) => item.eligible && item.action === action)
				.map((item) => [item.vmId, item])
		);
		const candidates = this.results.filter(
			(result) =>
				result.action === action &&
				result.phase === 'rejected' &&
				!result.operationId &&
				allowed.has(result.vmId)
		);
		if (candidates.length === 0) return false;

		const ids = new Set(candidates.map((result) => result.vmId));
		const generation = ++this.generation;
		const epoch = operationOutcomes.epoch;
		const now = Date.now();
		this.run = { ...this.run, stopped: false, retryCount: this.run.retryCount + 1 };
		this.results = this.results.map((result) => {
			if (result.action !== action || !ids.has(result.vmId)) return result;
			const item = allowed.get(result.vmId);
			return {
				...result,
				name: item?.name || result.name,
				phase: 'queued',
				operationId: null,
				outcomeKey: null,
				message: 'Queued for retry…',
				errorCode: null,
				errorMessage: null,
				attempt: result.attempt + 1,
				updatedAt: now
			};
		});
		this.launchWorkers(generation, epoch);
		return true;
	}

	/**
	 * Stop sending queued submissions. Requests already in flight (and tasks
	 * already accepted) continue unchanged.
	 */
	stopSubmissions(): boolean {
		if (!this.run || !this.hasQueued) return false;
		const now = Date.now();
		this.run = { ...this.run, stopped: true };
		this.results = this.results.map((result) =>
			result.phase === 'queued'
				? {
						...result,
						phase: 'not-submitted' as const,
						message:
							'Not submitted — submissions were stopped. No request was sent for this instance. Accepted work continues and is not cancelled.',
						updatedAt: now
					}
				: result
		);
		return true;
	}

	dismiss(): boolean {
		if (this.isSubmitting) return false;
		this.generation += 1;
		this.results = [];
		this.run = null;
		return true;
	}

	resetSession(): void {
		this.generation += 1;
		this.results = [];
		this.run = null;
	}

	private launchWorkers(generation: number, epoch: number): void {
		const queued = this.results.filter((result) => result.phase === 'queued').length;
		const workers = Math.min(BULK_VM_CONCURRENCY, queued);
		for (let i = 0; i < workers; i += 1) {
			void this.worker(generation, epoch);
		}
	}

	private async worker(generation: number, epoch: number): Promise<void> {
		while (true) {
			if (!this.isCurrent(generation, epoch)) {
				this.resetIfStale(generation, epoch);
				return;
			}
			const next = this.results.find((result) => result.phase === 'queued');
			if (!next) return;
			const meta = bulkActionMeta(next.action);
			this.patch(next.vmId, next.action, {
				phase: 'submitting',
				message: `Submitting ${meta.actionLabel} for ${next.name} (${next.vmId})…`
			});
			await this.submitOne(next, generation, epoch);
		}
	}

	private async submitOne(
		target: BulkVmTargetResult,
		generation: number,
		epoch: number
	): Promise<void> {
		const meta = bulkActionMeta(target.action);
		if (target.action === 'migrate' && !this.run?.targetNodeId) {
			this.recordFailure(target, new Error('Migration requires an explicit target host'));
			return;
		}
		if (target.action === 'snapshot' && !this.run?.snapshotName) {
			this.recordFailure(target, new Error('Snapshot name is required'));
			return;
		}
		const token = getStoredToken() ?? undefined;
		const operation = bulkVmOperationContext(target.action, {
			id: target.vmId,
			name: target.name
		});
		let raw: unknown;
		try {
			raw = await mutateWithRefresh(
				() => {
					if (target.action === 'delete') {
						return deleteVm({ vm_id: target.vmId, requested_by: 'webui' }, token);
					}
					if (target.action === 'migrate') {
						return mutateVm(
							{
								vm_id: target.vmId,
								action: 'migrate',
								force: false,
								target_node_id: this.run?.targetNodeId,
								pause_first: true
							},
							token
						);
					}
					if (target.action === 'snapshot') {
						return createSnapshot(
							{ vm_id: target.vmId, name: this.run?.snapshotName ?? '' },
							token
						);
					}
					return mutateVm(
						{ vm_id: target.vmId, action: target.apiAction, force: false },
						token
					);
				},
				{
					patterns: ['vms:'],
					detailId: target.vmId,
					operation
				}
			);
		} catch (err) {
			if (!this.isCurrent(generation, epoch)) {
				this.resetIfStale(generation, epoch);
				return;
			}
			this.recordFailure(target, err);
			return;
		}
		if (!this.isCurrent(generation, epoch)) {
			this.resetIfStale(generation, epoch);
			return;
		}
		const normalized = normalizeMutationResponse(raw, {
			...operation,
			expectOperationReference: true
		});
		const operationId = normalized.operation?.operationId ?? null;
		const targetLabel = `${target.name} (${target.vmId})`;
		this.patch(target.vmId, target.action, {
			phase: 'accepted',
			operationId,
			outcomeKey: null,
			message: operationId
				? `${meta.actionLabel} accepted for ${targetLabel} — task ${operationId} is pending.`
				: `${meta.actionLabel} accepted for ${targetLabel}.`,
			errorCode: normalized.errorCode ?? null,
			errorMessage: normalized.errorMessage ?? null
		});
	}

	private recordFailure(target: BulkVmTargetResult, err: unknown): void {
		const meta = bulkActionMeta(target.action);
		if (isMutationOutcomeError(err)) {
			const phase = err.outcomePhase as BulkVmTargetPhase;
			const entry =
				(err.outcomeKey ? operationOutcomes.byKey(err.outcomeKey) : undefined) ??
				(err.operationId ? operationOutcomes.byOperationId(err.operationId) : undefined);
			this.patch(target.vmId, target.action, {
				phase,
				operationId: err.operationId ?? entry?.operationId ?? null,
				outcomeKey: err.outcomeKey ?? null,
				message:
					err.message ||
					entry?.message ||
					`${meta.actionLabel} failed for ${target.name} (${target.vmId}).`,
				errorCode: err.code ?? entry?.errorCode ?? null,
				errorMessage: entry?.errorMessage ?? null
			});
			return;
		}
		const errorCode = errorCodeOf(err);
		const errorMessage = errorMessageOf(err);
		const message = formatRejectedMessage(
			bulkVmOperationContext(target.action, { id: target.vmId, name: target.name }),
			{ errorCode, errorMessage }
		);
		this.patch(target.vmId, target.action, {
			phase: 'rejected',
			operationId: null,
			outcomeKey: null,
			message,
			errorCode,
			errorMessage
		});
	}
}
