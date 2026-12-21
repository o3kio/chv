<script lang="ts">
	import { onDestroy } from 'svelte';
	import { Check, Copy } from 'lucide-svelte';

	interface Props {
		value?: string | null;
		label: string;
		showValue?: boolean;
		mono?: boolean;
	}

	let { value = '', label, showValue = true, mono = true }: Props = $props();

	let status = $state<'idle' | 'copied' | 'failed'>('idle');
	let resetTimer: ReturnType<typeof setTimeout> | undefined;

	onDestroy(() => {
		if (resetTimer) clearTimeout(resetTimer);
	});

	async function copyValue() {
		if (!value) return;
		try {
			if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
				await navigator.clipboard.writeText(value);
			} else if (typeof document !== 'undefined') {
				const textarea = document.createElement('textarea');
				textarea.value = value;
				textarea.setAttribute('readonly', '');
				textarea.style.position = 'fixed';
				textarea.style.opacity = '0';
				document.body.appendChild(textarea);
				textarea.select();
				const copied = document.execCommand?.('copy') ?? false;
				textarea.remove();
				if (!copied) throw new Error('Clipboard unavailable');
			} else {
				throw new Error('Clipboard unavailable');
			}
			status = 'copied';
		} catch {
			status = 'failed';
		}
		if (resetTimer) clearTimeout(resetTimer);
		resetTimer = setTimeout(() => {
			status = 'idle';
		}, 2000);
	}
</script>

<span class="copyable-id">
	{#if showValue}
		<code class="copyable-id__value" class:copyable-id__value--mono={mono}>{value || 'Not available'}</code>
	{/if}
	<button
		type="button"
		class="copyable-id__button"
		aria-label={value ? `Copy ${label} ${value}` : `${label} not available`}
		title={status === 'copied' ? 'Copied' : 'Copy ID'}
		disabled={!value}
		onclick={copyValue}
	>
		{#if status === 'copied'}
			<Check size={12} aria-hidden="true" />
		{:else}
			<Copy size={12} aria-hidden="true" />
		{/if}
	</button>
	{#if status !== 'idle'}
		<span class="copyable-id__status" role="status" aria-live="polite">
			{status === 'copied' ? 'Copied' : 'Copy failed'}
		</span>
	{/if}
</span>

<style>
	.copyable-id {
		display: inline-flex;
		align-items: center;
		gap: 0.3rem;
		min-width: 0;
		max-width: 100%;
		flex-wrap: wrap;
	}

	.copyable-id__value {
		min-width: 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text);
		overflow-wrap: anywhere;
	}

	.copyable-id__value--mono {
		font-family: var(--chv-font-mono);
	}

	.copyable-id__button {
		display: inline-grid;
		place-items: center;
		min-width: 1.5rem;
		min-height: 1.5rem;
		padding: 0.15rem;
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs);
		background: var(--shell-surface);
		color: var(--shell-text-muted);
		cursor: pointer;
	}

	.copyable-id__button:hover:not(:disabled) {
		border-color: var(--shell-accent);
		color: var(--shell-text);
		background: var(--shell-accent-soft);
	}

	.copyable-id__button:focus-visible {
		outline: 2px solid var(--shell-accent);
		outline-offset: 2px;
	}

	.copyable-id__button:disabled {
		opacity: 0.55;
		cursor: not-allowed;
	}

	.copyable-id__status {
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}

	@media (pointer: coarse) {
		.copyable-id__button {
			min-width: var(--control-height-comfortable);
			min-height: var(--control-height-comfortable);
		}
	}
</style>
