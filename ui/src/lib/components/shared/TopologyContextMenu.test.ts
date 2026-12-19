import { render, screen, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import TopologyContextMenu from './TopologyContextMenu.svelte';

const contextMenu = {
	x: 40,
	y: 40,
	title: 'Global Fleet',
	subtitle: '1 host · 2 workloads',
	type: 'fleet',
	actions: [
		{ label: 'Open instances', hint: 'All workloads', run: vi.fn() },
		{ label: 'Open tasks', hint: 'Operations', run: vi.fn() }
	]
};

describe('TopologyContextMenu', () => {
	let invoker: HTMLButtonElement;
	let otherButton: HTMLButtonElement;
	let outside: HTMLDivElement;

	beforeEach(() => {
		invoker = document.createElement('button');
		invoker.type = 'button';
		invoker.textContent = 'Invoker';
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
		const onClose = vi.fn();
		render(TopologyContextMenu, { props: { contextMenu, onClose } });
		const menu = await screen.findByRole('menu', { name: 'Topology actions for Global Fleet' });
		await waitFor(() => {
			expect(menu.querySelector('[role="menuitem"]')).toBe(document.activeElement);
		});
		return { menu, onClose };
	}

	it('Escape closes once and restores focus to the invoker', async () => {
		const { menu, onClose } = await renderOpen();
		const firstItem = menu.querySelector<HTMLButtonElement>('[role="menuitem"]')!;
		firstItem.focus();

		// Dispatch on the focused item so both the document capture handler and
		// the menu's own keydown handler could observe Escape; only one close
		// may fire.
		await fireEvent.keyDown(firstItem, { key: 'Escape' });

		expect(onClose).toHaveBeenCalledTimes(1);
		expect(document.activeElement).toBe(invoker);
	});

	it('outside click on non-interactive background restores focus to the invoker', async () => {
		const { onClose } = await renderOpen();
		// Simulate user focus moving to the clicked background before click.
		invoker.blur();
		(outside as HTMLElement).setAttribute('tabindex', '-1');
		outside.focus();
		(outside as HTMLElement).removeAttribute('tabindex');

		await fireEvent.click(outside);

		expect(onClose).toHaveBeenCalledTimes(1);
		expect(document.activeElement).toBe(invoker);
	});

	it('outside click on an interactive control leaves focus with that control', async () => {
		const { onClose } = await renderOpen();
		otherButton.focus();

		await fireEvent.click(otherButton);

		expect(onClose).toHaveBeenCalledTimes(1);
		expect(document.activeElement).toBe(otherButton);
	});

	it('catches rejected async actions so menu refresh failures do not leak unhandled rejections', async () => {
		const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
		const failingRun = vi.fn().mockRejectedValue(new Error('refresh failed'));
		const onClose = vi.fn();
		render(TopologyContextMenu, {
			props: {
				contextMenu: {
					...contextMenu,
					actions: [{ label: 'Refresh topology', hint: 'Fetch latest', run: failingRun }]
				},
				onClose
			}
		});
		const item = await screen.findByRole('menuitem', { name: /Refresh topology/i });

		await fireEvent.click(item);

		await waitFor(() => expect(consoleError).toHaveBeenCalled());
		expect(failingRun).toHaveBeenCalledTimes(1);
		expect(onClose).toHaveBeenCalledTimes(1);
		consoleError.mockRestore();
	});
});
