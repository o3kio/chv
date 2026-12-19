import { render, screen, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { describe, expect, it, afterEach, vi } from 'vitest';
import VmDetailActions from './VmDetailActions.svelte';
import { resolveInstanceActions } from '#lib/shell/instance-actions.ts';

describe('VmDetailActions', () => {
	afterEach(() => {
		cleanup();
	});

	function renderActions(context: Parameters<typeof resolveInstanceActions>[0]) {
		const onAction = vi.fn();
		const actions = resolveInstanceActions(context);
		render(VmDetailActions, {
			props: { actions, onAction, instanceName: 'web-server' }
		});
		return { onAction, actions };
	}

	it('renders labeled common actions and shows visible disabled reasons', () => {
		renderActions({ status: 'running', role: 'admin' });
		expect(screen.getByRole('button', { name: /^Start$/ })).toBeTruthy();
		expect((screen.getByRole('button', { name: /^Start$/ }) as HTMLButtonElement).disabled).toBe(true);
		expect(screen.getByText(/Start:/)).toBeTruthy();
		expect(screen.getByText(/Already running/)).toBeTruthy();
		expect(screen.getByRole('button', { name: /^Shutdown$/ })).toBeTruthy();
		expect(screen.getByRole('button', { name: /^Restart$/ })).toBeTruthy();
	});

	it('places dangerous and rare actions in the More actions menu', async () => {
		const { onAction } = renderActions({ status: 'running', role: 'admin' });
		await fireEvent.click(screen.getByRole('button', { name: /More actions/i }));
		expect(screen.getByRole('menuitem', { name: /Power Off/i })).toBeTruthy();
		expect(screen.getByRole('menuitem', { name: /Migrate/i })).toBeTruthy();
		expect(screen.getByRole('menuitem', { name: /Delete/i })).toBeTruthy();
		const rename = screen.getByRole('menuitem', { name: /Rename/i }) as HTMLButtonElement;
		expect(rename.getAttribute('aria-disabled')).toBe('true');
		expect(rename.hasAttribute('disabled')).toBe(false);
		expect(screen.getByText('Not yet supported')).toBeTruthy();
		await fireEvent.click(screen.getByRole('menuitem', { name: /Delete/i }));
		expect(onAction).toHaveBeenCalledWith('delete');
	});

	it('shows conservative reasons for unobserved power state while keeping Start and Delete available', async () => {
		renderActions({ status: 'unknown', role: 'admin' });
		expect((screen.getByRole('button', { name: /^Start$/ }) as HTMLButtonElement).disabled).toBe(false);
		expect((screen.getByRole('button', { name: /^Shutdown$/ }) as HTMLButtonElement).disabled).toBe(true);
		expect(screen.getAllByText(/Power state not observed/).length).toBeGreaterThan(0);
		await fireEvent.click(screen.getByRole('button', { name: /More actions/i }));
		expect((screen.getByRole('menuitem', { name: /Delete/i }) as HTMLButtonElement).disabled).toBe(false);
		const poweroff = screen.getByRole('menuitem', { name: /Power Off/i }) as HTMLButtonElement;
		expect(poweroff.getAttribute('aria-disabled')).toBe('true');
		const migrate = screen.getByRole('menuitem', { name: /Migrate/i }) as HTMLButtonElement;
		expect(migrate.getAttribute('aria-disabled')).toBe('true');
	});

	it('disables every action and explains why while an action is pending', async () => {
		renderActions({ status: 'running', role: 'admin', pendingAction: 'shutdown' });
		for (const name of [/^Console$/, /^Start$/, /^Shutdown$/, /^Restart$/]) {
			expect((screen.getByRole('button', { name }) as HTMLButtonElement).disabled).toBe(true);
		}
		expect(screen.getByText(/Shutdown in progress/)).toBeTruthy();
		expect(screen.getAllByText(/Wait for shutdown to finish/).length).toBeGreaterThan(0);
		await fireEvent.click(screen.getByRole('button', { name: /More actions/i }));
		const deleteItem = screen.getByRole('menuitem', { name: /Delete/i }) as HTMLButtonElement;
		expect(deleteItem.getAttribute('aria-disabled')).toBe('true');
	});

	it('requires operator or admin role for mutations and shows the role reason', async () => {
		renderActions({ status: 'running', role: 'viewer' });
		expect((screen.getByRole('button', { name: /^Shutdown$/ }) as HTMLButtonElement).disabled).toBe(true);
		expect(screen.getAllByText(/Requires operator or admin role/).length).toBeGreaterThan(0);
	});

	it('focuses the first item on open and supports arrow, Home/End navigation including disabled items', async () => {
		const { onAction } = renderActions({ status: 'running', role: 'admin' });
		const trigger = screen.getByRole('button', { name: /More actions/i });
		expect(trigger.getAttribute('aria-controls')).toBeNull();
		expect(trigger.getAttribute('aria-expanded')).toBe('false');
		await fireEvent.click(trigger);
		expect(trigger.getAttribute('aria-expanded')).toBe('true');
		const menu = screen.getByRole('menu', { name: /More actions for web-server/ });
		expect(menu.id).toBe('vm-detail-actions-menu');
		expect(trigger.getAttribute('aria-controls')).toBe('vm-detail-actions-menu');

		const powerOff = screen.getByRole('menuitem', { name: /Power Off/ });
		const migrate = screen.getByRole('menuitem', { name: /Migrate/ });
		const rename = screen.getByRole('menuitem', { name: /Rename/ });
		const deleteItem = screen.getByRole('menuitem', { name: /Delete/ });
		await waitFor(() => expect(document.activeElement).toBe(powerOff));

		await fireEvent.keyDown(menu, { key: 'ArrowDown' });
		expect(document.activeElement).toBe(migrate);
		await fireEvent.keyDown(menu, { key: 'ArrowDown' });
		expect(document.activeElement).toBe(rename);
		expect(rename.getAttribute('aria-disabled')).toBe('true');
		await fireEvent.keyDown(menu, { key: 'ArrowUp' });
		expect(document.activeElement).toBe(migrate);
		await fireEvent.keyDown(menu, { key: 'End' });
		expect(document.activeElement).toBe(deleteItem);
		await fireEvent.keyDown(menu, { key: 'Home' });
		expect(document.activeElement).toBe(powerOff);
		await fireEvent.keyDown(menu, { key: 'ArrowUp' });
		expect(document.activeElement).toBe(deleteItem);

		await fireEvent.keyDown(menu, { key: 'ArrowDown' });
		expect(document.activeElement).toBe(powerOff);
		await fireEvent.keyDown(menu, { key: 'Home' });
		await fireEvent.keyDown(menu, { key: 'ArrowDown' });
		await fireEvent.keyDown(menu, { key: 'ArrowDown' });
		expect(document.activeElement).toBe(rename);
		await fireEvent.keyDown(rename, { key: 'Enter' });
		expect(onAction).not.toHaveBeenCalled();
		expect(screen.getByRole('menu')).toBeTruthy();
	});

	it('closes on Escape and Tab, restores focus to the More actions trigger, and lets Tab advance natively', async () => {
		renderActions({ status: 'running', role: 'admin' });
		const trigger = screen.getByRole('button', { name: /More actions/i });
		await fireEvent.click(trigger);
		const first = screen.getByRole('menuitem', { name: /Power Off/ });
		await waitFor(() => expect(document.activeElement).toBe(first));

		await fireEvent.keyDown(first, { key: 'Escape' });
		expect(screen.queryByRole('menu')).toBeNull();
		expect(trigger.getAttribute('aria-controls')).toBeNull();
		expect(document.activeElement).toBe(trigger);

		await fireEvent.click(trigger);
		await waitFor(() => expect(document.activeElement).toBe(screen.getByRole('menuitem', { name: /Power Off/ })));
		const tabAllowed = await fireEvent.keyDown(screen.getByRole('menuitem', { name: /Power Off/ }), {
			key: 'Tab'
		});
		expect(tabAllowed).toBe(true);
		expect(screen.queryByRole('menu')).toBeNull();
		expect(document.activeElement).toBe(trigger);
	});

	it('activates a focused menu item with the keyboard and returns focus to the trigger', async () => {
		const { onAction } = renderActions({ status: 'running', role: 'admin' });
		const trigger = screen.getByRole('button', { name: /More actions/i });
		await fireEvent.click(trigger);
		const menu = screen.getByRole('menu');
		await waitFor(() => expect(document.activeElement).toBe(screen.getByRole('menuitem', { name: /Power Off/ })));
		await fireEvent.keyDown(menu, { key: 'End' });
		const deleteItem = screen.getByRole('menuitem', { name: /Delete/ });
		expect(document.activeElement).toBe(deleteItem);
		await fireEvent.keyDown(deleteItem, { key: 'Enter' });
		expect(onAction).toHaveBeenCalledWith('delete');
		expect(screen.queryByRole('menu')).toBeNull();
		expect(document.activeElement).toBe(trigger);
	});

	it('shows a neutral checking reason instead of sign-in text while the role hint is unresolved', () => {
		renderActions({ status: 'running', role: null, roleResolved: false });
		expect(screen.getAllByText(/Checking permissions/).length).toBeGreaterThan(0);
		expect(screen.queryByText(/sign in again/i)).toBeNull();
		expect((screen.getByRole('button', { name: /^Shutdown$/ }) as HTMLButtonElement).disabled).toBe(true);
	});
});
