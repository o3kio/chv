import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, waitFor } from '@testing-library/svelte';
import YamlEditor from './YamlEditor.svelte';
import { YamlEditorState } from '#lib/architectures/yaml-editor-state.svelte.ts';
import type { Finding, ValidationResult } from '#lib/bff/architectures.ts';

const FINDING: Finding = {
	severity: 'error',
	code: 'INVALID_CIDR',
	message: 'CIDR is not parseable',
	path: 'networks[0].cidr',
	resource_ref: 'networks/lan',
	blocking: true,
	suggestion: 'Use 10.0.0.0/24'
};

const INVALID: ValidationResult = {
	status: 'invalid',
	summary: { errors: 1, warnings: 0, info: 0 },
	findings: [FINDING]
};

const SCHEMA = {
	apiVersion: 'chv.kubedo.io/v1alpha1',
	kind: 'CHVArchitecture',
	architectureVersion: 2
};

describe('YamlEditor', () => {
	afterEach(() => cleanup());

	it('validates edited YAML and renders exact diagnostics with schema evidence', async () => {
		const state = new YamlEditorState();
		state.open('kind: CHVArchitecture\n');
		const onValidate = vi.fn().mockResolvedValue(INVALID);
		const onSave = vi.fn().mockResolvedValue(INVALID);
		const onSelectFinding = vi.fn();
		const { getByTestId, findAllByTestId } = render(YamlEditor, {
			props: {
				state,
				schemaEvidence: SCHEMA,
				onValidate,
				onSave,
				onSelectFinding,
				onClose: vi.fn()
			}
		});

		const textarea = getByTestId('yaml-editor') as HTMLTextAreaElement;
		await fireEvent.input(textarea, { target: { value: 'kind: CHVArchitecture\nbroken: true\n' } });
		await fireEvent.click(getByTestId('yaml-edit-validate-button'));

		await waitFor(() => expect(onValidate).toHaveBeenCalledWith('kind: CHVArchitecture\nbroken: true\n'));
		expect(await findAllByTestId('finding-cause')).toHaveLength(1);
		expect(getByTestId('yaml-diagnostic-status').textContent).toBe('invalid');
		expect(getByTestId('finding-diagnostic').textContent).toContain(
			'INVALID_CIDR @ networks[0].cidr · networks/lan'
		);
		expect(getByTestId('finding-schema-evidence').textContent).toContain(
			'CHVArchitecture · chv.kubedo.io/v1alpha1 · architecture v2'
		);
		expect(getByTestId('yaml-schema-evidence').textContent).toContain('architecture v2');

		await fireEvent.click(getByTestId('finding-field-link'));
		expect(onSelectFinding).toHaveBeenCalledWith(FINDING);
	});

	it('saves edited YAML through the save handler', async () => {
		const state = new YamlEditorState();
		state.open('kind: CHVArchitecture\n');
		const onSave = vi.fn().mockResolvedValue({
			status: 'valid',
			summary: { errors: 0, warnings: 0, info: 0 },
			findings: []
		});
		const { getByTestId, findByTestId } = render(YamlEditor, {
			props: {
				state,
				schemaEvidence: SCHEMA,
				onValidate: vi.fn(),
				onSave,
				onClose: vi.fn()
			}
		});

		const textarea = getByTestId('yaml-editor') as HTMLTextAreaElement;
		await fireEvent.input(textarea, { target: { value: 'kind: CHVArchitecture\nname: edited\n' } });
		await fireEvent.click(getByTestId('yaml-edit-save-button'));

		await waitFor(() => expect(onSave).toHaveBeenCalledWith('kind: CHVArchitecture\nname: edited\n'));
		expect((await findByTestId('yaml-diagnostics-empty')).textContent).toMatch(/valid/i);
	});

	it('surfaces failed validation/save requests inline', async () => {
		const state = new YamlEditorState();
		state.open('kind: CHVArchitecture\n');
		const { getByTestId, findByTestId } = render(YamlEditor, {
			props: {
				state,
				schemaEvidence: SCHEMA,
				onValidate: vi.fn().mockRejectedValue(new Error('validation unavailable')),
				onSave: vi.fn(),
				onClose: vi.fn()
			}
		});

		await fireEvent.click(getByTestId('yaml-edit-validate-button'));
		expect((await findByTestId('yaml-edit-error')).textContent).toContain('validation unavailable');
	});

	it('retains the draft and diagnostics when remounted with controller state', async () => {
		const state = new YamlEditorState();
		state.open('kind: CHVArchitecture\n');
		const props = {
			state,
			schemaEvidence: SCHEMA,
			onValidate: vi.fn().mockResolvedValue(INVALID),
			onSave: vi.fn().mockResolvedValue(INVALID),
			onClose: vi.fn()
		};
		const first = render(YamlEditor, { props });
		const edited = 'kind: CHVArchitecture\nunsaved: true\n';
		await fireEvent.input(first.getByTestId('yaml-editor'), { target: { value: edited } });
		await fireEvent.click(first.getByTestId('yaml-edit-validate-button'));
		await waitFor(() =>
			expect(first.getByTestId('yaml-diagnostic-status').textContent).toBe('invalid')
		);
		first.unmount();

		const second = render(YamlEditor, { props });
		expect((second.getByTestId('yaml-editor') as HTMLTextAreaElement).value).toBe(edited);
		expect(second.getByTestId('yaml-diagnostic-status').textContent).toBe('invalid');
		expect(second.getByTestId('finding-code').textContent).toBe('INVALID_CIDR');
	});
});
