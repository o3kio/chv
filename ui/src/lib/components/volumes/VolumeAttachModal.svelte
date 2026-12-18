<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import Modal from '#lib/components/primitives/Modal.svelte';
	import FormField from '#lib/components/shared/FormField.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { listVms } from '#lib/bff/vms.ts';
	import { toast } from '#lib/stores/toast.svelte.ts';

	interface Props {
		open: boolean;
		volumeId: string;
		nodeId: string;
		attachedVmId: string;
		onAttach: (vmId: string) => void;
	}

	let { open = $bindable(false), volumeId, nodeId, attachedVmId, onAttach }: Props = $props();

	let availableVms = $state<{ vm_id: string; name: string; node_id: string }[]>([]);
	let selectedVmId = $state('');
	let loadingVms = $state(false);

	$effect(() => {
		if (open) {
			void loadVms();
		}
	});

	async function loadVms() {
		selectedVmId = '';
		loadingVms = true;
		try {
			const token = getStoredToken() ?? undefined;
			const res = await listVms({ page: 1, page_size: 200, filters: {} }, token);
			const allVms = (res.items as any[]).map((v) => ({
				vm_id: v.vm_id as string,
				name: v.name as string,
				node_id: v.node_id as string
			}));
			// Filter VMs on the same node as the volume, excluding already-attached
			availableVms = allVms.filter(
				(v) => v.node_id === nodeId && v.vm_id !== attachedVmId
			);
		} catch {
			toast.error('Failed to load instances');
		} finally {
			loadingVms = false;
		}
	}

	function handleAttach() {
		if (!selectedVmId) {
			toast.error('Please select an instance');
			return;
		}
		open = false;
		onAttach(selectedVmId);
	}
</script>

<Modal bind:open title="Attach volume to instance">
	{#snippet children()}
		<div class="modal-body">
			<p class="modal-desc">
				Select an instance on host <strong>{nodeId}</strong> to attach this volume to.
			</p>
			<FormField label="Target instance" required>
				{#if loadingVms}
					<p class="text-sm text-muted">Loading instances...</p>
				{:else if availableVms.length === 0}
					<p class="text-sm text-muted">No available instances on this host.</p>
				{:else}
					<select bind:value={selectedVmId} class="vm-select">
						<option value="">Select an instance</option>
						{#each availableVms as vm}
							<option value={vm.vm_id}>{vm.name} ({vm.vm_id})</option>
						{/each}
					</select>
				{/if}
			</FormField>
		</div>
	{/snippet}
	{#snippet footer()}
		<div class="modal-footer">
			<Button variant="secondary" size="sm" onclick={() => (open = false)}>Cancel</Button>
			<Button
				variant="primary"
				size="sm"
				disabled={!selectedVmId || loadingVms}
				onclick={handleAttach}
			>
				Attach
			</Button>
		</div>
	{/snippet}
</Modal>

<style>
	.modal-body {
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}

	.modal-desc {
		font-size: 0.875rem;
		color: var(--color-muted);
	}

	.modal-footer {
		display: flex;
		justify-content: flex-end;
		gap: 0.5rem;
	}

	.vm-select {
		height: 2.25rem;
		width: 100%;
		border-radius: 0.375rem;
		border: 1px solid var(--content-control-border);
		padding: 0 0.75rem;
		font-size: 0.875rem;
		background: var(--content-surface);
		color: var(--content-text);
	}
</style>
