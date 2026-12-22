// Compute editability, parsing and resize-payload helpers for the Hardware tab.
//
// The BFF's `/v1/vms/resize` handler accepts `vm_id` plus optional `cpu_count`
// and `memory_bytes` (or legacy `memory_mb`), requires at least one of those
// dimensions to be supplied, and can accept same-value requests. Omitted
// dimensions resolve to the current VM row inside the handler's transaction.
// The UI sends only dimensions the operator actually changed and rejects no-op
// edits before submission.
//
// `expected_generation` is best-effort metadata only: the current BFF ignores
// this field because the resize contract has no proto field or compare-and-swap
// enforcement. Including it when a valid non-negative integer is available
// provides no protection until a separate backend/proto change implements it.
import type { ResizeVmRequest } from '#lib/bff/types.ts';

export const RESIZE_DISABLED_REASON =
	'Live CPU/memory change is not supported; stop the instance first';

export const NO_COMPUTE_CHANGE_ERROR = 'Enter a different vCPU or memory value.';

export const MIN_MEMORY_BYTES = 1;
export const MAX_MEMORY_BYTES = 1024 ** 4; // 1 TiB, matching the BFF guard.

export const MEMORY_UNITS = ['B', 'KiB', 'MiB', 'GiB'] as const;
export type MemoryUnit = (typeof MEMORY_UNITS)[number];

const MEMORY_UNIT_FACTORS: Record<MemoryUnit, bigint> = {
	B: 1n,
	KiB: 1024n,
	MiB: 1024n ** 2n,
	GiB: 1024n ** 3n
};

function minQuantityForUnit(unit: MemoryUnit): string {
	const factor = MEMORY_UNIT_FACTORS[unit];
	if (factor === 1n) return '1';
	// Every unit factor is a power of two, so 1/factor has an exact finite
	// decimal expansion: 5^e / 10^e where factor = 2^e.
	const exponent = factor.toString(2).length - 1;
	const numerator = 5n ** BigInt(exponent);
	return `0.${numerator.toString().padStart(exponent, '0')}`;
}

/**
 * HTML min/max bounds per unit derived from the same 1-byte..1-TiB bounds
 * enforced by client validation and the BFF.
 */
export const MEMORY_INPUT_BOUNDS = Object.fromEntries(
	MEMORY_UNITS.map((unit) => [
		unit,
		{
			min: minQuantityForUnit(unit),
			max: (BigInt(MAX_MEMORY_BYTES) / MEMORY_UNIT_FACTORS[unit]).toString()
		}
	])
) as Record<MemoryUnit, { min: string; max: string }>;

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
	const authority = normalizeState(summary.power_state);

	// An authority signal takes precedence over a stale explicit observation.
	// Missing or unexpected authority state fails closed.
	const authorityBlocks = source === 'authority' && !QUIESCENT_STATES.has(authority);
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

function parseDecimalProduct(
	quantityInput: string | number | null | undefined,
	unit: MemoryUnit
): { product: bigint; denominator: bigint } | null {
	const text = String(quantityInput ?? '').trim();
	if (!text || text.length > 80 || !/^\d+(?:\.\d+)?$/.test(text)) return null;
	const [whole, fraction = ''] = text.split('.');
	const numerator = BigInt(whole + fraction);
	const denominator = 10n ** BigInt(fraction.length);
	return { product: numerator * MEMORY_UNIT_FACTORS[unit], denominator };
}

function bytesFromProduct(
	product: bigint,
	denominator: bigint,
	roundFractionalBytes: boolean
): number | null {
	let bytes: bigint;
	if (product % denominator === 0n) {
		bytes = product / denominator;
	} else if (roundFractionalBytes) {
		// Round half up to the nearest whole byte.
		bytes = (product * 2n + denominator) / (denominator * 2n);
	} else {
		return null;
	}
	if (bytes < BigInt(MIN_MEMORY_BYTES) || bytes > BigInt(MAX_MEMORY_BYTES)) return null;
	return Number(bytes);
}

/**
 * Parse an exact decimal quantity in the given binary unit into whole bytes.
 * Fractional-byte results are rejected rather than rounded.
 */
