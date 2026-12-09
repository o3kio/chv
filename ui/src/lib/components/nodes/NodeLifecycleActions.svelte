<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import { Wrench, ArrowUpFromLine } from 'lucide-svelte';
	import type { NodeLifecycleAction } from './node-lifecycle.ts';

	interface Props {
		maintenance: boolean;
		pendingAction: string | null;
		isAdmin: boolean;
		onAction: (action: string) => void;
		onLifecycle: (action: NodeLifecycleAction) => void;
	}

	let { maintenance, pendingAction, isAdmin, onAction, onLifecycle }: Props = $props();
</script>

<div class="header-actions">
	{#if maintenance}
		<Button
			variant="secondary"
			disabled={pendingAction !== null}
			onclick={() => onAction('exit_maintenance')}
		>
			<Wrench size={14} />
			{pendingAction === 'exit_maintenance' ? 'EXECUTING...' : 'EXIT_MAINTENANCE'}
		</Button>
	{:else}
		<Button
			variant="secondary"
			disabled={pendingAction !== null}
			onclick={() => onLifecycle('enter_maintenance')}
		>
			<Wrench size={14} />
			ENTER_MAINTENANCE
		</Button>
	{/if}

	<Button variant="primary" disabled={pendingAction !== null} onclick={() => onLifecycle('drain')}>
		<ArrowUpFromLine size={14} />
		DRAIN_FABRIC
	</Button>

	<Button
		variant="secondary"
		disabled={pendingAction !== null}
		onclick={() => onAction('pause_scheduling')}
	>
		{pendingAction === 'pause_scheduling' ? 'EXECUTING...' : 'PAUSE_SCHEDULING'}
	</Button>

	<Button
		variant="secondary"
		disabled={pendingAction !== null}
		onclick={() => onAction('resume_scheduling')}
	>
		{pendingAction === 'resume_scheduling' ? 'EXECUTING...' : 'RESUME_SCHEDULING'}
	</Button>

	{#if isAdmin}
		<Button variant="danger" disabled={pendingAction !== null} onclick={() => onLifecycle('remove')}>
			{pendingAction === 'remove' ? 'EXECUTING...' : 'REMOVE_NODE'}
		</Button>
	{/if}
</div>

<style>
	.header-actions {
		display: flex;
		gap: 0.5rem;
	}
</style>
