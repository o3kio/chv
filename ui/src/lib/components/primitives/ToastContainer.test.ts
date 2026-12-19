import { render, screen, cleanup } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import ToastContainer from './ToastContainer.svelte';
import { toast } from '#lib/stores/toast.svelte.ts';
import {
	registerFocusTrap,
	unregisterFocusTrap,
	type FocusTrapEntry
} from '#lib/components/shared/focus-trap-manager.ts';

// jsdom does not implement the Web Animations API used by Svelte transitions.
if (!Element.prototype.animate) {
	Element.prototype.animate = function () {
		const animation = {
			onfinish: null as (() => void) | null,
			cancel() {},
			finish() {},
			effect: null
		};
		queueMicrotask(() => animation.onfinish?.());
		return animation as unknown as Animation;
	};
}

function isInertOrAriaHidden(element: Element): boolean {
	return element.closest('[inert], [aria-hidden="true"]') !== null;
}

describe('ToastContainer.svelte', () => {
	afterEach(() => {
		cleanup();
		for (const item of [...toast.toasts]) toast.dismiss(item.id);
		document.body.innerHTML = '';
		document.body.style.overflow = '';
	});

	it('keeps the notifications live region and dismiss action exposed while a focus trap is open', async () => {
		render(ToastContainer);
		toast.error('Maintenance window scheduled');

		const region = screen.getByRole('region', { name: 'Notifications' });
		const alert = await screen.findByRole('alert');
		const dismiss = screen.getByRole('button', { name: 'Dismiss notification' });

		expect(region.getAttribute('role')).toBe('region');
		expect(region.getAttribute('aria-live')).toBe('polite');
		expect(region.hasAttribute('data-focus-trap-ignore')).toBe(true);

		const dialog = document.createElement('div');
		dialog.innerHTML = '<div role="dialog" tabindex="-1"><button id="close">Close</button></div>';
		document.body.appendChild(dialog);
		const entry: FocusTrapEntry = {
			container: dialog,
			getOnEscape: () => undefined,
			getRestoreFocus: () => true,
			getInitialFocus: () => undefined,
			previouslyFocused: null,
			focusTimer: null
		};

		registerFocusTrap(entry);
		try {
			expect(region.hasAttribute('inert')).toBe(false);
			expect(region.getAttribute('aria-hidden')).toBeNull();
			expect(isInertOrAriaHidden(region)).toBe(false);
			expect(isInertOrAriaHidden(alert)).toBe(false);
			expect(isInertOrAriaHidden(dismiss)).toBe(false);

			dismiss.focus();
			expect(document.activeElement).toBe(dismiss);
			const close = dialog.querySelector<HTMLButtonElement>('#close')!;
			window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }));
			expect(document.activeElement).toBe(close);
			window.dispatchEvent(
				new KeyboardEvent('keydown', { key: 'Tab', shiftKey: true, bubbles: true, cancelable: true })
			);
			expect(document.activeElement).toBe(dismiss);
		} finally {
			unregisterFocusTrap(entry);
			dialog.remove();
		}
	});
});
