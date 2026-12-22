<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import { Cpu } from 'lucide-svelte';
	import { valueOrNotAvailable } from '#lib/webui/detail-presentation.ts';
	import { computeEditability } from '#lib/webui/vm-hardware.ts';
	import VmComputeEditDialog from './VmComputeEditDialog.svelte';

	interface Props {
		vmId: string;
		vmName?: string;
		cpu: string;
		memory: string;
		desiredPowerState?: string | null;
		observedPowerState?: string | null;
		powerState?: string | null;
		powerStateSource?: string | null;
		desiredGeneration?: unknown;
	}

	let {
		vmId,
		vmName = '',
		cpu,
		memory,
		desiredPowerState = null,
		observedPowerState = null,
		powerState = null,
		powerStateSource = null,
		desiredGeneration
	}: Props = $props();

	const reasonId = $props.id();
	let editOpen = $state(false);

	const editability = $derived(
		computeEditability({
			desired_power_state: desiredPowerState,
			observed_power_state: observedPowerState,
			power_state: powerState,
			power_state_source: powerStateSource
		})
	);

	const properties = $derived([
		{
			label: 'vCPUs',
			...valueOrNotAvailable(cpu, 'Configured vCPU allocation was not supplied.')
		},
		{
			label: 'Allocated memory',
			...valueOrNotAvailable(memory, 'Configured memory allocation was not supplied.')
		}
	]);

	function handleEdit() {
		if (!editability.enabled) return;
		editOpen = true;
	}
</script>

<SectionCard title="Compute" icon={Cpu}>
	{#snippet actions()}
		<button
			type="button"
			class="edit-button"
			aria-disabled={editability.enabled ? undefined : 'true'}
			aria-describedby={editability.enabled ? undefined : reasonId}
			title={editability.reason ?? 'Edit vCPU and memory'}
			onclick={handleEdit}
			data-testid="compute-edit"
		>
			Edit
		</button>
	{/snippet}
	<PropertyGrid properties={properties} columns={2} />
	{#if !editability.enabled && editability.reason}
		<p id={reasonId} class="disabled-reason" data-testid="compute-edit-disabled-reason">
			{editability.reason}
		</p>
	{/if}
</SectionCard>

<VmComputeEditDialog
	bind:open={editOpen}
	{vmId}
	{vmName}
	{cpu}
	{memory}
	{desiredGeneration}
/>

<style>
	.edit-button {
		display: inline-flex;
		align-items: center;
		justify-content: center;
		height: 1.75rem;
		padding: 0 0.5rem;
		font-size: var(--chv-text-xs);
		font-weight: 500;
		color: var(--action-secondary-text);
		background: var(--action-secondary-bg);
		border: 1px solid var(--action-secondary-border);
		border-radius: var(--radius-xs);
		cursor: pointer;
		transition:
			background-color 150ms ease-in-out,
			border-color 150ms ease-in-out;
	}

	.edit-button:hover {
		background: var(--action-secondary-bg-hover);
		border-color: var(--action-secondary-border-hover);
	}

	.edit-button:focus-visible {
		outline: 2px solid var(--content-focus);
		outline-offset: 2px;
	}

	.edit-button[aria-disabled='true'] {
		color: var(--content-disabled-text);
		background: var(--content-disabled-bg);
		border-color: var(--content-border);
		cursor: not-allowed;
	}

	.edit-button[aria-disabled='true']:hover {
		background: var(--content-disabled-bg);
		border-color: var(--content-border);
	}

	.disabled-reason {
		margin: 0.75rem 0 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}

	@media (pointer: coarse) {
		.edit-button {
			min-height: 2.5rem;
			min-width: 2.5rem;
		}
	}

	@media (prefers-reduced-motion: reduce) {
		.edit-button {
			transition: none;
		}
	}
</style>
