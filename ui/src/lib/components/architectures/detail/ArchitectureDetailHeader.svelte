<script lang="ts">
	import { goto } from '$app/navigation';
	import StarterCloneButton from '#lib/components/architectures/dashboard/StarterCloneButton.svelte';
	import Tooltip from '#lib/components/shared/Tooltip.svelte';
	import { CircleHelp } from 'lucide-svelte';

	interface Props {
		heading: string;
		architectureId: string;
		isStarter: boolean;
		cloning: boolean;
		onClone: () => void;
	}

	let { heading, architectureId, isStarter, cloning, onClone }: Props = $props();
</script>

<header class="page-header">
	<div>
		<button
			type="button"
			class="back-link"
			onclick={() => goto('/architectures')}
			aria-label="Back to architectures"
		>
			← Architectures
		</button>
		<h1 class="page-title" data-testid="architecture-name">{heading}</h1>
		<p class="page-subtitle">
			Design, validate, plan, and apply topology changes.
			<Tooltip content="Run a fleet check against current inventory before generating or applying a plan. Review the exact diff and warnings before confirming.">
				{#snippet children(id)}
					<button type="button" class="header-help" aria-label="Architecture workflow guidance" aria-describedby={id}><CircleHelp size={13} aria-hidden="true" /></button>
				{/snippet}
			</Tooltip>
		</p>
	</div>
	<div class="page-header-actions">
		{#if isStarter}
			<StarterCloneButton {cloning} {onClone} />
		{/if}
		<a
			class="runs-link"
			href={`/architectures/${architectureId}/runs`}
			data-testid="architecture-runs-link"
			aria-label={`View runs for ${heading}`}
		>
			View runs →
		</a>
	</div>
</header>

<style>
	.page-header {
		display: flex;
		flex-direction: row;
		align-items: flex-start;
		justify-content: space-between;
		gap: 0.65rem;
		flex-wrap: wrap;
	}

	.page-header-actions {
		display: flex;
		align-items: center;
		gap: 0.5rem;
	}

	.runs-link {
		font-size: var(--chv-text-xs);
		color: var(--shell-accent);
		text-decoration: none;
		padding: 0.25rem 0.5rem;
		border-radius: var(--radius-xs);
	}

	.runs-link:hover,
	.runs-link:focus-visible {
		text-decoration: underline;
		outline: 2px solid var(--color-primary);
		outline-offset: 2px;
	}

	.back-link {
		background: none;
		border: none;
		padding: 0;
		font-size: var(--chv-text-xs);
		color: var(--chv-color-neutral-500);
		cursor: pointer;
		align-self: flex-start;
	}

	.back-link:hover,
	.back-link:focus-visible {
		color: var(--color-primary);
		outline: none;
	}

	.page-title {
		font-size: var(--chv-text-2xl);
		font-weight: 600;
		margin: 0;
	}

	.page-subtitle {
		margin: 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-secondary);
		display: flex;
		align-items: center;
		gap: 0.35rem;
	}
	.header-help { display: inline-flex; min-width: 1.5rem; min-height: 1.5rem; align-items: center; justify-content: center; border: 0; border-radius: var(--radius-xs); background: transparent; color: var(--shell-text-muted); cursor: help; }
	.header-help:hover { background: var(--content-hover); color: var(--shell-text); }
	.header-help:focus-visible { outline: 2px solid var(--content-focus); outline-offset: 1px; }
	@media (pointer: coarse) {
		.back-link,
		.runs-link {
			display: inline-flex;
			align-items: center;
			min-height: var(--control-height-comfortable, 2.5rem);
		}
		.back-link,
		.runs-link,
		.header-help {
			min-width: var(--control-height-comfortable, 2.5rem);
		}
		.header-help {
			min-height: var(--control-height-comfortable, 2.5rem);
		}
	}
</style>
