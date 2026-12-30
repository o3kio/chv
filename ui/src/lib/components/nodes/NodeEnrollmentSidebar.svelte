<script lang="ts">
	import { onMount } from 'svelte';
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import PendingInvitationsPanel from './PendingInvitationsPanel.svelte';
	import { getStoredRole } from '#lib/api/client.ts';
	import type { NodeEnrollmentOverview } from '#lib/webui/node-enrollment-load.ts';

	interface Props {
		overview: NodeEnrollmentOverview;
	}

	let { overview }: Props = $props();

	let role = $state<string | null>(null);
	let roleResolved = $state(false);

	onMount(() => {
		role = getStoredRole();
		roleResolved = true;
	});
</script>

{#if overview.state === 'ready'}
	<PendingInvitationsPanel invitations={overview.invitations} {role} {roleResolved} />
{:else if overview.state === 'unavailable'}
	<SectionCard title="Host enrollment" badgeLabel="Unavailable" badgeTone="warning">
		<p class="m-0 text-xs text-(--shell-text-muted)" data-testid="enrollment-unavailable-reason">
			{overview.error ?? 'Node enrollment is unavailable on this control plane.'}
		</p>
	</SectionCard>
{:else}
	<SectionCard title="Host enrollment" badgeLabel="Unavailable" badgeTone="warning">
		<p class="m-0 text-xs text-(--shell-text-muted)" data-testid="enrollment-unavailable-reason">
			{overview.error ?? 'Node enrollment status could not be loaded.'}
		</p>
	</SectionCard>
{/if}
