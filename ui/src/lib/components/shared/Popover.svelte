<script lang="ts">
	import { tick, type Snippet } from 'svelte';
	import { CircleHelp, X } from 'lucide-svelte';

	interface Props {
		label: string;
		triggerText?: string;
		children: Snippet;
	}

	let { label, triggerText, children }: Props = $props();
	const componentId = $props.id();
	const id = 'chv-popover-' + componentId;
	let root = $state<HTMLDivElement | null>(null);
	let trigger = $state<HTMLButtonElement | null>(null);
	let panel = $state<HTMLElement | null>(null);
	let open = $state(false);
	let placed = $state(false);
	let left = $state(0);
	let top = $state(0);
	const gap = 6;
	const margin = 8;

	async function show() {
		open = true;
		await tick();
		const firstControl = panel?.querySelector<HTMLElement>(
			'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), [tabindex="0"]'
		);
		(firstControl ?? panel)?.focus();
	}

	function close(restoreFocus = false) {
		open = false;
		placed = false;
		if (restoreFocus) trigger?.focus();
	}

	function positionPanel() {
		if (!trigger || !panel || typeof window === 'undefined') return;
		const triggerRect = trigger.getBoundingClientRect();
		const panelRect = panel.getBoundingClientRect();
		const viewportWidth = window.innerWidth;
		const viewportHeight = window.innerHeight;
		const maxLeft = Math.max(margin, viewportWidth - panelRect.width - margin);
		let nextLeft = triggerRect.right - panelRect.width;
		nextLeft = Math.min(Math.max(nextLeft, margin), maxLeft);
		const below = triggerRect.bottom + gap;
		const above = triggerRect.top - panelRect.height - gap;
		let nextTop = below;
		if (below + panelRect.height > viewportHeight - margin && above >= margin) {
			nextTop = above;
		}
		const maxTop = Math.max(margin, viewportHeight - panelRect.height - margin);
		nextTop = Math.min(Math.max(nextTop, margin), maxTop);
		left = Math.round(nextLeft);
		top = Math.round(nextTop);
	}

	function onWindowKeydown(event: KeyboardEvent) {
		if (event.key !== 'Escape' || !open) return;
		event.preventDefault();
		// Keep Escape from reaching an enclosing focus trap, but allow other
		// open popovers' capture listeners on the same target to dismiss too.
		event.stopPropagation();
		close(true);
	}

	function onWindowPointer(event: PointerEvent) {
		if (!open || !(event.target instanceof Node) || root?.contains(event.target)) return;
		close();
		// An outside pointerdown on a non-focusable area blurs the focused
		// control in the panel, leaving focus on <body> after the panel closes.
		// After the pointer default action and panel removal settle, restore
		// the trigger only if focus was not moved to another control.
		setTimeout(() => {
			if (open || !trigger?.isConnected) return;
			const active = document.activeElement;
			if (!active || active === document.body || active === document.documentElement) {
				trigger.focus();
			}
		}, 0);
	}

	$effect(() => {
		if (!open) {
			placed = false;
			return;
		}
		// Consume Escape in capture phase while the panel is open before an
		// enclosing focus trap/modal sees it.
		window.addEventListener('keydown', onWindowKeydown, true);
		positionPanel();
		placed = true;
		const reposition = () => positionPanel();
		window.addEventListener('scroll', reposition, true);
		window.addEventListener('resize', reposition);
		return () => {
			window.removeEventListener('keydown', onWindowKeydown, true);
			window.removeEventListener('scroll', reposition, true);
			window.removeEventListener('resize', reposition);
		};
	});
</script>

<svelte:window onpointerdown={onWindowPointer} />

<div bind:this={root} class="help-popover-root">
	<button
		bind:this={trigger}
		type="button"
		class="help-popover-trigger"
		aria-label={label}
		aria-haspopup="dialog"
		aria-expanded={open}
		aria-controls={open ? id : undefined}
		onclick={() => (open ? close() : void show())}
		data-testid="popover-trigger"
	>
		<CircleHelp size={14} aria-hidden="true" />
		{#if triggerText}<span>{triggerText}</span>{/if}
	</button>
	{#if open}
		<div
			bind:this={panel}
			id={id}
			role="dialog"
			aria-modal="false"
			aria-label={label}
			tabindex="-1"
			class="help-popover-panel"
			class:help-popover-panel-open={placed}
			style="left: {left}px; top: {top}px"
			data-testid="popover-panel"
		>
			<header class="help-popover-header">
				<h2>{label}</h2>
				<button type="button" class="help-popover-close" aria-label="Close help" onclick={() => close(true)}>
					<X size={14} aria-hidden="true" />
				</button>
			</header>
			<div class="help-popover-body">{@render children()}</div>
		</div>
	{/if}
</div>

<style>
	.help-popover-root { position: relative; display: inline-flex; min-width: 0; }
	.help-popover-trigger, .help-popover-close {
		display: inline-flex; min-height: 1.75rem; align-items: center; justify-content: center; gap: 0.35rem;
		border: 1px solid transparent; border-radius: var(--radius-xs); background: transparent;
		color: var(--shell-text-secondary); cursor: pointer;
	}
	.help-popover-trigger { padding: 0.25rem 0.4rem; font: inherit; font-size: var(--chv-text-xs); }
	.help-popover-close { width: 1.75rem; padding: 0; }
	.help-popover-trigger:hover, .help-popover-close:hover { background: var(--shell-surface-muted); color: var(--shell-text); }
	.help-popover-trigger:focus-visible, .help-popover-close:focus-visible, .help-popover-panel:focus-visible { outline: 2px solid var(--content-focus); outline-offset: 2px; }
	.help-popover-panel {
		position: fixed; z-index: 70;
		width: min(24rem, calc(100vw - 1rem)); max-height: min(24rem, 70vh); overflow: auto;
		border: 1px solid var(--shell-line); border-radius: var(--radius-sm);
		background: var(--shell-surface); color: var(--shell-text); box-shadow: var(--chv-shadow-lg);
		opacity: 0; pointer-events: none;
	}
	.help-popover-panel-open { opacity: 1; pointer-events: auto; }
	.help-popover-header { display: flex; align-items: center; justify-content: space-between; gap: 0.5rem; padding: 0.4rem 0.5rem 0.4rem 0.75rem; border-bottom: 1px solid var(--shell-line); }
	.help-popover-header h2 { margin: 0; font-size: var(--chv-text-sm); font-weight: 600; }
	.help-popover-body { padding: 0.75rem; font-size: var(--chv-text-sm); line-height: 1.45; }
	@media (pointer: coarse) {
		.help-popover-trigger, .help-popover-close { min-width: var(--control-height-comfortable); min-height: var(--control-height-comfortable); }
	}
</style>
