import { render, screen, cleanup, fireEvent } from '@testing-library/svelte';
import { describe, expect, it, afterEach, vi } from 'vitest';
import NodeLifecycleDialog from './NodeLifecycleDialog.svelte';
import type { NodeHostedVm } from '#lib/bff/types.ts';

const workloads: NodeHostedVm[] = [
	{
		vm_id: 'vm-1',
		name: 'web-server',
		power_state: 'Running',
		observed_power_state: 'Running',
		power_state_source: 'observed',
		health: 'healthy',
		cpu: '2',
		memory: '4 GB'
	},
	{
		vm_id: 'vm-2',
		name: 'db-server',
		power_state: 'Stopped',
		observed_power_state: 'Stopped',
		power_state_source: 'observed',
		health: 'healthy',
		cpu: '4',
		memory: '8 GB'
	}
];

describe('NodeLifecycleDialog', () => {
	afterEach(() => {
		cleanup();
	});

	function renderDialog(action: 'drain' | 'enter_maintenance' | 'remove', opts: { busy?: boolean } = {}) {
		const onConfirm = vi.fn();
		const onCancel = vi.fn();
		render(NodeLifecycleDialog, {
			props: {
				open: true,
				action,
				nodeId: 'node-1',
				nodeName: 'hv-01',
				workloads,
				busy: opts.busy ?? false,
				onConfirm,
				onCancel
			}
		});
		return { onConfirm, onCancel };
	}

	it('drain confirms affected workloads and the currently supported stop opt-in behavior', async () => {
		const { onConfirm } = renderDialog('drain');
		expect(screen.getByText(/Drain host hv-01 \(node-1\)/)).toBeTruthy();
		expect(screen.getByText('Affected instances (2)')).toBeTruthy();
		expect(screen.getByText(/web-server \(vm-1\) — Running/)).toBeTruthy();
		expect(screen.getByText(/db-server \(vm-2\) — Stopped/)).toBeTruthy();
		expect(screen.getByText(/control plane refuses the request unless you opt in/i)).toBeTruthy();
		expect(screen.getByText(/Affected instances may block drain until you allow stopping them/i)).toBeTruthy();

		const checkbox = screen.getByLabelText(/Allow CHV to stop affected instances/i);
		await fireEvent.click(checkbox);
		await fireEvent.click(screen.getByRole('button', { name: /^Drain host$/ }));
		expect(onConfirm).toHaveBeenCalledWith({
			allow_workload_stop: true,
			force: false,
			reason: ''
		});
	});

	it('maintenance explains that forcing bypasses the workload check without stopping workloads', async () => {
		const { onConfirm } = renderDialog('enter_maintenance');
		expect(screen.getByText(/Forcing does not stop instances/i)).toBeTruthy();
		expect(screen.getByText(/Affected instances may block maintenance unless you force it with a reason/i)).toBeTruthy();

		await fireEvent.click(screen.getByLabelText(/Force maintenance while instances may still run/i));
		const confirm = screen.getByRole('button', { name: /^Enter maintenance$/ }) as HTMLButtonElement;
		expect(confirm.disabled).toBe(true);
		expect(screen.getByText('Enter a reason to continue.')).toBeTruthy();

		const reasonInput = screen.getByPlaceholderText(/kernel upgrade/i);
		await fireEvent.input(reasonInput, { target: { value: 'kernel upgrade' } });
		expect(confirm.disabled).toBe(false);
		await fireEvent.click(confirm);
		expect(onConfirm).toHaveBeenCalledWith({
			allow_workload_stop: false,
			force: true,
			reason: 'kernel upgrade'
		});
	});

	it('remove requires reason/typed node ID and states supported drain, stop, and identity behavior', async () => {
		const { onConfirm } = renderDialog('remove');
		expect(screen.getByText(/Remove host hv-01 \(node-1\)/)).toBeTruthy();
		expect(screen.getByText(/tombstones the host identity, and revokes its certificate/i)).toBeTruthy();
		expect(screen.getAllByText(/host ID cannot be reused/i).length).toBeGreaterThan(0);
		expect(screen.getByText(/legacy hosts\s+attempt a graceful stop and escalate to force-stop/i)).toBeTruthy();
		expect(screen.getByText(/core-managed\s+hosts wait for graceful stops and never force-stop/i)).toBeTruthy();

		const confirm = screen.getByRole('button', { name: /^Remove host$/ }) as HTMLButtonElement;
		expect(confirm.disabled).toBe(true);
		expect(screen.getByText('Type the host ID (node-1) to confirm.')).toBeTruthy();

		await fireEvent.input(screen.getByPlaceholderText(/hardware decommission/i), {
			target: { value: 'hardware refresh' }
		});
		await fireEvent.input(screen.getByPlaceholderText('node-1'), { target: { value: 'node-1' } });
		expect(confirm.disabled).toBe(false);

		await fireEvent.click(
			screen.getByLabelText(/Opt in to stopping affected instances before removal/i)
		);
		await fireEvent.click(confirm);
		expect(onConfirm).toHaveBeenCalledWith({
			allow_workload_stop: true,
			force: false,
			reason: 'hardware refresh'
		});
	});

	it('shows a visible explanation while busy', () => {
		renderDialog('drain', { busy: true });
		expect(screen.getByText('Operation in progress; wait for it to finish.')).toBeTruthy();
		expect((screen.getByRole('button', { name: /^Working…$/ }) as HTMLButtonElement).disabled).toBe(true);
	});
});
