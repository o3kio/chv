<script lang="ts">
	import OperationOutcomeNotice from './OperationOutcomeNotice.svelte';
	import type { OperationOutcomeEntry } from '#lib/stores/operation-outcome.svelte.ts';

	interface Props {
		message: string;
		error: string;
		mode: 'failed' | 'unknown' | 'success';
		outcome?: OperationOutcomeEntry;
		target?: string;
	}

	let { message, error, mode, outcome, target = '' }: Props = $props();
</script>

<div
	class="recovery"
	role={mode === 'success' ? 'status' : 'alert'}
	data-testid="add-disk-recovery"
	data-mode={mode}
>
	{#if outcome}
		<OperationOutcomeNotice entry={outcome} fallbackTarget={target} />
	{/if}
	<p class:recovery-message--success={mode === 'success'} class="recovery-message">{message}</p>
	<p class="recovery-note">
		{#if mode === 'failed'}
			The volume exists and was not deleted automatically. Retry the attach, or delete the volume
			explicitly if it is no longer wanted.
		{:else if mode === 'success'}
			The volume was created and attached; no recovery action is needed.
		{:else}
			The volume exists and was not deleted automatically. Reconcile the attach task before
			retrying; you may delete the created volume explicitly if it is no longer wanted.
		{/if}
	</p>
	{#if error}
		<p class="form-error" role="alert" data-testid="add-disk-recovery-error">{error}</p>
	{/if}
</div>

<style>
	.recovery {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.recovery-message {
		margin: 0;
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--color-danger);
		border-radius: 0.3rem;
		background: var(--color-danger-light);
		color: var(--color-danger);
		font-size: var(--chv-text-sm);
	}

	.recovery-message--success {
		border-color: var(--color-success);
		background: color-mix(in srgb, var(--color-success) 8%, transparent);
		color: var(--shell-text);
	}

	.recovery-note {
		margin: 0;
		font-size: var(--chv-text-sm);
		color: var(--shell-text-muted);
	}

	.form-error {
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--color-danger);
		border-radius: 0.3rem;
		background: var(--color-danger-light);
		color: var(--color-danger);
		font-size: var(--chv-text-sm);
		margin: 0;
	}
</style>
