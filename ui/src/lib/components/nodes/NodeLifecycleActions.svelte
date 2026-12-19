<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import { Wrench, ArrowUpFromLine } from 'lucide-svelte';
	import type { NodeLifecycleAction } from './node-lifecycle.ts';

	interface Props {
		maintenance: boolean;
		pendingAction: string | null;
		role: string | null;
		roleResolved?: boolean;
		onAction: (action: string) => void;
		onLifecycle: (action: NodeLifecycleAction) => void;
	}

	let {
		maintenance,
		pendingAction,
		role,
		roleResolved = true,
		onAction,
		onLifecycle
	}: Props = $props();

	const normalizedRole = $derived((role ?? '').trim().toLowerCase());
	const isAdmin = $derived(normalizedRole === 'admin');
	const canOperate = $derived(normalizedRole === 'admin' || normalizedRole === 'operator');
	const busy = $derived(pendingAction !== null || !roleResolved || !canOperate);
	const roleHint = $derived(
		!roleResolved
			? 'Checking permissions...'
			: normalizedRole === 'viewer'
				? 'Requires operator or admin role'
				: canOperate
					? null
					: 'Role not confirmed; sign in again'
	);
	const actionLabels: Record<string, string> = {
		drain: 'drain',
		enter_maintenance: 'maintenance entry',
		exit_maintenance: 'maintenance exit',
		pause_scheduling: 'scheduling pause',
		resume_scheduling: 'scheduling resume',
		remove: 'removal'
	};
</script>

<div class="node-actions">
	<div class="header-actions">
		{#if maintenance}
			<Button
				variant="secondary"
				disabled={busy}
				onclick={() => onAction('exit_maintenance')}
			>
				<Wrench size={14} />
				{pendingAction === 'exit_maintenance' ? 'Exiting maintenance…' : 'Exit maintenance'}
			</Button>
		{:else}
			<Button
				variant="secondary"
				disabled={busy}
				onclick={() => onLifecycle('enter_maintenance')}
			>
				<Wrench size={14} />
				{pendingAction === 'enter_maintenance' ? 'Entering maintenance…' : 'Enter maintenance'}
			</Button>
		{/if}

		<Button variant="primary" disabled={busy} onclick={() => onLifecycle('drain')}>
			<ArrowUpFromLine size={14} />
			{pendingAction === 'drain' ? 'Draining host…' : 'Drain host'}
		</Button>

		<Button
			variant="secondary"
			disabled={busy}
			onclick={() => onAction('pause_scheduling')}
		>
			{pendingAction === 'pause_scheduling' ? 'Pausing scheduling…' : 'Pause scheduling'}
		</Button>

		<Button
			variant="secondary"
			disabled={busy}
			onclick={() => onAction('resume_scheduling')}
		>
			{pendingAction === 'resume_scheduling' ? 'Resuming scheduling…' : 'Resume scheduling'}
		</Button>

		{#if isAdmin}
			<Button
				variant="danger"
				disabled={busy}
				onclick={() => onLifecycle('remove')}
			>
				{pendingAction === 'remove' ? 'Removing host…' : 'Remove host'}
			</Button>
		{/if}
	</div>
	{#if pendingAction}
		<p class="pending-hint" role="status">
			Action in progress ({actionLabels[pendingAction] ?? pendingAction}); wait for it to finish
			before starting another action.
		</p>
	{:else if roleHint}
		<p class="pending-hint" role="status">{roleHint}</p>
	{/if}
</div>

<style>
	.node-actions {
		display: flex;
		flex-direction: column;
		align-items: flex-end;
		gap: 0.375rem;
	}
	.header-actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		justify-content: flex-end;
	}
	.pending-hint {
		margin: 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}
</style>
