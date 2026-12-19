<script lang="ts">
	import { goto } from '$app/navigation';
	import StarterCloneButton from '#lib/components/architectures/dashboard/StarterCloneButton.svelte';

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
			Design the topology, validate it, and check it against current inventory before planning or applying.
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
		gap: 1rem;
		flex-wrap: wrap;
	}

	.page-header-actions {
		display: flex;
		align-items: center;
		gap: 0.5rem;
	}

	.runs-link {
		font-size: var(--chv-text-sm);
		color: var(--color-primary);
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
		font-size: var(--chv-text-lg);
		font-weight: 700;
		margin: 0;
	}

	.page-subtitle {
		margin: 0;
		font-size: var(--chv-text-sm);
		color: var(--chv-color-neutral-600);
	}
</style>
