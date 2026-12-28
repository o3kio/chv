// ISO media (read-only disk) and boot-order helpers for Hardware (#1213).
//
// Mutations are stopped-VM only, use next-boot desired configuration semantics,
// and never claim live device presence, guest eject, or boot success.
import type {
	AttachedVolume,
	MediaAttachment,
	MediaBootGate
} from '#lib/bff/types.ts';
import type {
	VmBootOrderRequest,
	VmIsoMediaAttachRequest,
	VmIsoMediaDetachRequest
} from '#lib/bff/vms.ts';
import type { OperationContext } from './operation-outcome.ts';

export const ISO_MEDIA_SECTION_TITLE = 'ISO media (read-only disk)';
export const ISO_MEDIA_NEXT_BOOT_NOTE =
	'ISO media is attached as a read-only raw disk for the next boot only; the VM must be stopped. Acceptance does not claim live device presence or boot success.';
export const ISO_MEDIA_DETACH_NOTE =
	'Detach removes ISO media from next-boot configuration only, sends no guest removal signal, and does not delete the host file.';
export const BOOT_ORDER_NEXT_BOOT_LABEL = 'Next boot, firmware-dependent';
export const BOOT_ORDER_NEXT_BOOT_NOTE =
	'Next boot, firmware-dependent: orders existing storage and ISO media attachment ids in generated configuration only. The VM must be stopped and firmware/guest boot selection is not guaranteed.';
export const ISO_MEDIA_ATTACH_PENDING_NOTE =
	'Attach is accepted as next-boot configuration only; no live device presence or boot success is claimed.';
export const ISO_MEDIA_DETACH_PENDING_NOTE =
	'Detach is accepted as next-boot configuration only; it does not delete the host file.';
export const BOOT_ORDER_PENDING_NOTE =
	'Boot order update is accepted as a next-boot firmware-dependent configuration hint only; it does not guarantee that the guest boots from a specific device.';

export const ISO_MEDIA_CAPABILITY_DISABLED_REASON =
	'ISO media (read-only disk) capability is not advertised by the owning node.';
export const BOOT_ORDER_CAPABILITY_DISABLED_REASON =
	'Boot-order ordering capability is not advertised by the owning node.';
export const MEDIA_BOOT_STOPPED_DISABLED_REASON =
	'Stop the instance before changing ISO media (read-only disk) or boot order.';
export const BOOT_ORDER_DIRECT_KERNEL_DISABLED_REASON =
	'Boot order is unavailable for direct-kernel boot; firmware boot is required.';
export const BOOT_ORDER_FIRMWARE_REQUIRED_REASON =
	'Boot order requires firmware boot.';

export const MAX_ISO_MEDIA_PATH_BYTES = 4096;
export const SAFE_ID_MAX_LENGTH = 128;

export interface MediaBootGateView {
	isoMediaEnabled: boolean;
	isoMediaDisabledReason: string | null;
	bootOrderEnabled: boolean;
	bootOrderDisabledReason: string | null;
	stopped: boolean;
	bootMode: string;
}

/** Resolve capability/stopped/boot-mode gating; absent gate fails closed. */
export function resolveMediaBootGate(gate?: MediaBootGate | null): MediaBootGateView {
	const attachCap = gate?.iso_media_attach_capability === true;
	const orderCap = gate?.boot_order_ordering_capability === true;
	const stopped = gate?.stopped === true;
	const bootMode = (gate?.boot_mode ?? '').trim() || 'unknown';
	const directKernel = gate?.direct_kernel_boot === true || bootMode === 'direct_kernel';
	const firmware = gate?.firmware_boot === true && bootMode !== 'direct_kernel';

	const isoMediaDisabledReason = !attachCap
		? ISO_MEDIA_CAPABILITY_DISABLED_REASON
		: !stopped
			? MEDIA_BOOT_STOPPED_DISABLED_REASON
			: null;
	const bootOrderDisabledReason = !orderCap
		? BOOT_ORDER_CAPABILITY_DISABLED_REASON
		: !stopped
			? MEDIA_BOOT_STOPPED_DISABLED_REASON
			: directKernel
				? BOOT_ORDER_DIRECT_KERNEL_DISABLED_REASON
				: !firmware
					? BOOT_ORDER_FIRMWARE_REQUIRED_REASON
					: null;
	return {
		isoMediaEnabled: isoMediaDisabledReason === null,
		isoMediaDisabledReason,
		bootOrderEnabled: bootOrderDisabledReason === null,
		bootOrderDisabledReason,
		stopped,
		bootMode
	};
}

