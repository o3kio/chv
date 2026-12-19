import { afterEach, describe, expect, it, vi } from 'vitest';
import { handleMenuNavigation } from './menu-keyboard.ts';

describe('handleMenuNavigation', () => {
	afterEach(() => {
		document.body.innerHTML = '';
	});

	it('closes on Tab without preventing the browser default for forward or backward tabbing', () => {
		const menu = document.createElement('div');
		menu.setAttribute('role', 'menu');
		const item = document.createElement('button');
		item.setAttribute('role', 'menuitem');
		item.tabIndex = -1;
		menu.appendChild(item);
		document.body.appendChild(menu);
		item.focus();

		const onClose = vi.fn();
		for (const shiftKey of [false, true]) {
			const event = new KeyboardEvent('keydown', {
				key: 'Tab',
				bubbles: true,
				cancelable: true,
				shiftKey
			});
			handleMenuNavigation(event, menu, onClose);
			expect(event.defaultPrevented).toBe(false);
		}
		expect(onClose).toHaveBeenCalledTimes(2);
	});
});
