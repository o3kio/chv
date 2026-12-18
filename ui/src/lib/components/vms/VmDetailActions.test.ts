import { render, screen, cleanup, fireEvent } from '@testing-library/svelte';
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
		expect(rename.disabled).toBe(true);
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
		expect(poweroff.disabled).toBe(true);
		const migrate = screen.getByRole('menuitem', { name: /Migrate/i }) as HTMLButtonElement;
		expect(migrate.disabled).toBe(true);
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
		expect(deleteItem.disabled).toBe(true);
	});

	it('requires operator or admin role for mutations and shows the role reason', async () => {
		renderActions({ status: 'running', role: 'viewer' });
		expect((screen.getByRole('button', { name: /^Shutdown$/ }) as HTMLButtonElement).disabled).toBe(true);
		expect(screen.getAllByText(/Requires operator or admin role/).length).toBeGreaterThan(0);
	});
});
