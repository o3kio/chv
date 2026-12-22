import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import NetworkDeleteDialog from './NetworkDeleteDialog.svelte';

describe('NetworkDeleteDialog focus and dismissal safety', () => {
	let trigger: HTMLButtonElement;

	beforeEach(() => {
		trigger = document.createElement('button');
		trigger.type = 'button';
		trigger.textContent = 'Open delete';
		document.body.append(trigger);
		trigger.focus();
	});

	afterEach(() => {
		cleanup();
		trigger.remove();
	});

	function renderDialog(opts: { submitting?: boolean } = {}) {
		const onConfirm = vi.fn();
		const onCancel = vi.fn();
		render(NetworkDeleteDialog, {
			props: {
				open: true,
				networkName: 'default-net',
				networkId: 'net-1',
				submitting: opts.submitting ?? false,
				onConfirm,
				onCancel
			}
		});
		return { onConfirm, onCancel };
	}

	function dialogControl(name: string | RegExp) {
		return within(screen.getByRole('dialog')).getByRole('button', { name });
	}

	it('places initial focus on Cancel instead of the destructive confirm action', async () => {
		renderDialog();
		const cancel = dialogControl('Cancel');
		const confirm = dialogControl('Confirm delete network default-net');
		await waitFor(() => expect(document.activeElement).toBe(cancel));
		expect(document.activeElement).not.toBe(confirm);
	});

	it('contains Tab and Shift+Tab focus within the dialog', async () => {
		renderDialog();
		const cancel = dialogControl('Cancel');
		const close = dialogControl('Close modal');
		const confirm = dialogControl('Confirm delete network default-net');
		await waitFor(() => expect(document.activeElement).toBe(cancel));

		await fireEvent.keyDown(window, { key: 'Tab' });
		expect(document.activeElement).toBe(confirm);
		await fireEvent.keyDown(window, { key: 'Tab' });
		expect(document.activeElement).toBe(close);
		await fireEvent.keyDown(window, { key: 'Tab', shiftKey: true });
		expect(document.activeElement).toBe(confirm);

		const outside = document.createElement('button');
		document.body.append(outside);
		outside.focus();
		await waitFor(() =>
			expect(screen.getByRole('dialog').contains(document.activeElement)).toBe(true)
		);
		outside.remove();
	});

	it('closes on Escape and restores focus to the opener', async () => {
		const { onCancel } = renderDialog();
		await waitFor(() => expect(document.activeElement).toBe(dialogControl('Cancel')));

		await fireEvent.keyDown(window, { key: 'Escape' });

		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
		expect(onCancel).toHaveBeenCalledTimes(1);
		await waitFor(() => expect(document.activeElement).toBe(trigger));
	});

	it('closes on backdrop click and restores focus to the opener', async () => {
		const { onCancel } = renderDialog();
		await waitFor(() => expect(document.activeElement).toBe(dialogControl('Cancel')));
		const dialog = screen.getByRole('dialog');
		const backdrop = dialog.previousElementSibling as HTMLElement;
		expect(backdrop).toBeTruthy();

		await fireEvent.click(backdrop);

		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
		expect(onCancel).toHaveBeenCalledTimes(1);
		await waitFor(() => expect(document.activeElement).toBe(trigger));
	});

	it('blocks Escape, close button, Cancel, and backdrop dismissal while submitting', async () => {
		const { onCancel } = renderDialog({ submitting: true });
		const dialog = screen.getByRole('dialog');
		const close = dialogControl('Close modal') as HTMLButtonElement;
		const cancel = dialogControl('Cancel') as HTMLButtonElement;
		const confirm = dialogControl('Confirm delete network default-net') as HTMLButtonElement;
		expect(close.disabled).toBe(true);
		expect(cancel.disabled).toBe(true);
		expect(confirm.disabled).toBe(true);
		const backdrop = dialog.previousElementSibling as HTMLElement;
		expect(backdrop).toBeTruthy();

		await fireEvent.click(close);
		await fireEvent.keyDown(window, { key: 'Escape' });
		await fireEvent.click(backdrop);
		await fireEvent.click(cancel);
		await new Promise((resolve) => setTimeout(resolve, 50));

		expect(screen.getByRole('dialog')).toBeTruthy();
		expect(onCancel).not.toHaveBeenCalled();
	});
});
