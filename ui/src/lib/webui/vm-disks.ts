// Disk action payloads and truthful copy for Hardware -> Disks (#1198).
//
// The BFF creates standalone volumes only (`POST /v1/volumes/create`) and
// attaches them separately (`POST /v1/volumes/mutate` with action 'attach').
// Keeping the payload builders here pins both contracts in Vitest, mirroring
// the sibling volume-create / volume-delete helpers.
import type {
	AttachedVolume,
	CreateVolumeRequest,
	DiskQos,
	ListVolumesResponse,
	MutateVolumeRequest,
	OnlineResizeGate,
	PageMeta,
	VolumeListItem
} from '#lib/bff/types.ts';
import {
	buildCreateVolumePayload,
	validateVolumeCreateInput,
	type VolumeCreateFieldErrors
} from './volume-create.ts';
import { formatDiskQos as formatDiskQosValue, type DiskQosFormValues } from './disk-qos.ts';
import type { OperationContext, OperationOutcomePhase } from './operation-outcome.ts';

export const DISK_RESIZE_DISABLED_REASON =
	'Resize is only available for attached local raw data volumes on a stopped instance';

export const DISK_SERIAL_BY_ID_PREFIX = '/dev/disk/by-id/virtio-';

export const DISK_SERIAL_GUEST_NOTE =
	'Disk serials are read-only and derived from the durable volume ID; Linux guests expose /dev/disk/by-id/virtio-<serial> for disks created or hot-added with a serial. Pre-serial configs are not backfilled by stop/start or respawn and require VM recreation/rebuild through the create path (or regenerating the config).';

export type DiskSerialPresentation = {
	serial: string;
	byIdPath: string;
};

/** Read-only serial + guest by-id hint for VM disk surfaces (no mutation). */
export function diskSerialPresentation(
	serial?: string | null
): DiskSerialPresentation | null {
	const value = (serial ?? '').trim();
	if (!value) return null;
	return { serial: value, byIdPath: `${DISK_SERIAL_BY_ID_PREFIX}${value}` };
}

export const GUEST_FILESYSTEM_GROWTH_NOTE =
	'Resizing grows the virtual disk only; expanding the guest filesystem is the operator\'s job.';

export const RESIZE_ACCEPTED_PENDING_NOTE =
	'Resize is accepted; the guest sees the new disk capacity at its next boot. Expanding the guest filesystem remains the operator\'s job.';

// #1203: online resize copy never claims guest-visible capacity from host-side
// growth alone. The device resize must complete before the guest sees it.
export const ONLINE_RESIZE_DEVICE_GROWTH_NOTE =
	'Online resizing grows the virtual disk while the instance is running. The guest does not see the new capacity until the device resize succeeds; the guest may need to rescan the disk, and expanding the guest filesystem remains the operator\'s job.';

export const ONLINE_RESIZE_ACCEPTED_PENDING_NOTE =
	'Online resize is accepted; backing storage may grow before the guest device resize completes. The guest does not see the new capacity until the device resize succeeds, and expanding the guest filesystem remains the operator\'s job.';

export const ONLINE_RESIZE_PARTIAL_NOTE =
	'Online resize is partially complete: backing storage has grown, but the guest device resize is still pending. This is not success; wait for the same task to finish and verify the guest disk before retrying.';

export const ONLINE_RESIZE_PENDING_MARKER_REASON =
	'An online resize is already pending for this disk; wait for that task to finish and inspect partial/device-pending state before retrying.';

const ONLINE_SAFE_ID_PATTERN = /^[A-Za-z0-9._-]+$/;
const ONLINE_SAFE_ID_MAX_LENGTH = 128;

function isSafeOnlineResizeId(value: string): boolean {
	return (
		value.length > 0 &&
		value.length <= ONLINE_SAFE_ID_MAX_LENGTH &&
		ONLINE_SAFE_ID_PATTERN.test(value) &&
		value !== '.' &&
		!value.includes('..')
	);
}

export type AttachedDiskResizeVmState = {
	desiredPowerState?: string | null;
	observedPowerState?: string | null;
	powerState?: string | null;
};

