<script lang="ts">
	interface Props { label: string; }
	let { label }: Props = $props();
	const normalized = $derived(label.toLowerCase());
	const tone = $derived.by(() => {
		switch (normalized) {
			case 'ready': case 'running': case 'active': case 'succeeded': case 'applied': return 'state-badge--healthy';
			case 'degraded': case 'warning': case 'starting': case 'stopping': case 'importing': case 'provisioning': case 'applying': case 'prepared': return 'state-badge--warning';
			case 'drifted': case 'drift_detected': return 'state-badge--warning';
			case 'error': case 'failed': case 'invalid': case 'missing_prerequisites': return 'state-badge--failed';
			default: return 'state-badge--neutral';
		}
	});
	const transitioning = $derived(['starting', 'stopping', 'importing', 'provisioning'].includes(normalized));
</script>

<span class="state-badge inline-flex items-center gap-1.5 border px-1.5 py-0.5 rounded-xs text-(length:--chv-text-xs) font-medium {tone}">
	<span class="status-dot w-1.5 h-1.5 rounded-full {transitioning ? 'animate-pulse' : ''}" style="background-color: currentColor" aria-hidden="true"></span>
	{label.replaceAll('_', ' ')}
</span>

<style>
	.state-badge { transition: color 120ms ease, border-color 120ms ease, background-color 120ms ease; }
	.state-badge--healthy { background-color: var(--status-healthy-bg); color: var(--status-healthy-text); border-color: var(--status-healthy-border); }
	.state-badge--warning { background-color: var(--status-warning-bg); color: var(--status-warning-text); border-color: var(--status-warning-border); }
	.state-badge--failed { background-color: var(--status-failed-bg); color: var(--status-failed-text); border-color: var(--status-failed-border); }
	.state-badge--neutral { background-color: var(--status-unknown-bg); color: var(--status-unknown-text); border-color: var(--status-unknown-border); }
	@media (prefers-reduced-motion: reduce) { .state-badge, .status-dot { transition: none; animation: none; } }
</style>
