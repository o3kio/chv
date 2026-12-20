import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { createRawSnippet } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import CopyableId from './CopyableId.svelte';
import ExpertDisclosure from './ExpertDisclosure.svelte';
import PropertyGrid from './PropertyGrid.svelte';

function stubClipboard() {
	const writeText = vi.fn().mockResolvedValue(undefined);
	Object.defineProperty(navigator, 'clipboard', {
		value: { writeText },
		configurable: true
	});
	return writeText;
}

describe('CopyableId', () => {
	beforeEach(() => {
		stubClipboard();
	});

	afterEach(() => {
		cleanup();
		vi.restoreAllMocks();
	});

	it('copies the supplied ID and announces the result', async () => {
		const writeText = stubClipboard();
		render(CopyableId, { props: { value: 'vol-42', label: 'Volume ID' } });

		expect(screen.getByText('vol-42')).toBeTruthy();
		await fireEvent.click(screen.getByRole('button', { name: 'Copy Volume ID vol-42' }));
		expect(writeText).toHaveBeenCalledWith('vol-42');
		await waitFor(() => expect(screen.getByRole('status').textContent).toContain('Copied'));
	});

	it('disables copying and labels the missing value honestly', () => {
		render(CopyableId, { props: { value: '', label: 'Volume ID' } });
		expect(screen.getByText('Not available')).toBeTruthy();
		const button = screen.getByRole('button', { name: 'Volume ID not available' }) as HTMLButtonElement;
		expect(button.disabled).toBe(true);
	});
});

describe('ExpertDisclosure', () => {
	afterEach(() => cleanup());

	it('renders a native collapsed details disclosure with title and description', () => {
		const children = createRawSnippet(() => ({
			render: () => '<p>Expert placement fields</p>'
		}));
		render(ExpertDisclosure, {
			props: {
				title: 'Technical details',
				description: 'Only supplied fields are shown.',
				children
			}
		});

		const disclosure = screen.getByTestId('expert-disclosure');
		expect(disclosure.tagName).toBe('DETAILS');
		expect((disclosure as HTMLDetailsElement).open).toBe(false);
		expect(screen.getByText('Technical details')).toBeTruthy();
		expect(screen.getByText('Only supplied fields are shown.')).toBeTruthy();
		expect(screen.getByText('Expert placement fields')).toBeTruthy();
	});
});

describe('PropertyGrid', () => {
	beforeEach(() => {
		stubClipboard();
	});

	afterEach(() => {
		cleanup();
		vi.restoreAllMocks();
	});

	it('renders real relationship links and copy controls alongside properties', async () => {
		const writeText = stubClipboard();
		render(PropertyGrid, {
			props: {
				properties: [
					{ label: 'Host', value: 'node-1', href: '/nodes/node-1', copyLabel: 'Host ID' },
					{ label: 'Health', value: 'Not observed', subtext: 'No health signal was supplied.' }
				]
			}
		});

		const hostLink = screen.getByRole('link', { name: 'node-1' });
		expect(hostLink.getAttribute('href')).toBe('/nodes/node-1');
		expect(screen.getByText('Not observed')).toBeTruthy();
		expect(screen.getByText('No health signal was supplied.')).toBeTruthy();
		await fireEvent.click(screen.getByRole('button', { name: 'Copy Host ID node-1' }));
		expect(writeText).toHaveBeenCalledWith('node-1');
	});
});
