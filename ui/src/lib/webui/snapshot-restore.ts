// Shared payload + validation helpers for VM snapshot restore.
//
// Core-managed restore fences on the VM's current desired-state generation.
// The Web UI uses the generation reported by `/v1/vms/get` and never guesses:
// missing, zero, negative, non-integer, or unsafe values fail closed before
// any mutation request is sent. A stale generation is rejected by the server
// as a typed 409 conflict; the caller surfaces that refusal truthfully.
import type { RestoreSnapshotRequest } from '#lib/bff/types.ts';

export const MISSING_DESIRED_GENERATION_MESSAGE =
	'Snapshot restore is unavailable: the control plane did not report a valid VM desired generation. Refresh the instance and try again.';

export function validDesiredGeneration(value: unknown): value is number {
	return typeof value === 'number' && Number.isSafeInteger(value) && value > 0;
}

export function buildRestoreSnapshotPayload(
	vmId: string,
	snapshotId: string,
	desiredGeneration: unknown
): RestoreSnapshotRequest | null {
	if (!validDesiredGeneration(desiredGeneration)) return null;
	return {
		vm_id: vmId,
		snapshot_id: snapshotId,
		expected_generation: desiredGeneration
	};
}
