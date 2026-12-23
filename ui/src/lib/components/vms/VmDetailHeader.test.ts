import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/env/public', () => ({ PUBLIC_CHV_API_BASE_URL: '' }));
vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: () => 'token-123'
}));
vi.mock('#lib/bff/vms.ts', () => ({
	updateVmMetadata: vi.fn()
}));
vi.mock('#lib/stores/mutation.svelte.ts', async () => {
	const actual = await vi.importActual<typeof import('#lib/stores/mutation.svelte.ts')>(
		'#lib/stores/mutation.svelte.ts'
	);
	return {
		...actual,
		mutateWithRefresh: vi.fn()
	};
});

import { updateVmMetadata } from '#lib/bff/vms.ts';
import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
import VmDetailHeader from './VmDetailHeader.svelte';

function renderHeader(overrides: Record<string, unknown> = {}) {
	return render(VmDetailHeader, {
		props: {
			vmId: 'vm-1',
			title: 'web-server',
			eyebrow: 'Instance ID vm-1',
			statusLabel: 'Running',
			statusValue: 'running',
			statusSource: 'observed',
			tone: 'healthy',
			parentLabel: 'Instances',
			parentHref: '/vms',
			instanceActions: [],
			onAction: vi.fn(),
			description: 'Operator note',
			labels: { env: 'prod' },
			desiredGeneration: 7,
			canEditMetadata: true,
			...overrides
		}
	});
}

describe('VmDetailHeader metadata actions', () => {
	beforeEach(() => {
		vi.mocked(updateVmMetadata).mockReset();
		vi.mocked(mutateWithRefresh).mockReset();
		vi.mocked(mutateWithRefresh).mockImplementation(async (fn) => {
			await fn();
			return { accepted: true } as never;
		});
		vi.mocked(updateVmMetadata).mockResolvedValue({
			accepted: true,
			task_id: 'task-1',
			vm_id: 'vm-1',
			summary: 'Updating VM metadata'
		});
	});

	afterEach(() => cleanup());

	it('renames inline with validation, pending disabled state, and refresh-scoped mutation', async () => {
		renderHeader();
		expect(screen.getByText('Operator note')).toBeTruthy();

		await fireEvent.click(screen.getByRole('button', { name: 'Rename instance' }));
		const input = screen.getByLabelText('Instance display name');
		await fireEvent.input(input, { target: { value: 'bad!name' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Save' }));
		expect(screen.getByTestId('rename-error').textContent).toContain('letters, digits');

		let resolveUpdate!: (value: unknown) => void;
		vi.mocked(updateVmMetadata).mockImplementation(
			() =>
				new Promise((resolve) => {
					resolveUpdate = resolve;
				}) as never
		);
		await fireEvent.input(input, { target: { value: 'renamed-vm' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Save' }));
		await waitFor(() => expect(updateVmMetadata).toHaveBeenCalledTimes(1));
		expect(input.hasAttribute('disabled')).toBe(true);
		expect(screen.getByRole('button', { name: 'Cancel' }).hasAttribute('disabled')).toBe(true);

		expect(vi.mocked(updateVmMetadata).mock.calls[0]?.[0]).toEqual({
			vm_id: 'vm-1',
			name: 'renamed-vm',
			expected_generation: 7
		});
		expect(vi.mocked(mutateWithRefresh).mock.calls[0]?.[1]).toMatchObject({
			patterns: ['vms:'],
			detailId: 'vm-1',
			throwOnRefreshFailure: true,
			operation: { action: 'UpdateVmMetadata', targetId: 'vm-1' }
		});

		resolveUpdate({
			accepted: true,
			task_id: 'task-1',
			vm_id: 'vm-1',
			summary: 'Updating VM metadata'
		});
		await waitFor(() =>
			expect(screen.queryByLabelText('Instance display name')).toBeNull()
		);
	});

	it('disables metadata editing truthfully when the role is insufficient', () => {
		renderHeader({ canEditMetadata: false });
		const rename = screen.getByRole('button', { name: 'Rename instance' });
		const edit = screen.getByRole('button', { name: 'Edit metadata' });
		expect(rename.hasAttribute('disabled')).toBe(true);
		expect(edit.hasAttribute('disabled')).toBe(true);
		expect(edit.getAttribute('title')).toBe('Requires operator or admin role');
	});

	it('opens the description/labels editor from the header', async () => {
		renderHeader();
		await fireEvent.click(screen.getByRole('button', { name: 'Edit metadata' }));
		const dialog = screen.getByRole('dialog', { name: 'Edit metadata' });
		expect(dialog).toBeTruthy();
		expect((screen.getByLabelText('Description') as HTMLInputElement).value).toBe('Operator note');
		expect((screen.getByLabelText('Label key 1') as HTMLInputElement).value).toBe('env');
		expect((screen.getByLabelText('Label value 1') as HTMLInputElement).value).toBe('prod');
	});
});
