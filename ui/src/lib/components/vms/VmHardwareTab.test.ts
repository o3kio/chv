import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/bff/vms.ts', () => ({
	resizeVm: vi.fn(),
	attachVmNic: vi.fn(),
	detachVmNic: vi.fn(),
	replaceVmNic: vi.fn(),
	attachVmIsoMedia: vi.fn(),
	detachVmIsoMedia: vi.fn(),
	updateVmBootOrder: vi.fn()
}));

vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn().mockReturnValue('test-token')
}));

vi.mock('#lib/stores/live-state.svelte.ts', () => ({
	liveState: { invalidateAndRefresh: vi.fn().mockResolvedValue(undefined) }
}));

import { BFFError } from '#lib/bff/client.ts';
import { resizeVm } from '#lib/bff/vms.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
import { toast } from '#lib/stores/toast.svelte.ts';
import { MEMORY_INPUT_BOUNDS, NO_COMPUTE_CHANGE_ERROR } from '#lib/webui/vm-hardware.ts';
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
			runtime_status: 'Stopped',
			explicit_observed_power_state: 'Stopped',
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

function acceptedResize(taskId = 'task-resize-1') {
	return {
		accepted: true,
		task_id: taskId,
		vm_id: 'vm-1',
		summary: 'Resizing VM vm-1'
	};
}

