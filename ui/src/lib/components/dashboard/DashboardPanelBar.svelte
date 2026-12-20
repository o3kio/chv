<script lang="ts">
	import { dashboardPanels, type PanelId } from '#lib/helpers/dashboard.ts';

	interface Props {
		visible: Record<PanelId, boolean>;
		onToggle: (id: PanelId) => void;
	}

	let { visible, onToggle }: Props = $props();
</script>

<div class="dashboard-panel-bar" role="group" aria-label="Dashboard panel visibility">
	<span>Dashboard panels</span>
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
