import { describe, expect, it, vi } from 'vitest';
import { YamlEditorState } from './yaml-editor-state.svelte.ts';
import type { ValidationResult } from '#lib/bff/architectures.ts';

const INVALID: ValidationResult = {
	status: 'invalid',
	summary: { errors: 1, warnings: 0, info: 0 },
	findings: [
		{
			severity: 'error',
			code: 'INVALID_CIDR',
			message: 'CIDR is not parseable',
			path: 'networks[0].cidr',
			resource_ref: 'networks/lan',
			blocking: true,
			suggestion: null
		}
	]
};

describe('YamlEditorState', () => {
	it('keeps the unsaved draft and diagnostics across navigation', async () => {
		const state = new YamlEditorState();
		state.open('kind: CHVArchitecture\n');
		state.setDraft('kind: CHVArchitecture\nbroken: true\n');

		const request = vi.fn().mockResolvedValue(INVALID);
		await state.run('validate', request);
		expect(request).toHaveBeenCalledWith('kind: CHVArchitecture\nbroken: true\n');
		expect(state.result).toEqual(INVALID);
		expect(state.pending).toBeNull();

		// Navigating away does not close or reset the controller-owned state.
		expect(state.editing).toBe(true);
		expect(state.draft).toBe('kind: CHVArchitecture\nbroken: true\n');
		expect(state.result).toEqual(INVALID);
	});

	it('surfaces request errors inline while retaining the draft', async () => {
		const state = new YamlEditorState();
		state.open('kind: CHVArchitecture\n');
		state.setDraft('edited');
		await state.run('save', vi.fn().mockRejectedValue(new Error('save unavailable')));
		expect(state.error).toBe('save unavailable');
		expect(state.draft).toBe('edited');
		expect(state.pending).toBeNull();
	});

	it('rejects overlapping requests while one is pending', async () => {
		const state = new YamlEditorState();
		state.open('kind: CHVArchitecture\n');
		let resolve!: (value: ValidationResult) => void;
		const request = vi.fn(
			() =>
				new Promise<ValidationResult>((done) => {
					resolve = done;
				})
		);
		const first = state.run('validate', request);
		expect(state.pending).toBe('validate');
		await state.run('save', request);
		expect(request).toHaveBeenCalledTimes(1);
		resolve(INVALID);
		await first;
		expect(state.pending).toBeNull();
	});

	it('resets transient diagnostics when reopening the editor', () => {
		const state = new YamlEditorState();
		state.open('old');
		state.setDraft('draft');
		state.error = 'previous error';
		state.close();
		state.open('fresh');
		expect(state.editing).toBe(true);
		expect(state.draft).toBe('fresh');
		expect(state.result).toBeNull();
		expect(state.error).toBeNull();
	});

	it('reset clears editing/draft/diagnostics and ignores late responses', async () => {
		const state = new YamlEditorState();
		state.open('old architecture');
		state.setDraft('old unsaved draft');
		let resolve!: (value: ValidationResult) => void;
		const pending = state.run(
			'validate',
			() =>
				new Promise<ValidationResult>((done) => {
					resolve = done;
				})
		);
		expect(state.pending).toBe('validate');
		state.reset();
		expect(state.editing).toBe(false);
		expect(state.draft).toBe('');
		expect(state.result).toBeNull();
		expect(state.pending).toBeNull();
		resolve(INVALID);
		await pending;
		expect(state.result).toBeNull();
		expect(state.pending).toBeNull();
	});
});
