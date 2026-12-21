<script lang="ts">
	import type { HTMLButtonAttributes } from 'svelte/elements';
	import { Loader2 } from 'lucide-svelte';

	interface Props extends HTMLButtonAttributes {
		variant?: 'primary' | 'secondary' | 'ghost' | 'danger';
		size?: 'sm' | 'md' | 'lg';
		loading?: boolean;
		disabled?: boolean;
		ariaLabel?: string;
		title?: string;
	}

	let {
		variant = 'primary',
		size = 'md',
		loading = false,
		disabled = false,
		ariaLabel,
		title,
		children,
		...rest
	}: Props = $props();

	const isDisabled = $derived(disabled || loading);

	const variantClasses = {
		primary:
			'bg-(--action-primary-bg) text-(--action-primary-text) border border-transparent hover:bg-(--action-primary-bg-hover) active:bg-(--action-primary-bg-active)',
		secondary:
			'bg-(--action-secondary-bg) text-(--action-secondary-text) border border-(--action-secondary-border) hover:bg-(--action-secondary-bg-hover) hover:border-(--action-secondary-border-hover)',
		ghost:
			'bg-transparent border border-transparent text-(--action-ghost-text) hover:bg-(--action-ghost-bg-hover) hover:text-(--action-ghost-text-hover)',
		danger:
			'bg-(--action-danger-bg) text-(--action-danger-text) border border-transparent hover:bg-(--action-danger-bg-hover) active:bg-(--action-danger-bg-active)'
	};

	const sizeClasses = {
		sm: 'h-7 px-2 text-xs',
		md: 'h-8 px-3 text-xs',
		lg: 'h-10 px-4 text-sm'
	};

	let buttonRef = $state<HTMLButtonElement | null>(null);
	let isIconOnly = $state(false);

	$effect(() => {
		if (buttonRef && !children) {
			isIconOnly = true;
		}
	});

	const iconOnlyClasses = $derived(
		isIconOnly
			? size === 'sm'
				? 'w-7 h-7 p-0'
				: size === 'lg'
					? 'w-10 h-10 p-0'
					: 'w-8 h-8 p-0'
			: ''
	);
</script>

<button
	bind:this={buttonRef}
	type="button"
	class="btn inline-flex items-center justify-center gap-1.5 rounded-xs font-medium cursor-pointer transition-colors duration-150 ease-in-out focus-visible:outline-2 focus-visible:outline-(--content-focus) focus-visible:outline-offset-2 disabled:bg-(--content-disabled-bg) disabled:text-(--content-disabled-text) disabled:border-(--content-border) disabled:cursor-not-allowed {variantClasses[variant]} {sizeClasses[size]} {iconOnlyClasses}"
	disabled={isDisabled}
	data-size={size}
	data-icon-only={isIconOnly ? 'true' : undefined}
	aria-disabled={isDisabled}
	aria-busy={loading}
	aria-label={ariaLabel}
	{title}
	{...rest}
>
	{#if loading}
		<Loader2 size={size === 'lg' ? 20 : 16} aria-hidden="true" class="animate-spin" />
	{/if}
	{@render children?.()}
</button>

<style>
	@keyframes spin {
		from {
			transform: rotate(0deg);
		}
		to {
			transform: rotate(360deg);
		}
	}

	@media (prefers-contrast: high) {
		.btn {
			border: 1px solid currentColor;
		}

		.btn:focus-visible {
			outline: 3px solid currentColor;
			outline-offset: 2px;
		}
	}

	@media (pointer: coarse) {
		.btn { min-height: 2.5rem; }
		.btn[data-icon-only='true'] { min-width: 2.5rem; }
	}

	@media (prefers-reduced-motion: reduce) {
		.btn {
			transition: none;
		}

		.btn:hover:not(:disabled) {
			transform: none;
		}
	}
</style>
