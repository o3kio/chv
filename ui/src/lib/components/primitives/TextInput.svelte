<script lang="ts">
	import type { HTMLInputAttributes } from 'svelte/elements';
	import { getFormFieldA11y } from '#lib/components/shared/formFieldContext.ts';

	interface Props extends HTMLInputAttributes {
		value?: string | number;
		error?: string;
		density?: 'compact' | 'comfortable';
	}

	let {
		value = $bindable(''),
		error,
		density = 'comfortable',
		type = 'text',
		placeholder,
		disabled,
		id,
		class: className = '',
		'aria-describedby': ariaDescribedBy,
		'aria-invalid': ariaInvalid,
		...rest
	}: Props = $props();

	// A FormField ancestor supplies the helper/error id. Explicit props win,
	// so a control outside a FormField keeps full manual control.
	const fieldA11y = getFormFieldA11y();

	let inputRef = $state<HTMLInputElement | null>(null);
	let isFocused = $state(false);

	export function focus() {
		inputRef?.focus();
	}

	// Foreground/background live in the state branches below so disabled controls
	// never emit enabled surface/text utilities with the same specificity.
	const baseClasses = $derived(
		density === 'compact'
			? 'h-8 w-full rounded-sm border px-2 py-1 text-[13px] font-sans transition-colors duration-150'
			: 'h-9 w-full rounded-sm border px-3 py-2 text-sm font-sans transition-colors duration-150'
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

<input
	bind:this={inputRef}
	bind:value
	{type}
	{placeholder}
	{disabled}
	{id}
	aria-describedby={ariaDescribedBy ?? fieldA11y?.describedBy}
	aria-invalid={ariaInvalid ?? (fieldA11y?.invalid ? 'true' : undefined)}
	class="{baseClasses} {stateClasses()} {className}"
	data-density={density}
	onfocus={() => (isFocused = true)}
	onblur={() => (isFocused = false)}
	{...rest}
/>

<style>
	@media (pointer: coarse) { input { min-height: 2.5rem; } }
</style>
