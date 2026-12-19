import { render, screen, cleanup, fireEvent } from '@testing-library/svelte';
import { describe, expect, it, afterEach, vi } from 'vitest';
import NodeLifecycleActions from './NodeLifecycleActions.svelte';

describe('NodeLifecycleActions', () => {
	afterEach(() => {
		cleanup();
	});

	function renderActions(props: {
		maintenance?: boolean;
		pendingAction?: string | null;
		role?: string | null;
		roleResolved?: boolean;
	}) {
		const onAction = vi.fn();
		const onLifecycle = vi.fn();
		render(NodeLifecycleActions, {
			props: {
				maintenance: props.maintenance ?? false,
				pendingAction: props.pendingAction ?? null,
				role: props.role === undefined ? 'admin' : props.role,
				roleResolved: props.roleResolved ?? true,
				onAction,
				onLifecycle
			}
		});
		return { onAction, onLifecycle };
	}

	it('exposes operator labels and admin removal for an admin session', async () => {
		const { onLifecycle } = renderActions({ role: 'admin' });
		expect(screen.getByRole('button', { name: /Enter maintenance/i })).toBeTruthy();
		expect(screen.getByRole('button', { name: /Drain host/i })).toBeTruthy();
		expect(screen.getByRole('button', { name: /Pause scheduling/i })).toBeTruthy();
		expect(screen.getByRole('button', { name: /Resume scheduling/i })).toBeTruthy();
		expect(screen.getByRole('button', { name: /Remove host/i })).toBeTruthy();
		await fireEvent.click(screen.getByRole('button', { name: /Drain host/i }));
		expect(onLifecycle).toHaveBeenCalledWith('drain');
	});

	it('hides removal for operators and disables host mutations for viewers with a visible reason', () => {
		renderActions({ role: 'operator' });
		expect(screen.queryByRole('button', { name: /Remove host/i })).toBeNull();
		expect((screen.getByRole('button', { name: /Drain host/i }) as HTMLButtonElement).disabled).toBe(false);
		cleanup();

		renderActions({ role: 'viewer' });
		expect(screen.getByText('Requires operator or admin role')).toBeTruthy();
		for (const name of [/Enter maintenance/i, /Drain host/i, /Pause scheduling/i, /Resume scheduling/i]) {
			expect((screen.getByRole('button', { name }) as HTMLButtonElement).disabled).toBe(true);
		}
	});

	it('fails conservatively when the role hint is missing and explains pending work', () => {
		renderActions({ role: null });
		expect(screen.getByText('Role not confirmed; sign in again')).toBeTruthy();
		expect((screen.getByRole('button', { name: /Drain host/i }) as HTMLButtonElement).disabled).toBe(true);
		cleanup();

		renderActions({ role: 'admin', pendingAction: 'drain' });
		expect(screen.getByText(/Action in progress \(drain\)/)).toBeTruthy();
		expect((screen.getByRole('button', { name: /^Draining host…$/ }) as HTMLButtonElement).disabled).toBe(true);
	});

	it('shows neutral permission-checking copy while the role hint is unresolved', () => {
		renderActions({ role: null, roleResolved: false });
		expect(screen.getByText('Checking permissions...')).toBeTruthy();
		expect(screen.queryByText('Role not confirmed; sign in again')).toBeNull();
		for (const name of [/Enter maintenance/i, /Drain host/i, /Pause scheduling/i, /Resume scheduling/i]) {
			expect((screen.getByRole('button', { name }) as HTMLButtonElement).disabled).toBe(true);
		}
		cleanup();

		renderActions({ role: 'admin', roleResolved: false });
		expect(screen.getByText('Checking permissions...')).toBeTruthy();
		expect((screen.getByRole('button', { name: /Drain host/i }) as HTMLButtonElement).disabled).toBe(true);
	});
});
