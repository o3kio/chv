import { render, screen, cleanup, fireEvent } from '@testing-library/svelte';
import { describe, expect, it, afterEach, vi } from 'vitest';
import PowerOffInstanceDialog from './PowerOffInstanceDialog.svelte';

describe('PowerOffInstanceDialog', () => {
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
		render(PowerOffInstanceDialog, {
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

	it('renders title with instance name and ID', () => {
		renderDialog({ instanceName: 'db-primary', instanceId: 'vm-99' });
		expect(screen.getByText(/Power off instance "db-primary"/)).toBeTruthy();
		expect(screen.getByText(/ID vm-99/)).toBeTruthy();
	});

	it('distinguishes forced hard stop from graceful Shutdown and notes volume retention', () => {
		renderDialog({});
		expect(screen.getByText(/Forced hard stop/)).toBeTruthy();
		expect(screen.getByText(/may cause data loss/)).toBeTruthy();
		expect(screen.getByText(/Use Shutdown for a graceful guest stop/)).toBeTruthy();
		expect(screen.getByText(/Volumes remain attached and are not deleted/)).toBeTruthy();
	});

	it('calls onConfirm when Power Off is clicked', async () => {
		const { onConfirm } = renderDialog({});
		const confirmButton = screen.getByRole('button', { name: /Power Off/i });
		await fireEvent.click(confirmButton);
		expect(onConfirm).toHaveBeenCalledTimes(1);
	});

	it('prevents duplicate submissions while power off is in flight', async () => {
		let resolveRequest!: (value: boolean) => void;
		const pending = new Promise<boolean>((resolve) => {
			resolveRequest = resolve;
		});
		const { onConfirm, onCancel } = renderDialog({ onConfirm: () => pending });
		const confirmButton = screen.getByRole('button', { name: /Power Off/i });
		await fireEvent.click(confirmButton);
		await fireEvent.click(confirmButton);
		expect(onConfirm).toHaveBeenCalledTimes(1);
		const closeButton = screen.getByRole('button', { name: /Close modal/i }) as HTMLButtonElement;
		expect(closeButton.disabled).toBe(true);
		expect((screen.getByRole('button', { name: /^Cancel$/i }) as HTMLButtonElement).disabled).toBe(true);
		const dialog = screen.getByRole('dialog');
		const backdrop = dialog.parentElement!.parentElement!;
		await fireEvent.click(closeButton);
		await fireEvent.keyDown(window, { key: 'Escape' });
		await fireEvent.click(backdrop);
		await new Promise((resolve) => setTimeout(resolve, 250));
		expect(onCancel).not.toHaveBeenCalled();
		expect(screen.getByRole('dialog')).toBeTruthy();
		resolveRequest(true);
		await pending;
	});

	it('calls onCancel when cancel is clicked', async () => {
		const { onCancel } = renderDialog({});
		const cancelButton = screen.getByRole('button', { name: /Cancel/i });
		await fireEvent.click(cancelButton);
		expect(onCancel).toHaveBeenCalledTimes(1);
	});
});
