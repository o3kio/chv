import { render, screen, cleanup, fireEvent, waitFor, within } from '@testing-library/svelte';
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

	async function expectTooltip(button: HTMLElement, expected: string) {
		const descriptionId = button.getAttribute('aria-describedby');
		expect(descriptionId).toBeTruthy();
		const tooltip = document.getElementById(descriptionId!);
		expect(tooltip?.textContent).toBe(expected);
		await fireEvent.focusIn(button);
		expect(tooltip?.classList.contains('tooltip-open')).toBe(true);
	}

	it('renders an icon-only segmented Power controls group with accessible names and state', async () => {
		renderActions({ status: 'running', role: 'admin' });
		const group = screen.getByRole('group', { name: 'Power controls' });
		const buttons = within(group).getAllByRole('button');
		expect(buttons.map((button) => button.getAttribute('aria-label'))).toEqual([
			'Start',
			'Pause',
			'Restart',
			'Shutdown'
		]);
		for (const button of buttons) {
			expect(button.textContent?.trim()).toBe('');
			expect(button.querySelector('span:not(.power-button__spinner)')).toBeNull();
		}

		const consoleButton = screen.getByRole('button', { name: 'Console' });
		const powerOff = screen.getByRole('button', { name: 'Power Off' });
		expect(group.contains(consoleButton)).toBe(false);
		expect(group.contains(powerOff)).toBe(false);
		expect(powerOff.className).toContain('action-button--danger');
		expect(screen.queryByRole('menuitem', { name: /Power Off/ })).toBeNull();

		const start = within(group).getByRole('button', { name: 'Start' });
		expect(start.getAttribute('aria-disabled')).toBe('true');
		expect(start.hasAttribute('disabled')).toBe(false);
		expect(start.getAttribute('aria-pressed')).toBe('true');
		expect(start.className).toContain('action-button--active');
		await expectTooltip(start, 'Start — Already running');

		const pause = within(group).getByRole('button', { name: 'Pause' });
		expect(pause.getAttribute('aria-disabled')).toBe('false');
		expect(pause.getAttribute('aria-pressed')).toBeNull();
		await expectTooltip(pause, 'Pause');
	});

	it('toggles the single Pause/Resume control with observed paused state', async () => {
		const { onAction } = renderActions({ status: 'paused', role: 'admin' });
		const group = screen.getByRole('group', { name: 'Power controls' });
		expect(within(group).getAllByRole('button').map((button) => button.getAttribute('aria-label'))).toEqual([
			'Start',
			'Resume',
			'Restart',
			'Shutdown'
		]);
		expect(within(group).queryByRole('button', { name: 'Pause' })).toBeNull();
		const resume = within(group).getByRole('button', { name: 'Resume' });
		expect(resume.getAttribute('aria-disabled')).toBe('false');
		await fireEvent.click(resume);
		expect(onAction).toHaveBeenCalledWith('resume');
	});

	it('suppresses pointer and keyboard activation of aria-disabled controls while keeping them focusable', async () => {
		const { onAction } = renderActions({ status: 'running', role: 'admin' });
		const group = screen.getByRole('group', { name: 'Power controls' });
		const start = within(group).getByRole('button', { name: 'Start' });
		start.focus();
		expect(document.activeElement).toBe(start);
		await fireEvent.click(start);
		await fireEvent.keyDown(start, { key: 'Enter' });
		await fireEvent.keyDown(start, { key: ' ' });
		expect(onAction).not.toHaveBeenCalled();

		await fireEvent.click(within(group).getByRole('button', { name: 'Pause' }));
		await fireEvent.click(screen.getByRole('button', { name: 'Console' }));
		await fireEvent.click(screen.getByRole('button', { name: 'Power Off' }));
		expect(onAction.mock.calls.map(([id]) => id)).toEqual(['pause', 'console', 'poweroff']);
	});

	it('shows the name and truthful disabled reason in the shared tooltip on keyboard focus', async () => {
		renderActions({ status: 'unknown', role: 'admin' });
		const group = screen.getByRole('group', { name: 'Power controls' });
		const start = within(group).getByRole('button', { name: 'Start' });
		expect(start.getAttribute('aria-disabled')).toBe('false');
		const pause = within(group).getByRole('button', { name: 'Pause' });
		expect(pause.getAttribute('aria-disabled')).toBe('true');
		await expectTooltip(pause, 'Pause — Power state not observed');
		const shutdown = within(group).getByRole('button', { name: 'Shutdown' });
		await expectTooltip(shutdown, 'Shutdown — Power state not observed');
		await expectTooltip(screen.getByRole('button', { name: 'Console' }), 'Console — Power state not observed');
		await expectTooltip(screen.getByRole('button', { name: 'Power Off' }), 'Power Off — Power state not observed');
	});

	it('shows a pending spinner on only the in-flight action button', async () => {
		renderActions({ status: 'running', role: 'admin', pendingAction: 'shutdown' });
		const group = screen.getByRole('group', { name: 'Power controls' });
		const shutdown = within(group).getByRole('button', { name: 'Shutdown' });
		expect(shutdown.getAttribute('aria-disabled')).toBe('true');
		expect(shutdown.hasAttribute('disabled')).toBe(false);
		expect(shutdown.getAttribute('data-pending')).toBe('true');
		expect(shutdown.querySelector('[data-spinner]')).toBeTruthy();
		await expectTooltip(shutdown, 'Shutdown — Shutdown in progress');
		for (const button of within(group).getAllByRole('button')) {
			if (button === shutdown) continue;
			expect(button.getAttribute('aria-disabled')).toBe('true');
			expect(button.querySelector('[data-spinner]')).toBeNull();
		}
		expect(screen.getByRole('button', { name: 'Console' }).getAttribute('aria-disabled')).toBe('true');
	});

	it('requires operator or admin role and tooltips the shared role reason', async () => {
		renderActions({ status: 'running', role: 'viewer' });
		const group = screen.getByRole('group', { name: 'Power controls' });
		const shutdown = within(group).getByRole('button', { name: 'Shutdown' });
		expect(shutdown.getAttribute('aria-disabled')).toBe('true');
		expect(shutdown.hasAttribute('disabled')).toBe(false);
		await expectTooltip(shutdown, 'Shutdown — Requires operator or admin role');
	});

	it('keeps Migrate, Inject NMI, and Delete in More actions', async () => {
		const { onAction } = renderActions({ status: 'running', role: 'admin' });
		await fireEvent.click(screen.getByRole('button', { name: 'More actions' }));
		expect(screen.queryByRole('menuitem', { name: /Power Off/ })).toBeNull();
		expect(screen.queryByRole('menuitem', { name: /Rename/ })).toBeNull();
		expect(screen.queryByText('Not yet supported')).toBeNull();
		expect(screen.getByRole('menuitem', { name: /Migrate/ })).toBeTruthy();
		const nmi = screen.getByRole('menuitem', { name: /Inject NMI/ });
		expect(nmi.getAttribute('aria-disabled')).toBe('false');
		expect(nmi.className).toContain('menu-item--danger');
		expect(screen.getByRole('menuitem', { name: /Delete/ })).toBeTruthy();
		await fireEvent.click(nmi);
		expect(onAction).toHaveBeenCalledWith('nmi');
	});

	it('shows Inject NMI as admin-only and requires a running instance', async () => {
		renderActions({ status: 'running', role: 'operator' });
		await fireEvent.click(screen.getByRole('button', { name: 'More actions' }));
		const nmi = screen.getByRole('menuitem', { name: /Inject NMI/ });
		expect(nmi.getAttribute('aria-disabled')).toBe('true');
		expect(nmi.textContent).toContain('Requires admin role');
		cleanup();

		renderActions({ status: 'stopped', role: 'admin' });
		await fireEvent.click(screen.getByRole('button', { name: 'More actions' }));
		const stopped = screen.getByRole('menuitem', { name: /Inject NMI/ });
		expect(stopped.getAttribute('aria-disabled')).toBe('true');
		expect(stopped.textContent).toContain('Instance is not running');
	});

	it('shows conservative unobserved reasons while keeping Start and Delete available', async () => {
		renderActions({ status: 'unknown', role: 'admin' });
		const group = screen.getByRole('group', { name: 'Power controls' });
		expect(within(group).getByRole('button', { name: 'Start' }).getAttribute('aria-disabled')).toBe('false');
		await fireEvent.click(screen.getByRole('button', { name: 'More actions' }));
		expect(screen.getByRole('menuitem', { name: /Delete/ }).getAttribute('aria-disabled')).toBe('false');
		expect(screen.getByRole('menuitem', { name: /Migrate/ }).getAttribute('aria-disabled')).toBe('true');
	});

	it('focuses the first item on open and supports arrow, Home/End navigation', async () => {
		const { onAction } = renderActions({ status: 'running', role: 'admin' });
		const trigger = screen.getByRole('button', { name: 'More actions' });
		expect(trigger.getAttribute('aria-controls')).toBeNull();
		expect(trigger.getAttribute('aria-expanded')).toBe('false');
		await fireEvent.click(trigger);
		expect(trigger.getAttribute('aria-expanded')).toBe('true');
		const menu = screen.getByRole('menu', { name: /More actions for web-server/ });
		expect(menu.id).toBe('vm-detail-actions-menu');
		expect(trigger.getAttribute('aria-controls')).toBe('vm-detail-actions-menu');

		const migrate = screen.getByRole('menuitem', { name: /Migrate/ });
		const nmi = screen.getByRole('menuitem', { name: /Inject NMI/ });
		const deleteItem = screen.getByRole('menuitem', { name: /Delete/ });
		await waitFor(() => expect(document.activeElement).toBe(migrate));

		await fireEvent.keyDown(menu, { key: 'ArrowDown' });
		expect(document.activeElement).toBe(nmi);
		await fireEvent.keyDown(menu, { key: 'ArrowDown' });
		expect(document.activeElement).toBe(deleteItem);
		await fireEvent.keyDown(menu, { key: 'ArrowUp' });
		expect(document.activeElement).toBe(nmi);
		await fireEvent.keyDown(menu, { key: 'Home' });
		expect(document.activeElement).toBe(migrate);
		await fireEvent.keyDown(menu, { key: 'End' });
		expect(document.activeElement).toBe(deleteItem);
		await fireEvent.keyDown(menu, { key: 'ArrowUp' });
		expect(document.activeElement).toBe(nmi);
		expect(onAction).not.toHaveBeenCalled();
	});

	it('closes on Escape and Tab, restores focus to the More actions trigger, and lets Tab advance natively', async () => {
		renderActions({ status: 'running', role: 'admin' });
		const trigger = screen.getByRole('button', { name: 'More actions' });
		await fireEvent.click(trigger);
		const first = screen.getByRole('menuitem', { name: /Migrate/ });
		await waitFor(() => expect(document.activeElement).toBe(first));

		await fireEvent.keyDown(first, { key: 'Escape' });
		expect(screen.queryByRole('menu')).toBeNull();
		expect(trigger.getAttribute('aria-controls')).toBeNull();
		expect(document.activeElement).toBe(trigger);

		await fireEvent.click(trigger);
		await waitFor(() => expect(document.activeElement).toBe(screen.getByRole('menuitem', { name: /Migrate/ })));
		const tabAllowed = await fireEvent.keyDown(screen.getByRole('menuitem', { name: /Migrate/ }), {
			key: 'Tab'
		});
		expect(tabAllowed).toBe(true);
		expect(screen.queryByRole('menu')).toBeNull();
		expect(document.activeElement).toBe(trigger);
	});

	it('activates a focused menu item with the keyboard and returns focus to the trigger', async () => {
		const { onAction } = renderActions({ status: 'running', role: 'admin' });
		const trigger = screen.getByRole('button', { name: 'More actions' });
		await fireEvent.click(trigger);
		const menu = screen.getByRole('menu');
		await waitFor(() => expect(document.activeElement).toBe(screen.getByRole('menuitem', { name: /Migrate/ })));
		await fireEvent.keyDown(menu, { key: 'End' });
		const deleteItem = screen.getByRole('menuitem', { name: /Delete/ });
		expect(document.activeElement).toBe(deleteItem);
		await fireEvent.keyDown(deleteItem, { key: 'Enter' });
		expect(onAction).toHaveBeenCalledWith('delete');
		expect(screen.queryByRole('menu')).toBeNull();
		expect(document.activeElement).toBe(trigger);
	});

	it('shows a neutral checking reason instead of sign-in text while the role hint is unresolved', async () => {
		renderActions({ status: 'running', role: null, roleResolved: false });
		const group = screen.getByRole('group', { name: 'Power controls' });
		const shutdown = within(group).getByRole('button', { name: 'Shutdown' });
		expect(shutdown.getAttribute('aria-disabled')).toBe('true');
		await expectTooltip(shutdown, 'Shutdown — Checking permissions...');
		expect(screen.queryByText(/sign in again/i)).toBeNull();
	});
});