export type AttachedDiskResizeEvaluation = {
	enabled: boolean;
	reason: string;
	currentBytes: number | null;
	expectedGeneration: number | null;
};

function resizePowerState(value: string | null | undefined): string {
	return (value ?? '').trim().toLowerCase();
}

/**
 * Truthful Hardware -> Disks resize gate. Mirrors the Core-managed stopped-attached
 * qualification (local raw standalone data volume, VM desired + observed Stopped)
 * and fails closed when capability evidence is absent. Missing storage_class and
 * image_type follow the server's local/raw defaults for legacy NULL rows.
 */
export function evaluateAttachedDiskResize(
	volume: AttachedVolume,
	vm: AttachedDiskResizeVmState
): AttachedDiskResizeEvaluation {
	const disabled = (reason: string): AttachedDiskResizeEvaluation => ({
		enabled: false,
		reason,
		currentBytes: null,
		expectedGeneration: null
	});
	const desired = resizePowerState(vm.desiredPowerState);
	const observed = resizePowerState(vm.observedPowerState);
	if (desired === '' || observed === '' || observed === 'unknown') {
		return disabled(
			'Attached disk resize requires desired and observed power state Stopped (state is unobserved).'
		);
	}
	if (desired !== 'stopped' || observed !== 'stopped') {
		return disabled(
			'Stop the instance before resizing an attached disk (desired and observed power state must both be Stopped).'
		);
	}
	const rawClass = (volume.storage_class ?? '').trim();
	const normalizedClass = rawClass.toLowerCase();
	const isLocal = ['', 'local', 'local-file', 'localdisk'].includes(normalizedClass);
	if (!isLocal) {
		return disabled(
			`Resize supports only local volumes (storage class is '${rawClass || 'unknown'}').`
		);
	}
	const rawImage = (volume.image_type ?? '').trim();
	if (rawImage !== '' && rawImage !== 'raw') {
		return disabled(
			`Resize supports only raw volumes (image type is '${rawImage || 'unknown'}').`
		);
	}
	const kind = (volume.volume_kind ?? '').trim();
	if (kind !== 'data') {
		return disabled(
			`Resize supports only standalone data volumes (volume kind is '${kind || 'unknown'}').`
		);
	}
	if ((volume.export_ref ?? '').trim() !== '') {
		return disabled('Resize refuses volumes with durable export provenance.');
	}
	if ((volume.owner_id ?? '').trim() === '') {
		return disabled('Resize requires durable volume owner provenance.');
	}
	const currentBytes = volume.capacity_bytes;
	const expectedGeneration = volume.desired_generation;
	if (
		typeof currentBytes !== 'number' ||
		!Number.isSafeInteger(currentBytes) ||
		currentBytes <= 0 ||
		typeof expectedGeneration !== 'number' ||
		!Number.isSafeInteger(expectedGeneration) ||
		expectedGeneration <= 0
	) {
		return disabled(
			'Resize requires an observed positive volume capacity and desired generation.'
		);
	}
	return { enabled: true, reason: '', currentBytes, expectedGeneration };
}

export function buildResizeVolumePayload(
	volumeId: string,
	newBytes: number,
	expectedGeneration: number
): MutateVolumeRequest {
	return {
		volume_id: volumeId.trim(),
		action: 'resize',
		force: false,
		resize_bytes: newBytes,
		expected_generation: expectedGeneration
	};
}

export type AttachedDiskOnlineResizeEvaluation = {
	enabled: boolean;
	reason: string;
	currentBytes: number | null;
	expectedGeneration: number | null;
	attachmentId: string | null;
};

export type OnlineResizeVolumeInput = {
	volume_id: string;
	capacity_bytes?: number;
	desired_generation?: number;
	volume_kind?: string;
	storage_class?: string;
	image_type?: string;
	owner_id?: string;
	export_ref?: string;
	attachment_id?: string | null;
	resize_operation_id?: string | null;
	resize_to_bytes?: number | null;
	online_resize_gate?: OnlineResizeGate | null;
};

/** Whether the server's durable capability evidence allows showing any online control. */
export function onlineResizeAffordanceVisible(volume: OnlineResizeVolumeInput): boolean {
	return volume.online_resize_gate?.capability === true;
}

