<script lang="ts">
	import type { Snippet } from 'svelte';
	import FocusTrap from '../shared/FocusTrap.svelte';

	interface Props {
		open: boolean;
		title?: string;
		width?: 'default' | 'wide';
		closeOnBackdrop?: boolean;
		closeOnEscape?: boolean;
		/** Blocks Escape, backdrop, and close-button dismissal while an operation is in flight. */
		closeDisabled?: boolean;
		/** Return false to intercept dismissal (Escape, backdrop, or close button). */
		beforeClose?: () => boolean;
		onClose?: () => void;
		description?: string;
		ariaLabel?: string;
		initialFocus?: string;
		header?: Snippet<[{ titleId: string }]>;
		children?: Snippet;
		footer?: Snippet;
	}

	let {
		open = $bindable(false),
		title,
		width = 'default',
		closeOnBackdrop = true,
		closeOnEscape = true,
		closeDisabled = false,
		beforeClose,
		onClose,
		description,
		ariaLabel,
		initialFocus,
		header,
		children,
		footer
	}: Props = $props();

	const widthClasses: Record<string, string> = {
		default: 'w-full max-w-[480px]',
		wide: 'w-full max-w-[640px]'
	};

	const modalId = $props.id();
	const titleId = `${modalId}-title`;
	let descId = $derived(description ? `${modalId}-description` : undefined);
	let fallbackLabel = $derived(ariaLabel ?? title ?? 'Dialog');

	function handleClose() {
		if (!open || closeDisabled) return;
		if (beforeClose && beforeClose() === false) return;
		open = false;
		onClose?.();
	}

	function handleBackdropClick() {
		if (closeOnBackdrop) handleClose();
	}
</script>

{#if open}
	<FocusTrap
		active={open}
		onEscape={closeOnEscape && !closeDisabled ? handleClose : undefined}
		{initialFocus}
	>
		<div class="fixed inset-0 z-50 flex items-center justify-center p-4">
			<!-- svelte-ignore a11y_click_events_have_key_events a11y_no_static_element_interactions -->
			<div
				class="absolute inset-0 bg-black/50 transition-opacity duration-200 ease-out"
				aria-hidden="true"
				onclick={handleBackdropClick}
			></div>
			<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
			<div
				role="dialog"
				aria-modal="true"
				aria-labelledby={header || title ? titleId : undefined}
				aria-label={header || title ? undefined : fallbackLabel}
				aria-describedby={descId}
				tabindex="-1"
				class="relative flex max-h-[calc(100dvh-2rem)] {widthClasses[width]} flex-col overflow-hidden rounded-lg bg-(--content-surface) shadow-[0_4px_16px_rgba(0,0,0,0.15)] transition-all duration-200 ease-out"
			>
				<div class="flex min-h-14 shrink-0 items-center justify-between gap-3 border-b border-line px-6 py-2 max-[480px]:px-4">
					{#if header}
						<div class="min-w-0 flex-1">
							{@render header({ titleId })}
						</div>
					{:else if title}
						<div class="min-w-0 flex-1">
							<h2 id={titleId} class="text-base font-semibold text-ink">{title}</h2>
							{#if description}
								<p id={descId} class="text-sm text-muted mt-0.5">{description}</p>
							{/if}
						</div>
					{:else}
						<div class="min-w-0 flex-1"></div>
					{/if}
					<button
						onclick={handleClose}
						disabled={closeDisabled}
						class="flex h-10 w-10 shrink-0 items-center justify-center rounded-sm text-muted transition-colors hover:bg-(--content-hover) hover:text-ink focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-(--content-focus) focus-visible:ring-offset-2 disabled:cursor-not-allowed disabled:opacity-50"
						aria-label="Close modal"
						type="button"
					>
						<svg xmlns="http://www.w3.org/2000/svg" width={20} height={20} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
							<path d="M18 6 6 18" />
							<path d="m6 6 12 12" />
						</svg>
					</button>
				</div>
				{#if children}
					<div class="min-h-0 flex-1 overflow-y-auto p-6 max-[480px]:p-4">
						{@render children()}
					</div>
				{/if}
				{#if footer}
					<div class="flex shrink-0 flex-wrap justify-end gap-2 border-t border-line px-6 py-4 max-[480px]:px-4">
						{@render footer()}
					</div>
				{/if}
			</div>
		</div>
	</FocusTrap>
{/if}
