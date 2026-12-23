// Network attachment helpers, payload builders and truthful copy for
// Hardware -> Network (#1201 step 1). Mutations are stopped-VM only and use
// one attach/detach/replace request each (replace is never detach + attach).
import type { AttachedNic } from '#lib/bff/types.ts';
import type {
	VmNicAttachRequest,
	VmNicDetachRequest,
	VmNicReplaceRequest
} from '#lib/bff/vms.ts';
import type { OperationContext } from './operation-outcome.ts';

export const NETWORK_ATTACHMENT_DISABLED_REASON =
	'stop the VM to change network attachments';

export const NETWORK_ACTION_PENDING_NOTE =
	'Network changes apply to the stopped instance config and its nwd port; the task reports completion.';

export const NETWORK_ATTACH_ACTION_PENDING_NOTE =
	'Attach is accepted; the NIC is added to the stopped instance config and its nwd port is created when the task completes.';

export const NETWORK_DETACH_ACTION_PENDING_NOTE =
	'Remove is accepted; the NIC is removed from the stopped instance config and its nwd port is deleted when the task completes.';

export const NETWORK_REPLACE_ACTION_PENDING_NOTE =
	'Change network is accepted as one atomic replace operation when the task completes.';

// Exact stopped-VM admission vocabulary shared with the control plane and
// BFF power-state precedence. State matching is case-sensitive after
// trimming; authority runtime_status Failed/Pending fails closed before any
// explicit observed power, and explicit empty/`unknown` observed power is
// treated as absent so runtime_status remains the fallback.
const DESIRED_STOPPED_STATES = new Set(['Stopped', 'Created']);
const OBSERVED_STOPPED_STATES = new Set(['Stopped', 'Created', 'Shutdown']);
const AUTHORITY_STATES = new Set(['Failed', 'Pending']);

export interface NetworkEditabilityInput {
	desired_power_state?: string | null;
	runtime_status?: string | null;
	explicit_observed_power_state?: string | null;
}

export interface NetworkEditability {
	enabled: boolean;
	reason: string | null;
}

function trimmedState(value: string | null | undefined): string | null {
	if (typeof value !== 'string') return null;
	const trimmed = value.trim();
	return trimmed.length > 0 ? trimmed : null;
}

/** CP desired-state predicate: exact trimmed `Stopped` or `Created`. */
export function isDesiredPowerStateStoppedForNetworkAttachment(
	desiredPowerState: string | null | undefined
): boolean {
	const state = trimmedState(desiredPowerState);
	return state !== null && DESIRED_STOPPED_STATES.has(state);
}

/**
 * Shared observed-state predicate: authority runtime_status trimmed to
 * `Failed` or `Pending` always fails closed; otherwise explicit observed power
 * (trimmed; empty or case-insensitive `unknown` is absent) overrides
 * runtime_status. Admitted observed states are exact trimmed `Stopped`,
 * `Created`, or `Shutdown`.
 */
export function isObservedPowerStateStoppedForNetworkAttachment(
	explicitObservedPowerState: string | null | undefined,
	runtimeStatus: string | null | undefined
): boolean {
	const runtime = trimmedState(runtimeStatus);
	if (runtime !== null && AUTHORITY_STATES.has(runtime)) return false;
	const explicitRaw = trimmedState(explicitObservedPowerState);
	const explicit =
		explicitRaw !== null && explicitRaw.toLowerCase() !== 'unknown' ? explicitRaw : null;
	const observed = explicit ?? runtime;
	return observed !== null && OBSERVED_STOPPED_STATES.has(observed);
}

/** Mirror CP/BFF stopped-state admission: stopped desired AND stopped observed. */
export function networkAttachmentEditability(
	summary: NetworkEditabilityInput
): NetworkEditability {
	const enabled =
		isDesiredPowerStateStoppedForNetworkAttachment(summary.desired_power_state) &&
		isObservedPowerStateStoppedForNetworkAttachment(
			summary.explicit_observed_power_state,
			summary.runtime_status
		);
	return enabled
		? { enabled: true, reason: null }
		: { enabled: false, reason: NETWORK_ATTACHMENT_DISABLED_REASON };
}

export interface NetworkOption {
	network_id: string;
	name: string;
}

export interface NetworkListLike {
	network_id?: unknown;
	name?: unknown;
	display_name?: unknown;
}

