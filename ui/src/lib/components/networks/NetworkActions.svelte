<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import ActionStrip from '#lib/components/shell/ActionStrip.svelte';
	import NetworkDeleteDialog from './NetworkDeleteDialog.svelte';
	import { deleteNetwork } from '#lib/bff/networks.ts';
	import { getStoredToken } from '#lib/api/client.ts';
	import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import { goto } from '$app/navigation';
	import { Shield, ShieldAlert, Activity, Pencil, Trash2 } from 'lucide-svelte';

	interface Props {
		networkId: string;
		networkName: string;
		exposure: string;
		onEdit: () => void;
	}

	let { networkId, networkName, exposure, onEdit }: Props = $props();

	let deleteOpen = $state(false);
	let deleting = $state(false);
	let deleteError = $state<string | null>(null);

	function openDelete() {
		deleteError = null;
		deleteOpen = true;
	}

	async function confirmDelete() {
		if (deleting) return;
		deleting = true;
		deleteError = null;
		try {
			const token = getStoredToken() ?? undefined;
			await mutateWithRefresh(() => deleteNetwork(networkId, token), {
				patterns: ['networks:'],
				detailId: networkId,
				// The network delete endpoint tombstones synchronously and its
				// contract returns `accepted: true, task_id: null`, so normalize
				// it as a synchronous mutation rather than an operation.
				skipOperationNormalization: true,
				successMessage: `Network ${networkName.trim() || networkId} deleted`
			});
			deleteOpen = false;
			await goto('/networks');
		} catch (err) {
			// Keep the dialog open and surface the backend refusal verbatim
			// (for example "cannot delete network ...: 1 VM(s) still attached").
			deleteError =
				err instanceof Error && err.message ? err.message : 'Network deletion failed';
		} finally {
			deleting = false;
		}
	}
</script>

<ActionStrip>
	{#if exposure === 'public'}
		<Button variant="secondary" size="sm" disabled title="Not available in this release">
			<ShieldAlert size={14} />
			Withdraw Exposure
		</Button>
	{:else}
		<Button variant="secondary" size="sm" disabled title="Not available in this release">
			<Shield size={14} />
			Expose Publicly
		</Button>
	{/if}
	<Button variant="secondary" size="sm" disabled title="Not available in this release">
		<Activity size={14} />
		Edit Policy
	</Button>
	<Button variant="secondary" size="sm" onclick={onEdit}>
		<Pencil size={14} />
		Edit
	</Button>
	<Button variant="danger" size="sm" onclick={openDelete} disabled={deleting}>
		<Trash2 size={14} />
		Delete
	</Button>
</ActionStrip>

<NetworkDeleteDialog
	bind:open={deleteOpen}
	{networkName}
	{networkId}
	submitting={deleting}
	error={deleteError}
	onConfirm={confirmDelete}
	onCancel={() => {
		if (!deleting) deleteError = null;
	}}
/>
