<script lang="ts">
	import { SlidersHorizontal } from 'lucide-svelte';
	import { dashboardPanels, type PanelId } from '#lib/helpers/dashboard.ts';

	interface Props {
		visible: Record<PanelId, boolean>;
		onToggle: (id: PanelId) => void;
	}

	let { visible, onToggle }: Props = $props();
</script>

<details class="dashboard-customize">
	<summary><SlidersHorizontal size={13} aria-hidden="true" /> Customize overview</summary>
	<div class="dashboard-panel-bar" role="group" aria-label="Dashboard panel visibility">
		{#each dashboardPanels as panel}
			<button
				type="button"
				class:dashboard-panel-toggle--active={visible[panel.id]}
				aria-pressed={visible[panel.id]}
				onclick={() => onToggle(panel.id)}
			>
				{panel.label}
			</button>
		{/each}
	</div>
</details>