const SAFE_ID_PATTERN = /^[A-Za-z0-9._-]+$/;

function isSafeId(value: string): boolean {
	return (
		value.length > 0 &&
		value.length <= SAFE_ID_MAX_LENGTH &&
		SAFE_ID_PATTERN.test(value) &&
		value !== '.' &&
		!value.includes('..')
	);
}

function validateSafeId(label: string, value: string): string | null {
	if (isSafeId(value)) return null;
	return `${label} must be a safe ASCII identifier (letters, digits, '.', '_', '-'; max 128 characters; no '.', '..', or ':').`;
}

/** Mirror Core/BFF absolute node-local ISO media source path validation. */
export function validateIsoMediaSourcePath(value: string): string | null {
	const path = value.trim();
	if (!path) return 'Source path is required.';
	if (new TextEncoder().encode(path).length > MAX_ISO_MEDIA_PATH_BYTES) {
		return `Source path must be at most ${MAX_ISO_MEDIA_PATH_BYTES} bytes.`;
	}
	if (!path.startsWith('/')) {
		return 'Source path must be an absolute node-local path under the node media root (relative paths and URLs are rejected).';
	}
	if (path.startsWith('//')) return 'Source path must not begin with a double slash.';
	if (path === '/' || path.endsWith('/')) {
		return 'Source path must name a regular file, not a directory.';
	}
	if (path.includes('\\') || path.includes('://')) {
		return 'Source path must be an absolute node-local path without URL or backslash syntax.';
	}
	for (const char of path) {
		const code = char.codePointAt(0) ?? 0;
		if (code === 0 || code < 0x20 || code === 0x7f) {
			return 'Source path must not contain NUL or control characters.';
		}
	}
	for (const component of path.slice(1).split('/')) {
		if (!component || component === '.' || component === '..') {
			return "Source path must not contain empty, '.' or '..' path components.";
		}
	}
	return null;
}

function validateExpectedGeneration(value?: number): string | null {
	if (value === undefined) return null;
	if (!Number.isSafeInteger(value) || value <= 0) {
		return 'Expected generation must be a positive integer.';
	}
	return null;
}

export function mediaSourceName(sourcePath: string): string {
	const trimmed = sourcePath.trim().replace(/\/+$/, '');
	const base = trimmed.slice(trimmed.lastIndexOf('/') + 1);
	return base || trimmed;
}

export type IsoMediaAttachInput = {
	vmId: string;
	sourcePath: string;
	attachmentId?: string;
	expectedGeneration?: number;
	existingAttachmentIds?: Iterable<string>;
};

export type IsoMediaAttachValidation =
	| { ok: true; payload: VmIsoMediaAttachRequest }
	| { ok: false; error: string };

export function buildIsoMediaAttachPayload(
	input: IsoMediaAttachInput
): IsoMediaAttachValidation {
	const vmId = input.vmId.trim();
	if (!vmId) return { ok: false, error: 'Instance id is required.' };
	const vmError = validateSafeId('Instance id', vmId);
	if (vmError) return { ok: false, error: vmError };
	const sourcePath = input.sourcePath.trim();
	const pathError = validateIsoMediaSourcePath(sourcePath);
	if (pathError) return { ok: false, error: pathError };
	const generationError = validateExpectedGeneration(input.expectedGeneration);
	if (generationError) return { ok: false, error: generationError };
	const attachmentId = input.attachmentId?.trim() ?? '';
	const payload: VmIsoMediaAttachRequest = {
		vm_id: vmId,
		source_path: sourcePath,
		read_only: true
	};
	if (attachmentId) {
		const idError = validateSafeId('Attachment id', attachmentId);
		if (idError) return { ok: false, error: idError };
		if (new Set(input.existingAttachmentIds ?? []).has(attachmentId)) {
			return {
				ok: false,
				error: `Attachment id '${attachmentId}' is already used by an attachment on this instance.`
			};
		}
		payload.attachment_id = attachmentId;
	}
	if (input.expectedGeneration !== undefined) {
		payload.expected_generation = input.expectedGeneration;
	}
	return { ok: true, payload };
}

export type IsoMediaDetachValidation =
	| { ok: true; payload: VmIsoMediaDetachRequest }
	| { ok: false; error: string };

