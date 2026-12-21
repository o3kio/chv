<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';

	interface Props {
		step?: number;
		submitting?: boolean;
		canProceedToStep2?: boolean | (() => boolean);
		canProceed?: boolean;
		onCancel?: () => void;
		onNext?: () => void;
		onBack?: () => void;
		onSubmit?: () => void;
		done?: boolean;
	}

	let {
		step = 1,
		submitting = false,
		canProceedToStep2 = false,
		canProceed: canProceedProp = false,
		onCancel = () => {},
		onNext = () => {},
		onBack = () => {},
		onSubmit = () => {},
		done = false
	}: Props = $props();

	const canProceed = $derived(
		typeof canProceedToStep2 === 'function' ? canProceedToStep2() : canProceedToStep2 || canProceedProp
	);
	const nextDisabled = $derived(submitting || (step < 3 && !canProceed));
</script>

{#if done}
	<Button variant="secondary" onclick={onCancel}>Close</Button>
{:else}
	{#if step === 1}
		<Button variant="secondary" onclick={onCancel} disabled={submitting}>Cancel</Button>
	{:else}
		<Button variant="secondary" onclick={onBack} disabled={submitting}>Back</Button>
	{/if}
	<Button variant="primary" onclick={step === 3 ? onSubmit : onNext} disabled={nextDisabled} loading={step === 3 && submitting}>
		{#if step === 3}{submitting ? 'Creating…' : 'Create instance'}{:else}Next{/if}
	</Button>
{/if}
