<script lang="ts">
	import type { Snippet } from 'svelte';

	interface Props {
		children: Snippet;
		active?: boolean;
		onEscape?: () => void;
		restoreFocus?: boolean;
		initialFocus?: string;
	}

	let {
		children,
		active = true,
		onEscape,
		restoreFocus = true,
		initialFocus
	}: Props = $props();

	let containerRef = $state<HTMLDivElement | null>(null);

	const FOCUSABLE_SELECTORS = [
		'button:not([disabled]):not([aria-hidden="true"])',
		'a[href]:not([aria-hidden="true"])',
		'input:not([disabled]):not([type="hidden"]):not([aria-hidden="true"])',
		'select:not([disabled]):not([aria-hidden="true"])',
		'textarea:not([disabled]):not([aria-hidden="true"])',
		'[tabindex]:not([tabindex="-1"]):not([aria-hidden="true"])',
		'[contenteditable]:not([contenteditable="false"])'
	].join(', ');

	function getFocusableElements(container: HTMLElement): HTMLElement[] {
		return Array.from(container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTORS)).filter((el) => {
			const style = window.getComputedStyle(el);
			if (style.display === 'none' || style.visibility === 'hidden') return false;
			if (el.hasAttribute('disabled') || el.closest('[hidden], [inert]')) return false;
			return true;
		});
	}

	function focusInitial(container: HTMLElement) {
		const candidates: HTMLElement[] = [];
		if (initialFocus) {
			const preferred = container.querySelector<HTMLElement>(initialFocus);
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

	let previousInitialFocus: string | undefined;

	$effect(() => {
		const selector = initialFocus;
		if (!active || !containerRef || selector === previousInitialFocus) return;
		previousInitialFocus = selector;
		const timer = window.setTimeout(() => {
			if (active && containerRef) focusInitial(containerRef);
		}, 0);
		return () => window.clearTimeout(timer);
	});

	$effect(() => {
		if (!active || !containerRef) return;
		const container = containerRef;
		const previouslyFocused =
			document.activeElement instanceof HTMLElement ? document.activeElement : null;
		const previousOverflow = document.body.style.overflow;
		const inerted: { el: HTMLElement; wasInert: boolean; previousAriaHidden: string | null }[] =
			[];

		// Walk from the trap container up to <body>, marking every sibling branch
		// inert so background content is unreachable by pointer, keyboard and AT.
		let node: HTMLElement | null = container;
		while (node && node.parentElement) {
			const parent: HTMLElement = node.parentElement;
			for (const sibling of Array.from(parent.children)) {
				if (sibling === node || !(sibling instanceof HTMLElement)) continue;
				const tag = sibling.tagName;
				if (tag === 'SCRIPT' || tag === 'STYLE' || tag === 'LINK') continue;
				if (sibling.hasAttribute('data-focus-trap-ignore')) continue;
				inerted.push({
					el: sibling,
					wasInert: sibling.inert,
					previousAriaHidden: sibling.getAttribute('aria-hidden')
				});
				sibling.inert = true;
				sibling.setAttribute('aria-hidden', 'true');
			}
			if (parent === document.body) break;
			node = parent;
		}
		document.body.style.overflow = 'hidden';

		function handleKeyDown(event: KeyboardEvent) {
			if (event.defaultPrevented) return;
			if (event.key === 'Escape' && onEscape) {
				event.preventDefault();
				event.stopPropagation();
				onEscape();
				return;
			}
			if (event.key !== 'Tab') return;

			const focusable = getFocusableElements(container);
			const dialog = container.querySelector<HTMLElement>('[role="dialog"]');
			if (focusable.length === 0) {
				event.preventDefault();
				dialog?.focus({ preventScroll: true });
				return;
			}

			const activeElement = document.activeElement as HTMLElement | null;
			const inside = Boolean(activeElement && container.contains(activeElement));
			const first = focusable[0];
			const last = focusable[focusable.length - 1];

			if (!inside) {
				event.preventDefault();
				(event.shiftKey ? last : first).focus();
			} else if (event.shiftKey) {
				if (activeElement === first || activeElement === dialog) {
					event.preventDefault();
					last.focus();
				}
			} else if (activeElement === last) {
				event.preventDefault();
				first.focus();
			}
		}

		function handleFocusIn(event: FocusEvent) {
			const target = event.target as Node | null;
			if (target && container.contains(target)) return;
			const focusable = getFocusableElements(container);
			const dialog = container.querySelector<HTMLElement>('[role="dialog"]');
			(focusable[0] ?? dialog)?.focus({ preventScroll: true });
		}

		const focusTimer = window.setTimeout(() => focusInitial(container), 0);
		window.addEventListener('keydown', handleKeyDown);
		document.addEventListener('focusin', handleFocusIn);

		return () => {
			window.clearTimeout(focusTimer);
			window.removeEventListener('keydown', handleKeyDown);
			document.removeEventListener('focusin', handleFocusIn);
			for (const item of inerted) {
				item.el.inert = item.wasInert;
				if (item.previousAriaHidden === null) {
					item.el.removeAttribute('aria-hidden');
				} else {
					item.el.setAttribute('aria-hidden', item.previousAriaHidden);
				}
			}
			document.body.style.overflow = previousOverflow;
			if (restoreFocus && previouslyFocused && previouslyFocused.isConnected) {
				previouslyFocused.focus({ preventScroll: true });
			}
		};
	});
</script>

<div bind:this={containerRef} class="focus-trap-container" data-focus-trap={active ? 'true' : undefined}>
	{@render children()}
</div>

<style>
	.focus-trap-container {
		display: contents;
	}
</style>