export function buildIsoMediaDetachPayload(input: {
	vmId: string;
	attachmentId: string;
	expectedGeneration?: number;
}): IsoMediaDetachValidation {
	const vmId = input.vmId.trim();
	if (!vmId) return { ok: false, error: 'Instance id is required.' };
	const vmError = validateSafeId('Instance id', vmId);
	if (vmError) return { ok: false, error: vmError };
	const attachmentId = input.attachmentId.trim();
	if (!attachmentId) return { ok: false, error: 'Attachment id is required.' };
	const idError = validateSafeId('Attachment id', attachmentId);
	if (idError) return { ok: false, error: idError };
	const generationError = validateExpectedGeneration(input.expectedGeneration);
	if (generationError) return { ok: false, error: generationError };
	const payload: VmIsoMediaDetachRequest = { vm_id: vmId, attachment_id: attachmentId };
	if (input.expectedGeneration !== undefined) {
		payload.expected_generation = input.expectedGeneration;
	}
	return { ok: true, payload };
}

export type BootOrderValidation =
	| { ok: true; payload: VmBootOrderRequest }
	| { ok: false; error: string };

export function buildBootOrderPayload(input: {
	vmId: string;
	orderedAttachmentIds: string[];
	expectedGeneration?: number;
}): BootOrderValidation {
	const vmId = input.vmId.trim();
	if (!vmId) return { ok: false, error: 'Instance id is required.' };
	const vmError = validateSafeId('Instance id', vmId);
	if (vmError) return { ok: false, error: vmError };
	const generationError = validateExpectedGeneration(input.expectedGeneration);
	if (generationError) return { ok: false, error: generationError };
	const seen = new Set<string>();
	const ids: string[] = [];
	for (const raw of input.orderedAttachmentIds) {
		const id = raw.trim();
		if (!id) return { ok: false, error: 'Boot-order attachment ids must not be empty.' };
		const idError = validateSafeId('Boot-order attachment id', id);
		if (idError) return { ok: false, error: idError };
		if (seen.has(id)) {
			return { ok: false, error: `Duplicate boot-order attachment id '${id}'.` };
		}
		seen.add(id);
		ids.push(id);
	}
	const payload: VmBootOrderRequest = { vm_id: vmId, ordered_attachment_ids: ids };
	if (input.expectedGeneration !== undefined) {
		payload.expected_generation = input.expectedGeneration;
	}
	return { ok: true, payload };
}

/** Eligible boot-order candidates: attached storage volume and attached media ids. */
export function bootOrderCandidates(
	volumes: AttachedVolume[] = [],
	media: MediaAttachment[] = []
): string[] {
	const ids = new Set<string>();
	for (const volume of volumes) {
		const id = volume.volume_id?.trim();
		if (id) ids.add(id);
	}
	for (const attachment of media) {
		const id = attachment.attachment_id?.trim();
		if (id && (attachment.desired_status === 'Attached' || !attachment.desired_status)) {
			ids.add(id);
		}
	}
	return [...ids];
}

export function validateBootOrderSelection(
	selected: string[],
	candidates: Iterable<string>
): string | null {
	const eligible = new Set(candidates);
	for (const id of selected) {
		if (!eligible.has(id)) {
			return `Boot order references '${id}', which is not an attached storage or ISO media attachment.`;
		}
	}
	return null;
}

function vmLabel(vmName: string, vmId: string): string {
	return vmName.trim() || vmId;
}

export function attachIsoMediaOperation(
	vmId: string,
	vmName: string,
	attachmentLabel: string
): OperationContext {
	return {
		action: 'AttachIsoMedia',
		actionLabel: 'Attach ISO media',
		targetKind: 'vm',
		targetId: vmId,
		targetLabel: `${vmLabel(vmName, vmId)} / ${attachmentLabel}`,
		pendingNote: ISO_MEDIA_ATTACH_PENDING_NOTE,
		expectOperationReference: true
	};
}

export function detachIsoMediaOperation(
	vmId: string,
	vmName: string,
	attachmentId: string
): OperationContext {
	return {
		action: 'DetachIsoMedia',
		actionLabel: 'Detach ISO media',
		targetKind: 'vm',
		targetId: vmId,
		targetLabel: `${vmLabel(vmName, vmId)} / ${attachmentId}`,
		pendingNote: ISO_MEDIA_DETACH_PENDING_NOTE,
		expectOperationReference: true
	};
}

export function bootOrderOperation(vmId: string, vmName: string): OperationContext {
	return {
		action: 'UpdateBootOrder',
		actionLabel: 'Update boot order',
		targetKind: 'vm',
		targetId: vmId,
		targetLabel: vmLabel(vmName, vmId),
		pendingNote: BOOT_ORDER_PENDING_NOTE,
		expectOperationReference: true
	};
}
