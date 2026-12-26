import { render, screen, cleanup, fireEvent } from '@testing-library/svelte';
import { describe, expect, it, afterEach, vi } from 'vitest';

vi.mock('#lib/bff/tasks.ts', () => ({ getTask: vi.fn() }));
vi.mock('#lib/stores/live-state.svelte.ts', () => ({
	liveState: { invalidateAndRefresh: vi.fn().mockResolvedValue(undefined) }
}));
vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn().mockReturnValue('test-token')
}));

import RestartInstanceDialog from './RestartInstanceDialog.svelte';

describe('RestartInstanceDialog', () => {
	afterEach(() => {
		cleanup();
	});

	function renderDialog(props: {
		open?: boolean;
		instanceName?: string;
		instanceId?: string;
		error?: string;
		pending?: boolean;
		disabledReason?: string;
		onConfirm?: () => void | boolean | Promise<void | boolean>;
	}) {
		const onConfirm = props.onConfirm ? vi.fn(props.onConfirm) : vi.fn();
		const onCancel = vi.fn();
		render(RestartInstanceDialog, {
			props: {
				open: props.open ?? true,
				instanceName: props.instanceName ?? 'test-instance',
				instanceId: props.instanceId ?? 'vm-1',
				error: props.error ?? '',
				pending: props.pending ?? false,
				disabledReason: props.disabledReason ?? '',
				onConfirm,
				onCancel
			}
		});
		return { onConfirm, onCancel };
	}

	it('renders the target and truthful VMM-level restart scope copy', () => {
		renderDialog({ instanceName: 'db-primary', instanceId: 'vm-99' });
		expect(screen.getByText(/Restart instance "db-primary"/)).toBeTruthy();
		expect(screen.getByText(/ID vm-99/)).toBeTruthy();
		expect(screen.getByText('VMM-level restart (RebootVm)')).toBeTruthy();
		expect(screen.getByText(/hypervisor\/VMM-level restart/)).toBeTruthy();
		expect(screen.getByText(/may be interrupted/)).toBeTruthy();
		expect(screen.getByText(/This is not Ctrl-Alt-Del/)).toBeTruthy();
		expect(screen.getByText(/no keyboard reset sequence is sent/)).toBeTruthy();
		expect(screen.queryByText(/send Ctrl-Alt-Del/i)).toBeNull();
	});

	it('cancel closes without invoking onConfirm', async () => {
		const { onConfirm, onCancel } = renderDialog({});
		await fireEvent.click(screen.getByRole('button', { name: /^Cancel$/ }));
		expect(onCancel).toHaveBeenCalledTimes(1);
		expect(onConfirm).not.toHaveBeenCalled();
	});

	it('calls onConfirm once when Restart instance is clicked', async () => {
		const { onConfirm } = renderDialog({});
		const confirmButton = screen.getByRole('button', { name: /Restart instance/i });
		await fireEvent.click(confirmButton);
		expect(onConfirm).toHaveBeenCalledTimes(1);
	});

	it('prevents duplicate submissions while the restart request is in flight', async () => {
		let resolveRequest!: (value: boolean) => void;
		const pending = new Promise<boolean>((resolve) => {
			resolveRequest = resolve;
		});
		const { onConfirm, onCancel } = renderDialog({ onConfirm: () => pending });
		const confirmButton = screen.getByRole('button', { name: /Restart instance/i });
		await fireEvent.click(confirmButton);
		await fireEvent.click(confirmButton);
		expect(onConfirm).toHaveBeenCalledTimes(1);
		const closeButton = screen.getByRole('button', { name: /Close modal/i }) as HTMLButtonElement;
		expect(closeButton.disabled).toBe(true);
		expect((screen.getByRole('button', { name: /^Cancel$/i }) as HTMLButtonElement).disabled).toBe(
			true
		);
		await fireEvent.click(closeButton);
		await fireEvent.keyDown(window, { key: 'Escape' });
		expect(onCancel).not.toHaveBeenCalled();
		resolveRequest(true);
		await pending;
	});

	it('shows an error passed by the parent when no task reference could be confirmed', () => {
		renderDialog({ error: 'Restart failed before a task could be confirmed.' });
		expect(screen.getByTestId('restart-dialog-error').textContent).toContain(
			'Restart failed before a task could be confirmed.'
		);
	});

	it('disables confirm and shows the reason while a restart is pending', async () => {
		const { onConfirm } = renderDialog({
			pending: true,
			disabledReason: 'Restart in progress'
		});
		const confirmButton = screen.getByRole('button', {
			name: /Restart instance/i
		}) as HTMLButtonElement;
		expect(confirmButton.disabled).toBe(true);
		expect(screen.getByTestId('restart-dialog-disabled-reason').textContent).toContain(
			'Restart in progress'
		);
		await fireEvent.click(confirmButton);
		expect(onConfirm).not.toHaveBeenCalled();
	});

	it('disables confirm and surfaces gating reasons', async () => {
		const { onConfirm, onCancel } = renderDialog({
			disabledReason: 'Instance is stopped'
		});
		const confirmButton = screen.getByRole('button', {
			name: /Restart instance/i
		}) as HTMLButtonElement;
		expect(confirmButton.disabled).toBe(true);
		const reason = screen.getByTestId('restart-dialog-disabled-reason');
		expect(reason.textContent).toContain('Instance is stopped');
		await fireEvent.click(confirmButton);
		expect(onConfirm).not.toHaveBeenCalled();
		await fireEvent.click(screen.getByRole('button', { name: /^Cancel$/ }));
		expect(onCancel).toHaveBeenCalledTimes(1);
	});
});
