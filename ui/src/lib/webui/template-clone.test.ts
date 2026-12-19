import { describe, expect, it } from 'vitest';
import {
	buildTemplateCloneCloudInitPayload,
	templateReferenceState
} from './template-clone.ts';

const baseInput = {
	useCustomUserData: false,
	customUserData: '',
	cloudInitTemplateId: '',
	cloudInitVars: {},
	renderedPreview: '',
	previewLoading: false,
	previewError: '',
	templateDefaultUserData: '#cloud-config\npackages:\n  - default\n'
};

describe('template clone cloud-init payload', () => {
	it('submits the exact rendered selected template as custom_user_data with no variables', () => {
		const rendered =
			'#cloud-config\nhostname: web-01\nnote: literal {{hostname}} stays intact\n';
		const payload = buildTemplateCloneCloudInitPayload({
			...baseInput,
			cloudInitTemplateId: 'ci-1',
			cloudInitVars: { hostname: 'web-01' },
			renderedPreview: rendered
		});
		expect(payload.error).toBeUndefined();
		expect(payload.variables).toEqual({});
		expect(payload.custom_user_data).toBe(rendered);
		expect(payload.reviewedUserData).toBe(rendered);
	});

	it('blocks submission while the selected template is still rendering or failed', () => {
		const loading = buildTemplateCloneCloudInitPayload({
			...baseInput,
			cloudInitTemplateId: 'ci-1',
			previewLoading: true
		});
		expect(loading.error).toContain('still rendering');

		const failed = buildTemplateCloneCloudInitPayload({
			...baseInput,
			cloudInitTemplateId: 'ci-1',
			previewError: 'renderer unavailable'
		});
		expect(failed.error).toContain('renderer unavailable');
	});

	it('keeps custom user data authoritative with no template variables', () => {
		const custom = '#cloud-config\npackages:\n  - nginx\n';
		const payload = buildTemplateCloneCloudInitPayload({
			...baseInput,
			useCustomUserData: true,
			customUserData: custom,
			cloudInitTemplateId: 'ci-1',
			cloudInitVars: { hostname: 'ignored' },
			renderedPreview: '#cloud-config\nignored\n'
		});
		expect(payload).toEqual({
			variables: {},
			custom_user_data: custom,
			reviewedUserData: custom
		});
	});

	it('preserves template-default variables when no cloud-init template is selected', () => {
		const vars = { hostname: 'web-01' };
		const payload = buildTemplateCloneCloudInitPayload({
			...baseInput,
			cloudInitVars: vars
		});
		expect(payload.error).toBeUndefined();
		expect(payload.variables).toEqual(vars);
		expect(payload.custom_user_data).toBeUndefined();
		expect(payload.reviewedUserData).toBe(baseInput.templateDefaultUserData);
	});
});

describe('template reference state', () => {
	it('distinguishes unreferenced, loading, error, found, empty and missing inventories', () => {
		expect(templateReferenceState('', [], 'ready')).toBe('not-referenced');
		expect(templateReferenceState('default', [], 'ready')).toBe('not-referenced');
		expect(templateReferenceState('img-1', [], 'idle')).toBe('loading');
		expect(templateReferenceState('img-1', [], 'loading')).toBe('loading');
		expect(templateReferenceState('img-1', [], 'error')).toBe('error');
		expect(templateReferenceState('img-1', ['img-1'], 'ready')).toBe('found');
		expect(templateReferenceState('img-1', [], 'ready')).toBe('empty');
		expect(templateReferenceState('img-1', ['img-2'], 'ready')).toBe('missing');
	});
});
