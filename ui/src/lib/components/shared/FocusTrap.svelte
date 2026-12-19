<script lang="ts">
	import type { Snippet } from 'svelte';
	import {
		focusTrapInitialByContainer,
		registerFocusTrap,
		unregisterFocusTrap,
		type FocusTrapEntry
	} from './focus-trap-manager.ts';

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

	$effect(() => {
		const isActive = active;
		const container = containerRef;
		if (!isActive || !container) return;

		const entry: FocusTrapEntry = {
			container,
			getOnEscape: () => onEscape,
			getRestoreFocus: () => restoreFocus,
			getInitialFocus: () => initialFocus,
			previouslyFocused: null,
			focusTimer: null
		};
		registerFocusTrap(entry);
		return () => unregisterFocusTrap(entry);
	});

	let lastInitialSelector: string | undefined;

	$effect(() => {
		const selector = initialFocus;
		const container = containerRef;
		const isActive = active;
		if (!isActive || !container) {
			lastInitialSelector = undefined;
			return;
		}
		const key = selector ?? '';
		if (lastInitialSelector === undefined) {
			lastInitialSelector = key;
			return;
		}
		if (key === lastInitialSelector) return;
		lastInitialSelector = key;

		const timer = window.setTimeout(() => {
			focusTrapInitialByContainer(container);
		}, 0);
		return () => window.clearTimeout(timer);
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
