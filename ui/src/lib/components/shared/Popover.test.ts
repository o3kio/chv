import { cleanup, fireEvent, render, screen } from '@testing-library/svelte';
import { tick } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import PopoverFixture from './PopoverFixture.svelte';

const viewportDescriptors = {
	innerWidth: Object.getOwnPropertyDescriptor(window, 'innerWidth'),
	innerHeight: Object.getOwnPropertyDescriptor(window, 'innerHeight')
};

function restoreViewport() {
	for (const key of ['innerWidth', 'innerHeight'] as const) {
		const descriptor = viewportDescriptors[key];
		if (descriptor) {
			Object.defineProperty(window, key, descriptor);
		} else {
			delete (window as unknown as Record<string, unknown>)[key];
		}
	}
}

describe('Popover', () => {
	afterEach(() => {
		cleanup();
		vi.restoreAllMocks();
		restoreViewport();
	});

	it('opens structured help, focuses the first control, and restores focus on Escape', async () => {
		render(PopoverFixture);
		const trigger = screen.getByRole('button', { name: 'Power state help' });
		await fireEvent.click(trigger);
		await tick();
		expect(screen.getByRole('dialog', { name: 'Power state help' })).toBeTruthy();
		expect(screen.getByRole('link', { name: 'View tasks' })).toBeTruthy();
		expect(screen.getByRole('button', { name: 'Close help' })).toBe(document.activeElement);
		await fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });
		expect(screen.queryByRole('dialog')).toBeNull();
		expect(trigger).toBe(document.activeElement);
	});

	it('closes from the close button and restores focus to the trigger', async () => {
		render(PopoverFixture);
		const trigger = screen.getByRole('button', { name: 'Power state help' });
		await fireEvent.click(trigger);
		await tick();
		const close = screen.getByRole('button', { name: 'Close help' });
		expect(close).toBe(document.activeElement);
		await fireEvent.click(close);
		expect(screen.queryByRole('dialog')).toBeNull();
		expect(trigger).toBe(document.activeElement);
	});


	it('clamps inside the left edge and flips above when space below is constrained', async () => {
		Object.defineProperty(window, 'innerWidth', { configurable: true, value: 360 });
		Object.defineProperty(window, 'innerHeight', { configurable: true, value: 240 });
		vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
			this: HTMLElement
		) {
			if (this.classList.contains('help-popover-trigger')) {
				return DOMRect.fromRect({ x: 10, y: 200, width: 32, height: 28 });
			}
			if (this.classList.contains('help-popover-panel')) {
				return DOMRect.fromRect({ x: 0, y: 0, width: 300, height: 160 });
			}
			return DOMRect.fromRect({ x: 0, y: 0, width: 0, height: 0 });
		});
		render(PopoverFixture);
		const trigger = screen.getByRole('button', { name: 'Power state help' });
		await fireEvent.click(trigger);
		await tick();
		const panel = screen.getByRole('dialog', { name: 'Power state help' });
		await vi.waitFor(() => expect(panel.style.left).toBe('8px'));
		expect(panel.style.top).toBe('34px');
		expect(panel.classList.contains('help-popover-panel-open')).toBe(true);
	});

	it('repositions while open on scroll and resize', async () => {
		Object.defineProperty(window, 'innerWidth', { configurable: true, value: 800 });
		Object.defineProperty(window, 'innerHeight', { configurable: true, value: 600 });
		let triggerRect = DOMRect.fromRect({ x: 100, y: 100, width: 32, height: 28 });
		vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
			this: HTMLElement
		) {
			if (this.classList.contains('help-popover-trigger')) return triggerRect;
			if (this.classList.contains('help-popover-panel')) {
				return DOMRect.fromRect({ x: 0, y: 0, width: 200, height: 100 });
			}
			return DOMRect.fromRect({ x: 0, y: 0, width: 0, height: 0 });
		});
		render(PopoverFixture);
		const trigger = screen.getByRole('button', { name: 'Power state help' });
		await fireEvent.click(trigger);
		await tick();
		const panel = screen.getByRole('dialog', { name: 'Power state help' });
		await vi.waitFor(() => expect(panel.style.left).toBe('8px'));
		expect(panel.style.top).toBe('134px');

		triggerRect = DOMRect.fromRect({ x: 500, y: 300, width: 32, height: 28 });
		window.dispatchEvent(new Event('scroll'));
		await tick();
		expect(panel.style.left).toBe('332px');
		expect(panel.style.top).toBe('334px');

		triggerRect = DOMRect.fromRect({ x: 700, y: 520, width: 32, height: 28 });
		window.dispatchEvent(new Event('resize'));
		await tick();
		expect(panel.style.left).toBe('532px');
		expect(panel.style.top).toBe('414px');
	});

	it('closes on Escape while focus has returned to the trigger', async () => {
		render(PopoverFixture);
		const trigger = screen.getByRole('button', { name: 'Power state help' });
		await fireEvent.click(trigger);
		await tick();
		expect(screen.getByRole('dialog', { name: 'Power state help' })).toBeTruthy();
		trigger.focus();
		expect(trigger).toBe(document.activeElement);
		await fireEvent.keyDown(trigger, { key: 'Escape' });
		expect(screen.queryByRole('dialog')).toBeNull();
		expect(trigger).toBe(document.activeElement);
	});

	it('consumes Escape before an enclosing focus trap listener while open', async () => {
		render(PopoverFixture);
		const trigger = screen.getByRole('button', { name: 'Power state help' });
		await fireEvent.click(trigger);
		await tick();
		const parentEscape = vi.fn();
		window.addEventListener('keydown', parentEscape);
		try {
			await fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });
			expect(screen.queryByRole('dialog')).toBeNull();
			expect(parentEscape).not.toHaveBeenCalled();

			await tick();
			await fireEvent.keyDown(document.body, { key: 'Escape' });
			expect(parentEscape).toHaveBeenCalledTimes(1);
		} finally {
			window.removeEventListener('keydown', parentEscape);
		}
	});

	it('dismisses all open popovers on one Escape without reaching an enclosing focus trap', async () => {
		render(PopoverFixture);
		render(PopoverFixture);
		const triggers = screen.getAllByRole('button', { name: 'Power state help' });
		await fireEvent.click(triggers[0]);
		await tick();
		await fireEvent.click(triggers[1]);
		await tick();
		expect(screen.getAllByRole('dialog', { name: 'Power state help' })).toHaveLength(2);

		const parentEscape = vi.fn();
		window.addEventListener('keydown', parentEscape);
		try {
			await fireEvent.keyDown(document.body, { key: 'Escape' });
			expect(screen.queryAllByRole('dialog', { name: 'Power state help' })).toHaveLength(0);
			expect(parentEscape).not.toHaveBeenCalled();

			await tick();
			await fireEvent.keyDown(document.body, { key: 'Escape' });
			expect(parentEscape).toHaveBeenCalledTimes(1);
		} finally {
			window.removeEventListener('keydown', parentEscape);
		}
	});

	it('closes on an outside pointerdown but stays open for inside pointerdowns', async () => {
		render(PopoverFixture);
		const trigger = screen.getByRole('button', { name: 'Power state help' });
		await fireEvent.click(trigger);
		await tick();
		const dialog = screen.getByRole('dialog', { name: 'Power state help' });
		await fireEvent.pointerDown(dialog);
		expect(screen.queryByRole('dialog')).toBeTruthy();
		await fireEvent.pointerDown(document.body);
		expect(screen.queryByRole('dialog')).toBeNull();
	});

	it('restores trigger focus when an outside pointerdown lands on a non-focusable area', async () => {
		render(PopoverFixture);
		const trigger = screen.getByRole('button', { name: 'Power state help' });
		await fireEvent.click(trigger);
		await tick();
		expect(screen.getByRole('button', { name: 'Close help' })).toBe(document.activeElement);

		await fireEvent.pointerDown(document.body);
		expect(screen.queryByRole('dialog')).toBeNull();
		await vi.waitFor(() => expect(trigger).toBe(document.activeElement));
	});

	it('keeps focus on a focusable outside target after an outside pointerdown', async () => {
		render(PopoverFixture);
		const trigger = screen.getByRole('button', { name: 'Power state help' });
		await fireEvent.click(trigger);
		await tick();
		const outside = document.createElement('button');
		outside.textContent = 'Outside action';
		document.body.append(outside);
		try {
			await fireEvent.pointerDown(outside);
			outside.focus();
			await new Promise((resolve) => setTimeout(resolve, 10));
			expect(screen.queryByRole('dialog')).toBeNull();
			expect(outside).toBe(document.activeElement);
		} finally {
			outside.remove();
		}
	});
});
