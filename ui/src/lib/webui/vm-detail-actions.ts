import { getStoredRole, getStoredToken } from '#lib/api/client.ts';
import { deleteVm, mutateVm } from '#lib/bff/vms.ts';
import {
	isMutationOutcomeError,
	mutateWithRefresh,
	type MutationOutcomePhase
} from '#lib/stores/mutation.svelte.ts';
import { vmOperationContext } from '#lib/webui/vm-operation-context.ts';
import { normalizeMutationResponse } from '#lib/webui/operation-outcome.ts';

export type DetailLifecycleAction =
	| 'start'
	| 'pause'
	| 'resume'
	| 'shutdown'
	| 'restart'
	| 'poweroff';

/** Read the non-credential role hint; the BFF remains authoritative. */
export function readStoredRoleHint(): string | null {
	return getStoredRole();
}

export interface VmLifecycleActionResult {
	ok: boolean;
	taskId: string | null;
	outcomePhase: MutationOutcomePhase | null;
	outcomeKey?: string | null;
}

export async function executeVmLifecycleActionDetailed(
	vmId: string,
	vmName: string,
	action: DetailLifecycleAction
): Promise<VmLifecycleActionResult> {
	const token = getStoredToken() ?? undefined;
	const apiAction = action === 'shutdown' || action === 'poweroff' ? 'stop' : action;
	const isForce = action === 'poweroff';
	try {
		const result = await mutateWithRefresh(
			() => mutateVm({ vm_id: vmId, action: apiAction, force: isForce }, token),
			{
				patterns: ['vms:'],
				detailId: vmId,
				delayMs: 2000,
				successMessage: `Instance ${action} accepted`,
				errorMessage: action === 'poweroff' ? 'Power off failed' : 'Instance action failed',
				operation: vmOperationContext(action, { id: vmId, name: vmName })
			}
		);
		const normalized = normalizeMutationResponse(result);
		const taskId = normalized.operation?.operationId ?? null;
		return { ok: true, taskId, outcomePhase: null };
	} catch (err) {
		// Error already toasted by mutateWithRefresh
		if (isMutationOutcomeError(err)) {
			return {
				ok: false,
				taskId: err.operationId ?? null,
				outcomePhase: err.outcomePhase,
				outcomeKey: err.outcomeKey ?? null
			};
		}
		return { ok: false, taskId: null, outcomePhase: null, outcomeKey: null };
	}
}

export async function executeVmLifecycleAction(
	vmId: string,
	vmName: string,
	action: DetailLifecycleAction
): Promise<boolean> {
	return (await executeVmLifecycleActionDetailed(vmId, vmName, action)).ok;
}

export interface PendingLifecycleRunner {
	runPendingAction(
		action: string,
		execute: () => Promise<VmLifecycleActionResult>
	): Promise<boolean>;
}

/**
 * Console restart uses the same audited VMM-level restart mutation as the
 * detail header action, retaining the task/outcome details for the console
 * notice while the refresh controller tracks observed state transitions.
 */
export async function executeConsoleRestart(
	runner: PendingLifecycleRunner,
	vmId: string,
	vmName: string
): Promise<VmLifecycleActionResult> {
	let result: VmLifecycleActionResult = {
		ok: false,
		taskId: null,
		outcomePhase: null,
		outcomeKey: null
	};
	await runner.runPendingAction('restart', async () => {
		result = await executeVmLifecycleActionDetailed(vmId, vmName, 'restart');
		return result;
	});
	return result;
}

export async function deleteVmFromDetail(vmId: string, vmName: string): Promise<boolean> {
	const token = getStoredToken() ?? undefined;
	try {
		await mutateWithRefresh(
			() => deleteVm({ vm_id: vmId, requested_by: 'webui' }, token),
			{
				patterns: ['vms:'],
				detailId: vmId,
				delayMs: 2000,
				successMessage: `Instance ${vmId} delete accepted`,
				errorMessage: 'Delete failed',
				operation: vmOperationContext('delete', { id: vmId, name: vmName })
			}
		);
		return true;
	} catch {
		// Error already toasted by mutateWithRefresh
		return false;
	}
}

/** Fresh safe operation id for one NMI diagnostic invocation. */
export function generateNmiOperationId(): string {
	const cryptoApi = globalThis.crypto as Crypto | undefined;
	const suffix =
		cryptoApi && typeof cryptoApi.randomUUID === 'function'
			? cryptoApi.randomUUID()
			: `${Date.now()}-${Math.random().toString(36).slice(2)}`;
	return `nmi-${suffix}`;
}

/** NMI is journal-only; never claim the guest rebooted, recovered, or survived. */
export async function injectNmiFromDetail(vmId: string, vmName: string): Promise<boolean> {
	const token = getStoredToken() ?? undefined;
	const operation_id = generateNmiOperationId();
	try {
		await mutateWithRefresh(
			() => mutateVm({ vm_id: vmId, action: 'nmi', force: false, operation_id }, token),
			{
				patterns: ['vms:'],
				detailId: vmId,
				successMessage: `NMI injection into instance ${vmId} accepted`,
				errorMessage: 'NMI injection failed',
				operation: vmOperationContext('nmi', { id: vmId, name: vmName })
			}
		);
		return true;
	} catch {
		// Error already toasted by mutateWithRefresh
		return false;
	}
}

/** Migration is always stop-the-world (pause_first=true); live is never sent. */
export async function migrateVmFromDetail(
	vmId: string,
	vmName: string,
	targetNodeId: string
): Promise<boolean> {
	const token = getStoredToken() ?? undefined;
	try {
		await mutateWithRefresh(
			() =>
				mutateVm(
					{
						vm_id: vmId,
						action: 'migrate',
						force: false,
						target_node_id: targetNodeId,
						pause_first: true
					},
					token
				),
			{
				patterns: ['vms:'],
				detailId: vmId,
				successMessage: `Migration of instance ${vmId} accepted`,
				errorMessage: 'Migration failed',
				operation: vmOperationContext('migrate', { id: vmId, name: vmName })
			}
		);
		return true;
	} catch {
		// Error already toasted by mutateWithRefresh
		return false;
	}
}
