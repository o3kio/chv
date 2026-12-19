<script lang="ts">
	import ResourceDetailHeader from '#lib/components/shell/ResourceDetailHeader.svelte';
	import VmDetailActions from '#lib/components/vms/VmDetailActions.svelte';
	import type { InstanceActionDefinition } from '#lib/api/types.ts';
	import type { ShellTone } from '#lib/shell/app-shell.ts';

	interface Props {
		title: string;
		eyebrow: string;
		statusLabel: string;
		tone: ShellTone;
		parentLabel: string;
		parentHref: string;
		instanceActions: InstanceActionDefinition[];
		onAction: (actionId: string) => void;
	}

	let {
		title,
		eyebrow,
		statusLabel,
		tone,
		parentLabel,
		parentHref,
		instanceActions,
		onAction
	}: Props = $props();
</script>

<ResourceDetailHeader
	{title}
	{eyebrow}
	{statusLabel}
	{tone}
	{parentLabel}
	{parentHref}
>
	{#snippet actions()}
		<VmDetailActions actions={instanceActions} {onAction} instanceName={title} />
	{/snippet}
</ResourceDetailHeader>