export function parseMemoryQuantity(
	quantityInput: string | number | null | undefined,
	unit: MemoryUnit
): number | null {
	const parsed = parseDecimalProduct(quantityInput, unit);
	return parsed ? bytesFromProduct(parsed.product, parsed.denominator, false) : null;
}

/**
 * Parse an operator-entered decimal quantity into whole bytes, rounding
 * fractional bytes to the nearest byte (half up). This accepts common decimal
 * entries such as 1.1 GiB and 4.2 GiB before enforcing the BFF's 1-byte..1-TiB
 * bounds.
 */
export function parseMemoryInputBytes(
	quantityInput: string | number | null | undefined,
	unit: MemoryUnit
): number | null {
	const parsed = parseDecimalProduct(quantityInput, unit);
	return parsed ? bytesFromProduct(parsed.product, parsed.denominator, true) : null;
}

export interface ParsedMemorySummary {
	bytes: number;
	quantity: string;
	unit: MemoryUnit;
}

/** Strip insignificant trailing fractional zeros without changing the value. */
export function normalizeMemoryQuantity(quantity: string): string {
	const text = quantity.trim();
	const [whole, fraction = ''] = text.split('.');
	const trimmed = fraction.replace(/0+$/, '');
	return trimmed ? `${whole}.${trimmed}` : whole;
}

function parseMemorySummaryText(
	value: string | null | undefined
): { quantity: string; unit: MemoryUnit } | null {
	const match = /^\s*(\d+(?:\.\d+)?)\s*(B|KiB|MiB|GiB)\s*$/i.exec(value ?? '');
	if (!match) return null;
	const unit = MEMORY_UNITS.find(
		(candidate) => candidate.toLowerCase() === match[2].toLowerCase()
	);
	if (!unit) return null;
	const quantity = normalizeMemoryQuantity(match[1]);
	if (parseMemoryQuantity(quantity, unit) === null) {
		// Summary values are formatted with one decimal place, so e.g.
		// "4.2 GiB" may not be an exact byte count but is still prefilling a
		// real summary value.
		if (unit === 'B' || parseMemoryInputBytes(quantity, unit) === null) {
			return null;
		}
	}
	return { quantity, unit };
}

/** Parse a BFF summary memory string such as "4.0 GiB", "512.0 MiB", "4.0 KiB" or "100 B". */
export function parseMemorySummary(value: string | null | undefined): ParsedMemorySummary | null {
	const parsed = parseMemorySummaryText(value);
	if (!parsed) return null;
	const bytes = parseMemoryQuantity(parsed.quantity, parsed.unit);
	return bytes === null ? null : { bytes, quantity: parsed.quantity, unit: parsed.unit };
}

export function parseMemoryBytes(value: string | null | undefined): number | null {
	return parseMemorySummary(value)?.bytes ?? null;
}

export interface MemoryInputValue {
	quantity: string;
	unit: MemoryUnit;
}

/**
 * Prefill the editor using the summary's own unit so KiB/MiB/B values are not
 * converted to a tiny or rounded GiB number. Rounded BFF summaries keep their
 * displayed quantity so an untouched memory dimension is never resubmitted.
 * Values the summary cannot parse stay blank rather than inventing a number.
 */
export function memoryInputFromSummary(value: string | null | undefined): MemoryInputValue {
	const parsed = parseMemorySummaryText(value);
	if (!parsed) return { quantity: '', unit: 'GiB' };
	return parsed;
}

/** `expected_generation` is sent only when it is a valid non-negative integer. */
export function validExpectedGeneration(value: unknown): value is number {
	return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0;
}

export interface ResizeVmChanges {
	cpuCount?: number;
	memoryBytes?: number;
}

export interface ComputeCurrentValues {
	cpu?: string | number | null;
	memory?: string | null;
}

export interface ComputeInputValues {
	cpu?: string | number | null;
	memoryQuantity?: string | number | null;
	memoryUnit?: MemoryUnit;
}

export type ComputeChangeValidation =
	| { ok: true; payload: ResizeVmRequest }
	| { ok: false; error: string };

