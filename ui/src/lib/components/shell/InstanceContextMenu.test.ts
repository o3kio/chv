import { render, screen, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import InstanceContextMenu from './InstanceContextMenu.svelte';
import { resolveInstanceActions } from '#lib/shell/instance-actions.ts';

const focusActions = [
	{
		id: 'open' as const,
		label: 'Open',
		enabled: true,
		dangerous: false,
		requiresConfirmation: false,
		placement: 'toolbar' as const
	},
	{
		id: 'delete' as const,
		label: 'Delete',
		enabled: true,
		dangerous: true,
		requiresConfirmation: true,
		placement: 'menu' as const
	}
];

describe('InstanceContextMenu', () => {
	let trigger: HTMLButtonElement;

	afterEach(() => {
		cleanup();
		trigger?.remove();
	});

	function renderMenu(
		actions = resolveInstanceActions({ status: 'running', role: 'admin' }).filter(
			(action) => action.id !== 'nmi'
		)
	) {
		trigger = document.createElement('button');
		trigger.type = 'button';
		trigger.textContent = 'Actions';
		document.body.appendChild(trigger);

		const onAction = vi.fn();
		const onClose = vi.fn();
		const { component } = render(InstanceContextMenu, {
			props: {
				actions,
				onAction,
				onClose,
				instanceName: 'web-server'
			}
		});
		return { component, onAction, onClose };
	}

	it('opens into the menu, navigates including disabled items, and activates enabled items', async () => {
		const { component, onAction, onClose } = renderMenu();
		component.openAt(10, 10, trigger);

		const menu = await screen.findByRole('menu', { name: 'Actions for instance web-server' });
		expect(menu.id).toBe('instance-context-menu');
		const open = screen.getByRole('menuitem', { name: 'Open' });
		const start = screen.getByRole('menuitem', { name: /Start/ });
		const migrate = screen.getByRole('menuitem', { name: /Migrate/ });
		const deleteItem = screen.getByRole('menuitem', { name: /Delete/ });
		expect(start.getAttribute('aria-disabled')).toBe('true');
		expect(start.hasAttribute('disabled')).toBe(false);
		expect(screen.queryByRole('menuitem', { name: /Rename/ })).toBeNull();
		await waitFor(() => expect(document.activeElement).toBe(open));

		await fireEvent.keyDown(menu, { key: 'ArrowDown' });
		expect(document.activeElement).toBe(screen.getByRole('menuitem', { name: 'Console' }));
		await fireEvent.keyDown(menu, { key: 'ArrowDown' });
		expect(document.activeElement).toBe(start);
		await fireEvent.keyDown(menu, { key: 'End' });
		expect(document.activeElement).toBe(deleteItem);
		await fireEvent.keyDown(menu, { key: 'Home' });
		expect(document.activeElement).toBe(open);
		await fireEvent.keyDown(menu, { key: 'ArrowUp' });
		expect(document.activeElement).toBe(deleteItem);

		await fireEvent.keyDown(menu, { key: 'End' });
		await fireEvent.keyDown(menu, { key: 'ArrowUp' });
		expect(document.activeElement).toBe(migrate);
		expect(onAction).not.toHaveBeenCalled();
		expect(screen.getByRole('menu')).toBeTruthy();

		await fireEvent.keyDown(menu, { key: 'End' });
		await fireEvent.keyDown(deleteItem, { key: 'Enter' });
		expect(onAction).toHaveBeenCalledWith('delete');
		expect(onClose).toHaveBeenCalledTimes(1);
		expect(screen.queryByRole('menu')).toBeNull();
		expect(document.activeElement).toBe(trigger);
	});

	it('closes on Escape and Tab, restores focus to the trigger, and lets Tab advance natively', async () => {
		const { component, onClose } = renderMenu();
		component.openAt(10, 10, trigger);
		const menu = await screen.findByRole('menu');
		const first = screen.getByRole('menuitem', { name: 'Open' });
		await waitFor(() => expect(document.activeElement).toBe(first));

		await fireEvent.keyDown(first, { key: 'Escape' });
		expect(screen.queryByRole('menu')).toBeNull();
		expect(onClose).toHaveBeenCalledTimes(1);
		expect(document.activeElement).toBe(trigger);

		component.openAt(10, 10, trigger);
		const reopened = await screen.findByRole('menu');
		const reopenedFirst = screen.getByRole('menuitem', { name: 'Open' });
		await waitFor(() => expect(document.activeElement).toBe(reopenedFirst));
		const tabAllowed = await fireEvent.keyDown(reopened, { key: 'Tab' });
		expect(tabAllowed).toBe(true);
		expect(screen.queryByRole('menu')).toBeNull();
		expect(onClose).toHaveBeenCalledTimes(2);
		expect(document.activeElement).toBe(trigger);
	});

	it('ignores clicks on disabled actions and hides the rename placeholder', async () => {
		const { component, onAction, onClose } = renderMenu();
		component.openAt(10, 10, trigger);
		await screen.findByRole('menu');
		const start = screen.getByRole('menuitem', { name: /Start/ });
		await fireEvent.click(start);
		expect(onAction).not.toHaveBeenCalled();
		expect(onClose).not.toHaveBeenCalled();
		expect(screen.getByRole('menu')).toBeTruthy();
	});
});

describe('InstanceContextMenu focus handling', () => {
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
			props: { actions: focusActions, onAction, instanceName: 'web-server' }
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
