import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/bff/vms.ts', () => ({
	resizeVm: vi.fn()
}));

vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn().mockReturnValue('test-token')
}));

vi.mock('#lib/stores/live-state.svelte.ts', () => ({
	liveState: { invalidateAndRefresh: vi.fn().mockResolvedValue(undefined) }
}));

import { resizeVm } from '#lib/bff/vms.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
import { toast } from '#lib/stores/toast.svelte.ts';
import { buildDetailModel, type VmDetailModel } from '#lib/webui/vm-detail-model.ts';
import VmHardwareTab from './VmHardwareTab.svelte';

function detailFrom(overrides: Record<string, unknown> = {}): VmDetailModel {
	return buildDetailModel(
		{
			vm_id: 'vm-1',
			name: 'web-server',
			node_id: 'node-1',
			power_state: 'Stopped',
			desired_power_state: 'Stopped',
			desired_generation: 7,
			observed_power_state: 'Stopped',
			power_state_source: 'observed',
			health: 'healthy',
			cpu: '2',
			memory: '4.0 GiB',
			recent_tasks: [],
			attached_volumes: [],
			attached_nics: [],
			snapshot_count: 0,
			...overrides
		},
		'hardware'
	);
}

describe('VmHardwareTab', () => {
	beforeEach(() => {
		vi.mocked(resizeVm).mockReset();
		vi.mocked(liveState.invalidateAndRefresh).mockReset().mockResolvedValue(undefined);
		operationOutcomes.clear();
		toast.clear();
	});

	afterEach(() => {
		cleanup();
		toast.clear();
	});

	it('keeps the unedited configuration fields truthfully visible alongside Compute', () => {
		render(VmHardwareTab, { props: { detail: detailFrom() } });

		const compute = screen.getByRole('heading', { name: 'Compute' }).closest('section')!;
		expect(within(compute).getByText('vCPUs')).toBeTruthy();
		expect(within(compute).getByText('2')).toBeTruthy();
		expect(within(compute).getByText('Allocated memory')).toBeTruthy();
		expect(within(compute).getByText('4.0 GiB')).toBeTruthy();

		const config = screen.getByRole('heading', { name: 'Instance configuration' }).closest('section')!;
		expect(within(config).getByText('Desired generation')).toBeTruthy();
		expect(within(config).getByText('7')).toBeTruthy();
		expect(within(config).queryByText('vCPUs')).toBeNull();
	});

	it('enables Edit for a stopped VM and sends the exact resize payload with expected_generation', async () => {
		vi.mocked(resizeVm).mockResolvedValue({
			accepted: true,
			task_id: 'task-resize-1',
			vm_id: 'vm-1',
			summary: 'Resizing VM vm-1'
		});
		render(VmHardwareTab, { props: { detail: detailFrom() } });

		const edit = screen.getByTestId('compute-edit');
		expect(edit.getAttribute('aria-disabled')).toBeNull();
		expect(screen.queryByTestId('compute-edit-disabled-reason')).toBeNull();

		await fireEvent.click(edit);
		const dialog = await screen.findByRole('dialog', { name: 'Edit compute' });
		const cpu = within(dialog).getByLabelText('vCPU') as HTMLInputElement;
		const memory = within(dialog).getByLabelText('Memory (GiB)') as HTMLInputElement;
		expect(cpu.value).toBe('2');
		expect(memory.value).toBe('4');

		await fireEvent.input(cpu, { target: { value: '4' } });
		await fireEvent.input(memory, { target: { value: '8' } });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Save' }));

		await waitFor(() =>
			expect(resizeVm).toHaveBeenCalledWith(
				{
					vm_id: 'vm-1',
					cpu_count: 4,
					memory_bytes: 8 * 1024 ** 3,
					expected_generation: 7
				},
				'test-token'
			)
		);
		await waitFor(() =>
			expect(liveState.invalidateAndRefresh).toHaveBeenCalledWith({
				patterns: ['vms:'],
				sidebar: true,
				detailId: 'vm-1',
				delayMs: undefined
			})
		);
		expect(operationOutcomes.byOperationId('task-resize-1')?.phase).toBe('accepted-running');
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('keeps Edit visible and focusable with the exact backend reason while running', async () => {
		render(VmHardwareTab, {
			props: {
				detail: detailFrom({
					power_state: 'Running',
					desired_power_state: 'Running',
					observed_power_state: 'Running'
				})
			}
		});

		const edit = screen.getByTestId('compute-edit') as HTMLButtonElement;
		expect(edit.getAttribute('aria-disabled')).toBe('true');
		expect(edit.hasAttribute('disabled')).toBe(false);
		edit.focus();
		expect(document.activeElement).toBe(edit);
		expect(screen.getByTestId('compute-edit-disabled-reason').textContent).toContain(
			'Live CPU/memory change is not supported; stop the instance first'
		);

		await fireEvent.click(edit);
		expect(screen.queryByRole('dialog')).toBeNull();
		expect(resizeVm).not.toHaveBeenCalled();
	});

	it('disables Edit when desired and observed disagree', async () => {
		render(VmHardwareTab, {
			props: {
				detail: detailFrom({
					desired_power_state: 'Stopped',
					observed_power_state: 'Running'
				})
			}
		});

		const edit = screen.getByTestId('compute-edit');
		expect(edit.getAttribute('aria-disabled')).toBe('true');
		expect(screen.getByTestId('compute-edit-disabled-reason').textContent).toContain(
			'Live CPU/memory change is not supported; stop the instance first'
		);
		await fireEvent.click(edit);
		expect(screen.queryByRole('dialog')).toBeNull();
	});
});