/**
 * #1203: capability-gated online resize evaluation. It only enables when the
 * BFF gate carries durable advertised capability, explicit core-managed
 * authority, scoped eligibility, strict Running VM state, no pending resize
 * marker, and a resolved durable attachment_id distinct from the volume id.
 * Missing/partial evidence fails closed.
 */
export function evaluateAttachedDiskOnlineResize(
	volume: OnlineResizeVolumeInput
): AttachedDiskOnlineResizeEvaluation {
	const disabled = (reason: string): AttachedDiskOnlineResizeEvaluation => ({
		enabled: false,
		reason,
		currentBytes: null,
		expectedGeneration: null,
		attachmentId: null
	});
	const gate = volume.online_resize_gate;
	if (!gate || gate.capability !== true) {
		return disabled(
			'Online resize is unavailable: the owning node does not durably advertise the online-volume-resize capability.'
		);
	}
	const resizeOperationId = (volume.resize_operation_id ?? '').trim();
	const resizeToBytes = volume.resize_to_bytes;
	if (
		gate.pending_resize === true ||
		resizeOperationId !== '' ||
		(resizeToBytes !== null && resizeToBytes !== undefined)
	) {
		return disabled(ONLINE_RESIZE_PENDING_MARKER_REASON);
	}
	if (
		gate.core_managed_authority !== true ||
		gate.scope_eligible !== true ||
		gate.vm_running !== true ||
		gate.supported !== true
	) {
		return disabled(
			(gate.refusal_reason ?? '').trim() ||
				'Online resize is not eligible for this disk (node authority, capability, VM state, or volume scope is not qualified).'
		);
	}
	const attachmentId = (volume.attachment_id ?? '').trim();
	if (
		!isSafeOnlineResizeId(attachmentId) ||
		attachmentId === volume.volume_id.trim()
	) {
		return disabled(
			'Online resize requires a resolved durable attachment_id distinct from the volume ID.'
		);
	}
	const rawClass = (volume.storage_class ?? '').trim().toLowerCase();
	if (!['', 'local', 'local-file', 'localdisk'].includes(rawClass)) {
		return disabled(
			`Online resize supports only local volumes (storage class is '${volume.storage_class?.trim() || 'unknown'}').`
		);
	}
	const rawImage = (volume.image_type ?? '').trim();
	if (rawImage !== 'raw') {
		return disabled(
			`Online resize supports only raw volumes (image type is '${rawImage || 'unknown'}').`
		);
	}
	const kind = (volume.volume_kind ?? '').trim();
	if (kind !== 'data') {
		return disabled(
			`Online resize supports only standalone data volumes (volume kind is '${kind || 'unknown'}').`
		);
	}
	if ((volume.export_ref ?? '').trim() !== '') {
		return disabled('Online resize refuses volumes with durable export provenance.');
	}
	if (!isSafeOnlineResizeId(volume.owner_id ?? '')) {
		return disabled('Online resize requires durable volume owner provenance.');
	}
	const currentBytes = volume.capacity_bytes;
	const expectedGeneration = volume.desired_generation;
	if (
		typeof currentBytes !== 'number' ||
		!Number.isSafeInteger(currentBytes) ||
		currentBytes <= 0 ||
		typeof expectedGeneration !== 'number' ||
		!Number.isSafeInteger(expectedGeneration) ||
		expectedGeneration <= 0
	) {
		return disabled(
			'Online resize requires an observed positive volume capacity and desired generation.'
		);
	}
	return {
		enabled: true,
		reason: '',
		currentBytes,
		expectedGeneration,
		attachmentId
	};
}

export function buildOnlineResizeVolumePayload(
	volumeId: string,
	newBytes: number,
	expectedGeneration: number,
	attachmentId: string
): MutateVolumeRequest {
	return {
		volume_id: volumeId.trim(),
		action: 'resize',
		force: false,
		resize_bytes: newBytes,
		expected_generation: expectedGeneration,
		online: true,
		attachment_id: attachmentId.trim()
	};
}

