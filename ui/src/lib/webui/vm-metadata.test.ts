import { describe, expect, it } from 'vitest';
import {
	buildMetadataUpdateRequest,
	buildRenameRequest,
	createVmMetadataDraft,
	formatVmLabels,
	labelRowsFromLabels,
	labelsFromRows,
	validateVmDescription,
	validateVmDisplayName
} from './vm-metadata.ts';

describe('vm metadata validation and payloads', () => {
	it('validates display names with the Core charset and length bounds', () => {
		expect(validateVmDisplayName('web-server_01.test')).toBeNull();
		expect(validateVmDisplayName('')).toBeTruthy();
		expect(validateVmDisplayName('a'.repeat(65))).toBeTruthy();
		expect(validateVmDisplayName('bad/name')).toBeTruthy();
		expect(validateVmDisplayName('bad\nname')).toBeTruthy();
	});

	it('validates descriptions for length and control characters', () => {
		expect(validateVmDescription('Short operator note.')).toBeNull();
		expect(validateVmDescription('')).toBeNull();
		expect(validateVmDescription('a'.repeat(1025))).toBeTruthy();
		expect(validateVmDescription('line one\nline two')).toBeTruthy();
		// Core rejects every char::is_control character, including the C1 range.
		expect(validateVmDescription('C1\u0080control')).toBeTruthy();
		expect(validateVmDescription('C1\u0085control')).toBeTruthy();
		expect(validateVmDescription('C1\u009fcontrol')).toBeTruthy();
	});

	it('parses label rows, skips fully blank rows, and rejects malformed keys or duplicates', () => {
		expect(
			labelsFromRows([
				{ key: 'env', value: 'prod' },
				{ key: 'tier', value: '' },
				{ key: '', value: '' }
			])
		).toEqual({ ok: true, labels: { env: 'prod', tier: '' } });

		for (const rows of [
			[{ key: '', value: 'orphan' }],
			[{ key: '-bad', value: 'x' }],
			[{ key: 'bad key', value: 'x' }],
			[
				{ key: 'env', value: 'a' },
				{ key: 'env', value: 'b' }
			],
			[{ key: 'env', value: 'café' }],
			[{ key: 'env', value: 'a'.repeat(257) }]
		]) {
			expect(labelsFromRows(rows).ok).toBe(false);
		}
	});

	it('builds rename requests with optional positive expected_generation only', () => {
		expect(buildRenameRequest('vm-1', 'old-name', 'new-name', 7)).toEqual({
			ok: true,
			request: { vm_id: 'vm-1', name: 'new-name', expected_generation: 7 }
		});
		expect(buildRenameRequest('vm-1', 'old-name', 'new-name', 0)).toEqual({
			ok: true,
			request: { vm_id: 'vm-1', name: 'new-name' }
		});
		expect(buildRenameRequest('vm-1', 'old-name', 'old-name').ok).toBe(false);
		expect(buildRenameRequest('vm-1', 'old-name', 'bad!name').ok).toBe(false);
	});

	it('builds description/labels updates with clear semantics and changed-only fields', () => {
		const current = { description: 'Old note', labels: { env: 'prod', tier: 'web' } };
		const draft = createVmMetadataDraft(current);
		expect(draft).toEqual({
			description: 'Old note',
			labels: [
				{ key: 'env', value: 'prod' },
				{ key: 'tier', value: 'web' }
			]
		});

		expect(
			buildMetadataUpdateRequest('vm-1', current, {
				description: '',
				labels: [{ key: 'env', value: 'prod' }]
			}, 9)
		).toEqual({
			ok: true,
			request: {
				vm_id: 'vm-1',
				description: null,
				labels: { env: 'prod' },
				expected_generation: 9
			}
		});

		expect(
			buildMetadataUpdateRequest('vm-1', current, {
				description: 'Old note',
				labels: labelRowsFromLabels(current.labels)
			}).ok
		).toBe(false);

		expect(
			buildMetadataUpdateRequest('vm-1', { description: null, labels: {} }, {
				description: 'New note',
				labels: [{ key: '', value: '' }]
			})
		).toEqual({
			ok: true,
			request: { vm_id: 'vm-1', description: 'New note' }
		});
	});

	it('formats labels deterministically for display', () => {
		expect(formatVmLabels({ tier: 'web', env: 'prod' })).toBe('env=prod, tier=web');
		expect(formatVmLabels({})).toBe('');
		expect(formatVmLabels(null)).toBe('');
	});
});
