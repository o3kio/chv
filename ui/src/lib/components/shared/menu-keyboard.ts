/**
 * Shared WAI-ARIA menu keyboard/focus helpers.
 *
 * Disabled menu items remain focusable (aria-disabled rather than native
 * disabled) so assistive technology users can discover why an action is
 * unavailable. Activation is guarded by the caller and by this helper.
 */

export function getMenuItems(menu: HTMLElement | null): HTMLElement[] {
	if (!menu) return [];
	return Array.from(menu.querySelectorAll<HTMLElement>('[role="menuitem"]'));
}

export function focusMenuItem(menu: HTMLElement | null, index: number): void {
	const items = getMenuItems(menu);
	if (items.length === 0) {
		menu?.focus();
		return;
	}
	const next = ((index % items.length) + items.length) % items.length;
	items[next]?.focus();
}

export function focusFirstMenuItem(menu: HTMLElement | null): void {
	focusMenuItem(menu, 0);
}

export function getFocusedMenuItem(menu: HTMLElement | null): HTMLElement | null {
	const active = document.activeElement;
	if (!(active instanceof HTMLElement)) return null;
	return getMenuItems(menu).includes(active) ? active : null;
}

export function handleMenuNavigation(
	event: KeyboardEvent,
	menu: HTMLElement | null,
	onClose: () => void
): void {
	const items = getMenuItems(menu);
	const currentIndex = items.indexOf(document.activeElement as HTMLElement);

	switch (event.key) {
		case 'ArrowDown':
			event.preventDefault();
			if (items.length > 0) {
				focusMenuItem(menu, currentIndex < 0 ? 0 : currentIndex + 1);
			}
			break;
		case 'ArrowUp':
			event.preventDefault();
			if (items.length > 0) {
				focusMenuItem(menu, currentIndex < 0 ? items.length - 1 : currentIndex - 1);
			}
			break;
		case 'Home':
			event.preventDefault();
			focusMenuItem(menu, 0);
			break;
		case 'End':
			event.preventDefault();
			focusMenuItem(menu, items.length - 1);
			break;
		case 'Escape':
			event.preventDefault();
			event.stopPropagation();
			onClose();
			break;
		case 'Tab':
			// Close and place focus back on the trigger without preventing the
			// browser's default Tab action so one Tab advances out of the menu
			// to the next/previous tabbable element in document order.
			onClose();
			break;
		case 'Enter':
		case ' ': {
			const item = getFocusedMenuItem(menu);
			if (!item) return;
			event.preventDefault();
			if (item.getAttribute('aria-disabled') !== 'true') {
				item.click();
			}
			break;
		}
	}
}