/** Normalize the BFF network list into sorted picker options. */
export function normalizeNetworkOptions(items: unknown[]): NetworkOption[] {
	const options: NetworkOption[] = [];
	for (const raw of items) {
		if (!raw || typeof raw !== 'object') continue;
		const item = raw as NetworkListLike;
		const networkId = typeof item.network_id === 'string' ? item.network_id.trim() : '';
		if (!networkId) continue;
		const rawName =
			typeof item.name === 'string' && item.name.trim()
				? item.name.trim()
				: typeof item.display_name === 'string' && item.display_name.trim()
					? item.display_name.trim()
					: networkId;
		options.push({ network_id: networkId, name: rawName });
	}
	return options.sort((a, b) => a.name.localeCompare(b.name));
}

export const OPTIONAL_MAC_PLACEHOLDER = 'Optional, e.g. 02:00:00:00:00:01';

const MAC_PATTERN = /^[0-9a-fA-F]{2}(?::[0-9a-fA-F]{2}){5}$/;

export interface NetworkAttachmentInput {
	vmId: string;
	networkId: string;
	macAddress: string;
	attachmentId?: string;
}

export const SAFE_ID_MAX_LENGTH = 128;
export const MAX_DERIVED_ATTACHMENT_SUFFIX = 10_000;

function fnv1a64Hex(input: string): string {
	let hash = 0xcbf29ce484222325n;
	for (const byte of new TextEncoder().encode(input)) {
		hash ^= BigInt(byte);
		hash = (hash * 0x100000001b3n) & 0xffffffffffffffffn;
	}
	return hash.toString(16).padStart(16, '0');
}

/**
 * Deterministically derive the bounded safe-id candidate for a suffix (`null`
 * is `{vmId}-{networkId}`, a number is `-{suffix}`). Identical to
 * `chv_common::derived_attachment_id_candidate`: full legacy ids are preserved
 * while they fit 128 chars; longer bases use a safe truncated prefix plus a
 * 16-hex FNV-1a hash so the result is deterministic, <=128 chars, and distinct
 * per suffix.
 */
export function derivedAttachmentIdCandidate(
	vmId: string,
	networkId: string,
	suffix: number | null = null
): string {
	const base = `${vmId.trim()}-${networkId.trim()}`;
	const suffixText = suffix === null ? '' : `-${suffix}`;
	const full = `${base}${suffixText}`;
	if (validateSafeIdValue(full)) return full;
	const marker = suffix === null ? 'base' : String(suffix);
	const hash = fnv1a64Hex(`${base}\x1f${marker}`);
	const tail = `-${hash}${suffixText}`;
	const budget = SAFE_ID_MAX_LENGTH - tail.length;
	const prefix = [...base]
		.filter((ch) => /[A-Za-z0-9._-]/.test(ch))
		.slice(0, Math.max(0, budget))
		.join('');
	return `${prefix}${tail}`;
}

/**
 * Deterministically choose a unique attachment id for the next NIC: the first
 * NIC on a network keeps the legacy `{vmId}-{networkId}` id, later NICs use
 * `{base}-2`, `{base}-3`, ... while the id is already present. Reusing the
 * same existing-id set yields the same candidate, so a retry before creation
 * is stable. Candidate generation is bounded by
 * `MAX_DERIVED_ATTACHMENT_SUFFIX` and always produces a canonical safe id;
 * on exhaustion the caller must supply an explicit attachment id.
 */
export function nextAttachmentId(
	vmId: string,
	networkId: string,
	existingAttachmentIds: Iterable<string> = []
): string {
	const used = new Set(existingAttachmentIds);
	const first = derivedAttachmentIdCandidate(vmId, networkId);
	if (!used.has(first)) return first;
	for (let suffix = 2; suffix <= MAX_DERIVED_ATTACHMENT_SUFFIX; suffix += 1) {
		const candidate = derivedAttachmentIdCandidate(vmId, networkId, suffix);
		if (!used.has(candidate)) return candidate;
	}
	throw new Error(
		`Could not derive an unused attachment id within ${MAX_DERIVED_ATTACHMENT_SUFFIX + 1} deterministic candidates; supply an explicit NIC id.`
	);
}

const SAFE_ID_PATTERN = /^[A-Za-z0-9._-]+$/;

/** Mirror chv_common::validate_safe_id exactly (canonical shared contract). */
function validateSafeIdValue(value: string): boolean {
	return (
		value.length > 0 &&
		value.length <= SAFE_ID_MAX_LENGTH &&
		SAFE_ID_PATTERN.test(value) &&
		value !== '.' &&
		!value.includes('..')
	);
}

function validateSafeId(label: string, value: string): string | null {
	if (!validateSafeIdValue(value)) {
		return `${label} must be a safe ASCII identifier (letters, digits, '.', '_', '-'; max 128 characters; no '.', '..', or ':').`;
	}
	return null;
}

