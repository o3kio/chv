// Disk action payloads and truthful copy for Hardware -> Disks (#1198).
//
// The BFF creates standalone volumes only (`POST /v1/volumes/create`) and
// attaches them separately (`POST /v1/volumes/mutate` with action 'attach').
// Keeping the payload builders here pins both contracts in Vitest, mirroring
// the sibling volume-create / volume-delete helpers.
import type {
	CreateVolumeRequest,
	MutateVolumeRequest,
	VolumeListItem
} from '#lib/bff/types.ts';
import {
	buildCreateVolumePayload,
	validateVolumeCreateInput,
	type VolumeCreateFieldErrors
} from './volume-create.ts';

export const DISK_RESIZE_DISABLED_REASON =
	'Resize requires a detached local raw volume (online resize pending B3)';

export const MISSING_NODE_ERROR =
	'Placement node is required; the instance has no host placement.';

export interface AddDiskInput {
	name: string;
	nodeId: string;
	sizeGib: number;
	storageClass: string;
}

export type AddDiskValidation =
	| { ok: true; payload: CreateVolumeRequest; errors: VolumeCreateFieldErrors }
	| { ok: false; errors: VolumeCreateFieldErrors };

/** Suggest a valid display name for a new disk from the instance identity. */
export function suggestDiskName(vmName: string, vmId: string): string {
	const raw = (vmName.trim() || vmId.trim() || 'instance').replace(/[^A-Za-z0-9._-]+/g, '-');
	const trimmed = raw.replace(/^-+|-+$/g, '') || 'instance';
	const suffix = '-disk';
	const base = trimmed.slice(0, 64 - suffix.length);
	return `${base}${suffix}`;
}

/** Validate and build the create-volume payload; the VM's node fails closed. */
export function validateAddDiskInput(input: AddDiskInput): AddDiskValidation {
	const errors: VolumeCreateFieldErrors = validateVolumeCreateInput({
		name: input.name,
		nodeId: input.nodeId,
		sizeGib: input.sizeGib,
		storageClass: input.storageClass
	});
	if (input.nodeId.trim() === '') {
		errors.nodeId = MISSING_NODE_ERROR;
	}
	if (Object.keys(errors).length > 0) {
		return { ok: false, errors };
	}
	return {
		ok: true,
		errors,
		payload: buildCreateVolumePayload({
			name: input.name,
			nodeId: input.nodeId,
			sizeGib: input.sizeGib,
			storageClass: input.storageClass
		})
	};
}

export function buildAttachVolumePayload(volumeId: string, vmId: string): MutateVolumeRequest {
	return {
		volume_id: volumeId.trim(),
		action: 'attach',
		force: false,
		vm_id: vmId.trim()
	};
}

export function buildDetachVolumePayload(volumeId: string, vmId: string): MutateVolumeRequest {
	return {
		volume_id: volumeId.trim(),
		action: 'detach',
		force: false,
		vm_id: vmId.trim()
	};
}

/** Unattached volumes that share the instance's placement node. */
export function filterUnattachedVolumesForNode(
	items: VolumeListItem[],
	nodeId: string
): VolumeListItem[] {
	const node = nodeId.trim();
	if (!node) return [];
	return items.filter(
		(item) => (item.node_id ?? '').trim() === node && (item.attached_vm_id ?? '').trim() === ''
	);
}

export function formatAttachFailureMessage(
	volumeName: string,
	volumeId: string,
	reason: string
): string {
	return `Volume "${volumeName}" (${volumeId}) was created but not attached: ${reason}`;
}
