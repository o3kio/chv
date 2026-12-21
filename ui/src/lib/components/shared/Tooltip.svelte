<script lang="ts">
	import { onDestroy, type Snippet } from 'svelte';

	interface Props {
		content: string;
		placement?: 'top' | 'bottom';
		/**
		 * Help/definition triggers may pin their description on click or tap.
		 * Actionable children must disable click pinning so activating the
		 * wrapped control closes the transient tooltip instead of leaving an
		 * overlay that can cover adjacent decision controls.
		 */
		pinOnClick?: boolean;
		children: Snippet<[string]>;
	}

	let { content, placement = 'top', pinOnClick = true, children }: Props = $props();
	const componentId = $props.id();
	const id = 'chv-tooltip-' + componentId;
	let root = $state<HTMLSpanElement | null>(null);
	let tooltip = $state<HTMLSpanElement | null>(null);
	let open = $state(false);
	let placed = $state(false);
	let pinned = $state(false);
	let left = $state(0);
	let top = $state(0);
	let timer: ReturnType<typeof setTimeout> | undefined;

	function clearTimer() {
		if (timer !== undefined) clearTimeout(timer);
		timer = undefined;
	}

	function closeNow() {
		clearTimer();
		pinned = false;
		placed = false;
		open = false;
	}

	function showSoon() {
		if (pinned) return;
		// Re-entering while already visible (for example after keyboard focus
		// or inside the hide window) must cancel any pending hide instead of
		// scheduling a timer that would clear `placed` without reopening.
		if (open) {
			clearTimer();
			return;
		}
		clearTimer();
		timer = setTimeout(() => {
			if (open) return;
			placed = false;
			open = true;
		}, 250);
	}

	function showNow() {
		if (!open) placed = false;
		clearTimer();
		open = true;
	}

	function scheduleHide() {
		clearTimer();
		timer = setTimeout(() => {
			open = false;
			placed = false;
		}, 80);
	}

	function handlePointerLeave() {
		if (pinned) return;
		// Keyboard focus keeps the description available even if the pointer
		// leaves; touch taps also keep focus on the trigger while interacting.
		if (
			typeof document !== 'undefined' &&
			document.activeElement instanceof Node &&
			root?.contains(document.activeElement)
		) {
			return;
		}
		scheduleHide();
	}

	function handleFocusOut(event: FocusEvent) {
		const next = event.relatedTarget;
		if (typeof Node !== 'undefined' && next instanceof Node && root?.contains(next)) return;
		if (pinned) {
			closeNow();
			return;
		}
		scheduleHide();
	}

	function handleClick(event: MouseEvent) {
		if (event.target instanceof Node && tooltip?.contains(event.target)) return;
		clearTimer();
		if (!pinOnClick) {
			// Do not prevent or stop the child activation event; simply close
			// the transient tooltip once the actionable child runs.
			closeNow();
			return;
		}
		if (pinned) {
			pinned = false;
			placed = false;
			open = false;
			return;
		}
		pinned = true;
		if (!open) placed = false;
		open = true;
	}

	function handleWindowPointerDown(event: PointerEvent) {
		if (!open) return;
		if (event.target instanceof Node && root?.contains(event.target)) return;
		closeNow();
	}

	function dismiss(event: KeyboardEvent) {
		if (event.key !== 'Escape' || !open) return;
		event.preventDefault();
		// Keep Escape from reaching an enclosing focus trap, but allow other
		// open tooltips' capture listeners on the same target to dismiss too.
		event.stopPropagation();
		closeNow();
	}

	function positionTooltip() {
		if (!root || !tooltip || typeof window === 'undefined') return;
		const trigger = root.getBoundingClientRect();
		const tip = tooltip.getBoundingClientRect();
		const margin = 8;
		left = Math.max(
			margin,
			Math.min(
				window.innerWidth - tip.width - margin,
				trigger.left + (trigger.width - tip.width) / 2
			)
		);
		const above = trigger.top - tip.height - margin;
		const below = trigger.bottom + margin;
		const spaceAbove = trigger.top - margin;
		const spaceBelow = window.innerHeight - trigger.bottom - margin;
		const maxTop = Math.max(margin, window.innerHeight - tip.height - margin);
		let desired: number;
		if (placement === 'top' && above >= margin) {
			desired = above;
		} else if (below + tip.height <= window.innerHeight - margin) {
			desired = below;
		} else if (spaceBelow > spaceAbove) {
			desired = below;
		} else {
			desired = above;
		}
		top = Math.min(maxTop, Math.max(margin, desired));
	}

	$effect(() => {
		if (!open) {
			placed = false;
			return;
		}
		// Escape must be consumed in capture phase while the tooltip is open so
		// a surrounding focus trap only receives Escape after the tooltip closes.
		window.addEventListener('keydown', dismiss, true);
		positionTooltip();
		placed = true;
		const reposition = () => positionTooltip();
		window.addEventListener('scroll', reposition, true);
		window.addEventListener('resize', reposition);
		return () => {
			window.removeEventListener('keydown', dismiss, true);
			window.removeEventListener('scroll', reposition, true);
			window.removeEventListener('resize', reposition);
		};
	});

	onDestroy(clearTimer);
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<span
	bind:this={root}
	class="tooltip-root"
	role="presentation"
	onpointerenter={showSoon}
	onpointerleave={handlePointerLeave}
	onfocusin={showNow}
	onfocusout={handleFocusOut}
	onclick={handleClick}
>
	{@render children(id)}
	<span
		bind:this={tooltip}
		id={id}
		role="tooltip"
		class="tooltip-content"
		class:tooltip-open={open && placed}
		style="left: {left}px; top: {top}px"
		data-testid="tooltip"
	>{content}</span>
</span>

<svelte:window onpointerdown={handleWindowPointerDown} />

<style>
	.tooltip-root { display: inline-flex; min-width: 0; }
	.tooltip-content {
		position: fixed; z-index: 80; max-width: min(20rem, calc(100vw - 1rem)); max-height: calc(100vh - 1rem); overflow-y: auto;
		padding: 0.35rem 0.5rem; border: 1px solid var(--shell-line-strong);
		border-radius: var(--radius-xs); background: var(--shell-surface); color: var(--shell-text);
		box-shadow: var(--chv-shadow-md); font-size: var(--chv-text-xs); line-height: 1.35;
		white-space: normal; pointer-events: auto; visibility: hidden; opacity: 0;
		transition: opacity 100ms ease-out;
	}
	.tooltip-open { visibility: visible; opacity: 1; }
	@media (prefers-reduced-motion: reduce) { .tooltip-content { transition: none; } }
</style>
