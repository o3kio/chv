/**
 * Shared focus-trap stack.
 *
 * Every mounted `FocusTrap` registers an entry here. Only the topmost entry
 * handles keyboard/focus containment, and only its background branches are
 * marked `inert`/`aria-hidden`. Body scroll locking and document listeners are
 * shared and cleaned up when the stack becomes empty.
 */

export interface FocusTrapEntry {
	container: HTMLElement;
	getOnEscape: () => (() => void) | undefined;
	getRestoreFocus: () => boolean;
	getInitialFocus: () => string | undefined;
	previouslyFocused: HTMLElement | null;
	focusTimer: number | null;
}

const FOCUSABLE_SELECTORS = [
	'button:not([disabled]):not([aria-hidden="true"])',
	'a[href]:not([aria-hidden="true"])',
	'input:not([disabled]):not([type="hidden"]):not([aria-hidden="true"])',
	'select:not([disabled]):not([aria-hidden="true"])',
	'textarea:not([disabled]):not([aria-hidden="true"])',
	'[tabindex]:not([tabindex="-1"]):not([aria-hidden="true"])',
	'[contenteditable]:not([contenteditable="false"])'
].join(', ');

const stack: FocusTrapEntry[] = [];
let bodyOverflowLocks = 0;
let previousBodyOverflow = '';
let listenersAttached = false;

interface ManagedElementState {
	wasInert: boolean;
	previousAriaHidden: string | null;
}

function setInert(element: HTMLElement, value: boolean) {
	if (value) element.setAttribute('inert', '');
	else element.removeAttribute('inert');
}

const managedElements = new Map<HTMLElement, ManagedElementState>();

function getFocusableElements(container: HTMLElement): HTMLElement[] {
	return Array.from(container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTORS)).filter((el) => {
		const style = window.getComputedStyle(el);
		if (style.display === 'none' || style.visibility === 'hidden') return false;
		if (el.hasAttribute('disabled') || el.closest('[hidden], [inert]')) return false;
		return true;
	});
}

function getExposedIgnoredRegions(): HTMLElement[] {
	return Array.from(document.querySelectorAll<HTMLElement>('[data-focus-trap-ignore]')).filter(
		(el) => !el.closest('[inert], [aria-hidden="true"]')
	);
}

function isInFocusTrapScope(container: HTMLElement, node: Node): boolean {
	if (container.contains(node)) return true;
	const element = node instanceof Element ? node : node.parentElement;
	const ignored = element?.closest<HTMLElement>('[data-focus-trap-ignore]');
	return Boolean(ignored && !ignored.closest('[inert], [aria-hidden="true"]'));
}

function getTrapFocusableElements(container: HTMLElement): HTMLElement[] {
	const elements = getFocusableElements(container);
	const seen = new Set(elements);
	for (const region of getExposedIgnoredRegions()) {
		for (const el of getFocusableElements(region)) {
			if (!seen.has(el)) {
				seen.add(el);
				elements.push(el);
			}
		}
	}
	return elements.sort((a, b) => {
		if (a === b) return 0;
		return a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING ? -1 : 1;
	});
}

function focusInitial(entry: FocusTrapEntry) {
	const container = entry.container;
	const candidates: HTMLElement[] = [];
	const selector = entry.getInitialFocus();
	if (selector) {
		const preferred = container.querySelector<HTMLElement>(selector);
		if (preferred) candidates.push(preferred);
	}
	const marked = container.querySelector<HTMLElement>('[data-focus-initial]');
	if (marked) candidates.push(marked);
	const focusable = getFocusableElements(container);
	if (focusable.length > 0) candidates.push(focusable[0]);
	const dialog = container.querySelector<HTMLElement>('[role="dialog"]');
	if (dialog) candidates.push(dialog);

	const target = candidates.find(
		(el) => el && document.contains(el) && !el.hasAttribute('disabled')
	);
	target?.focus({ preventScroll: true });
}

function restoreManagedElements() {
	for (const [element, state] of managedElements) {
		setInert(element, state.wasInert);
		if (state.previousAriaHidden === null) {
			element.removeAttribute('aria-hidden');
		} else {
			element.setAttribute('aria-hidden', state.previousAriaHidden);
		}
	}
	managedElements.clear();
}

function markElementHidden(element: HTMLElement) {
	if (!managedElements.has(element)) {
		managedElements.set(element, {
			wasInert: element.hasAttribute('inert'),
			previousAriaHidden: element.getAttribute('aria-hidden')
		});
	}
	setInert(element, true);
	element.setAttribute('aria-hidden', 'true');
}

/**
 * Hide a background subtree, preserving any `data-focus-trap-ignore` regions
 * (such as toast/live-region roots) even when they are nested inside a wrapper
 * that is itself a background sibling. When an exempt descendant exists, the
 * wrapper cannot be marked inert/aria-hidden because both attributes inherit to
 * descendants, so hide its non-exempt children instead.
 */
function hideBackgroundSibling(sibling: HTMLElement) {
	if (sibling.hasAttribute('data-focus-trap-ignore')) return;
	const tag = sibling.tagName;
	if (tag === 'SCRIPT' || tag === 'STYLE' || tag === 'LINK') return;
	if (sibling.querySelector('[data-focus-trap-ignore]')) {
		for (const child of Array.from(sibling.children)) {
			if (child instanceof HTMLElement) hideBackgroundSibling(child);
		}
		return;
	}
	markElementHidden(sibling);
}

