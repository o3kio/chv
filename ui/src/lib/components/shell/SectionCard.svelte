<script lang="ts">
	interface Props {
		title: string;
		icon?: any;
		children: import('svelte').Snippet;
		actions?: import('svelte').Snippet;
		badgeLabel?: string;
		badgeTone?: 'healthy' | 'warning' | 'degraded' | 'failed' | 'neutral';
		collapsed?: boolean;
	}

	let { title, icon: Icon, children, actions, badgeLabel, badgeTone = 'neutral', collapsed = false }: Props = $props();

	const badgeToneClasses: Record<string, string> = {
		healthy: 'bg-(--status-healthy-bg) text-(--status-healthy-text) border border-(--status-healthy-border)',
		warning: 'bg-(--status-warning-bg) text-(--status-warning-text) border border-(--status-warning-border)',
		degraded: 'bg-(--status-degraded-bg) text-(--status-degraded-text) border border-(--status-degraded-border)',
		failed: 'bg-(--status-failed-bg) text-(--status-failed-text) border border-(--status-failed-border)',
		neutral: 'bg-(--status-unknown-bg) text-(--status-unknown-text) border border-(--status-unknown-border)'
	};
</script>

<section class="bg-(--shell-surface) border border-(--shell-line) rounded-[0.35rem] flex flex-col overflow-hidden">
	<header class="flex justify-between items-center px-3 py-[0.65rem] border-b border-(--shell-line) bg-(--shell-surface-muted)">
		<div class="flex items-center gap-2">
			{#if Icon}<Icon size={14} class="text-(--shell-text-muted)" />{/if}
			<h3 class="text-(length:--chv-text-xs) font-bold uppercase tracking-wider text-(--shell-text-muted) m-0">{title}</h3>
			{#if badgeLabel}
				<span class="text-[10px] font-bold px-[0.4rem] py-[0.1rem] rounded-full {badgeToneClasses[badgeTone]}">{badgeLabel}</span>
			{/if}
		</div>
		{#if actions}
			<div class="flex gap-2">
				{@render actions()}
			</div>
		{/if}
	</header>
	{#if !collapsed}
		<div class="p-3 text-(length:--chv-text-sm)">
			{@render children()}
		</div>
	{/if}
</section>
