<script lang="ts">
	import Tooltip from './Tooltip.svelte';
</script>

<Tooltip content="Observed Running state">
	{#snippet children(tooltipId)}
		<button type="button" aria-describedby={tooltipId}>Status</button>
	{/snippet}
</Tooltip>
