import type { InstanceTreeItem, VM } from '#lib/api/types.ts';
import { normalizeInstanceStatus } from './instance-actions.ts';

export function vmToTreeItem(vm: VM): InstanceTreeItem {
	return {
		id: vm.id,
		name: vm.name,
		nodeId: vm.node_id ?? '',
		status: normalizeInstanceStatus(vm.actual_state)
	};
}

/**
 * Resolve the context-menu target from the current inventory so status changes
 * from polling are reflected while the menu stays open. The clicked snapshot
 * remains a fallback if the VM disappears from inventory while the menu is open.
 */
export function resolveContextMenuInstance(
	vmId: string | null,
	fallback: InstanceTreeItem | null,
	vms: VM[]
): InstanceTreeItem | null {
	if (!vmId) return null;
	const vm = vms.find((candidate) => candidate.id === vmId);
	if (vm) return vmToTreeItem(vm);
	return fallback?.id === vmId ? fallback : null;
}