async function renderAndOpen(overrides: Record<string, unknown> = {}) {
	render(VmHardwareTab, { props: { detail: detailFrom(overrides) } });
	await fireEvent.click(screen.getByTestId('compute-edit'));
	const dialog = await screen.findByRole('dialog', { name: 'Edit compute' });
	return {
		dialog,
		cpu: within(dialog).getByLabelText('vCPU') as HTMLInputElement,
		memory: within(dialog).getByLabelText('Memory') as HTMLInputElement,
		unit: within(dialog).getByLabelText('Memory unit') as HTMLSelectElement,
		save: within(dialog).getByRole('button', { name: 'Save' })
	};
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

	it('enables Edit for a stopped VM and sends both changed dimensions with expected_generation', async () => {
		vi.mocked(resizeVm).mockResolvedValue(acceptedResize());
		render(VmHardwareTab, { props: { detail: detailFrom() } });

		const edit = screen.getByTestId('compute-edit');
		expect(edit.getAttribute('aria-disabled')).toBeNull();
		expect(screen.queryByTestId('compute-edit-disabled-reason')).toBeNull();

		await fireEvent.click(edit);
		const dialog = await screen.findByRole('dialog', { name: 'Edit compute' });
		const cpu = within(dialog).getByLabelText('vCPU') as HTMLInputElement;
		const memory = within(dialog).getByLabelText('Memory') as HTMLInputElement;
		const unit = within(dialog).getByLabelText('Memory unit') as HTMLSelectElement;
		expect(cpu.value).toBe('2');
		expect(memory.value).toBe('4');
		expect(unit.value).toBe('GiB');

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

	it('rejects an unchanged submit inline and then sends only cpu_count for a CPU-only change', async () => {
		vi.mocked(resizeVm).mockResolvedValue(acceptedResize());
		const { dialog, cpu, save } = await renderAndOpen();

		await fireEvent.click(save);
		const error = await within(dialog).findByTestId('compute-edit-error');
		expect(error.textContent).toBe(NO_COMPUTE_CHANGE_ERROR);
		expect(resizeVm).not.toHaveBeenCalled();
		expect(screen.getByRole('dialog', { name: 'Edit compute' })).toBeTruthy();

		await fireEvent.input(cpu, { target: { value: '4' } });
		await fireEvent.click(save);
		await waitFor(() =>
			expect(resizeVm).toHaveBeenCalledWith(
				{ vm_id: 'vm-1', cpu_count: 4, expected_generation: 7 },
				'test-token'
			)
		);
		const payload = vi.mocked(resizeVm).mock.calls[0][0];
		expect(payload).not.toHaveProperty('memory_bytes');
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('sends only memory_bytes for a memory-only change and updates unit bounds', async () => {
		vi.mocked(resizeVm).mockResolvedValue(acceptedResize());
		const { dialog, cpu, memory, unit, save } = await renderAndOpen({ memory: '512.0 MiB' });

		expect(cpu.value).toBe('2');
		expect(memory.value).toBe('512');
		expect(unit.value).toBe('MiB');
		expect(memory.min).toBe(MEMORY_INPUT_BOUNDS.MiB.min);
		expect(memory.max).toBe(MEMORY_INPUT_BOUNDS.MiB.max);

		await fireEvent.change(unit, { target: { value: 'GiB' } });
		expect(memory.min).toBe(MEMORY_INPUT_BOUNDS.GiB.min);
		expect(memory.max).toBe(MEMORY_INPUT_BOUNDS.GiB.max);
		await fireEvent.input(memory, { target: { value: '1' } });
		await fireEvent.click(save);

		await waitFor(() =>
			expect(resizeVm).toHaveBeenCalledWith(
				{ vm_id: 'vm-1', memory_bytes: 1024 ** 3, expected_generation: 7 },
				'test-token'
			)
		);
		const payload = vi.mocked(resizeVm).mock.calls[0][0];
		expect(payload).not.toHaveProperty('cpu_count');
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('prefills a small B summary exactly and omits untouched memory from a CPU-only submit', async () => {
		vi.mocked(resizeVm).mockResolvedValue(acceptedResize());
		const { cpu, memory, unit, save } = await renderAndOpen({ memory: '100 B' });

		expect(memory.value).toBe('100');
		expect(unit.value).toBe('B');
		expect(memory.value).not.toBe('0');

		await fireEvent.input(cpu, { target: { value: '3' } });
		await fireEvent.click(save);
		await waitFor(() =>
			expect(resizeVm).toHaveBeenCalledWith(
				{ vm_id: 'vm-1', cpu_count: 3, expected_generation: 7 },
				'test-token'
			)
		);
		expect(vi.mocked(resizeVm).mock.calls[0][0]).not.toHaveProperty('memory_bytes');
	});

	it('allows a CPU-only edit when summary memory is blank or unparseable and the field stays blank', async () => {
		vi.mocked(resizeVm).mockResolvedValue(acceptedResize());
		const { dialog, cpu, memory, save } = await renderAndOpen({ memory: '4 GB' });

		expect(memory.value).toBe('');
		await fireEvent.click(save);
		const error = await within(dialog).findByTestId('compute-edit-error');
		expect(error.textContent).toBe(NO_COMPUTE_CHANGE_ERROR);
		expect(resizeVm).not.toHaveBeenCalled();

		await fireEvent.input(cpu, { target: { value: '4' } });
		await fireEvent.click(save);
		await waitFor(() =>
			expect(resizeVm).toHaveBeenCalledWith(
				{ vm_id: 'vm-1', cpu_count: 4, expected_generation: 7 },
				'test-token'
			)
		);
		expect(vi.mocked(resizeVm).mock.calls[0][0]).not.toHaveProperty('memory_bytes');
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('rounds operator decimal memory entries to whole bytes before submitting', async () => {
		vi.mocked(resizeVm).mockResolvedValue(acceptedResize());
		const { memory, unit, save } = await renderAndOpen();

		expect(unit.value).toBe('GiB');
		await fireEvent.input(memory, { target: { value: '4.2' } });
		await fireEvent.click(save);

		await waitFor(() =>
			expect(resizeVm).toHaveBeenCalledWith(
				{ vm_id: 'vm-1', memory_bytes: 4509715661, expected_generation: 7 },
				'test-token'
			)
		);
		expect(vi.mocked(resizeVm).mock.calls[0][0]).not.toHaveProperty('cpu_count');
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
	});

	it('omits expected_generation without blocking when the summary does not supply one', async () => {
		vi.mocked(resizeVm).mockResolvedValue(acceptedResize());
		const { cpu, save } = await renderAndOpen({ desired_generation: undefined });

		await fireEvent.input(cpu, { target: { value: '4' } });
		await fireEvent.click(save);

		await waitFor(() =>
			expect(resizeVm).toHaveBeenCalledWith({ vm_id: 'vm-1', cpu_count: 4 }, 'test-token')
		);
		const payload = vi.mocked(resizeVm).mock.calls[0][0];
		expect(payload).not.toHaveProperty('memory_bytes');
		expect(payload).not.toHaveProperty('expected_generation');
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
					observed_power_state: 'Paused'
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

	it('disables Edit for an authority Pending state even with stale quiescent observations', async () => {
		render(VmHardwareTab, {
			props: {
				detail: detailFrom({
					power_state: 'Pending',
					power_state_source: 'authority',
					desired_power_state: 'Stopped',
					observed_power_state: 'Stopped'
				})
			}
		});

		const edit = screen.getByTestId('compute-edit');
		expect(edit.getAttribute('aria-disabled')).toBe('true');
		expect(screen.queryByRole('dialog')).toBeNull();
	});

	it('shows the HTTP 409 server rejection detail inline without closing the dialog', async () => {
		vi.mocked(resizeVm).mockRejectedValueOnce(
			new BFFError(
				'vm vm-1 must be stopped before resize (desired_power_state=Running)',
				409,
				'CONFLICT'
			)
		);
		const { dialog, cpu, save } = await renderAndOpen();

		await fireEvent.input(cpu, { target: { value: '4' } });
		await fireEvent.click(save);

		const error = await within(dialog).findByTestId('compute-edit-error');
		expect(error.textContent).toContain('vm vm-1 must be stopped before resize');
		expect(error.textContent).not.toBe('Compute resize failed');
		expect(within(dialog).getByRole('button', { name: 'Save' })).toBeTruthy();
		expect(toast.toasts.some((entry) => entry.message.includes('must be stopped'))).toBe(true);
		expect(resizeVm).toHaveBeenCalledTimes(1);
	});

	it('surfaces a rejected operation response detail inline', async () => {
		vi.mocked(resizeVm).mockResolvedValueOnce({
			accepted: false,
			error_code: 'QUOTA_EXCEEDED',
			error_message: 'vCPU quota exceeded'
		} as never);
		const { dialog, cpu, save } = await renderAndOpen();

		await fireEvent.input(cpu, { target: { value: '4' } });
		await fireEvent.click(save);

		const error = await within(dialog).findByTestId('compute-edit-error');
		expect(error.textContent).toContain('vCPU quota exceeded');
		expect(error.textContent).not.toBe('Compute resize failed');
		expect(operationOutcomes.entries.some((entry) => entry.errorCode === 'QUOTA_EXCEEDED')).toBe(
			true
		);
		expect(within(dialog).getByRole('button', { name: 'Save' })).toBeTruthy();
	});

	it('keeps a persistent ambiguous outcome notice for a timed-out request', async () => {
		vi.mocked(resizeVm).mockRejectedValueOnce(new BFFError('Request timed out', 0, 'TIMEOUT'));
		const { dialog, cpu, save } = await renderAndOpen();

		await fireEvent.input(cpu, { target: { value: '4' } });
		await fireEvent.click(save);

		const notice = await within(dialog).findByTestId('operation-outcome');
		expect(notice.getAttribute('data-phase')).toBe('ambiguous');
		expect(notice.textContent).toContain('Request timed out');
		expect(notice.textContent).toContain('No success or failure is confirmed');
		expect(within(dialog).getByRole('button', { name: 'Close' })).toBeTruthy();
		expect(within(dialog).queryByRole('button', { name: 'Save' })).toBeNull();
		expect(operationOutcomes.entries.some((entry) => entry.phase === 'ambiguous')).toBe(true);
	});

	it('keeps a persistent refresh-unknown outcome notice when state refresh fails', async () => {
		vi.mocked(resizeVm).mockResolvedValueOnce(acceptedResize());
		vi.mocked(liveState.invalidateAndRefresh).mockRejectedValueOnce(new Error('inventory 503'));
		const { dialog, cpu, save } = await renderAndOpen();

		await fireEvent.input(cpu, { target: { value: '4' } });
		await fireEvent.click(save);

		const notice = await within(dialog).findByTestId('operation-outcome');
		expect(notice.getAttribute('data-phase')).toBe('refresh-unknown');
		expect(notice.textContent).toContain('inventory 503');
		expect(notice.textContent).toContain('Displayed data may be stale');
		expect(within(dialog).getByTestId('operation-refresh')).toBeTruthy();
		expect(within(dialog).getByRole('button', { name: 'Close' })).toBeTruthy();
		expect(operationOutcomes.entries.some((entry) => entry.phase === 'refresh-unknown')).toBe(true);
		expect(toast.toasts.some((entry) => entry.type === 'success')).toBe(false);
	});

	it('keeps a persistent terminal-failure outcome notice with server details', async () => {
		vi.mocked(resizeVm).mockResolvedValueOnce({
			accepted: true,
			task_id: 'task-resize-failed',
			vm_id: 'vm-1',
			summary: 'Resizing VM vm-1',
			recorded_status: 'Failed',
			error_code: 'RESIZE_FAILED',
			error_message: 'quota exhausted during placement'
		} as never);
		const { dialog, cpu, save } = await renderAndOpen();

		await fireEvent.input(cpu, { target: { value: '4' } });
		await fireEvent.click(save);

		const notice = await within(dialog).findByTestId('operation-outcome');
		expect(notice.getAttribute('data-phase')).toBe('terminal-failure');
		expect(notice.textContent).toContain('quota exhausted during placement');
		expect(notice.textContent).toContain('RESIZE_FAILED');
		expect(within(dialog).getByRole('button', { name: 'Close' })).toBeTruthy();
		expect(liveState.invalidateAndRefresh).not.toHaveBeenCalled();
	});
});
