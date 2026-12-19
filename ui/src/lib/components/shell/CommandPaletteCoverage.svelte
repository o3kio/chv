<script lang="ts">
	import type { SearchCoverage } from '#lib/stores/search.svelte.ts';

	interface Props {
		coverage: SearchCoverage;
		onNavigate: (href: string) => void;
	}

	let { coverage, onNavigate }: Props = $props();

	const statusText = $derived.by(() => {
		const counts = `${coverage.hostsCount} host${coverage.hostsCount === 1 ? '' : 's'}, ${coverage.instancesCount} instance${coverage.instancesCount === 1 ? '' : 's'}`;
		if (coverage.inventoryError && coverage.inventoryLoaded) {
			return `Inventory refresh failed (${coverage.inventoryError}). Searching the last loaded inventory: ${counts}.`;
		}
		if (coverage.inventoryError) {
			return `Inventory unavailable (${coverage.inventoryError}). Searching pages and actions only.`;
		}
		if (!coverage.inventoryLoaded && coverage.inventoryLoading) {
			return 'Loading authorized Hosts and Instances. Searching pages and actions while inventory loads.';
		}
		if (!coverage.inventoryLoaded) {
			return 'Authorized Hosts and Instances are not loaded. Searching pages and actions only.';
		}
		return `Searching pages, actions, and loaded inventory (${counts}). Loaded inventory only — records outside the loaded set are not indexed.`;
	});
</script>

<div
	class="shrink-0 border-b border-(--border-subtle) bg-(--shell-surface-muted) px-4 py-2 text-(length:--chv-text-xs) text-(--shell-text-muted)"
	data-testid="search-coverage"
>
	<p class="leading-snug" role="status" aria-live="polite">{statusText}</p>
	<div class="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1">
		<span>Full inventory:</span>
		<button
			type="button"
			class="inline-flex min-h-6 items-center rounded-xs px-1.5 underline underline-offset-2 hover:text-(--shell-text) focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-primary/50"
			onclick={() => onNavigate('/nodes')}
		>
			Hosts
		</button>
		<button
			type="button"
			class="inline-flex min-h-6 items-center rounded-xs px-1.5 underline underline-offset-2 hover:text-(--shell-text) focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-primary/50"
			onclick={() => onNavigate('/vms')}
		>
			Instances
		</button>
	</div>
</div>
