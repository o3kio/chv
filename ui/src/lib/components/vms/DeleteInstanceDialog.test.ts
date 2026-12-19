import { render, screen, cleanup, fireEvent } from '@testing-library/svelte';
import { describe, expect, it, afterEach, vi } from 'vitest';
import DeleteInstanceDialog from './DeleteInstanceDialog.svelte';

describe('DeleteInstanceDialog', () => {
	afterEach(() => {
		cleanup();
	});

	function renderDialog(props: { open?: boolean; instanceName?: string; instanceId?: string }) {
		const onConfirm = vi.fn();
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

	it('renders title with instance name', () => {
		renderDialog({ instanceName: 'web-server-01' });
		expect(screen.getByText(/Delete instance "web-server-01"/)).toBeTruthy();
	});

	it('lists affected items', () => {
		renderDialog({});
		expect(screen.getByText('Instance configuration')).toBeTruthy();
		expect(screen.getByText('Root disk')).toBeTruthy();
		expect(screen.getByText('Cloud-init disk')).toBeTruthy();
		expect(screen.getByText('Runtime state')).toBeTruthy();
	});

	it('disables delete button when confirmation text is empty', () => {
		renderDialog({});
		const deleteButton = screen.getByRole('button', { name: /Delete Instance/i });
		expect((deleteButton as HTMLButtonElement).disabled).toBe(true);
	});

	it('disables delete button when confirmation text does not match instance name', async () => {
		renderDialog({ instanceName: 'web-server-01' });
		const input = screen.getByLabelText(/Type instance name to confirm deletion/i);
		await fireEvent.input(input, { target: { value: 'wrong-name' } });
		const deleteButton = screen.getByRole('button', { name: /Delete Instance/i });
		expect((deleteButton as HTMLButtonElement).disabled).toBe(true);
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
