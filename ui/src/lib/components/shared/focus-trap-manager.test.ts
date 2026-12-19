import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
	focusTrapInitialByContainer,
	registerFocusTrap,
	unregisterFocusTrap,
	type FocusTrapEntry
} from './focus-trap-manager.ts';

type EntryOptions = {
	onEscape?: () => void;
	restoreFocus?: boolean;
	initialFocus?: string;
};

const mounted: FocusTrapEntry[] = [];

function track(entry: FocusTrapEntry): FocusTrapEntry {
	mounted.push(entry);
	return entry;
}

function makeEntry(container: HTMLElement, options: EntryOptions = {}): FocusTrapEntry {
	return track({
		container,
		getOnEscape: () => options.onEscape,
		getRestoreFocus: () => options.restoreFocus ?? true,
		getInitialFocus: () => options.initialFocus,
		previouslyFocused: null,
		focusTimer: null
	});
}

async function flushFocusTimer() {
	await new Promise((resolve) => setTimeout(resolve, 0));
}

function pressKey(key: string, options: KeyboardEventInit = {}) {
	window.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...options }));
}

function cleanupEntries() {
	for (const entry of mounted.splice(0)) unregisterFocusTrap(entry);
}

describe('focus-trap-manager stack', () => {
	beforeEach(() => {
		document.body.innerHTML = `
			<button id="outside">Outside</button>
			<div id="app">
				<section id="layer1">
					<button id="a">A</button>
					<button id="b">B</button>
				</section>
				<section id="layer2">
					<button id="c">C</button>
					<button id="d">D</button>
				</section>
			</div>
			<main id="main"><button id="m">Main</button></main>
		`;
		document.body.style.overflow = '';
	});

	afterEach(() => {
		cleanupEntries();
		document.body.innerHTML = '';
		document.body.style.overflow = '';
	});

	it('marks background inert, locks overflow, traps Tab, and restores on LIFO close', async () => {
		document.body.style.overflow = 'scroll';
		const outside = document.getElementById('outside') as HTMLButtonElement;
		const a = document.getElementById('a') as HTMLButtonElement;
		const b = document.getElementById('b') as HTMLButtonElement;
		const onEscape = vi.fn();
		outside.focus();

		const entry = makeEntry(document.getElementById('layer1')!, { onEscape });
		registerFocusTrap(entry);
		await flushFocusTimer();

		expect(a).toBe(document.activeElement);
		expect(document.body.style.overflow).toBe('hidden');
		expect(outside.hasAttribute('inert')).toBe(true);
		expect(outside.getAttribute('aria-hidden')).toBe('true');
		expect(document.getElementById('layer1')!.hasAttribute('inert')).toBe(false);
		expect(document.getElementById('layer2')!.hasAttribute('inert')).toBe(true);

		pressKey('Escape');
		expect(onEscape).toHaveBeenCalledTimes(1);

		b.focus();
		pressKey('Tab');
		expect(a).toBe(document.activeElement);
		pressKey('Tab', { shiftKey: true });
		expect(b).toBe(document.activeElement);

		unregisterFocusTrap(entry);
		expect(outside).toBe(document.activeElement);
		expect(document.body.style.overflow).toBe('scroll');
		expect(document.querySelectorAll('[inert]')).toHaveLength(0);
		expect(outside.hasAttribute('aria-hidden')).toBe(false);
	});

	it('keeps direct and nested data-focus-trap-ignore regions exposed while inerting background', async () => {
		document.body.innerHTML = `
			<div id="outside"><button id="outside-btn">Outside</button></div>
			<section id="trap"><button id="trap-btn">Trap</button></section>
			<div id="ignored" data-focus-trap-ignore><button id="ignored-btn">Live</button></div>
			<div id="wrapper">
				<button id="wrapper-btn">Background action</button>
				<div id="nested">
					<div id="deep-ignored" data-focus-trap-ignore><button id="deep-btn">Nested live</button></div>
				</div>
			</div>
		`;

		const entry = makeEntry(document.getElementById('trap')!);
		registerFocusTrap(entry);
		await flushFocusTimer();

		const outside = document.getElementById('outside')!;
		const outsideBtn = document.getElementById('outside-btn')!;
		const ignored = document.getElementById('ignored')!;
		const ignoredBtn = document.getElementById('ignored-btn')!;
		const wrapper = document.getElementById('wrapper')!;
		const wrapperBtn = document.getElementById('wrapper-btn')!;
		const deepIgnored = document.getElementById('deep-ignored')!;
		const deepBtn = document.getElementById('deep-btn')!;

		expect(outside.hasAttribute('inert')).toBe(true);
		expect(outside.getAttribute('aria-hidden')).toBe('true');
		expect(outsideBtn.closest('[inert]')).not.toBeNull();
		expect(ignored.hasAttribute('inert')).toBe(false);
		expect(ignored.getAttribute('aria-hidden')).toBeNull();
		expect(ignoredBtn.hasAttribute('inert')).toBe(false);
		expect(ignoredBtn.getAttribute('aria-hidden')).toBeNull();
		// Wrappers containing an exempt region cannot be inert themselves, but
		// their non-exempt children are still hidden.
		expect(wrapper.hasAttribute('inert')).toBe(false);
		expect(wrapper.getAttribute('aria-hidden')).toBeNull();
		expect(wrapperBtn.hasAttribute('inert')).toBe(true);
		expect(wrapperBtn.getAttribute('aria-hidden')).toBe('true');
		expect(deepIgnored.hasAttribute('inert')).toBe(false);
		expect(deepIgnored.getAttribute('aria-hidden')).toBeNull();
		expect(deepBtn.hasAttribute('inert')).toBe(false);
		expect(deepBtn.getAttribute('aria-hidden')).toBeNull();

		// Exempt controls remain focusable and join the trap's Tab cycle.
		ignoredBtn.focus();
		expect(document.activeElement).toBe(ignoredBtn);
		pressKey('Tab');
		expect(document.activeElement).toBe(deepBtn);
		pressKey('Tab');
		expect(document.activeElement).toBe(document.getElementById('trap-btn'));
		pressKey('Tab', { shiftKey: true });
		expect(document.activeElement).toBe(deepBtn);

		unregisterFocusTrap(entry);
		expect(document.querySelectorAll('[inert]')).toHaveLength(0);
		expect(document.querySelectorAll('[aria-hidden="true"]')).toHaveLength(0);
	});

	it('gives keyboard handling only to the topmost trap and restores layered focus', async () => {
		const outside = document.getElementById('outside') as HTMLButtonElement;
		const a = document.getElementById('a') as HTMLButtonElement;
		const c = document.getElementById('c') as HTMLButtonElement;
		const d = document.getElementById('d') as HTMLButtonElement;
		const onEscape1 = vi.fn();
		const onEscape2 = vi.fn();
		outside.focus();

		const first = makeEntry(document.getElementById('layer1')!, { onEscape: onEscape1 });
		registerFocusTrap(first);
		await flushFocusTimer();
		expect(a).toBe(document.activeElement);

		const second = makeEntry(document.getElementById('layer2')!, { onEscape: onEscape2 });
		registerFocusTrap(second);
		await flushFocusTimer();
		expect(c).toBe(document.activeElement);
		expect(document.body.style.overflow).toBe('hidden');
		expect(document.getElementById('layer1')!.hasAttribute('inert')).toBe(true);
		expect(document.getElementById('layer2')!.hasAttribute('inert')).toBe(false);

		// Only the topmost trap receives Escape.
		pressKey('Escape');
		expect(onEscape2).toHaveBeenCalledTimes(1);
		expect(onEscape1).not.toHaveBeenCalled();

		// Tab wraps within the topmost trap, not the underlying one.
		d.focus();
		pressKey('Tab');
		expect(c).toBe(document.activeElement);
		pressKey('Tab', { shiftKey: true });
		expect(d).toBe(document.activeElement);

		// Focus escaping to the background is pulled back to the topmost trap.
		document.getElementById('m')!.focus();
		expect(c).toBe(document.activeElement);

		// Closing the topmost trap restores focus inside the remaining trap.
		unregisterFocusTrap(second);
		expect(a).toBe(document.activeElement);
		expect(document.body.style.overflow).toBe('hidden');
		expect(outside.hasAttribute('inert')).toBe(true);
		expect(document.getElementById('layer1')!.hasAttribute('inert')).toBe(false);

		pressKey('Escape');
		expect(onEscape1).toHaveBeenCalledTimes(1);

		unregisterFocusTrap(first);
		expect(outside).toBe(document.activeElement);
		expect(document.body.style.overflow).toBe('');
		expect(document.querySelectorAll('[inert]')).toHaveLength(0);
	});

	it('does not restore focus when a lower trap closes while a trap above it remains active', async () => {
		const outside = document.getElementById('outside') as HTMLButtonElement;
		const c = document.getElementById('c') as HTMLButtonElement;
		const onEscape1 = vi.fn();
		const onEscape2 = vi.fn();
		outside.focus();

		const first = makeEntry(document.getElementById('layer1')!, { onEscape: onEscape1 });
		registerFocusTrap(first);
		await flushFocusTimer();

		const second = makeEntry(document.getElementById('layer2')!, { onEscape: onEscape2 });
		registerFocusTrap(second);
		await flushFocusTimer();
		expect(c).toBe(document.activeElement);

		// Removing the lower trap must not steal focus back to its old invoker.
		unregisterFocusTrap(first);
		expect(c).toBe(document.activeElement);
		expect(outside).not.toBe(document.activeElement);
		expect(document.body.style.overflow).toBe('hidden');
		expect(outside.hasAttribute('inert')).toBe(true);
		expect(document.getElementById('layer1')!.hasAttribute('inert')).toBe(true);

		pressKey('Escape');
		expect(onEscape1).not.toHaveBeenCalled();
		expect(onEscape2).toHaveBeenCalledTimes(1);

		// The second trap's original focus target was removed with layer1, so
		// it must not focus a disconnected node, while still releasing locks.
		document.getElementById('layer1')!.remove();
		unregisterFocusTrap(second);
		expect(document.body.style.overflow).toBe('');
		expect(document.querySelectorAll('[inert]')).toHaveLength(0);
	});

	it('supports overlapping traps in the reverse open/close order', async () => {
		const outside = document.getElementById('outside') as HTMLButtonElement;
		const a = document.getElementById('a') as HTMLButtonElement;
		const c = document.getElementById('c') as HTMLButtonElement;
		outside.focus();

		const lower = makeEntry(document.getElementById('layer2')!);
		registerFocusTrap(lower);
		await flushFocusTimer();
		expect(c).toBe(document.activeElement);

		const upper = makeEntry(document.getElementById('layer1')!);
		registerFocusTrap(upper);
		await flushFocusTimer();
		expect(a).toBe(document.activeElement);
		expect(document.getElementById('layer2')!.hasAttribute('inert')).toBe(true);

		unregisterFocusTrap(upper);
		expect(c).toBe(document.activeElement);
		expect(document.body.style.overflow).toBe('hidden');
		expect(document.getElementById('layer2')!.hasAttribute('inert')).toBe(false);

		unregisterFocusTrap(lower);
		expect(outside).toBe(document.activeElement);
		expect(document.body.style.overflow).toBe('');
	});

	it('moves focus when the topmost trap changes its initialFocus selector', async () => {
		const a = document.getElementById('a') as HTMLButtonElement;
		const b = document.getElementById('b') as HTMLButtonElement;
		let selector: string | undefined = '#a';

		const entry = track({
			container: document.getElementById('layer1')!,
			getOnEscape: () => undefined,
			getRestoreFocus: () => true,
			getInitialFocus: () => selector,
			previouslyFocused: null,
			focusTimer: null
		});
		registerFocusTrap(entry);
		await flushFocusTimer();
		expect(a).toBe(document.activeElement);

		selector = '#b';
		focusTrapInitialByContainer(entry.container);
		expect(b).toBe(document.activeElement);
	});
});
