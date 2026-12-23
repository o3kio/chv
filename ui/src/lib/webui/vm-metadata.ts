// Client-side validation and payload construction for #1202 VM metadata.
//
// The BFF and Core remain authoritative. These helpers mirror the bounded
// Core validation rules closely enough to reject obviously invalid input
// before the request, while server rejections are still surfaced inline.
import type { UpdateVmMetadataRequest } from '#lib/bff/types.ts';

export const MAX_VM_DISPLAY_NAME_CHARS = 64;
export const MAX_VM_DESCRIPTION_CHARS = 1024;
export const MAX_VM_LABELS = 32;
export const MAX_VM_LABEL_KEY_CHARS = 64;
export const MAX_VM_LABEL_VALUE_CHARS = 256;

export interface VmLabelRow {
	key: string;
	value: string;
}

export interface VmMetadataSnapshot {
	description?: string | null;
	labels?: Record<string, string> | null;
}

export interface VmMetadataDraft {
	description: string;
	labels: VmLabelRow[];
}

export function validateVmDisplayName(value: string): string | null {
	if (value.length === 0 || [...value].length > MAX_VM_DISPLAY_NAME_CHARS) {
		return `Display name must be 1..=${MAX_VM_DISPLAY_NAME_CHARS} characters.`;
	}
	if (!/^[A-Za-z0-9 ._-]+$/.test(value)) {
		return 'Display name may only contain letters, digits, spaces, dots, underscores and hyphens.';
	}
	return null;
}

export function validateVmDescription(value: string): string | null {
	if ([...value].length > MAX_VM_DESCRIPTION_CHARS) {
		return `Description must be at most ${MAX_VM_DESCRIPTION_CHARS} characters.`;
	}
	for (const char of value) {
		const code = char.codePointAt(0) ?? 0;
		if (code < 0x20 || (code >= 0x7f && code <= 0x9f)) {
			return 'Description must not contain control characters or newlines.';
		}
	}
	return null;
}

export function labelRowsFromLabels(labels?: Record<string, string> | null): VmLabelRow[] {
	return Object.entries(labels ?? {})
		.sort(([a], [b]) => a.localeCompare(b))
		.map(([key, value]) => ({ key, value }));
}

export function labelsFromRows(
	rows: VmLabelRow[]
): { ok: true; labels: Record<string, string> } | { ok: false; error: string } {
	const labels: Record<string, string> = {};
	for (const row of rows) {
		if (row.key === '' && row.value === '') continue;
		const key = row.key;
		if (key.length === 0 || [...key].length > MAX_VM_LABEL_KEY_CHARS) {
			return {
				ok: false,
				error: `Label key must be 1..=${MAX_VM_LABEL_KEY_CHARS} characters.`
			};
		}
		if (!/^[A-Za-z0-9][A-Za-z0-9._/-]*$/.test(key)) {
			return {
				ok: false,
				error: `Label key "${key}" must start with a letter or digit and contain only letters, digits, dots, underscores, hyphens or slashes.`
			};
		}
		if (Object.prototype.hasOwnProperty.call(labels, key)) {
			return { ok: false, error: `Label key "${key}" is duplicated.` };
		}
		if ([...row.value].length > MAX_VM_LABEL_VALUE_CHARS) {
			return {
				ok: false,
				error: `Label value for "${key}" must be at most ${MAX_VM_LABEL_VALUE_CHARS} characters.`
			};
		}
		if (!/^[\x20-\x7e]*$/.test(row.value)) {
			return {
				ok: false,
				error: `Label value for "${key}" must contain only printable ASCII characters.`
			};
		}
		labels[key] = row.value;
		if (Object.keys(labels).length > MAX_VM_LABELS) {
			return { ok: false, error: `At most ${MAX_VM_LABELS} labels are allowed.` };
		}
	}
	return { ok: true, labels };
}

export function formatVmLabels(labels?: Record<string, string> | null): string {
	return Object.entries(labels ?? {})
		.sort(([a], [b]) => a.localeCompare(b))
		.map(([key, value]) => `${key}=${value}`)
		.join(', ');
}

export function createVmMetadataDraft(snapshot: VmMetadataSnapshot): VmMetadataDraft {
	return {
		description: snapshot.description ?? '',
		labels: labelRowsFromLabels(snapshot.labels)
	};
}

export function validPositiveGeneration(value: unknown): value is number {
	return typeof value === 'number' && Number.isSafeInteger(value) && value > 0;
}

function sameLabels(a: Record<string, string>, b: Record<string, string>): boolean {
	const keys = Object.keys(a);
	if (keys.length !== Object.keys(b).length) return false;
	return keys.every((key) => b[key] === a[key]);
}

function addExpectedGeneration(request: UpdateVmMetadataRequest, expectedGeneration: unknown): void {
	if (validPositiveGeneration(expectedGeneration)) {
		request.expected_generation = expectedGeneration;
	}
}

export type MetadataRequestResult =
	| { ok: true; request: UpdateVmMetadataRequest }
	| { ok: false; error: string };

export function buildMetadataUpdateRequest(
	vmId: string,
	current: VmMetadataSnapshot,
	draft: VmMetadataDraft,
	expectedGeneration?: unknown
): MetadataRequestResult {
	const id = vmId.trim();
	if (!id) return { ok: false, error: 'Missing instance ID.' };
	if (draft.description !== (current.description ?? '')) {
		const descriptionError = validateVmDescription(draft.description);
		if (descriptionError) return { ok: false, error: descriptionError };
	}
	const parsedLabels = labelsFromRows(draft.labels);
	if (!parsedLabels.ok) return { ok: false, error: parsedLabels.error };

	const request: UpdateVmMetadataRequest = { vm_id: id };
	if (draft.description !== (current.description ?? '')) {
		request.description = draft.description === '' ? null : draft.description;
	}
	const currentLabels = current.labels ?? {};
	if (!sameLabels(parsedLabels.labels, currentLabels)) {
		request.labels = parsedLabels.labels;
	}
	if (request.description === undefined && request.labels === undefined) {
		return { ok: false, error: 'No metadata changes to save.' };
	}
	addExpectedGeneration(request, expectedGeneration);
	return { ok: true, request };
}

export function buildRenameRequest(
	vmId: string,
	currentName: string,
	nextName: string,
	expectedGeneration?: unknown
): MetadataRequestResult {
	const id = vmId.trim();
	if (!id) return { ok: false, error: 'Missing instance ID.' };
	const nameError = validateVmDisplayName(nextName);
	if (nameError) return { ok: false, error: nameError };
	if (nextName === currentName) {
		return { ok: false, error: 'Enter a different display name.' };
	}
	const request: UpdateVmMetadataRequest = { vm_id: id, name: nextName };
	addExpectedGeneration(request, expectedGeneration);
	return { ok: true, request };
}
