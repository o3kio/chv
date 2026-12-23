<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import InventoryTable from '#lib/components/shell/InventoryTable.svelte';
	import StatusBadge from '#lib/components/shell/StatusBadge.svelte';
	import { Network, Plus } from 'lucide-svelte';
	import type { ShellTone } from '#lib/shell/app-shell.ts';
	import type { AttachedNic } from '#lib/bff/types.ts';
	import { networkAttachmentEditability, nicDisplayName } from '#lib/webui/vm-network.ts';
	import VmNetworkAttachmentDialog from './VmNetworkAttachmentDialog.svelte';
	import VmDetachNetworkDialog from './VmDetachNetworkDialog.svelte';

	interface Props {
		vmId: string;
		vmName?: string;
		nics?: AttachedNic[];
		desiredPowerState?: string | null;
		runtimeStatus?: string | null;
		explicitObservedPowerState?: string | null;
	}

	let {
		vmId,
		vmName = '',
		nics = [],
		desiredPowerState = null,
		runtimeStatus = null,
		explicitObservedPowerState = null
	}: Props = $props();

	const reasonId = $props.id();
	let attachOpen = $state(false);
	let replaceOpen = $state(false);
	let replaceNic = $state<AttachedNic | null>(null);
	let detachOpen = $state(false);
	let detachNic = $state<AttachedNic | null>(null);

	const editability = $derived(
		networkAttachmentEditability({
			desired_power_state: desiredPowerState,
			runtime_status: runtimeStatus,
			explicit_observed_power_state: explicitObservedPowerState
		})
	);

	const columns = [
		{ key: 'network_name', label: 'Network' },
		{ key: 'ip_address', label: 'IP address' },
		{ key: 'mac_address', label: 'MAC address' },
		{ key: 'addressing_mode', label: 'Addressing', align: 'center' as const },
		{ key: 'actions', label: 'Actions', align: 'right' as const }
	];

	const rows = $derived(
		nics.map((nic) => {
			const rawMode = nic.addressing_mode?.trim().toLowerCase() ?? '';
			const mode =
				rawMode === 'internal' || rawMode === 'chv'
					? { label: 'DHCP', tone: 'healthy' as ShellTone }
					: rawMode === 'external'
						? { label: 'External', tone: 'warning' as ShellTone }
						: rawMode === 'static' || rawMode === 'none'
							? { label: 'Static', tone: 'warning' as ShellTone }
							: rawMode
								? { label: nic.addressing_mode, tone: 'unknown' as ShellTone }
								: { label: 'Not observed', tone: 'unknown' as ShellTone };
			return {
				...nic,
				network_name: nicDisplayName(nic),
				ip_address: nic.ip_address || 'Not observed',
				mac_address: nic.mac_address || 'Not observed',
				addressing_mode: mode
			};
		})
	);

	function openAdd() {
		if (!editability.enabled) return;
		attachOpen = true;
	}

	function openReplace(nic: AttachedNic) {
		if (!editability.enabled) return;
		replaceNic = nic;
		replaceOpen = true;
	}

	function openDetach(nic: AttachedNic) {
		if (!editability.enabled) return;
		detachNic = nic;
		detachOpen = true;
	}
</script>

