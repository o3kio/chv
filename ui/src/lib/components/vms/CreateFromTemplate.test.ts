import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { CloudInitTemplate, VMTemplate } from '#lib/api/types.ts';

const api = vi.hoisted(() => ({
	cloneFromTemplate: vi.fn(),
	listCloudInitTemplates: vi.fn(),
	renderCloudInitTemplate: vi.fn()
}));

vi.mock('#lib/api/client.ts', () => ({
	createAPIClient: vi.fn(() => api),
	getStoredToken: vi.fn(() => '')
}));

vi.mock('#lib/stores/mutation.svelte.ts', () => ({
	mutateWithRefresh: vi.fn(async (mutator: () => Promise<unknown>) => mutator()),
	isMutationOutcomeError: vi.fn(() => false)
}));

vi.mock('#lib/stores/operation-outcome.svelte.ts', () => ({
	operationOutcomes: {
		byOperationId: vi.fn(),
		byKey: vi.fn()
	}
}));

vi.mock('#lib/webui/vm-operation-context.ts', () => ({
	createVmOperationContext: vi.fn((name: string) => ({ action: 'CreateVm', targetLabel: name }))
}));

import CreateFromTemplate from './CreateFromTemplate.svelte';

const cloudInitTemplate: CloudInitTemplate = {
	id: 'ci-1',
	name: 'web-init',
	content: '#cloud-config\nhostname: {{hostname}}\n',
	variables: ['hostname'],
	created_at: ''
};

const template: VMTemplate = {
	id: 'tpl-1',
	node_id: 'node-1',
	name: 'ubuntu-web',
	vcpu: 2,
	memory_mb: 2048,
	image_id: 'img-1',
	network_id: 'net-1',
	storage_pool_id: '',
	cloud_init_config: '#cloud-config\nhostname: template-default\n',
	created_at: ''
};

function renderModal(overrides: Record<string, unknown> = {}) {
	const onSuccess = vi.fn();
	render(CreateFromTemplate, {
		props: {
			open: true,
			template,
			images: [],
			networks: [],
			onSuccess,
			...overrides
		}
	});
	return { onSuccess };
}

async function waitForCloudInitTemplates() {
	await waitFor(() => {
		expect(screen.getByRole('option', { name: 'web-init' })).toBeTruthy();
	});
}

async function enterName(name = 'clone-01') {
	await fireEvent.input(screen.getByLabelText(/Instance name/), { target: { value: name } });
}

