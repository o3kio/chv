<script lang="ts">
	import Tooltip from './Tooltip.svelte';

	interface Props {
		onHelp?: () => void;
		onAdjacent?: () => void;
	}

	let { onHelp = () => {}, onAdjacent = () => {} }: Props = $props();
</script>

<Tooltip content="Observed Running state">
	{#snippet children(tooltipId)}
		<button type="button" aria-describedby={tooltipId} onclick={onHelp}>Help</button>
	{/snippet}
</Tooltip>
<button type="button" onclick={onAdjacent}>Cancel</button>
