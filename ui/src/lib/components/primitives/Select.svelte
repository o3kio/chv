<script lang="ts">
	import type { HTMLSelectAttributes } from 'svelte/elements';
	import { getFormFieldA11y } from '#lib/components/shared/formFieldContext.ts';

	interface SelectOption {
		value: string;
		label: string;
		disabled?: boolean;
		title?: string;
	}

	interface Props extends HTMLSelectAttributes {
		value?: string;
		options: SelectOption[];
		placeholder?: string;
		error?: string;
		density?: 'compact' | 'comfortable';
	}

	let {
		value = $bindable(''),
		options,
		placeholder,
		error,
		density = 'comfortable',
		disabled,
		id,
		class: className = '',
		'aria-describedby': ariaDescribedBy,
		'aria-invalid': ariaInvalid,
		...rest
	}: Props = $props();

	const fieldA11y = getFormFieldA11y();

	let selectRef = $state<HTMLSelectElement | null>(null);
	let isFocused = $state(false);

	export function focus() {
		selectRef?.focus();
	}

	// Foreground/background live in the state branches below so disabled controls
	// never emit enabled surface/text utilities with the same specificity.
	const baseClasses = $derived(
		density === 'compact'
			? 'h-8 w-full appearance-none rounded-sm border px-2 py-1 pr-8 text-[13px] font-sans transition-colors duration-150'
			: 'h-9 w-full appearance-none rounded-sm border px-3 py-2 pr-10 text-sm font-sans transition-colors duration-150'
	);

	const stateClasses = $derived(() => {
		if (disabled) {
			return 'border-(--content-border) bg-(--content-disabled-bg) text-(--content-disabled-text) cursor-not-allowed';
		}
		if (error) {
			return 'border-danger bg-(--content-surface) text-(--content-text) focus:border-danger focus:outline-hidden focus:ring-2 focus:ring-danger/20';
		}
		if (isFocused) {
			return 'border-(--content-focus) bg-(--content-surface) text-(--content-text) focus:outline-hidden focus:ring-2 focus:ring-(--content-focus) focus:ring-offset-1';
		}
		return 'border-(--content-control-border) bg-(--content-surface) text-(--content-text) hover:border-(--content-control-border-hover) focus:border-(--content-focus) focus:outline-hidden focus:ring-2 focus:ring-(--content-focus) focus:ring-offset-1';
	});
</script>

<div class="relative">
	<select
		bind:this={selectRef}
		bind:value
		{disabled}
		{id}
		aria-describedby={ariaDescribedBy ?? fieldA11y?.describedBy}
		aria-invalid={ariaInvalid ?? (fieldA11y?.invalid ? 'true' : undefined)}
		class="{baseClasses} {stateClasses()} {className}"
		data-density={density}
		onfocus={() => (isFocused = true)}
		onblur={() => (isFocused = false)}
		{...rest}
	>
		{#if placeholder}
			<option value="" disabled selected>{placeholder}</option>
		{/if}
		{#each options as option}
			<option value={option.value} disabled={option.disabled} title={option.title}>
				{option.label}
			</option>
		{/each}
	</select>

	<!-- Chevron Icon -->
	<div
		class="pointer-events-none absolute right-3 top-1/2 -translate-y-1/2 text-(--content-muted)"
		aria-hidden="true"
	>
		<svg
			xmlns="http://www.w3.org/2000/svg"
			width="16"
			height="16"
			viewBox="0 0 24 24"
			fill="none"
			stroke="currentColor"
			stroke-width="2"
			stroke-linecap="round"
			stroke-linejoin="round"
		>
			<path d="m6 9 6 6 6-6" />
		</svg>
	</div>
</div>

<style>
	@media (pointer: coarse) { select { min-height: 2.5rem; } }
</style>
