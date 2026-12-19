import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import UserMenu from './UserMenu.svelte';
import { theme } from '#lib/stores/theme.svelte.ts';

vi.mock('#lib/api/client.ts', () => ({
	createAPIClient: vi.fn(() => ({ logout: vi.fn(async () => {}) })),
	clearToken: vi.fn()
}));

function classTokens(element: Element): string[] {
	return (element.getAttribute('class') ?? '').split(/\s+/).filter(Boolean);
}

describe('UserMenu menu states', () => {
	beforeAll(() => {
		if (!Element.prototype.animate) {
			Element.prototype.animate = vi.fn(() => ({
				cancel: vi.fn(),
				finish: vi.fn(),
				play: vi.fn(),
				pause: vi.fn(),
				effect: null,
				onfinish: null,
				currentTime: 0
			})) as unknown as typeof Element.prototype.animate;
		}
	});

	afterEach(() => {
		cleanup();
	});

	it('selected items use selected text without the base sidebar text utility', async () => {
		render(UserMenu);
		const trigger = screen.getByRole('button', { name: /Administrator/ });
		await fireEvent.click(trigger);
		const items = await screen.findAllByRole('menuitem');

		const selectedTokens = classTokens(items[0]);
		expect(selectedTokens).toContain('bg-(--sidebar-selected-bg)');
		expect(selectedTokens).toContain('text-(--sidebar-selected-text)');
		expect(selectedTokens).not.toContain('text-(--sidebar-text)');

		await fireEvent.keyDown(trigger, { key: 'ArrowDown' });
		await fireEvent.keyDown(trigger, { key: 'ArrowDown' });
		const themeToggleTokens = classTokens(screen.getAllByRole('menuitem')[2]);
		expect(themeToggleTokens).toContain('bg-(--sidebar-selected-bg)');
		expect(themeToggleTokens).toContain('text-(--sidebar-selected-text)');
		expect(themeToggleTokens).not.toContain('text-(--sidebar-text)');
	});

	it('activates the pointer-focused item when Enter is pressed', async () => {
		render(UserMenu);
		const trigger = screen.getByRole('button', { name: /Administrator/ });
		await fireEvent.click(trigger);
		const themeToggle = screen.getByRole('menuitem', { name: /(Dark|Light) Mode/ });
		const before = theme.value;
		themeToggle.focus();
		await fireEvent.keyDown(themeToggle, { key: 'Enter' });
		expect(theme.value).not.toBe(before);
		theme.toggle();
	});

	it('selected logout item uses danger text without the base sidebar text utility', async () => {
		render(UserMenu);
		const trigger = screen.getByRole('button', { name: /Administrator/ });
		await fireEvent.click(trigger);
		await screen.findAllByRole('menuitem');

		await fireEvent.keyDown(trigger, { key: 'End' });
		await waitFor(() => {
			const logoutTokens = classTokens(screen.getAllByRole('menuitem')[3]);
			expect(logoutTokens).toContain('bg-(--sidebar-hover)');
			expect(logoutTokens).toContain('text-(--sidebar-danger-text)');
			expect(logoutTokens).not.toContain('text-(--sidebar-text)');
		});
	});
});
