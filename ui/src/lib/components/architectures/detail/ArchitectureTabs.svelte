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
		gap: 0.1rem;
		border-bottom: 1px solid var(--shell-line);
	}

	.tab {
		appearance: none;
		background: none;
		border: none;
		min-height: 2rem;
		padding: 0.35rem 0.65rem;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-secondary);
		cursor: pointer;
		border-bottom: 2px solid transparent;
		margin-bottom: -1px;
	}

	.tab:hover {
		color: var(--shell-text);
	}

	.tab:focus-visible {
		outline: 2px solid var(--content-focus);
		outline-offset: 2px;
	}

	.tab-active {
		color: var(--shell-accent);
		border-bottom-color: var(--color-primary);
		font-weight: 600;
	}

	@media (pointer: coarse) {
		.tab {
			min-height: var(--control-height-comfortable, 2.5rem);
		}
	}
</style>
