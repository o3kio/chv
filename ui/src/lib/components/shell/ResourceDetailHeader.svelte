<script lang="ts">
	import type { Snippet } from 'svelte';
	import StatusBadge from './StatusBadge.svelte';
	import type { StatusDomain } from '#lib/webui/status-visual.ts';
	import type { ShellTone } from '#lib/shell/app-shell.ts';
	import { ChevronRight } from 'lucide-svelte';

	interface Props {
		title: string;
		titleContent?: Snippet;
		eyebrow?: string;
		tone?: ShellTone;
		statusLabel?: string;
		statusDomain?: StatusDomain;
		statusValue?: string | null;
		statusSource?: string;
		description?: string;
		parentHref?: string;
		parentLabel?: string;
		actions?: import('svelte').Snippet;
	}

	let { title, titleContent, eyebrow, tone = 'unknown', statusLabel, statusDomain, statusValue, statusSource, description, parentHref, parentLabel, actions }: Props = $props();
</script>

<header class="flex justify-between items-start py-2 px-0 border-b border-(--shell-line) mb-3 gap-4 max-[768px]:flex-col max-[768px]:gap-2">
	<div class="flex flex-col gap-0.5 flex-1">
		{#if parentHref && parentLabel}
			<nav class="flex items-center gap-1 text-(length:--chv-text-xs) text-(--shell-text-muted)">
				<a href={parentHref} class="resource-detail-parent text-inherit no-underline hover:text-(--shell-text)">{parentLabel}</a>
				<ChevronRight size={12} class="opacity-50" />
			</nav>
		{/if}
		
			<div class="flex flex-wrap items-baseline gap-2">
			<div class="flex flex-col">
				{#if eyebrow}<span class="text-(length:--chv-text-xs) font-medium text-(--shell-text-muted)">{eyebrow}</span>{/if}
				{#if titleContent}
					{@render titleContent()}
				{:else}
					<h1 class="text-(length:--chv-text-2xl) font-semibold text-(--shell-text) m-0 leading-tight">{title}</h1>
				{/if}
			</div>
			
			<div>
				<StatusBadge
					label={statusLabel || 'unknown'}
					{tone}
					domain={statusDomain}
					value={statusValue}
					source={statusSource}
					domainLabelOverride={statusDomain ? statusLabel : undefined}
				/>
			</div>
		</div>

		{#if description}
			<p class="text-(length:--chv-text-sm) text-(--shell-text-muted) mt-1 mb-0 max-w-[600px]">{description}</p>
		{/if}
	</div>

	{#if actions}
		<div class="flex gap-2 pt-1">
			{@render actions()}
		</div>
	{/if}
</header>

<style>
	@media (pointer: coarse) {
		.resource-detail-parent {
			display: inline-flex;
			align-items: center;
			min-width: var(--control-height-comfortable);
			min-height: var(--control-height-comfortable);
		}
	}
</style>
