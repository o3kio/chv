import { getStoredRole, getStoredToken } from '#lib/api/client.ts';
import { deleteVm, mutateVm } from '#lib/bff/vms.ts';
import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
import { vmOperationContext } from '#lib/webui/vm-operation-context.ts';

export type DetailLifecycleAction = 'start' | 'shutdown' | 'restart' | 'poweroff';

/** Read the non-credential role hint; the BFF remains authoritative. */
export function readStoredRoleHint(): string | null {
	return getStoredRole();
}

export async function executeVmLifecycleAction(
	vmId: string,
	vmName: string,
	action: DetailLifecycleAction
): Promise<boolean> {
	const token = getStoredToken() ?? undefined;
	const apiAction = action === 'shutdown' || action === 'poweroff' ? 'stop' : action;
	const isForce = action === 'poweroff';
	try {
		await mutateWithRefresh(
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
		return true;
	} catch {
		// Error already toasted by mutateWithRefresh
		return false;
	}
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
