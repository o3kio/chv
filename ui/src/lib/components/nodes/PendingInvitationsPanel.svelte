<script lang="ts">
	import { onDestroy } from 'svelte';
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import CancelInvitationDialog from './CancelInvitationDialog.svelte';
	import type { EnrollmentInvitation } from '#lib/bff/node-enrollment.ts';
	import {
		formatEnrollmentCountdown,
		pendingInvitations
	} from '#lib/webui/node-enrollment.ts';

	interface Props {
		invitations: EnrollmentInvitation[];
		role: string | null;
		roleResolved: boolean;
	}

	let { invitations, role, roleResolved }: Props = $props();

	let nowMs = $state(Date.now());
	let cancelTarget = $state<EnrollmentInvitation | null>(null);
	let cancelOpen = $state(false);

	const pending = $derived(pendingInvitations(invitations));
	const isAdmin = $derived(roleResolved && (role ?? '').trim().toLowerCase() === 'admin');
	const timer = setInterval(() => {
		nowMs = Date.now();
	}, 1000);
	onDestroy(() => clearInterval(timer));

	function openCancel(invitation: EnrollmentInvitation) {
		cancelTarget = invitation;
		cancelOpen = true;
	}
</script>

{#if pending.length > 0}
	<SectionCard title="Pending invitations" badgeLabel={String(pending.length)}>
		<div class="pending-list" data-testid="pending-enrollment-invitations">
			<p class="m-0 text-xs text-(--shell-text-muted)">
				Invitations awaiting a fresh host. They are not hosts and do not appear in host counts or
				details. One-time join bundles are never shown again.
			</p>
			<ul class="pending-rows">
				{#each pending as invitation (invitation.invitation_id)}
					<li class="pending-row" data-testid={`pending-invitation-${invitation.invitation_id}`}>
						<div class="pending-meta">
							<strong>{invitation.node_id}</strong>
							<span>Invited by {invitation.created_by}</span>
							<span aria-live="off">{formatEnrollmentCountdown(invitation.expires_at, nowMs)}</span>
							<span class="pending-status">Pending</span>
						</div>
						{#if isAdmin}
							<Button
								variant="secondary"
								size="sm"
								onclick={() => openCancel(invitation)}
								ariaLabel={`Cancel invitation for ${invitation.node_id}`}
							>
								Cancel
							</Button>
						{/if}
					</li>
				{/each}
			</ul>
		</div>
	</SectionCard>
{/if}

{#if cancelTarget}
	<CancelInvitationDialog
		bind:open={cancelOpen}
		invitationId={cancelTarget.invitation_id}
		nodeId={cancelTarget.node_id}
		onCancelled={() => {
			cancelTarget = null;
		}}
	/>
{/if}

<style>
	.pending-list {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
	}
	.pending-rows {
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.pending-row {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 0.75rem;
		padding: 0.4rem 0.55rem;
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs);
		background: var(--shell-surface-muted);
	}
	.pending-meta {
		display: flex;
		flex-wrap: wrap;
		align-items: baseline;
		gap: 0.25rem 0.75rem;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}
	.pending-meta strong {
		color: var(--shell-text);
	}
	.pending-status {
		text-transform: uppercase;
		letter-spacing: 0.04em;
		font-weight: 600;
	}
</style>
