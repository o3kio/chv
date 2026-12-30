<script lang="ts">
	import { onMount } from 'svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import AddHostModal from './AddHostModal.svelte';
	import { Plus } from 'lucide-svelte';
	import { getStoredRole } from '#lib/api/client.ts';
	import type { NodeEnrollmentCapability } from '#lib/bff/node-enrollment.ts';

	interface Props {
		loadState: 'ready' | 'unavailable' | 'error';
		capabilities: NodeEnrollmentCapability | null;
		error: string | null;
	}

	let { loadState, capabilities, error }: Props = $props();

	let role = $state<string | null>(null);
	let roleResolved = $state(false);
	let open = $state(false);

	onMount(() => {
		role = getStoredRole();
		roleResolved = true;
	});

	const normalizedRole = $derived((role ?? '').trim().toLowerCase());
	const isAdmin = $derived(roleResolved && normalizedRole === 'admin');
	const available = $derived(loadState === 'ready' && capabilities?.available === true);
	const disabled = $derived(!roleResolved || !isAdmin || !available);
	const hint = $derived(
		!roleResolved
			? 'Checking permissions…'
			: normalizedRole !== 'admin'
				? 'Requires admin role'
				: loadState === 'unavailable'
					? (error ?? 'Node enrollment is unavailable on this control plane.')
					: loadState === 'error'
						? (error ?? 'Node enrollment status could not be loaded.')
						: !available
							? (error ?? 'Node enrollment is unavailable on this control plane.')
							: null
	);
</script>

<div class="add-host-control">
	{#if hint}
		<span class="add-host-hint" role="status" data-testid="add-host-hint">{hint}</span>
	{/if}
	<Button
		variant="primary"
		disabled={disabled}
		onclick={() => (open = true)}
		ariaLabel={hint ? `Add host (${hint})` : 'Add host'}
		title={hint ?? undefined}
	>
		<Plus size={14} aria-hidden="true" />
		Add host
	</Button>
</div>

<AddHostModal bind:open {capabilities} />

<style>
	.add-host-control {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		min-width: 0;
	}
	.add-host-hint {
		max-width: 22rem;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		text-align: right;
	}
	@media (max-width: 720px) {
		.add-host-hint {
			display: none;
		}
	}
</style>
