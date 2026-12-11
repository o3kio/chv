import { getContext, setContext } from 'svelte';

/**
 * Accessibility wiring `FormField` exposes to the control rendered inside it.
 * `describedBy` is the helper or error element id (the error wins, matching
 * which of the two `FormField` actually renders), and `invalid` mirrors the
 * rendered error state.
 */
export interface FormFieldA11y {
	readonly describedBy: string | undefined;
	readonly invalid: boolean;
}

const FORM_FIELD_A11Y = Symbol('chv-form-field-a11y');

export function setFormFieldA11y(a11y: FormFieldA11y): void {
	setContext(FORM_FIELD_A11Y, a11y);
}

export function getFormFieldA11y(): FormFieldA11y | undefined {
	return getContext<FormFieldA11y | undefined>(FORM_FIELD_A11Y);
}
