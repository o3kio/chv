<script lang="ts">
	import Modal from '../primitives/Modal.svelte';
	import LocalImageUpload from './LocalImageUpload.svelte';
	import AdminImageImportForm from './AdminImageImportForm.svelte';

	interface Props {
		open?: boolean;
		onSuccess?: () => void;
	}

	let { open = $bindable(false), onSuccess }: Props = $props();

	let activeTab = $state<'upload' | 'admin'>('upload');
	let busy = $state(false);

	function reset() {
		activeTab = 'upload';
		busy = false;
	}

	function handleCancel() {
		if (busy) return;
		open = false;
	}

	function handleSuccess() {
		if (busy) return;
		open = false;
		reset();
		onSuccess?.();
	}

	$effect(() => {
		if (!open) reset();
	});
</script>

<Modal bind:open title="Import image" closeDisabled={busy} onClose={() => reset()}>
	{#snippet children()}
		<div class="tabs flex border-b border-line mb-4" role="tablist" aria-label="Image registration method">
			<button
				type="button"
				role="tab"
				id="tab-upload"
				aria-selected={activeTab === 'upload'}
				aria-controls="panel-image-upload"
				disabled={busy}
				class="px-4 py-2 text-sm font-medium {activeTab === 'upload'
					? 'border-b-2 border-accent text-accent'
					: 'text-muted'}"
				onclick={() => (activeTab = 'upload')}
			>
				Upload qcow2
			</button>
			<button
				type="button"
				role="tab"
				id="tab-admin"
				aria-selected={activeTab === 'admin'}
				aria-controls="panel-image-admin"
				disabled={busy}
				class="px-4 py-2 text-sm font-medium {activeTab === 'admin'
					? 'border-b-2 border-accent text-accent'
					: 'text-muted'}"
				onclick={() => (activeTab = 'admin')}
			>
				Advanced / admin registration
			</button>
		</div>

		{#if activeTab === 'upload'}
			<LocalImageUpload bind:busy onSuccess={handleSuccess} onCancel={handleCancel} />
		{:else}
			<AdminImageImportForm bind:busy onSuccess={handleSuccess} onCancel={handleCancel} />
		{/if}
	{/snippet}
</Modal>

<style>
	.tabs button {
		transition: all 0.2s;
	}
</style>
