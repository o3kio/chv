import { cleanup, fireEvent, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import CreateVMTemplateModal from './CreateVMTemplateModal.svelte';

const baseProps = {
	open: true,
	newTemplateName: '',
	newTemplateDescription: '',
	selectedVMId: '',
	selectedCloudInitId: '',
	creatingTemplate: false,
	vms: [],
	cloudInitTemplates: [],
	handleCreateVMTemplate: vi.fn()
};

afterEach(() => {
	cleanup();
});

describe('CreateVMTemplateModal source instance states', () => {
	it('shows a load error with targeted retry instead of the empty-inventory copy', async () => {
		const onRetryVms = vi.fn();
		render(CreateVMTemplateModal, {
			props: {
				...baseProps,
				vmsStatus: 'error',
				vmsError: 'vm list unavailable',
				onRetryVms
			}
		});

		expect(screen.getByRole('alert').textContent).toContain(
			'Source instances could not be loaded: vm list unavailable'
		);
		expect(screen.queryByText(/No instances available/)).toBeNull();
		await fireEvent.click(screen.getByRole('button', { name: 'Retry instances' }));
		expect(onRetryVms).toHaveBeenCalledTimes(1);
	});

	it('shows the empty-inventory copy only when the source list genuinely loaded empty', () => {
		render(CreateVMTemplateModal, {
			props: { ...baseProps, vmsStatus: 'ready' }
		});

		expect(
			screen.getByText(
				'No instances available. Create an instance first to use as a template.'
			)
		).toBeTruthy();
		expect(screen.queryByRole('alert')).toBeNull();
	});

	it('shows a loading status while source instances are pending', () => {
		render(CreateVMTemplateModal, {
			props: { ...baseProps, vmsStatus: 'loading' }
		});

		expect(screen.getByRole('status').textContent).toContain('Loading instances');
		expect(screen.queryByText(/No instances available/)).toBeNull();
	});
});
