<script lang="ts">
	interface Props {
		variant?: 'default' | 'success' | 'warning' | 'danger' | 'info';
		dot?: boolean;
		animate?: boolean;
	}

	let {
		variant = 'default',
		dot = false,
		animate = false,
		children
	}: Props & { children?: import('svelte').Snippet } = $props();

	const variantClasses = {
		default: 'bg-(--status-unknown-bg) text-(--status-unknown-text) border-(--status-unknown-border)',
		success: 'bg-(--status-healthy-bg) text-(--status-healthy-text) border-(--status-healthy-border)',
		warning: 'bg-(--status-warning-bg) text-(--status-warning-text) border-(--status-warning-border)',
		danger: 'bg-(--status-failed-bg) text-(--status-failed-text) border-(--status-failed-border)',
		info: 'bg-(--status-degraded-bg) text-(--status-degraded-text) border-(--status-degraded-border)'
	};

	const dotClasses = {
		default: 'bg-(--chv-color-neutral-400)',
		success: 'bg-success shadow-(--shadow-glow-success)',
		warning: 'bg-warning',
		danger: 'bg-danger',
		info: 'bg-(--color-info)'
	};
</script>

<span
	class="inline-flex items-center gap-1 px-2.5 py-0.5 text-xs font-semibold uppercase tracking-wide rounded-full border {variantClasses[variant]}"
	role="status"
>
	{#if dot}
		<span class="w-1.5 h-1.5 rounded-full {dotClasses[variant]} {animate ? 'animate-pulse' : ''}" aria-hidden="true"
		></span>
	{/if}
	{@render children?.()}
</span>
