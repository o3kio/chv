// Shared per-disk I/O QoS form helpers (#1258). Mirrors the backend
// `DiskQos` validation: positive integers only, bursts require their matching
// sustained rate, and all-blank means "no QoS configured". QoS is enforced by
// Cloud Hypervisor token buckets when a disk is created or newly attached;
// changes for an existing attached disk take effect only after detach/re-attach
// or VM recreation/new attachment, never on a live disk.
import type { DiskQos, MutateVolumeRequest } from '#lib/bff/types.ts';

export type DiskQosFormValues = {
	maxBytesPerSec: string;
	maxIops: string;
	maxBytesBurst: string;
	maxIopsBurst: string;
};

export type DiskQosFormErrors = {
	maxBytesPerSec?: string;
	maxIops?: string;
	maxBytesBurst?: string;
	maxIopsBurst?: string;
};

export const DISK_QOS_LIVE_CHANGE_NOTE =
	'QoS applies when a disk is created or newly attached; for an existing attached disk, changes take effect only after detach/re-attach or VM recreation/new attachment, never live.';

export const DISK_QOS_BACKEND_NOTE =
	'Enforced by Cloud Hypervisor per-disk token buckets (not cgroups). Rates are per second; bursts are optional one-time allowances and require their matching rate.';

export function emptyDiskQosForm(): DiskQosFormValues {
	return { maxBytesPerSec: '', maxIops: '', maxBytesBurst: '', maxIopsBurst: '' };
}

function valueText(value: number | null | undefined): string {
	return typeof value === 'number' && Number.isFinite(value) ? String(value) : '';
}

export function diskQosFormFrom(qos?: DiskQos | null): DiskQosFormValues {
	return {
		maxBytesPerSec: valueText(qos?.max_bytes_per_sec),
		maxIops: valueText(qos?.max_iops),
		maxBytesBurst: valueText(qos?.max_bytes_burst),
		maxIopsBurst: valueText(qos?.max_iops_burst)
	};
}

function parsePositive(raw: string | number | null | undefined): number | null | 'invalid' {
	if (raw === null || raw === undefined) return null;
	if (typeof raw === 'number') {
		if (!Number.isSafeInteger(raw) || raw <= 0) return 'invalid';
		return raw;
	}
	const trimmed = raw.trim();
	if (trimmed === '') return null;
	if (!/^\d+$/.test(trimmed)) return 'invalid';
	const value = Number(trimmed);
	if (!Number.isSafeInteger(value) || value <= 0) return 'invalid';
	return value;
}

export function validateDiskQosForm(values: DiskQosFormValues): DiskQosFormErrors {
	const errors: DiskQosFormErrors = {};
	const parsed = {
		maxBytesPerSec: parsePositive(values.maxBytesPerSec),
		maxIops: parsePositive(values.maxIops),
		maxBytesBurst: parsePositive(values.maxBytesBurst),
		maxIopsBurst: parsePositive(values.maxIopsBurst)
	};
	for (const key of Object.keys(parsed) as Array<keyof typeof parsed>) {
		if (parsed[key] === 'invalid') {
			errors[key] = 'Must be a positive whole number';
		}
	}
	if (parsed.maxBytesBurst !== null && parsed.maxBytesBurst !== 'invalid' && parsed.maxBytesPerSec === null) {
		errors.maxBytesBurst = 'Bandwidth burst requires max bandwidth';
	}
	if (parsed.maxIopsBurst !== null && parsed.maxIopsBurst !== 'invalid' && parsed.maxIops === null) {
		errors.maxIopsBurst = 'IOPS burst requires max IOPS';
	}
	return errors;
}

/** Build the wire QoS object, or null when all fields are blank. */
export function buildDiskQosPayload(values: DiskQosFormValues): DiskQos | null {
	if (Object.keys(validateDiskQosForm(values)).length > 0) {
		throw new Error('invalid disk QoS');
	}
	const qos: DiskQos = {};
	const num = (raw: string) => {
		const parsed = parsePositive(raw);
		return typeof parsed === 'number' ? parsed : undefined;
	};
	const maxBytesPerSec = num(values.maxBytesPerSec);
	const maxIops = num(values.maxIops);
	const maxBytesBurst = num(values.maxBytesBurst);
	const maxIopsBurst = num(values.maxIopsBurst);
	if (maxBytesPerSec !== undefined) qos.max_bytes_per_sec = maxBytesPerSec;
	if (maxIops !== undefined) qos.max_iops = maxIops;
	if (maxBytesBurst !== undefined) qos.max_bytes_burst = maxBytesBurst;
	if (maxIopsBurst !== undefined) qos.max_iops_burst = maxIopsBurst;
	return Object.keys(qos).length > 0 ? qos : null;
}

function formatBytesPerSecond(value: number): string {
	if (value >= 1024 ** 3 && value % 1024 ** 3 === 0) return `${value / 1024 ** 3} GiB/s`;
	if (value >= 1024 ** 2 && value % 1024 ** 2 === 0) return `${value / 1024 ** 2} MiB/s`;
	if (value >= 1024 && value % 1024 === 0) return `${value / 1024} KiB/s`;
	return `${value} B/s`;
}

function formatBytes(value: number): string {
	if (value >= 1024 ** 3 && value % 1024 ** 3 === 0) return `${value / 1024 ** 3} GiB`;
	if (value >= 1024 ** 2 && value % 1024 ** 2 === 0) return `${value / 1024 ** 2} MiB`;
	if (value >= 1024 && value % 1024 === 0) return `${value / 1024} KiB`;
	return `${value} B`;
}

/** Build the audited `update_qos` mutation payload (no `force` field). */
export function buildUpdateVolumeQosPayload(
	volumeId: string,
	qos: DiskQos | null,
	expectedGeneration?: number
): MutateVolumeRequest {
	const payload: MutateVolumeRequest = {
		volume_id: volumeId.trim(),
		action: 'update_qos',
		qos
	};
	if (
		typeof expectedGeneration === 'number' &&
		Number.isSafeInteger(expectedGeneration) &&
		expectedGeneration > 0
	) {
		payload.expected_generation = expectedGeneration;
	}
	return payload;
}

/** Read-only operator-facing presentation of configured QoS. */
export function formatDiskQos(qos?: DiskQos | null): string {
	if (!qos) return 'Not configured';
	const parts: string[] = [];
	if (typeof qos.max_bytes_per_sec === 'number') {
		const burst =
			typeof qos.max_bytes_burst === 'number' ? ` (burst ${formatBytes(qos.max_bytes_burst)})` : '';
		parts.push(`${formatBytesPerSecond(qos.max_bytes_per_sec)}${burst}`);
	}
	if (typeof qos.max_iops === 'number') {
		const burst =
			typeof qos.max_iops_burst === 'number' ? ` (burst ${qos.max_iops_burst} IOPS)` : '';
		parts.push(`${qos.max_iops} IOPS${burst}`);
	}
	return parts.length > 0 ? parts.join(', ') : 'Not configured';
}