describe('CreateFromTemplate cloud-init payload', () => {
	beforeEach(() => {
		vi.mocked(api.cloneFromTemplate).mockReset().mockResolvedValue({ vm_id: 'vm-1' });
		vi.mocked(api.listCloudInitTemplates).mockReset().mockResolvedValue([cloudInitTemplate]);
		vi.mocked(api.renderCloudInitTemplate)
			.mockReset()
			.mockImplementation(async (_templateId: string, input: { variables: Record<string, string> }) => ({
				template_id: 'ci-1',
				rendered: `#cloud-config\nhostname: ${input.variables.hostname ?? ''}\nliteral: {{hostname}}\n`,
				variables: input.variables
			}));
	});

	afterEach(() => {
		cleanup();
	});

	it('submits the exact reviewed rendered script as custom_user_data without template variables', async () => {
		renderModal();
		await waitForCloudInitTemplates();
		await enterName();

		await fireEvent.change(screen.getByLabelText('Cloud-init template'), {
			target: { value: 'ci-1' }
		});
		await waitFor(() =>
			expect(api.renderCloudInitTemplate).toHaveBeenCalledWith('ci-1', { variables: {} })
		);
		await fireEvent.input(screen.getByLabelText('hostname'), {
			target: { value: 'web-01' }
		});

		const expectedPayload =
			'#cloud-config\nhostname: web-01\nliteral: {{hostname}}\n';
		await waitFor(() => {
			expect(api.renderCloudInitTemplate).toHaveBeenLastCalledWith('ci-1', {
				variables: { hostname: 'web-01' }
			});
			expect(screen.getByTestId('exact-cloud-init-payload').textContent?.trim()).toBe(
				expectedPayload.trim()
			);
		});

		const submit = screen.getByRole('button', { name: 'Create instance' });
		expect((submit as HTMLButtonElement).disabled).toBe(false);
		await fireEvent.click(submit);

		await waitFor(() => expect(api.cloneFromTemplate).toHaveBeenCalledTimes(1));
		expect(api.cloneFromTemplate).toHaveBeenCalledWith('tpl-1', {
			name: 'clone-01',
			variables: {},
			custom_user_data: expectedPayload
		});
	});

	it('clears template variables and submits the raw default when the selector returns to none', async () => {
		renderModal();
		await waitForCloudInitTemplates();
		await enterName('fallback-01');

		const selector = screen.getByLabelText('Cloud-init template');
		await fireEvent.change(selector, { target: { value: 'ci-1' } });
		await waitFor(() =>
			expect(api.renderCloudInitTemplate).toHaveBeenCalledWith('ci-1', { variables: {} })
		);
		await fireEvent.input(screen.getByLabelText('hostname'), {
			target: { value: 'web-01' }
		});
		await waitFor(() =>
			expect(screen.getByTestId('exact-cloud-init-payload').textContent).toContain(
				'hostname: web-01'
			)
		);

		await fireEvent.change(selector, { target: { value: '' } });
		await waitFor(() => expect(screen.queryByLabelText('hostname')).toBeNull());
		expect(screen.queryByText(/hostname: web-01/)).toBeNull();

		await fireEvent.click(screen.getByRole('button', { name: 'Show preview' }));
		expect(screen.getByText(/hostname: template-default/)).toBeTruthy();

		const submit = screen.getByRole('button', { name: 'Create instance' });
		await waitFor(() => expect((submit as HTMLButtonElement).disabled).toBe(false));
		await fireEvent.click(submit);

		await waitFor(() => expect(api.cloneFromTemplate).toHaveBeenCalledTimes(1));
		expect(api.cloneFromTemplate).toHaveBeenCalledWith('tpl-1', {
			name: 'fallback-01',
			variables: {},
			custom_user_data: undefined
		});
	});

	it('blocks submission when rendering fails and recovers through the retry control', async () => {
		vi.mocked(api.renderCloudInitTemplate).mockRejectedValueOnce(
			new Error('renderer unavailable')
		);
		renderModal();
		await waitForCloudInitTemplates();
		await enterName();

		await fireEvent.change(screen.getByLabelText('Cloud-init template'), {
			target: { value: 'ci-1' }
		});

		expect(
			await screen.findByText(/Could not render selected cloud-init template: renderer unavailable/)
		).toBeTruthy();
		const submit = screen.getByRole('button', { name: 'Create instance' }) as HTMLButtonElement;
		expect(submit.disabled).toBe(true);
		await fireEvent.click(submit);
		expect(api.cloneFromTemplate).not.toHaveBeenCalled();

		await fireEvent.click(screen.getByRole('button', { name: 'Retry preview' }));
		await waitFor(() => {
			expect(screen.getByTestId('exact-cloud-init-payload')).toBeTruthy();
			expect(submit.disabled).toBe(false);
		});
	});

	it('submits custom user data with no template variables', async () => {
		renderModal();
		await waitForCloudInitTemplates();
		await enterName('custom-01');
		await fireEvent.click(screen.getByLabelText('Custom user data'));

		const custom = '#cloud-config\npackages:\n  - nginx\n';
		await fireEvent.input(screen.getByLabelText('Custom user data', { selector: 'textarea' }), {
			target: { value: custom }
		});
		const submit = screen.getByRole('button', { name: 'Create instance' });
		await waitFor(() => expect((submit as HTMLButtonElement).disabled).toBe(false));
		await fireEvent.click(submit);

		await waitFor(() => expect(api.cloneFromTemplate).toHaveBeenCalledTimes(1));
		expect(api.cloneFromTemplate).toHaveBeenCalledWith('tpl-1', {
			name: 'custom-01',
			variables: {},
			custom_user_data: custom
		});
	});

	it('keeps template reference warnings, retry and setup links visible while preserving the name', async () => {
		const onRetryImages = vi.fn();
		const onRetryNetworks = vi.fn();
		renderModal({
			imagesStatus: 'error',
			imagesError: 'image registry unavailable',
			networksStatus: 'ready',
			networks: [],
			onRetryImages,
			onRetryNetworks
		});
		await waitForCloudInitTemplates();
		await enterName('keep-me');

		expect(
			screen.getByText(
				'Image inventory could not be loaded: image registry unavailable. Cannot verify this reference.'
			)
		).toBeTruthy();
		expect(
			screen.getByText(
				'Referenced network "net-1" is not available because the network inventory is empty.'
			)
		).toBeTruthy();
		await fireEvent.click(screen.getByRole('button', { name: 'Retry images' }));
		await fireEvent.click(screen.getByRole('button', { name: 'Retry networks' }));
		expect(onRetryImages).toHaveBeenCalledTimes(1);
		expect(onRetryNetworks).toHaveBeenCalledTimes(1);
		expect(screen.getByRole('link', { name: 'Open Images' }).getAttribute('href')).toBe(
			'/images'
		);
		expect(screen.getByRole('link', { name: 'Open Networks' }).getAttribute('href')).toBe(
			'/networks'
		);
		expect((screen.getByLabelText(/Instance name/) as HTMLInputElement).value).toBe('keep-me');
	});
});
