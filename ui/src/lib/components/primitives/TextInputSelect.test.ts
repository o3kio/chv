import { cleanup, render } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import TextInput from './TextInput.svelte';
import Select from './Select.svelte';

function classTokens(element: Element): string[] {
	return (element.getAttribute('class') ?? '').split(/\s+/).filter(Boolean);
}

describe('TextInput and Select state classes', () => {
	afterEach(() => {
		cleanup();
	});

	it('renders disabled TextInput with only disabled surface/text utilities', () => {
		const { container } = render(TextInput, { props: { disabled: true, value: 'locked' } });
		const input = container.querySelector('input');
		expect(input).toBeTruthy();
		const tokens = classTokens(input!);

		expect(tokens).toContain('bg-(--content-disabled-bg)');
		expect(tokens).toContain('text-(--content-disabled-text)');
		expect(tokens).not.toContain('bg-(--content-surface)');
		expect(tokens).not.toContain('text-(--content-text)');
	});

	it('renders disabled Select with only disabled surface/text utilities', () => {
		const { container } = render(Select, {
			props: {
				disabled: true,
				value: 'internal',
				options: [{ value: 'internal', label: 'Internal' }]
			}
		});
		const select = container.querySelector('select');
		expect(select).toBeTruthy();
		const tokens = classTokens(select!);

		expect(tokens).toContain('bg-(--content-disabled-bg)');
		expect(tokens).toContain('text-(--content-disabled-text)');
		expect(tokens).not.toContain('bg-(--content-surface)');
		expect(tokens).not.toContain('text-(--content-text)');
	});

	it('keeps enabled surface/text utilities when not disabled', () => {
		const { container } = render(TextInput, { props: { value: 'ready' } });
		const input = container.querySelector('input')!;
		const tokens = classTokens(input);

		expect(tokens).toContain('bg-(--content-surface)');
		expect(tokens).toContain('text-(--content-text)');
		expect(tokens).not.toContain('bg-(--content-disabled-bg)');
		expect(tokens).not.toContain('text-(--content-disabled-text)');
	});
});
