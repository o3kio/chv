<script lang="ts">
	import { tick, type Snippet } from 'svelte';

	interface Props {
		content: string;
		placement?: 'top' | 'bottom';
		children: Snippet<[string]>;
	}

	let { content, placement = 'top', children }: Props = $props();
	const componentId = $props.id();
	const id = 'chv-tooltip-' + componentId;
	let root = $state<HTMLSpanElement | null>(null);
	let tooltip = $state<HTMLSpanElement | null>(null);
	let open = $state(false);
	let left = $state(0);
	let top = $state(0);
	let timer: ReturnType<typeof setTimeout> | undefined;

	function clearTimer() {
		if (timer !== undefined) clearTimeout(timer);
		timer = undefined;
	}

	function showSoon() {
		clearTimer();
		timer = setTimeout(() => (open = true), 250);
	}

	function showNow() {
		clearTimer();
		open = true;
	}

	function hideSoon(event?: PointerEvent | FocusEvent) {
		const next = event?.relatedTarget;
		if (typeof Node !== 'undefined' && next instanceof Node && root?.contains(next)) return;
		clearTimer();
		timer = setTimeout(() => (open = false), 80);
	}

	function dismiss(event: KeyboardEvent) {
		if (event.key !== 'Escape' || !open) return;
		event.preventDefault();
		event.stopPropagation();
		clearTimer();
		open = false;
	}

	async function placeTooltip() {
		await tick();
		if (!root || !tooltip || typeof window === 'undefined') return;
		const trigger = root.getBoundingClientRect();
		const tip = tooltip.getBoundingClientRect();
		const margin = 8;
		left = Math.max(margin, Math.min(window.innerWidth - tip.width - margin, trigger.left + (trigger.width - tip.width) / 2));
		const above = trigger.top - tip.height - margin;
		const below = trigger.bottom + margin;
		top = placement === 'top' && above >= margin ? above : below + tip.height <= window.innerHeight - margin ? below : Math.max(margin, above);
	}

	$effect(() => {
		if (open) void placeTooltip();
	});
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<span
	bind:this={root}
	class="tooltip-root"
	role="presentation"
	onpointerenter={showSoon}
	onpointerleave={hideSoon}
	onfocusin={showNow}
	onfocusout={hideSoon}
	onkeydown={dismiss}
>
	{@render children(id)}
	<span
		bind:this={tooltip}
		id={id}
		role="tooltip"
		class="tooltip-content"
		class:tooltip-open={open}
		style="left: {left}px; top: {top}px"
		data-testid="tooltip"
	>{content}</span>
</span>

<style>
	.tooltip-root { display: inline-flex; min-width: 0; }
	.tooltip-content {
		position: fixed; z-index: 80; max-width: min(20rem, calc(100vw - 1rem));
		padding: 0.35rem 0.5rem; border: 1px solid var(--shell-line-strong);
		border-radius: var(--radius-xs); background: var(--shell-surface); color: var(--shell-text);
		box-shadow: var(--chv-shadow-md); font-size: var(--chv-text-xs); line-height: 1.35;
		white-space: normal; pointer-events: auto; visibility: hidden; opacity: 0;
		transition: opacity 100ms ease-out;
	}
	.tooltip-open { visibility: visible; opacity: 1; }
	@media (prefers-reduced-motion: reduce) { .tooltip-content { transition: none; } }
</style>
