// Compute editability, parsing and wire-payload helpers for the Hardware tab.
//
// The BFF's `/v1/vms/resize` handler accepts `vm_id`, `cpu_count`,
// `memory_bytes` (or legacy `memory_mb`) and refuses a VM whose desired or
// observed power state is not quiescent. The Web UI sends the observed
// `desired_generation` as `expected_generation`, matching the other
// generation-fenced VM/volume mutations.
import type { ResizeVmRequest } from '#lib/bff/types.ts';

export const RESIZE_DISABLED_REASON =
	'Live CPU/memory change is not supported; stop the instance first';

export const MAX_MEMORY_BYTES = 1024 ** 4; // 1 TiB, matching the BFF guard.

const QUIESCENT_STATES = new Set(['stopped', 'created']);

export interface ComputeEditabilityInput {
	desired_power_state?: string | null;
	observed_power_state?: string | null;
	power_state?: string | null;
	power_state_source?: string | null;
}

export interface ComputeEditability {
	enabled: boolean;
	reason: string | null;
}

function normalizeState(value: string | null | undefined): string {
	return (value ?? '').trim().toLowerCase();
}

export function computeEditability(summary: ComputeEditabilityInput): ComputeEditability {
	const desired = normalizeState(summary.desired_power_state);
	const observed = normalizeState(summary.observed_power_state);
	const source = normalizeState(summary.power_state_source);
	const authority = source === 'authority' ? normalizeState(summary.power_state) : '';

	const authorityBlocks =
		source === 'authority' && authority !== '' && !QUIESCENT_STATES.has(authority);
	const enabled =
		!authorityBlocks && QUIESCENT_STATES.has(desired) && QUIESCENT_STATES.has(observed);

	return enabled
		? { enabled: true, reason: null }
		: { enabled: false, reason: RESIZE_DISABLED_REASON };
}

export function parseCpuCount(value: string | number | null | undefined): number | null {
	const text = String(value ?? '').trim();
	if (!/^\d+$/.test(text)) return null;
	const parsed = Number(text);
	return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : null;
}

const MEMORY_UNITS: Record<string, number> = {
	b: 1,
	kib: 1024,
	kb: 1024,
	mib: 1024 ** 2,
	mb: 1024 ** 2,
	gib: 1024 ** 3,
	gb: 1024 ** 3,
	tib: 1024 ** 4,
	tb: 1024 ** 4
};

/** Parse a summary memory string such as "4.0 GiB" or "4 GB" into bytes. */
export function parseMemoryBytes(value: string | null | undefined): number | null {
	const match = /^\s*([0-9]+(?:\.[0-9]+)?)\s*([a-z]+)\s*$/i.exec(value ?? '');
	if (!match) return null;
	const amount = Number(match[1]);
	const unit = MEMORY_UNITS[match[2].toLowerCase()];
	if (!Number.isFinite(amount) || amount <= 0 || unit === undefined) return null;
	const bytes = Math.round(amount * unit);
	return Number.isSafeInteger(bytes) && bytes > 0 && bytes <= MAX_MEMORY_BYTES ? bytes : null;
}

/** Render a summary memory string as an editable GiB value without trailing zeros. */
export function formatMemoryGibInput(value: string | null | undefined): string {
	const bytes = parseMemoryBytes(value);
	if (bytes === null) return '';
	const gib = bytes / 1024 ** 3;
	return String(Number(gib.toFixed(4)));
}

export function parseMemoryGib(value: string | number | null | undefined): number | null {
	const text = String(value ?? '').trim();
	if (!/^\d+(?:\.\d+)?$/.test(text)) return null;
	const amount = Number(text);
	if (!Number.isFinite(amount) || amount <= 0) return null;
	const bytes = Math.round(amount * 1024 ** 3);
	return Number.isSafeInteger(bytes) && bytes > 0 && bytes <= MAX_MEMORY_BYTES ? bytes : null;
}

export function validateComputeInput(
	cpuInput: string | number | null | undefined,
	memoryGibInput: string | number | null | undefined
):
	| { ok: true; cpuCount: number; memoryBytes: number }
	| { ok: false; error: string } {
	const cpuCount = parseCpuCount(cpuInput);
	if (cpuCount === null) {
		return { ok: false, error: 'vCPU must be a positive whole number.' };
	}
	const memoryBytes = parseMemoryGib(memoryGibInput);
	if (memoryBytes === null) {
		return { ok: false, error: 'Memory must be between 1 byte and 1 TiB.' };
	}
	return { ok: true, cpuCount, memoryBytes };
}

export function validExpectedGeneration(value: unknown): value is number {
	return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0;
}

export function buildResizeVmPayload(
	vmId: string,
	cpuCount: number,
	memoryBytes: number,
	expectedGeneration: unknown
): ResizeVmRequest | null {
	const id = vmId.trim();
	if (!id) return null;
	if (!Number.isSafeInteger(cpuCount) || cpuCount <= 0) return null;
	if (
		!Number.isSafeInteger(memoryBytes) ||
		memoryBytes <= 0 ||
		memoryBytes > MAX_MEMORY_BYTES
	) {
		return null;
	}
	if (!validExpectedGeneration(expectedGeneration)) return null;
	return {
		vm_id: id,
		cpu_count: cpuCount,
		memory_bytes: memoryBytes,
		expected_generation: expectedGeneration
	};
}
