<script lang="ts">
	import type { InstanceStatus } from '#lib/api/types.ts';
	import DomainStatusBadge from '#lib/components/shared/DomainStatusBadge.svelte';

	interface Props {
		status: InstanceStatus;
		showText?: boolean;
	}

	let { status, showText = true }: Props = $props();
</script>

<DomainStatusBadge domain="power" value={status} source="observed" {showText} />
