import { deleteVm, mutateVm } from '#lib/bff/vms.ts';
import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
import { vmOperationContext } from '#lib/webui/vm-operation-context.ts';
import { getStoredToken } from '#lib/api/client.ts';
import type { InstanceTreeItem } from '#lib/api/types.ts';

/** Execute a direct lifecycle mutation from the sidebar instance menu. */
export async function executeSidebarLifecycleAction(
	inst: InstanceTreeItem,
	action: 'start' | 'pause' | 'resume' | 'shutdown' | 'restart'
): Promise<boolean> {
	const token = getStoredToken() ?? undefined;
	const apiAction = action === 'shutdown' ? 'stop' : action;
	try {
		await mutateWithRefresh(
			() => mutateVm({ vm_id: inst.id, action: apiAction, force: false }, token),
			{
				patterns: ['vms:'],
				errorMessage: `${action} failed`,
				operation: vmOperationContext(action, { id: inst.id, name: inst.name })
			}
		);
		return true;
	} catch {
		// Error already toasted by mutateWithRefresh
		return false;
	}
}

/** Delete a VM from the sidebar after the typed-name confirmation dialog. */
export async function deleteSidebarInstance(inst: InstanceTreeItem): Promise<boolean> {
	const token = getStoredToken() ?? undefined;
	try {
		await mutateWithRefresh(
			() => deleteVm({ vm_id: inst.id, requested_by: 'webui' }, token),
			{
				patterns: ['vms:'],
				successMessage: `Delete accepted for ${inst.name}`,
				errorMessage: 'Delete failed',
				operation: vmOperationContext('delete', { id: inst.id, name: inst.name })
			}
		);
		return true;
	} catch {
		// Error already toasted by mutateWithRefresh
		return false;
	}
}

/** Force-stop a VM from the sidebar after the hard-stop confirmation dialog. */
export async function powerOffSidebarInstance(inst: InstanceTreeItem): Promise<boolean> {
	const token = getStoredToken() ?? undefined;
	try {
		await mutateWithRefresh(
			() => mutateVm({ vm_id: inst.id, action: 'stop', force: true }, token),
			{
				patterns: ['vms:'],
				errorMessage: 'Power off failed',
				operation: vmOperationContext('poweroff', { id: inst.id, name: inst.name })
			}
		);
		return true;
	} catch {
		// Error already toasted by mutateWithRefresh
		return false;
	}
}