/**
 * Recompute background inertness from the current topmost trap. Recomputing
 * (instead of per-trap snapshots) keeps layered traps correct in both open and
 * close orders without leaking another trap's `aria-hidden` state.
 */
function syncBackgroundInert() {
	restoreManagedElements();
	const top = stack[stack.length - 1];
	if (!top) return;

	let node: HTMLElement | null = top.container;
	while (node && node.parentElement) {
		const parent: HTMLElement = node.parentElement;
		for (const sibling of Array.from(parent.children)) {
			if (sibling === node || !(sibling instanceof HTMLElement)) continue;
			const tag = sibling.tagName;
			if (tag === 'SCRIPT' || tag === 'STYLE' || tag === 'LINK') continue;
			hideBackgroundSibling(sibling);
		}
		if (parent === document.body) break;
		node = parent;
	}
}

function lockBodyOverflow() {
	if (bodyOverflowLocks === 0) {
		previousBodyOverflow = document.body.style.overflow;
		document.body.style.overflow = 'hidden';
	}
	bodyOverflowLocks += 1;
}

function unlockBodyOverflow() {
	if (bodyOverflowLocks === 0) return;
	bodyOverflowLocks -= 1;
	if (bodyOverflowLocks === 0) {
		document.body.style.overflow = previousBodyOverflow;
	}
}

function handleKeyDown(event: KeyboardEvent) {
	const top = stack[stack.length - 1];
	if (!top || event.defaultPrevented) return;

	if (event.key === 'Escape') {
		const onEscape = top.getOnEscape();
		if (onEscape) {
			event.preventDefault();
			event.stopPropagation();
			onEscape();
		}
		return;
	}
	if (event.key !== 'Tab') return;

	const { container } = top;
	const focusable = getTrapFocusableElements(container);
	const dialog = container.querySelector<HTMLElement>('[role="dialog"]');
	if (focusable.length === 0) {
		event.preventDefault();
		dialog?.focus({ preventScroll: true });
		return;
	}

	const activeElement = document.activeElement as HTMLElement | null;
	const activeIndex = activeElement ? focusable.indexOf(activeElement) : -1;
	if (activeIndex === -1) {
		event.preventDefault();
		(event.shiftKey ? focusable[focusable.length - 1] : focusable[0]).focus();
		return;
	}

	const delta = event.shiftKey ? -1 : 1;
	const nextIndex = (activeIndex + delta + focusable.length) % focusable.length;
	event.preventDefault();
	focusable[nextIndex].focus();
}

function handleFocusIn(event: FocusEvent) {
	const top = stack[stack.length - 1];
	if (!top) return;
	const target = event.target as Node | null;
	if (target && isInFocusTrapScope(top.container, target)) return;
	const focusable = getTrapFocusableElements(top.container);
	const dialog = top.container.querySelector<HTMLElement>('[role="dialog"]');
	(focusable[0] ?? dialog)?.focus({ preventScroll: true });
}

function attachListeners() {
	if (listenersAttached || typeof window === 'undefined') return;
	window.addEventListener('keydown', handleKeyDown);
	document.addEventListener('focusin', handleFocusIn);
	listenersAttached = true;
}

function detachListeners() {
	if (!listenersAttached || typeof window === 'undefined') return;
	window.removeEventListener('keydown', handleKeyDown);
	document.removeEventListener('focusin', handleFocusIn);
	listenersAttached = false;
}

export function registerFocusTrap(entry: FocusTrapEntry) {
	if (stack.includes(entry)) return;
	entry.previouslyFocused =
		document.activeElement instanceof HTMLElement ? document.activeElement : null;
	stack.push(entry);
	lockBodyOverflow();
	attachListeners();
	syncBackgroundInert();

	entry.focusTimer = window.setTimeout(() => {
		entry.focusTimer = null;
		if (stack[stack.length - 1] === entry) focusInitial(entry);
	}, 0);
}

export function unregisterFocusTrap(entry: FocusTrapEntry) {
	const index = stack.indexOf(entry);
	if (index === -1) return;

	if (entry.focusTimer !== null) {
		window.clearTimeout(entry.focusTimer);
		entry.focusTimer = null;
	}

	const wasTopmost = index === stack.length - 1;
	stack.splice(index, 1);
	unlockBodyOverflow();
	if (stack.length === 0) detachListeners();
	syncBackgroundInert();

	const previouslyFocused = entry.previouslyFocused;
	entry.previouslyFocused = null;
	if (!wasTopmost) return;

	const nextTop = stack[stack.length - 1];
	const restoreFocus = entry.getRestoreFocus();
	if (nextTop) {
		if (
			restoreFocus &&
			previouslyFocused?.isConnected &&
			nextTop.container.contains(previouslyFocused)
		) {
			previouslyFocused.focus({ preventScroll: true });
		} else {
			const active = document.activeElement;
			if (!active || !nextTop.container.contains(active)) {
				focusInitial(nextTop);
			}
		}
		return;
	}

	if (restoreFocus && previouslyFocused?.isConnected) {
		previouslyFocused.focus({ preventScroll: true });
	}
}

/** Re-focus the initial control when a topmost trap's initialFocus changes. */
export function focusTrapInitialByContainer(container: HTMLElement) {
	const top = stack[stack.length - 1];
	if (top?.container === container) focusInitial(top);
}