<SectionCard title="Network" icon={Network} badgeLabel={String(nics.length)}>
	{#snippet actions()}
		<button
			type="button"
			class="add-button"
			aria-disabled={editability.enabled ? undefined : 'true'}
			aria-describedby={editability.enabled ? undefined : reasonId}
			title={editability.enabled ? 'Add a network interface' : editability.reason}
			onclick={openAdd}
			data-testid="network-add"
		>
			<Plus size={14} />
			Add NIC
		</button>
	{/snippet}

	{#if nics.length === 0}
		<p class="empty-hint">No networks are attached to this instance.</p>
	{:else}
		<InventoryTable {columns} {rows}>
			{#snippet cell({ column, row }: { column: any; row: Record<string, any> })}
				{#if column.key === 'network_name'}
					{#if row.network_id}
						<a class="cell-link" href={`/networks/${row.network_id}`}>{row.network_name}</a>
					{:else}
						<span class="cell-text">{row.network_name}</span>
					{/if}
				{:else if column.key === 'addressing_mode'}
					<StatusBadge label={row.addressing_mode.label} tone={row.addressing_mode.tone} />
				{:else if column.key === 'actions'}
					<div class="row-actions">
						<button
							type="button"
							class="inline-action"
							aria-disabled={editability.enabled ? undefined : 'true'}
							aria-describedby={editability.enabled ? undefined : reasonId}
							title={editability.enabled ? 'Change network' : editability.reason}
							onclick={() => openReplace(row as AttachedNic)}
							data-testid={`network-replace-${row.nic_id}`}
						>
							Change network
						</button>
						<button
							type="button"
							class="inline-action inline-action-danger"
							aria-disabled={editability.enabled ? undefined : 'true'}
							aria-describedby={editability.enabled ? undefined : reasonId}
							title={editability.enabled ? 'Remove NIC' : editability.reason}
							onclick={() => openDetach(row as AttachedNic)}
							data-testid={`network-remove-${row.nic_id}`}
						>
							Remove
						</button>
					</div>
				{:else}
					<span class="cell-text">{row[column.key]}</span>
				{/if}
			{/snippet}
		</InventoryTable>
	{/if}

	{#if !editability.enabled && editability.reason}
		<p id={reasonId} class="disabled-reason" data-testid="network-actions-disabled-reason">
			{editability.reason}
		</p>
	{/if}
</SectionCard>

<VmNetworkAttachmentDialog
	bind:open={attachOpen}
	mode="attach"
	{vmId}
	{vmName}
	existingAttachmentIds={nics.map((nic) => nic.nic_id)}
/>
<VmNetworkAttachmentDialog
	bind:open={replaceOpen}
	mode="replace"
	{vmId}
	{vmName}
	attachmentId={replaceNic?.nic_id ?? ''}
	initialNetworkId={replaceNic?.network_id ?? ''}
/>
<VmDetachNetworkDialog bind:open={detachOpen} {vmId} {vmName} nic={detachNic} />

<style>
	.empty-hint {
		margin: 0;
		padding: 1rem 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		text-align: center;
	}

	.cell-link {
		color: var(--shell-text);
		font-weight: 600;
		text-decoration: none;
	}

	.cell-link:hover {
		color: var(--shell-accent);
		text-decoration: underline;
	}

	.cell-text {
		color: var(--shell-text-secondary);
	}

	.row-actions {
		display: inline-flex;
		align-items: center;
		justify-content: flex-end;
		gap: 0.5rem;
	}

	.add-button,
	.inline-action {
		display: inline-flex;
		align-items: center;
		justify-content: center;
		gap: 0.25rem;
		height: 1.75rem;
		padding: 0 0.5rem;
		font-size: var(--chv-text-xs);
		font-weight: 500;
		color: var(--action-secondary-text);
		background: var(--action-secondary-bg);
		border: 1px solid var(--action-secondary-border);
		border-radius: var(--radius-xs);
		cursor: pointer;
	}

	.add-button:hover,
	.inline-action:hover {
		background: var(--action-secondary-bg-hover);
		border-color: var(--action-secondary-border-hover);
	}

	.inline-action-danger {
		color: var(--color-danger);
	}

	.add-button:focus-visible,
	.inline-action:focus-visible {
		outline: 2px solid var(--content-focus);
		outline-offset: 2px;
	}

	.add-button[aria-disabled='true'],
	.inline-action[aria-disabled='true'] {
		color: var(--content-disabled-text);
		background: var(--content-disabled-bg);
		border-color: var(--content-border);
		cursor: not-allowed;
	}

	.add-button[aria-disabled='true']:hover,
	.inline-action[aria-disabled='true']:hover {
		background: var(--content-disabled-bg);
		border-color: var(--content-border);
	}

	.disabled-reason {
		margin: 0.75rem 0 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}

	@media (pointer: coarse) {
		.add-button,
		.inline-action {
			min-height: 2.5rem;
			min-width: 2.5rem;
		}
	}
</style>
