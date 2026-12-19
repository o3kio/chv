<script lang="ts">
	import type { TemplateReferenceState } from '#lib/webui/template-clone.ts';

	interface Props {
		kind: 'image' | 'network';
		referenceId: string;
		state: TemplateReferenceState;
		error?: string;
		setupHref: string;
		setupLabel: string;
		onRetry?: () => void;
	}

	let {
		kind,
		referenceId,
		state,
		error = '',
		setupHref,
		setupLabel,
		onRetry
	}: Props = $props();

	const label = $derived(kind === 'image' ? 'Image' : 'Network');
	const inventory = $derived(kind === 'image' ? 'image' : 'network');
	const retryLabel = $derived(`Retry ${kind === 'image' ? 'images' : 'networks'}`);
</script>

{#if state === 'loading'}
	<span class="block text-xs text-muted" role="status">Loading {inventory} inventory…</span>
{:else if state === 'error'}
	<span class="block text-xs text-danger" role="alert">
		{label} inventory could not be loaded{error ? `: ${error}` : ''}. Cannot verify this reference.
	</span>
	<span class="block text-xs">
		{#if onRetry}<button type="button" class="underline" onclick={onRetry}>{retryLabel}</button>{/if}
		<a class="underline" href={setupHref} target="_blank" rel="noopener">{setupLabel}</a>
	</span>
{:else if state === 'empty' || state === 'missing'}
	<span class="block text-xs text-warning">
		{state === 'empty'
			? `Referenced ${inventory} "${referenceId}" is not available because the ${inventory} inventory is empty.`
			: `Referenced ${inventory} is not in the current inventory.`}
	</span>
	<span class="block text-xs">
		{#if onRetry}<button type="button" class="underline" onclick={onRetry}>{retryLabel}</button>{/if}
		<a class="underline" href={setupHref} target="_blank" rel="noopener">{setupLabel}</a>
	</span>
{/if}
