<script lang="ts">
	import InfrastructureState from './InfrastructureState.svelte';
	
	interface Props {
		title: string;
		description: string;
		hint?: string;
		action?: import('svelte').Snippet;
	}

	let { title, description, hint = '', action }: Props = $props();
</script>

<InfrastructureState variant="empty" {title} {description} {hint} {action} />
