<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';

	interface Props {
		mode: 'form' | 'outcome' | 'failed' | 'unknown';
		submitting: boolean;
		attaching: boolean;
		deleting: boolean;
		nodeUnavailable: boolean;
		onClose: () => void;
		onSubmit: () => void;
		onRetryAttach: () => void;
		onDeleteVolume: () => void;
	}

	let {
		mode,
		submitting,
		attaching,
		deleting,
		nodeUnavailable,
		onClose,
		onSubmit,
		onRetryAttach,
		onDeleteVolume
	}: Props = $props();
</script>

{#if mode === 'outcome'}
	<Button type="button" variant="secondary" size="sm" onclick={onClose}>Close</Button>
{:else if mode === 'failed' || mode === 'unknown'}
	<Button
		type="button"
		variant="secondary"
		size="sm"
		disabled={attaching || deleting}
		onclick={onClose}
	>
		Close
	</Button>
	<Button
		type="button"
		variant="danger"
		size="sm"
		loading={deleting}
		disabled={attaching || deleting}
		onclick={onDeleteVolume}
	>
		Delete volume
	</Button>
	{#if mode === 'failed'}
		<Button
			type="button"
			variant="primary"
			size="sm"
			loading={attaching}
			disabled={attaching || deleting}
			onclick={onRetryAttach}
		>
			Attach
		</Button>
	{/if}
{:else}
	<Button type="button" variant="secondary" size="sm" disabled={submitting} onclick={onClose}>
		Cancel
	</Button>
	<Button
		type="button"
		variant="primary"
		size="sm"
		loading={submitting}
		disabled={nodeUnavailable || submitting}
		onclick={onSubmit}
	>
		Add disk
	</Button>
{/if}
