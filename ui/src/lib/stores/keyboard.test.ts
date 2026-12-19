import { afterEach, describe, expect, it, vi } from 'vitest';
import {
	createGlobalShortcuts,
	initKeyboardShortcuts,
	registerShortcuts
} from './keyboard.svelte.ts';

vi.mock('$app/navigation', () => ({
	goto: vi.fn()
}));

describe('global command palette shortcuts', () => {
	let cleanupKeyboard: (() => void) | undefined;
	let unregister: (() => void) | undefined;

	afterEach(() => {
		cleanupKeyboard?.();
		unregister?.();
		cleanupKeyboard = undefined;
		unregister = undefined;
		document.body.innerHTML = '';
	});

	it('opens the single palette handler for both Ctrl+K and Meta+K', () => {
		const openPalette = vi.fn();
		const openQuickActions = vi.fn();
		cleanupKeyboard = initKeyboardShortcuts();
		unregister = registerShortcuts(createGlobalShortcuts(openQuickActions, openPalette));

		window.dispatchEvent(
			new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true, cancelable: true })
		);
		window.dispatchEvent(
			new KeyboardEvent('keydown', { key: 'k', metaKey: true, bubbles: true, cancelable: true })
		);

		expect(openPalette).toHaveBeenCalledTimes(2);
		expect(openQuickActions).not.toHaveBeenCalled();
	});

	it('keeps the palette shortcut suppressed inside editable fields', () => {
		const openPalette = vi.fn();
		const input = document.createElement('input');
		document.body.appendChild(input);
		input.focus();
		cleanupKeyboard = initKeyboardShortcuts();
		unregister = registerShortcuts(createGlobalShortcuts(vi.fn(), openPalette));

		input.dispatchEvent(
			new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true, cancelable: true })
		);

		expect(openPalette).not.toHaveBeenCalled();
	});
});
