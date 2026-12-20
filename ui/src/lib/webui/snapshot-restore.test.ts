import { describe, expect, it } from 'vitest';

import {
	MISSING_DESIRED_GENERATION_MESSAGE,
	buildRestoreSnapshotPayload,
	validDesiredGeneration
} from './snapshot-restore';

describe('snapshot-restore generation helpers', () => {
	it('builds the restore payload with the observed positive integer generation', () => {
		const payload = buildRestoreSnapshotPayload('vm-1', 'snap-1', 7);
		expect(payload).toEqual({
			vm_id: 'vm-1',
			snapshot_id: 'snap-1',
			expected_generation: 7
		});
	});

	it.each([undefined, null, 0, -1, 1.5, NaN, Infinity, Number.MAX_SAFE_INTEGER + 1, '7'])(
		'fails closed for missing or invalid generation %s',
		(value) => {
			expect(validDesiredGeneration(value)).toBe(false);
			expect(buildRestoreSnapshotPayload('vm-1', 'snap-1', value)).toBeNull();
		}
	);

	it('states that restore is unavailable when generation is missing', () => {
		expect(MISSING_DESIRED_GENERATION_MESSAGE).toContain('desired generation');
		expect(MISSING_DESIRED_GENERATION_MESSAGE).toContain('Refresh');
	});
});