export const MISSING_NODE_ERROR =
	'Placement node is required; the instance has no host placement.';

export const ATTACH_ACCEPTED_PENDING_NOTE =
	'Attach is accepted; the guest gains the disk only when the task completes (optimistic desired state may show it immediately).';

export const DETACH_ACCEPTED_PENDING_NOTE =
	'Detach is accepted; the guest loses the disk only when the task completes (optimistic desired state may hide it immediately).';

export const CREATE_DISK_PENDING_NOTE =
	'The disk is created standalone, then attached as a second tracked operation.';

export const CREATE_MISSING_VOLUME_ID_MESSAGE =
	'The volume create was accepted but the response did not include a volume ID — inspect task history and the Volumes list before creating another disk.';

export const DELETE_CREATED_DISK_PENDING_NOTE =
	'Deleting the unattached volume removes its backing store on the node only when the task completes.';

export const VOLUME_LIST_PAGE_SIZE = 200;
export const MAX_VOLUME_LIST_PAGES = 50;
export const VOLUME_LIST_TRUNCATED_ERROR =
	'Volume list is too large to enumerate safely; open the Volumes page or narrow the selection instead.';

export type AddDiskRecoveryMode = 'failed' | 'unknown' | 'success';

export type AddDiskRecovery = {
	volumeId: string;
	name: string;
	message: string;
	mode: AddDiskRecoveryMode;
};

export type AddDiskFooterMode = 'form' | 'outcome' | 'failed' | 'unknown';

export function addDiskFooterMode(
	recoveryMode: AddDiskRecoveryMode | null,
	hasOutcome: boolean,
	outcomeLocked: boolean
): AddDiskFooterMode {
	if (!recoveryMode) return hasOutcome || outcomeLocked ? 'outcome' : 'form';
	if (recoveryMode === 'failed') return 'failed';
	if (recoveryMode === 'unknown') return 'unknown';
	return 'outcome';
}

/**
 * Derive recovery copy/actions from the current operation outcome so button
 * and wording stay truthful after reconciliation or SSE advances the task.
 */
export function resolveAddDiskRecovery(
	recovery: AddDiskRecovery,
	outcomePhase?: OperationOutcomePhase | null
): AddDiskRecovery {
	if (!outcomePhase) return recovery;
	if (outcomePhase === 'terminal-success') {
		return {
			...recovery,
			mode: 'success',
			message: formatAttachSuccessMessage(recovery.name, recovery.volumeId)
		};
	}
	if (outcomePhase === 'terminal-failure') {
		return {
			...recovery,
			mode: 'failed',
			message: formatAttachTerminalFailureMessage(
				recovery.name,
				recovery.volumeId,
				outcomePhase
			)
		};
	}
	if (outcomePhase === 'terminal-cancelled') {
		return {
			...recovery,
			mode: 'unknown',
			message: formatAttachTerminalFailureMessage(
				recovery.name,
				recovery.volumeId,
				outcomePhase
			)
		};
	}
	return {
		...recovery,
		mode: 'unknown',
		message: formatAttachOutcomeUnknownMessage(recovery.name, recovery.volumeId)
	};
}

export function attachDiskRecovery(
	volumeId: string,
	volumeName: string,
	outcomePhase: string
): AddDiskRecovery {
	return {
		volumeId,
		name: volumeName,
		mode: outcomePhase === 'terminal-failure' ? 'failed' : 'unknown',
		message: formatAttachOutcomeMessage(volumeName, volumeId, outcomePhase)
	};
}

export function createDiskOperation(volumeName: string): OperationContext {
	return {
		action: 'CreateVolume',
		actionLabel: 'Create disk',
		targetKind: 'volume',
		targetLabel: volumeName,
		pendingNote: CREATE_DISK_PENDING_NOTE,
		expectOperationReference: true
	};
}

export function attachDiskOperation(
	volumeId: string,
	volumeName: string,
	actionLabel = 'Attach disk'
): OperationContext {
	return {
		action: 'AttachVolume',
		actionLabel,
		targetKind: 'volume',
		targetId: volumeId,
		targetLabel: volumeName,
		pendingNote: ATTACH_ACCEPTED_PENDING_NOTE,
		expectOperationReference: true
	};
}

