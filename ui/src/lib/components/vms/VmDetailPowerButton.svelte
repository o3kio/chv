<script lang="ts">
	import Tooltip from '#lib/components/shared/Tooltip.svelte';
	import type { InstanceActionDefinition } from '#lib/api/types.ts';
	import {
		ArrowRightLeft,
		LoaderCircle,
		Pause,
		Play,
		Power,
		RotateCcw,
		Terminal,
		Zap
	} from 'lucide-svelte';

	interface Props {
		action: InstanceActionDefinition;
		onAction: (actionId: string) => void;
		danger?: boolean;
	}

	let { action, onAction, danger = false }: Props = $props();

	const iconMap: Record<string, typeof Play> = {
		console: Terminal,
		start: Play,
		pause: Pause,
		resume: Play,
		restart: RotateCcw,
		shutdown: Power,
		poweroff: Zap,
		migrate: ArrowRightLeft
	};

	const tooltipText = $derived(
		!action.enabled && action.disabledReason
			? `${action.label} — ${action.disabledReason}`
			: action.label
	);

	function handleClick(event: MouseEvent) {
		if (!action.enabled) {
			event.preventDefault();
			event.stopPropagation();
			return;
		}
		onAction(action.id);
	}

	function handleKeydown(event: KeyboardEvent) {
		if (!action.enabled && (event.key === 'Enter' || event.key === ' ')) {
			event.preventDefault();
			event.stopPropagation();
		}
	}
</script>

<Tooltip content={tooltipText} placement="bottom" pinOnClick={false}>
	{#snippet children(tooltipId)}
		{@const Icon = iconMap[action.id]}
		<button
			type="button"
			class="action-button power-button"
			class:action-button--danger={danger || action.dangerous}
			class:action-button--active={action.active}
			data-action-id={action.id}
			data-pending={action.pending ? 'true' : undefined}
			aria-label={action.label}
			aria-describedby={tooltipId}
			aria-disabled={!action.enabled}
			aria-pressed={action.active ? 'true' : undefined}
			onclick={handleClick}
			onkeydown={handleKeydown}
		>
			{#if action.pending}
				<span class="power-button__spinner" data-spinner aria-hidden="true">
					<LoaderCircle size={16} />
				</span>
			{:else if Icon}
				<Icon size={16} strokeWidth={1.75} aria-hidden="true" />
			{/if}
		</button>
	{/snippet}
</Tooltip>

<style>
	.power-button {
		position: relative;
		display: inline-flex;
		align-items: center;
		justify-content: center;
		inline-size: 28px;
		block-size: 28px;
		min-inline-size: 28px;
		min-block-size: 28px;
		padding: 0;
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs);
		background: var(--shell-surface);
		color: var(--shell-text-secondary);
		cursor: pointer;
		transition:
			background-color var(--duration-fast) var(--ease-default),
			border-color var(--duration-fast) var(--ease-default),
			color var(--duration-fast) var(--ease-default);
	}
	.power-button:hover:not([aria-disabled='true']) {
		border-color: var(--shell-accent);
		background: var(--shell-accent-soft);
		color: var(--shell-text);
	}
	.power-button:focus-visible {
		z-index: 2;
		outline: 2px solid var(--shell-accent);
		outline-offset: 2px;
	}
	.power-button[aria-disabled='true'] {
		cursor: not-allowed;
		opacity: 0.5;
	}
	.power-button[data-pending='true'] {
		cursor: progress;
	}
	.power-button.action-button--active {
		border-color: var(--shell-accent);
		background: var(--shell-accent-soft);
		color: var(--shell-text);
		box-shadow: inset 0 1px 2px rgba(0, 0, 0, 0.14);
	}
	.power-button.action-button--active[aria-disabled='true'] {
		opacity: 0.72;
	}
	.power-button.action-button--danger:hover:not([aria-disabled='true']),
	.power-button.action-button--danger:focus-visible {
		border-color: var(--color-danger);
		background: var(--color-danger-light);
		color: var(--color-danger);
		outline-color: var(--color-danger);
	}
	.power-button__spinner {
		display: inline-flex;
		animation: power-button-spin 800ms linear infinite;
	}
	@keyframes power-button-spin {
		to {
			transform: rotate(360deg);
		}
	}
	@media (pointer: coarse) {
		.power-button {
			inline-size: var(--control-height-comfortable);
			block-size: var(--control-height-comfortable);
			min-inline-size: var(--control-height-comfortable);
			min-block-size: var(--control-height-comfortable);
		}
	}
	@media (prefers-reduced-motion: reduce) {
		.power-button {
			transition: none;
		}
		.power-button__spinner {
			animation: none;
		}
	}
</style>
