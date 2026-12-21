<script lang="ts">
	import { Ban, Check, CircleQuestionMark, Clock, Loader2, Pause, Play, Square, TriangleAlert } from 'lucide-svelte';
	import type { StatusDomain, StatusIconName, StatusTone } from '#lib/webui/status-visual.ts';
	import { resolveStatusVisual } from '#lib/webui/status-visual.ts';

	interface Props {
		domain: StatusDomain;
		value: string | null | undefined;
		source?: string;
		showText?: boolean;
		labelOverride?: string;
		class?: string;
	}

	let { domain, value, source = 'observed', showText = true, labelOverride, class: className = '' }: Props = $props();
	const icons: Record<StatusIconName, typeof Play> = {
		play: Play, square: Square, pause: Pause, alert: TriangleAlert, help: CircleQuestionMark,
		pending: Clock, progress: Loader2, complete: Check, cancelled: Ban
	};
	const visual = $derived(resolveStatusVisual(domain, value, source));
	const label = $derived(labelOverride?.trim() ? labelOverride : visual.label);
	const Icon = $derived(icons[visual.icon]);
	const toneClass: Record<StatusTone, string> = {
		healthy: 'status-healthy', warning: 'status-warning', degraded: 'status-degraded',
		failed: 'status-failed', unknown: 'status-unknown'
	};
</script>

<span
	class="domain-status {toneClass[visual.tone]} {className}"
	role="img"
	aria-label="{domain === 'power' ? 'Power state' : domain === 'health' ? 'Health' : 'Task status'}: {label}"
	data-domain={domain}
	data-status-icon={visual.icon}
	data-status-value={visual.value.toLowerCase()}
>
	<Icon
		size={showText ? 13 : 14}
		strokeWidth={visual.icon === 'play' ? 0 : 2}
		fill={visual.icon === 'play' ? 'currentColor' : 'none'}
		class="domain-status__icon {visual.icon === 'progress' ? 'animate-spin' : ''}"
		aria-hidden="true"
	/>
	{#if showText}<span class="domain-status__label" data-tone={visual.tone}>{label}</span>{/if}
</span>

<style>
	.domain-status {
		display: inline-flex;
		min-width: 0;
		align-items: center;
		gap: 0.35rem;
		white-space: nowrap;
		font-size: var(--chv-text-sm);
		font-weight: 500;
		line-height: 1.2;
	}
	.domain-status__icon { flex: none; }
	.domain-status__label { min-width: 0; }
	.status-healthy { color: var(--status-healthy-text); }
	.status-warning { color: var(--status-warning-text); }
	.status-degraded { color: var(--status-degraded-text); }
	.status-failed { color: var(--status-failed-text); }
	.status-unknown { color: var(--status-unknown-text); }
	:global(.shell-sidebar) .status-healthy,
	:global(.navigation-drawer) .status-healthy { color: var(--sidebar-success-text); }
	:global(.shell-sidebar) .status-warning,
	:global(.navigation-drawer) .status-warning { color: var(--sidebar-warning-text); }
	:global(.shell-sidebar) .status-degraded,
	:global(.navigation-drawer) .status-degraded { color: var(--sidebar-info-text); }
	:global(.shell-sidebar) .status-failed,
	:global(.navigation-drawer) .status-failed { color: var(--sidebar-danger-text); }
	:global(.shell-sidebar) .status-unknown,
	:global(.navigation-drawer) .status-unknown { color: var(--sidebar-text-muted); }
	@media (prefers-reduced-motion: reduce) {
		.domain-status__icon.animate-spin { animation: none; }
	}
</style>
