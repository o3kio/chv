import { render, screen, cleanup, fireEvent } from '@testing-library/svelte';
import { describe, expect, it, afterEach, vi } from 'vitest';
import DeleteInstanceDialog from './DeleteInstanceDialog.svelte';

describe('DeleteInstanceDialog', () => {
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
		render(DeleteInstanceDialog, {
			props: {
				open: props.open ?? true,
				instanceName: props.instanceName ?? 'test-instance',
				instanceId: props.instanceId ?? 'inst-1',
				onConfirm,
				onCancel
			}
		});
		return { onConfirm, onCancel };
	}

	it('renders title with instance name and target ID', () => {
		renderDialog({ instanceName: 'web-server-01', instanceId: 'vm-42' });
		expect(screen.getByText(/Delete instance "web-server-01"/)).toBeTruthy();
		expect(screen.getByText(/ID vm-42/)).toBeTruthy();
	});

	it('states the verified retained and removed resources without claiming volume deletion', () => {
		renderDialog({});
		expect(screen.getByText('Instance configuration and runtime state')).toBeTruthy();
		expect(screen.getByText(/Network attachments and guest DHCP reservation/)).toBeTruthy();
		expect(
			screen.getByText(/Attached volumes and disks stay intact until you explicitly delete them/)
		).toBeTruthy();
		expect(screen.getByText(/retry\/idempotency tombstone/)).toBeTruthy();
		expect(screen.getByText(/no automatic rollback/i)).toBeTruthy();
		expect(screen.queryByText('Root disk')).toBeNull();
		expect(screen.queryByText('Cloud-init disk')).toBeNull();
		expect(screen.queryByText(/This will delete/i)).toBeNull();
	});

	it('disables delete button when confirmation text is empty and explains why', () => {
		renderDialog({});
		const deleteButton = screen.getByRole('button', { name: /Delete Instance/i });
		expect((deleteButton as HTMLButtonElement).disabled).toBe(true);
		expect(screen.getByText(/Enter the exact instance name to enable deletion/)).toBeTruthy();
	});

	it('disables delete button when confirmation text does not match instance name', async () => {
		renderDialog({ instanceName: 'web-server-01' });
		const input = screen.getByLabelText(/Type instance name to confirm deletion/i);
		await fireEvent.input(input, { target: { value: 'wrong-name' } });
		const deleteButton = screen.getByRole('button', { name: /Delete Instance/i });
		expect((deleteButton as HTMLButtonElement).disabled).toBe(true);
		expect(screen.getByText(/does not match the instance name/)).toBeTruthy();
	});

	it('enables delete button when confirmation text exactly matches instance name', async () => {
		renderDialog({ instanceName: 'web-server-01' });
		const input = screen.getByLabelText(/Type instance name to confirm deletion/i);
		await fireEvent.input(input, { target: { value: 'web-server-01' } });
		const deleteButton = screen.getByRole('button', { name: /Delete Instance/i });
		expect((deleteButton as HTMLButtonElement).disabled).toBe(false);
	});

	it('trims accidental spaces before comparing confirmation text', async () => {
		renderDialog({ instanceName: 'web-server-01' });
		const input = screen.getByLabelText(/Type instance name to confirm deletion/i);
		await fireEvent.input(input, { target: { value: '  web-server-01  ' } });
		const deleteButton = screen.getByRole('button', { name: /Delete Instance/i });
		expect((deleteButton as HTMLButtonElement).disabled).toBe(false);
	});

	it('calls onConfirm when delete is clicked with matching text', async () => {
		const { onConfirm } = renderDialog({ instanceName: 'web-server-01' });
		const input = screen.getByLabelText(/Type instance name to confirm deletion/i);
		await fireEvent.input(input, { target: { value: 'web-server-01' } });
		const deleteButton = screen.getByRole('button', { name: /Delete Instance/i });
		await fireEvent.click(deleteButton);
		expect(onConfirm).toHaveBeenCalledTimes(1);
	});

	it('prevents duplicate submissions while delete is in flight', async () => {
		let resolveRequest!: (value: boolean) => void;
		const pending = new Promise<boolean>((resolve) => {
			resolveRequest = resolve;
		});
		const { onConfirm, onCancel } = renderDialog({
			instanceName: 'web-server-01',
			onConfirm: () => pending
		});
		const input = screen.getByLabelText(/Type instance name to confirm deletion/i);
		await fireEvent.input(input, { target: { value: 'web-server-01' } });
		const deleteButton = screen.getByRole('button', { name: /Delete Instance/i });
		await fireEvent.click(deleteButton);
		await fireEvent.click(deleteButton);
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

	it('labels each dialog from its own rendered heading with unique IDs', () => {
		const props = {
			open: true,
			instanceId: 'vm-1',
			onConfirm: vi.fn(),
			onCancel: vi.fn()
		};
		render(DeleteInstanceDialog, { props: { ...props, instanceName: 'alpha' } });
		render(DeleteInstanceDialog, { props: { ...props, instanceName: 'beta' } });

		// The topmost FocusTrap marks lower dialogs inert, so inspect DOM
		// directly rather than the accessible tree to compare both IDs.
		const dialogs = Array.from(document.querySelectorAll<HTMLElement>('[role="dialog"]'));
		expect(dialogs).toHaveLength(2);
		const labelIds = dialogs.map((dialog) => dialog.getAttribute('aria-labelledby'));
		expect(labelIds.every(Boolean)).toBe(true);
		expect(new Set(labelIds).size).toBe(2);
		expect(labelIds).not.toContain('modal-title');
		expect(document.getElementById(labelIds[0]!)?.textContent).toContain(
			'Delete instance "alpha"?'
		);
		expect(document.getElementById(labelIds[1]!)?.textContent).toContain(
			'Delete instance "beta"?'
		);

		const ids = Array.from(document.querySelectorAll('[id]')).map((el) => el.id);
		expect(new Set(ids).size).toBe(ids.length);
	});
});
