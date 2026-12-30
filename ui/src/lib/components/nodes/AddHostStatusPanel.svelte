<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import type { EnrollmentInvitation } from '#lib/bff/node-enrollment.ts';
	import {
		formatEnrollmentCountdown,
		invitationStatusLabel,
		isPendingInvitation
	} from '#lib/webui/node-enrollment.ts';

	interface Props {
		invitation: EnrollmentInvitation;
		stage: 'waiting' | 'consumed' | 'ended';
		nowMs: number;
		pollingError: string;
		onCancel: () => void;
		onReissue: () => void;
		onClose: () => void;
	}

	let {
		invitation,
		stage,
		nowMs,
		pollingError,
		onCancel,
		onReissue,
		onClose
	}: Props = $props();

	const pending = $derived(isPendingInvitation(invitation.status));
	const statusLabel = $derived(invitationStatusLabel(invitation.status));
	const countdown = $derived(formatEnrollmentCountdown(invitation.expires_at, nowMs));
</script>

<div class="status-panel" data-testid="add-host-status-panel">
	{#if stage === 'consumed'}
		<p class="m-0 text-sm text-(--shell-text)" role="status">
			Host <strong>{invitation.node_id}</strong> joined the cluster. Its managed identity is now
			enrolled; the host list has been refreshed.
		</p>
		<p class="m-0 text-xs text-(--shell-text-muted)">
			The console remains disabled/unavailable on this joined host until per-node console trust is
			configured.
		</p>
		<div class="flex flex-wrap justify-end gap-2">
			<Button variant="secondary" onclick={onClose}>Close</Button>
			<a class="status-link" href={`/nodes/${encodeURIComponent(invitation.node_id)}`}>
				View host
			</a>
		</div>
	{:else if stage === 'ended' || !pending}
		<p class="m-0 text-sm text-(--shell-text)" role="status">
			Invitation for <strong>{invitation.node_id}</strong> is {statusLabel.toLowerCase()}.
			{#if invitation.cancel_reason}
				Reason: {invitation.cancel_reason}.
			{/if}
		</p>
		<p class="m-0 text-xs text-(--shell-text-muted)">
			Any previously downloaded bundle can no longer enroll. Issue a new invitation to try again.
		</p>
		<div class="flex flex-wrap justify-end gap-2">
			<Button variant="secondary" onclick={onClose}>Close</Button>
			<Button variant="primary" onclick={onReissue}>Issue new invitation</Button>
		</div>
	{:else}
		<div class="status-waiting" role="status" aria-live="polite">
			<p class="m-0 text-sm text-(--shell-text)">
				Waiting for <strong>{invitation.node_id}</strong> to join.
			</p>
			<p class="m-0 text-xs text-(--shell-text-muted)">
				The fresh host enrolls with its one-time bundle. Status updates automatically; existing
				cluster services are not restarted.
			</p>
			<p class="m-0 text-xs text-(--shell-text-muted)" aria-live="off">
				Invitation {countdown}.
			</p>
		</div>
		{#if pollingError}
			<p class="m-0 text-xs text-warning" role="status">
				Status check failed; retrying: {pollingError}
			</p>
		{/if}
		<div class="flex flex-wrap justify-end gap-2">
			<Button variant="secondary" onclick={onCancel}>Cancel invitation</Button>
			<Button variant="ghost" onclick={onClose}>Close</Button>
		</div>
	{/if}
</div>

<style>
	.status-panel {
		display: flex;
		flex-direction: column;
		gap: 0.85rem;
	}
	.status-waiting {
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
		padding: 0.75rem;
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs);
		background: var(--shell-surface-muted);
	}
	.status-link {
		display: inline-flex;
		align-items: center;
		height: 2rem;
		padding: 0 0.75rem;
		border-radius: var(--radius-xs);
		background: var(--action-primary-bg);
		color: var(--action-primary-text);
		font-size: var(--chv-text-xs);
		font-weight: 500;
		text-decoration: none;
	}
	.status-link:hover {
		background: var(--action-primary-bg-hover);
	}
</style>