export function buildResizeVmPayload(
	vmId: string,
	changes: ResizeVmChanges,
	expectedGeneration?: unknown
): ResizeVmRequest | null {
	const id = vmId.trim();
	if (!id) return null;
	const { cpuCount, memoryBytes } = changes;
	if (cpuCount === undefined && memoryBytes === undefined) return null;
	if (cpuCount !== undefined && (!Number.isSafeInteger(cpuCount) || cpuCount <= 0)) {
		return null;
	}
	if (
		memoryBytes !== undefined &&
		(!Number.isSafeInteger(memoryBytes) ||
			memoryBytes < MIN_MEMORY_BYTES ||
			memoryBytes > MAX_MEMORY_BYTES)
	) {
		return null;
	}

	const payload: ResizeVmRequest = { vm_id: id };
	if (cpuCount !== undefined) payload.cpu_count = cpuCount;
	if (memoryBytes !== undefined) payload.memory_bytes = memoryBytes;
	// Never block submission when the generation is absent or malformed; simply
	// omit the field. The current BFF ignores it and provides no CAS protection.
	if (validExpectedGeneration(expectedGeneration)) {
		payload.expected_generation = expectedGeneration;
	}
	return payload;
}

export function validateComputeChange(
	vmId: string,
	current: ComputeCurrentValues,
	next: ComputeInputValues,
	expectedGeneration?: unknown
): ComputeChangeValidation {
	const id = vmId.trim();
	if (!id) return { ok: false, error: 'Missing instance identifier.' };

	const cpuCount = parseCpuCount(next.cpu);
	if (cpuCount === null) {
		return { ok: false, error: 'vCPU must be a positive whole number.' };
	}

	const currentCpu = parseCpuCount(current.cpu);
	const cpuChanged = currentCpu === null || currentCpu !== cpuCount;

	const currentMemoryText = memoryInputFromSummary(current.memory);
	const currentMemory = parseMemoryBytes(current.memory);
	const nextMemoryUnit = next.memoryUnit ?? 'GiB';
	const nextMemoryQuantity = normalizeMemoryQuantity(String(next.memoryQuantity ?? ''));
	const memoryTextUnchanged =
		currentMemoryText.quantity !== '' &&
		nextMemoryUnit === currentMemoryText.unit &&
		nextMemoryQuantity === currentMemoryText.quantity;
	const currentMemoryUnavailable = currentMemoryText.quantity === '';
	const nextMemoryBlank = nextMemoryQuantity === '';

	let memoryBytes: number | null;
	let memoryChanged: boolean;
	if (currentMemoryUnavailable && nextMemoryBlank) {
		// The summary did not expose a parseable memory value and the operator
		// left the field blank: omit memory, allowing a CPU-only change while a
		// complete no-op is still rejected below.
		memoryBytes = null;
		memoryChanged = false;
	} else if (memoryTextUnchanged && currentMemory === null) {
		// A rounded BFF summary such as "4.2 GiB" may not resolve to an exact
		// whole-byte value; leaving it untouched must not fail validation or
		// resubmit an approximation.
		memoryBytes = null;
		memoryChanged = false;
	} else {
		const parsedMemoryBytes = parseMemoryInputBytes(next.memoryQuantity, nextMemoryUnit);
		if (parsedMemoryBytes === null) {
			return { ok: false, error: 'Memory must be between 1 byte and 1 TiB.' };
		}
		memoryBytes = parsedMemoryBytes;
		memoryChanged = currentMemory === null || currentMemory !== parsedMemoryBytes;
	}
	if (!cpuChanged && !memoryChanged) {
		return { ok: false, error: NO_COMPUTE_CHANGE_ERROR };
	}

	const changes: ResizeVmChanges = {};
	if (cpuChanged) changes.cpuCount = cpuCount;
	if (memoryChanged && memoryBytes !== null) changes.memoryBytes = memoryBytes;
	const payload = buildResizeVmPayload(id, changes, expectedGeneration);
	if (!payload) return { ok: false, error: 'Compute change is invalid.' };
	return { ok: true, payload };
}
