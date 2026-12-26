import { render, screen, cleanup, fireEvent } from '@testing-library/svelte';
import { describe, expect, it, afterEach, vi } from 'vitest';
import NmiInstanceDialog from './NmiInstanceDialog.svelte';

describe('NmiInstanceDialog', () => {
	afterEach(() => {
		cleanup();
	});

	function renderDialog(props: {
		open?: boolean;
		instanceName?: string;
		instanceId?: string;
		onConfirm?: () => void | boolean | Promise<void | boolean>;
	}) {
		const onConfirm = props.onConfirm ? vi.fn(props.onConfirm) : vi.fn();
		const onCancel = vi.fn();
		render(NmiInstanceDialog, {
			props: {
				open: props.open ?? true,
				instanceName: props.instanceName ?? 'test-instance',
				instanceId: props.instanceId ?? 'vm-1',
				onConfirm,
				onCancel
			}
		});
		return { onConfirm, onCancel };
	}

	it('renders the exact crash warning and names the target without claiming recovery', () => {
		renderDialog({ instanceName: 'db-primary', instanceId: 'vm-99' });
		expect(screen.getByText(/Inject NMI into instance "db-primary"/)).toBeTruthy();
		expect(screen.getByText(/ID vm-99/)).toBeTruthy();
		expect(screen.getByText('This may crash the guest OS')).toBeTruthy();
		expect(screen.getByText(/does not reboot, stop, or recover/)).toBeTruthy();
		expect(screen.getByText(/may not react or survive/)).toBeTruthy();
		expect(screen.queryByText(/reboot the guest/i)).toBeNull();
	});

	it('cancel closes without invoking onConfirm', async () => {
		const { onConfirm, onCancel } = renderDialog({});
		await fireEvent.click(screen.getByRole('button', { name: /^Cancel$/ }));
		expect(onCancel).toHaveBeenCalledTimes(1);
		expect(onConfirm).not.toHaveBeenCalled();
	});

	it('calls onConfirm once when Inject NMI is clicked', async () => {
		const { onConfirm } = renderDialog({});
		await fireEvent.click(screen.getByRole('button', { name: /Inject NMI/i }));
		expect(onConfirm).toHaveBeenCalledTimes(1);
	});

	it('prevents duplicate submissions while the NMI request is in flight', async () => {
		let resolveRequest!: (value: boolean) => void;
		const pending = new Promise<boolean>((resolve) => {
			resolveRequest = resolve;
		});
		const { onConfirm, onCancel } = renderDialog({ onConfirm: () => pending });
		const confirmButton = screen.getByRole('button', { name: /Inject NMI/i });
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
});
