<script lang="ts">
	import type { PageDefinition } from '#lib/shell/app-shell.ts';

	interface Props {
		page: PageDefinition;
		actions?: import('svelte').Snippet;
	}

	let { page, actions }: Props = $props();
</script>

<header class="flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1">
	<div class="grid h-7 w-7 shrink-0 place-items-center rounded-sm border border-(--shell-line) bg-(--shell-surface) text-(--shell-accent)" aria-hidden="true">
		<page.icon size={15}></page.icon>
	</div>
	<div class="flex min-w-0 flex-1 flex-wrap items-baseline gap-x-2 gap-y-0.5">
		<h1 class="m-0 whitespace-nowrap text-(length:--chv-text-2xl) font-semibold leading-tight text-(--shell-text)">{page.title}</h1>
		<span class="sr-only">{page.eyebrow}</span>
		<p class="m-0 min-w-0 flex-1 basis-48 text-(length:--chv-text-xs) leading-snug text-(--shell-text-secondary)" data-testid="page-header-description">{page.description}</p>
	</div>
	{#if actions}
		<div class="flex shrink-0 items-center gap-1.5">
			{@render actions()}
		</div>
	{/if}
</header>