export function deleteCreatedDiskOperation(
	volumeId: string,
	volumeName: string
): OperationContext {
	return {
		action: 'DeleteVolume',
		actionLabel: 'Delete created disk',
		targetKind: 'volume',
		targetId: volumeId,
		targetLabel: volumeName,
		pendingNote: DELETE_CREATED_DISK_PENDING_NOTE,
		expectOperationReference: true
	};
}

export interface AddDiskInput {
	name: string;
	nodeId: string;
	sizeGib: number;
	storageClass: string;
	qos?: DiskQosFormValues;
}

/** Read-only QoS presentation for attached VM disk rows (#1258). */
export function formatAttachedDiskQos(qos?: DiskQos | null): string {
	return formatDiskQosValue(qos);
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
		storageClass: input.storageClass,
		qos: input.qos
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
			storageClass: input.storageClass,
			qos: input.qos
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

function nonNegativeInt(value: unknown): number | null {
	return typeof value === 'number' && Number.isFinite(value) && value >= 0
		? Math.floor(value)
		: null;
}

function positiveInt(value: unknown): number | null {
	const n = nonNegativeInt(value);
	return n !== null && n > 0 ? n : null;
}

function totalPagesFor(meta: PageMeta | undefined, itemCount: number): number {
	const pageSize = positiveInt(meta?.page_size) ?? VOLUME_LIST_PAGE_SIZE;
	const totalItems = nonNegativeInt(meta?.total_items) ?? itemCount;
	const byItems = totalItems > 0 ? Math.ceil(totalItems / pageSize) : 1;
	const declared = nonNegativeInt(meta?.total_pages) ?? 1;
	return Math.max(1, declared, byItems);
}

/**
 * Enumerate every volume page without silently truncating past page one.
 * The page count is bounded so a runaway/malformed response fails loudly
 * instead of issuing unbounded requests.
 */
export async function collectAllVolumePages(
	fetchPage: (page: number) => Promise<ListVolumesResponse>,
	maxPages = MAX_VOLUME_LIST_PAGES
): Promise<VolumeListItem[]> {
	const items: VolumeListItem[] = [];
	let page = 1;
	let totalPages = 1;
	while (page <= totalPages) {
		if (page > maxPages) throw new Error(VOLUME_LIST_TRUNCATED_ERROR);
		const response = await fetchPage(page);
		const pageItems = Array.isArray(response.items) ? response.items : [];
		items.push(...pageItems);
		totalPages = totalPagesFor(response.page, pageItems.length);
		if (pageItems.length === 0) break;
		page += 1;
	}
	return items;
}

export function diskMutationErrorText(err: unknown, fallback: string): string {
	return err instanceof Error && err.message ? err.message : fallback;
}

export function formatAttachFailureMessage(
	volumeName: string,
	volumeId: string,
	reason: string
): string {
	return `Volume "${volumeName}" (${volumeId}) was created but not attached: ${reason}`;
}

export function formatAttachOutcomeUnknownMessage(volumeName: string, volumeId: string): string {
	return `Volume "${volumeName}" (${volumeId}) was created; attach outcome unknown — reconcile before retrying.`;
}

export function formatAttachSuccessMessage(volumeName: string, volumeId: string): string {
	return `Volume "${volumeName}" (${volumeId}) was created and attached.`;
}

export function formatAttachTerminalFailureMessage(
	volumeName: string,
	volumeId: string,
	phase: string
): string {
	if (phase === 'terminal-cancelled') {
		return `Volume "${volumeName}" (${volumeId}) was created, but the attach task was cancelled — reconcile before retrying.`;
	}
	return `Volume "${volumeName}" (${volumeId}) was created, but the attach task failed — review the cause before retrying.`;
}

export function formatAttachOutcomeMessage(
	volumeName: string,
	volumeId: string,
	phase: string
): string {
	return phase === 'terminal-failure' || phase === 'terminal-cancelled'
		? formatAttachTerminalFailureMessage(volumeName, volumeId, phase)
		: formatAttachOutcomeUnknownMessage(volumeName, volumeId);
}
