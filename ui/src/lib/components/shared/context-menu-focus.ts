const INTERACTIVE_SELECTOR = [
	'a[href]',
	'button',
	'input',
	'select',
	'textarea',
	'summary',
	'[tabindex]:not([tabindex="-1"])',
	'[contenteditable="true"]'
].join(', ');

/**
 * True when a click landed on (or inside) an element that owns focus itself.
 * Outside clicks on non-interactive canvas/background should return focus to
 * the menu invoker; clicks on interactive controls should let the control own
 * focus instead of stealing it back.
 */
export function isInteractiveEventTarget(target: EventTarget | null): boolean {
	return target instanceof Element && Boolean(target.closest(INTERACTIVE_SELECTOR));
}

export function restoreFocusIfConnected(element: HTMLElement | null): void {
	if (element?.isConnected) element.focus({ preventScroll: true });
}
