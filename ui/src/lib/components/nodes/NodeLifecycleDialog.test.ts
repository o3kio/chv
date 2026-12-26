import { render, screen, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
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

	function renderDialog(
		action: 'drain' | 'enter_maintenance' | 'remove',
		opts: {
			busy?: boolean;
			onConfirm?: (opts: {
				allow_workload_stop: boolean;
				force: boolean;
				reason: string;
			}) => void | boolean | Promise<void | boolean>;
		} = {}
	) {
		const onConfirm = opts.onConfirm ? vi.fn(opts.onConfirm) : vi.fn();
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

	it('drain confirms affected instances and the currently supported stop opt-in behavior', async () => {
		const { onConfirm } = renderDialog('drain');
		expect(screen.getByText(/Drain host hv-01 \(node-1\)/)).toBeTruthy();
		expect(screen.getByText('Affected instances (2)')).toBeTruthy();
		expect(screen.getByText(/web-server \(vm-1\) — Running/)).toBeTruthy();
		expect(screen.getByText(/db-server \(vm-2\) — Stopped/)).toBeTruthy();
		const normalized = (element: HTMLElement) =>
			(element.textContent ?? '').replace(/\s+/g, ' ');
		const description = normalized(
			screen.getByText(/Drain pauses new placement on this host/i)
		);
		expect(description).toContain(
			'preflight-clean migratable instances still follow the re-home path'
		);
		expect(description).toContain(
			'stop opt-in only explicitly stops preflight-refused or Blocked instances'
		);
		expect(description).toContain(
			'failed/rolled-back/cancelled outcomes are neither migrated nor stopped'
		);
		expect(description).toContain(
			'On legacy hosts, the control plane refuses the request unless you opt in'
		);
		const note = normalized(screen.getByText(/Without the stop opt-in/i));
		expect(note).toContain(
			'core-managed hosts keep preflight-refused or Blocked instances running'
		);
		expect(note).toContain(
			'preflight-clean migratable instances still follow the re-home path'
		);
		expect(note).toContain(
			'Legacy hosts may block drain until you opt in to stopping affected instances'
		);
		expect(note).toContain('Volumes are not deleted');

		const label = normalized(
			screen.getByText(/On core-managed hosts, stop opt-in/i)
		);
		expect(label).toContain(
			'On core-managed hosts, stop opt-in explicitly stops only preflight-refused or Blocked instances'
		);
		expect(label).toContain(
			'preflight-clean migratable instances still re-home (failed/rolled-back/cancelled outcomes are neither migrated nor stopped)'
		);
		expect(label).toContain(
			'On legacy hosts, opt-in stops affected instances (graceful stop; causes downtime)'
		);
		const checkbox = screen.getByLabelText(
			/On core-managed hosts, stop opt-in explicitly stops only preflight-refused or Blocked instances/i
		);
		await fireEvent.click(checkbox);
		await fireEvent.click(screen.getByRole('button', { name: /^Drain host$/ }));
		expect(onConfirm).toHaveBeenCalledWith({
			allow_workload_stop: true,
			force: false,
			reason: ''
		});
	});

	it('maintenance explains that forcing bypasses the instance check without stopping instances', async () => {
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

	it('remove requires reason/typed host ID and states supported drain, stop, and identity behavior', async () => {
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

	it('keeps the dialog and operator input open when the handler returns false', async () => {
		renderDialog('remove', { onConfirm: async () => false });
		const reasonInput = screen.getByPlaceholderText(/hardware decommission/i) as HTMLInputElement;
		const nodeIdInput = screen.getByPlaceholderText('node-1') as HTMLInputElement;
		const optIn = screen.getByLabelText(/Opt in to stopping affected instances before removal/i) as HTMLInputElement;
		await fireEvent.input(reasonInput, { target: { value: 'hardware refresh' } });
		await fireEvent.input(nodeIdInput, { target: { value: 'node-1' } });
		await fireEvent.click(optIn);
		const confirm = screen.getByRole('button', { name: /^Remove host$/ }) as HTMLButtonElement;
		await fireEvent.click(confirm);
		await waitFor(() => expect(confirm.disabled).toBe(false));
		expect(screen.getByRole('dialog')).toBeTruthy();
		expect(reasonInput.value).toBe('hardware refresh');
		expect(nodeIdInput.value).toBe('node-1');
		expect(optIn.checked).toBe(true);
	});

	it('keeps the dialog and operator input open when the handler rejects', async () => {
		renderDialog('remove', {
			onConfirm: async () => {
				throw new Error('mutation failed');
			}
		});
		const reasonInput = screen.getByPlaceholderText(/hardware decommission/i) as HTMLInputElement;
		const nodeIdInput = screen.getByPlaceholderText('node-1') as HTMLInputElement;
		const optIn = screen.getByLabelText(/Opt in to stopping affected instances before removal/i) as HTMLInputElement;
		await fireEvent.input(reasonInput, { target: { value: 'hardware refresh' } });
		await fireEvent.input(nodeIdInput, { target: { value: 'node-1' } });
		await fireEvent.click(optIn);
		const confirm = screen.getByRole('button', { name: /^Remove host$/ }) as HTMLButtonElement;
		await fireEvent.click(confirm);
		await waitFor(() => expect(confirm.disabled).toBe(false));
		expect(screen.getByRole('dialog')).toBeTruthy();
		expect(reasonInput.value).toBe('hardware refresh');
		expect(nodeIdInput.value).toBe('node-1');
		expect(optIn.checked).toBe(true);
	});


	it('shows workload loading/unavailable truthfully and surfaces a refusal error', () => {
		render(NodeLifecycleDialog, {
			props: {
				open: true,
				action: 'drain',
				nodeId: 'node-1',
				nodeName: 'hv-01',
				workloads: [],
				workloadsState: 'loading',
				error: 'DRAIN_BLOCKED: node still has workload(s) that may run',
				onConfirm: vi.fn()
			}
		});
		expect(screen.getByText('Loading affected instances…')).toBeTruthy();
		expect(screen.queryByText(/No instances are currently recorded on this host/)).toBeNull();
		expect(screen.getByRole('alert').textContent).toContain('DRAIN_BLOCKED');

		cleanup();
		render(NodeLifecycleDialog, {
			props: {
				open: true,
				action: 'drain',
				nodeId: 'node-1',
				nodeName: 'hv-01',
				workloads: [],
				workloadsState: 'unavailable',
				onConfirm: vi.fn()
			}
		});
		expect(screen.getByText('Affected instances could not be loaded for this host.')).toBeTruthy();
		expect(screen.queryByText(/No instances are currently recorded on this host/)).toBeNull();
	});

	it('blocks Escape, close button, and backdrop dismissal while submitting', async () => {
		let resolveRequest!: () => void;
		const pending = new Promise<void>((resolve) => {
			resolveRequest = resolve;
		});
		renderDialog('drain', { onConfirm: () => pending });
		await fireEvent.click(screen.getByRole('button', { name: /^Drain host$/ }));
		const closeButton = screen.getByRole('button', { name: /Close modal/i }) as HTMLButtonElement;
		expect(closeButton.disabled).toBe(true);
		expect((screen.getByRole('button', { name: /^Cancel$/i }) as HTMLButtonElement).disabled).toBe(true);
		const dialog = screen.getByRole('dialog');
		const backdrop = dialog.parentElement!.parentElement!;
		await fireEvent.click(closeButton);
		await fireEvent.keyDown(window, { key: 'Escape' });
		await fireEvent.click(backdrop);
		await new Promise((resolve) => setTimeout(resolve, 250));
		expect(screen.getByRole('dialog')).toBeTruthy();
		resolveRequest();
	});
});
