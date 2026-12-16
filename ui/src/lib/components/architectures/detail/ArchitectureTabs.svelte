<script lang="ts">
	import { ARCHITECTURE_TABS, type ArchitectureTab } from './tabs.ts';

	interface Props {
		active: ArchitectureTab;
		onChange: (tab: ArchitectureTab) => void;
	}

	let { active, onChange }: Props = $props();
</script>

<div class="tablist" role="tablist" aria-label="Architecture views">
	{#each ARCHITECTURE_TABS as tab (tab.id)}
		<button
			type="button"
			role="tab"
			id={`tab-${tab.id}`}
			aria-selected={active === tab.id}
			aria-controls={`tab-panel-${tab.id}`}
			class="tab"
			class:tab-active={active === tab.id}
			onclick={() => onChange(tab.id)}
			data-testid={`tab-${tab.id}`}
		>
			{tab.label}
		</button>
	{/each}
</div>

<style>
	.tablist {
		display: flex;
		gap: 0.25rem;
		border-bottom: 1px solid var(--chv-color-neutral-200);
	}

	.tab {
		appearance: none;
		background: none;
		border: none;
		padding: 0.5rem 0.85rem;
		font-size: var(--chv-text-sm);
		color: var(--chv-color-neutral-600);
		cursor: pointer;
		border-bottom: 2px solid transparent;
		margin-bottom: -1px;
	}

	.tab:hover {
		color: var(--chv-color-neutral-900);
	}

	.tab:focus-visible {
		outline: 2px solid var(--color-primary);
		outline-offset: 2px;
	}

	.tab-active {
		color: var(--color-primary);
		border-bottom-color: var(--color-primary);
		font-weight: 600;
	}
</style>