export function validateMacAddress(value: string): { ok: true; mac?: string } | { ok: false; error: string } {
	const trimmed = value.trim();
	if (!trimmed) return { ok: true };
	if (!MAC_PATTERN.test(trimmed)) {
		return {
			ok: false,
			error: 'Enter a colon-separated MAC address such as 02:00:00:00:00:01, or leave it blank.'
		};
	}
	return { ok: true, mac: trimmed.toLowerCase() };
}

export type AttachNicValidation =
	| { ok: true; payload: VmNicAttachRequest }
	| { ok: false; error: string };

export function buildAttachNicPayload(input: NetworkAttachmentInput): AttachNicValidation {
	const vmId = input.vmId.trim();
	const networkId = input.networkId.trim();
	if (!vmId) return { ok: false, error: 'Instance id is required.' };
	const vmError = validateSafeId('Instance id', vmId);
	if (vmError) return { ok: false, error: vmError };
	if (!networkId) return { ok: false, error: 'Select a network.' };
	const networkError = validateSafeId('Network id', networkId);
	if (networkError) return { ok: false, error: networkError };
	const mac = validateMacAddress(input.macAddress);
	if (!mac.ok) return mac;
	const payload: VmNicAttachRequest = { vm_id: vmId, network_id: networkId };
	const attachmentId = input.attachmentId?.trim();
	if (attachmentId) {
		const attachmentError = validateSafeId('NIC id', attachmentId);
		if (attachmentError) return { ok: false, error: attachmentError };
		payload.attachment_id = attachmentId;
	}
	if (mac.mac) payload.mac_address = mac.mac;
	return { ok: true, payload };
}

export type ReplaceNicValidation =
	| { ok: true; payload: VmNicReplaceRequest }
	| { ok: false; error: string };

export function buildReplaceNicPayload(
	input: NetworkAttachmentInput & { attachmentId: string }
): ReplaceNicValidation {
	const vmId = input.vmId.trim();
	const attachmentId = input.attachmentId.trim();
	const networkId = input.networkId.trim();
	if (!vmId) return { ok: false, error: 'Instance id is required.' };
	const vmError = validateSafeId('Instance id', vmId);
	if (vmError) return { ok: false, error: vmError };
	if (!attachmentId) return { ok: false, error: 'NIC id is required.' };
	const attachmentError = validateSafeId('NIC id', attachmentId);
	if (attachmentError) return { ok: false, error: attachmentError };
	if (!networkId) return { ok: false, error: 'Select a network.' };
	const networkError = validateSafeId('Network id', networkId);
	if (networkError) return { ok: false, error: networkError };
	const mac = validateMacAddress(input.macAddress);
	if (!mac.ok) return mac;
	const payload: VmNicReplaceRequest = {
		vm_id: vmId,
		attachment_id: attachmentId,
		network_id: networkId
	};
	if (mac.mac) payload.mac_address = mac.mac;
	return { ok: true, payload };
}

export function buildDetachNicPayload(vmId: string, attachmentId: string): VmNicDetachRequest {
	return { vm_id: vmId.trim(), attachment_id: attachmentId.trim() };
}

export function nicDisplayName(nic: AttachedNic): string {
	return nic.network_name?.trim() || nic.network_id?.trim() || nic.nic_id;
}

export function attachNicOperation(vmId: string, vmName: string, networkName: string): OperationContext {
	const label = vmName.trim() || vmId;
	return {
		action: 'AttachNetwork',
		actionLabel: 'Add NIC',
		targetKind: 'vm',
		targetId: vmId,
		targetLabel: `${label} / ${networkName}`,
		pendingNote: NETWORK_ATTACH_ACTION_PENDING_NOTE,
		expectOperationReference: true
	};
}

export function detachNicOperation(
	vmId: string,
	vmName: string,
	attachmentId: string,
	networkName: string
): OperationContext {
	const label = vmName.trim() || vmId;
	return {
		action: 'DetachNetwork',
		actionLabel: 'Remove NIC',
		targetKind: 'vm',
		targetId: vmId,
		targetLabel: `${label} / ${networkName || attachmentId}`,
		pendingNote: NETWORK_DETACH_ACTION_PENDING_NOTE,
		expectOperationReference: true
	};
}

export function replaceNicOperation(
	vmId: string,
	vmName: string,
	attachmentId: string,
	networkName: string
): OperationContext {
	const label = vmName.trim() || vmId;
	return {
		action: 'ReplaceNetworkAttachment',
		actionLabel: 'Change network',
		targetKind: 'vm',
		targetId: vmId,
		targetLabel: `${label} / ${attachmentId}`,
		pendingNote: NETWORK_REPLACE_ACTION_PENDING_NOTE,
		expectOperationReference: true
	};
}
