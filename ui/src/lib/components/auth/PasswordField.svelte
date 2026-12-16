<script lang="ts">
	import type { HTMLInputAttributes } from 'svelte/elements';

	interface Props {
		id: string;
		label: string;
		value: string;
		placeholder?: string;
		autocomplete?: HTMLInputAttributes['autocomplete'];
		hint?: string;
		onkeydown?: (event: KeyboardEvent) => void;
	}

	let {
		id,
		label,
		value = $bindable(''),
		placeholder,
		autocomplete,
		hint,
		onkeydown
	}: Props = $props();
</script>

<div class="input-group">
	<label for={id}>{label}</label>
	<div class="input-wrapper">
		<input {id} bind:value {onkeydown} type="password" {placeholder} {autocomplete} />
	</div>
	{#if hint}
		<span class="hint">{hint}</span>
	{/if}
</div>

<style>
	.input-group {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
	}

	.input-group label {
		font-size: 10px;
		text-transform: uppercase;
		font-weight: 700;
		color: var(--chv-color-neutral-500);
		letter-spacing: 0.05em;
	}

	.input-wrapper input {
		width: 100%;
		background: var(--bg-surface-muted);
		border: 1px solid var(--border-subtle);
		border-radius: var(--radius-xs);
		padding: 0.75rem 1rem;
		font-size: var(--chv-text-sm);
		color: var(--chv-color-neutral-900);
		transition: all 0.2s ease;
	}

	.input-wrapper input:focus {
		outline: none;
		border-color: var(--color-primary);
		background: var(--bg-surface);
		box-shadow: 0 0 0 3px var(--color-primary-light);
	}

	.hint {
		font-size: 10px;
		color: var(--chv-color-neutral-400);
	}
</style>
