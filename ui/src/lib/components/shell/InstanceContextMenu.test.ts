import { render, screen, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import InstanceContextMenu from './InstanceContextMenu.svelte';

const actions = [
	{
		id: 'open' as const,
		label: 'Open',
		enabled: true,
		dangerous: false,
		requiresConfirmation: false
	},
	{
		id: 'delete' as const,
		label: 'Delete',
		enabled: true,
		dangerous: true,
		requiresConfirmation: true
	}
];

describe('InstanceContextMenu', () => {
	let invoker: HTMLButtonElement;
	let otherButton: HTMLButtonElement;
	let outside: HTMLDivElement;

	beforeEach(() => {
		invoker = document.createElement('button');
		invoker.type = 'button';
		invoker.textContent = 'Instance actions';
		otherButton = document.createElement('button');
		otherButton.type = 'button';
		otherButton.textContent = 'Other action';
		outside = document.createElement('div');
		outside.textContent = 'Background';
		document.body.append(invoker, otherButton, outside);
		invoker.focus();
	});

	afterEach(() => {
		cleanup();
		invoker.remove();
		otherButton.remove();
		outside.remove();
	});

	async function renderOpen() {
		const onAction = vi.fn();
		const result = render(InstanceContextMenu, {
			props: { actions, onAction, instanceName: 'web-server' }
		});
		result.component.openAt(12, 12);
		const menu = await screen.findByRole('menu', { name: 'Actions for instance web-server' });
		await waitFor(() => {
			expect(menu.querySelector('[role="menuitem"]')).toBe(document.activeElement);
		});
		return { menu, onAction, ...result };
	}

	it('Escape closes once and restores focus to the invoker', async () => {
		const { menu, onAction } = await renderOpen();
		const firstItem = menu.querySelector<HTMLButtonElement>('[role="menuitem"]')!;
		firstItem.focus();

		await fireEvent.keyDown(firstItem, { key: 'Escape' });

		await waitFor(() => expect(screen.queryByRole('menu')).toBeNull());
		expect(onAction).not.toHaveBeenCalled();
		expect(document.activeElement).toBe(invoker);
	});

	it('outside click on non-interactive background restores focus to the invoker', async () => {
		await renderOpen();
		(outside as HTMLElement).setAttribute('tabindex', '-1');
		outside.focus();
		(outside as HTMLElement).removeAttribute('tabindex');

		await fireEvent.click(outside);

		await waitFor(() => expect(screen.queryByRole('menu')).toBeNull());
		expect(document.activeElement).toBe(invoker);
	});

	it('outside click on an interactive control leaves focus with that control', async () => {
		await renderOpen();
		otherButton.focus();

		await fireEvent.click(otherButton);

		await waitFor(() => expect(screen.queryByRole('menu')).toBeNull());
		expect(document.activeElement).toBe(otherButton);
	});
});
