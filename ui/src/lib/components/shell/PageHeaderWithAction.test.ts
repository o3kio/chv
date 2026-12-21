import { cleanup, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import { getPageDefinition } from '#lib/shell/app-shell.ts';
import PageHeaderWithAction from './PageHeaderWithAction.svelte';

describe('PageHeaderWithAction', () => {
	afterEach(() => cleanup());

	it('keeps the full page description readable without truncation or a native title tooltip', () => {
		const page = getPageDefinition('/vms');
		render(PageHeaderWithAction, { props: { page } });
		const description = screen.getByTestId('page-header-description');
		expect(description.textContent).toBe(page.description);
		expect(description.hasAttribute('title')).toBe(false);
		expect(description.className).not.toContain('truncate');
		expect(description.className).toContain('text-(length:--chv-text-xs)');
	});
});
