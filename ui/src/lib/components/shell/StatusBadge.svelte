<script lang="ts">
	import type { ShellTone } from '#lib/shell/app-shell.ts';
	import DomainStatusBadge from '#lib/components/shared/DomainStatusBadge.svelte';
	import type { StatusDomain } from '#lib/webui/status-visual.ts';

	interface Props {
		label: string;
		tone: ShellTone;
		domain?: StatusDomain;
		value?: string | null;
		source?: string;
		domainLabelOverride?: string;
	}

	let { label, tone, domain, value, source, domainLabelOverride }: Props = $props();

	const toneClasses: Record<string, string> = {
		healthy: 'bg-(--status-healthy-bg) border-(--status-healthy-border) text-(--status-healthy-text)',
		warning: 'bg-(--status-warning-bg) border-(--status-warning-border) text-(--status-warning-text)',
		degraded: 'bg-(--status-degraded-bg) border-(--status-degraded-border) text-(--status-degraded-text)',
		failed: 'bg-(--status-failed-bg) border-(--status-failed-border) text-(--status-failed-text)',
		unknown: 'bg-(--status-unknown-bg) border-(--status-unknown-border) text-(--status-unknown-text)'
	};
</script>

{#if domain}
	<!-- Preserve explicit null (for example an unobserved power state) so the
	     domain visual is not derived from the display label. -->
	<DomainStatusBadge {domain} value={value === undefined ? label : value} {source} labelOverride={domainLabelOverride} />
{:else}
	<span data-tone={tone} class="inline-flex items-center border rounded-sm px-1.5 py-0.5 text-(length:--chv-text-xs) font-medium normal-case whitespace-nowrap {toneClasses[tone]}">{label}</span>
{/if}
