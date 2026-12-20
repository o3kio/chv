import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';

// architecture-store transitively imports SvelteKit modules; mirror the
// environment mocks used by the other architecture component suites.
vi.mock('$app/env/public', () => ({ PUBLIC_CHV_API_BASE_URL: '' }));
vi.mock('$app/navigation', () => ({
	goto: vi.fn(),
	refreshAll: vi.fn()
}));
vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn(() => 'test-token'),
	clearToken: vi.fn()
}));
vi.mock('#lib/stores/architecture-store.svelte.ts', () => ({
	architectureStore: {
		update: vi.fn()
	},
	StaleVersionError: class StaleVersionError extends Error {}
}));

import ArchitectureMetaPanel from './ArchitectureMetaPanel.svelte';
import {
	architectureStore,
	StaleVersionError
} from '#lib/stores/architecture-store.svelte.ts';
import type { Architecture } from '#lib/bff/architectures.ts';

function arch(id: string, overrides: Partial<Architecture> = {}): Architecture {
	return {
		id,
		name: `slug-${id}`,
		display_name: `Display ${id}`,
		description: `Description ${id}`,
		environment: 'development',
		status: 'draft',
		owner_user_id: null,
		last_validation_status: null,
		last_fleet_check_status: null,
		version_number: 1,
		created_at: '2026-01-01T00:00:00Z',
		updated_at: '2026-01-01T00:00:00Z',
		archived_at: null,
		...overrides
	};
}

const updateMock = vi.mocked(architectureStore.update);

describe('ArchitectureMetaPanel architecture-id isolation', () => {
	afterEach(() => {
		cleanup();
		vi.clearAllMocks();
	});

	it('resets an open metadata form and drafts when the architecture id changes', async () => {
		const onUpdated = vi.fn();
		const onStaleVersion = vi.fn();
		const first = arch('arch-1');
		const { getByRole, getByTestId, queryByTestId, rerender } = render(
			ArchitectureMetaPanel,
			{
				props: { architecture: first, onUpdated, onStaleVersion }
			}
		);

		await fireEvent.click(getByRole('button', { name: /edit metadata/i }));
		const displayName = getByTestId('architecture-meta-edit-form').querySelector(
			'#meta-display-name'
		) as HTMLInputElement;
		const description = getByTestId('architecture-meta-edit-form').querySelector(
			'#meta-description'
		) as HTMLTextAreaElement;
		await fireEvent.input(displayName, { target: { value: 'A unsaved draft' } });
		await fireEvent.input(description, { target: { value: 'A unsaved description' } });

		const second = arch('arch-2', {
			display_name: 'Display B',
			description: 'Description B'
		});
		await rerender({ architecture: second, onUpdated, onStaleVersion });
		await tick();

		expect(queryByTestId('architecture-meta-edit-form')).toBeNull();
		expect(getByTestId('meta-name').textContent).toBe('Display B');
		expect(getByTestId('meta-description').textContent).toBe('Description B');
		expect(updateMock).not.toHaveBeenCalled();

		// Re-opening the editor on B must seed B's metadata, never A's drafts.
		await fireEvent.click(getByRole('button', { name: /edit metadata/i }));
		const nextForm = getByTestId('architecture-meta-edit-form');
		expect(
			(nextForm.querySelector('#meta-display-name') as HTMLInputElement).value
		).toBe('Display B');
		expect(
			(nextForm.querySelector('#meta-description') as HTMLTextAreaElement).value
		).toBe('Description B');
	});

	it('discards a deferred metadata save success from A after switching to B', async () => {
		const onUpdated = vi.fn();
		const onStaleVersion = vi.fn();
		const first = arch('arch-1');
		const { getByRole, getByTestId, queryByTestId, rerender } = render(
			ArchitectureMetaPanel,
			{
				props: { architecture: first, onUpdated, onStaleVersion }
			}
		);

		await fireEvent.click(getByRole('button', { name: /edit metadata/i }));
		const form = getByTestId('architecture-meta-edit-form');
		await fireEvent.input(form.querySelector('#meta-display-name') as HTMLInputElement, {
			target: { value: 'A save pending' }
		});
		let resolveUpdate!: (value: Architecture) => void;
		updateMock.mockReturnValueOnce(
			new Promise<Architecture>((resolve) => {
				resolveUpdate = resolve;
			})
		);
		await fireEvent.click(getByRole('button', { name: /save metadata/i }));
		expect(updateMock).toHaveBeenCalledTimes(1);
		expect(updateMock.mock.calls[0][0]).toBe('arch-1');

		const second = arch('arch-2', {
			display_name: 'Display B',
			description: 'Description B',
			version_number: 4
		});
		await rerender({ architecture: second, onUpdated, onStaleVersion });
		await tick();

		resolveUpdate(
			arch('arch-1', {
				display_name: 'A stale result',
				description: 'A stale description',
				version_number: 2
			})
		);
		await waitFor(() => expect(updateMock).toHaveBeenCalledTimes(1));
		await tick();

		expect(onUpdated).not.toHaveBeenCalled();
		expect(onStaleVersion).not.toHaveBeenCalled();
		expect(queryByTestId('architecture-meta-edit-form')).toBeNull();
		expect(getByTestId('meta-name').textContent).toBe('Display B');
		expect(getByTestId('meta-description').textContent).toBe('Description B');
		expect(getByTestId('meta-version').textContent).toBe('4');

		// B remains editable and seeds its own drafts.
		await fireEvent.click(getByRole('button', { name: /edit metadata/i }));
		expect(
			(getByTestId('architecture-meta-edit-form').querySelector(
				'#meta-display-name'
			) as HTMLInputElement).value
		).toBe('Display B');
	});

	it('discards a deferred StaleVersionError from A after switching to B', async () => {
		const onUpdated = vi.fn();
		const onStaleVersion = vi.fn();
		const first = arch('arch-1');
		const { getByRole, getByTestId, queryByTestId, rerender } = render(
			ArchitectureMetaPanel,
			{
				props: { architecture: first, onUpdated, onStaleVersion }
			}
		);

		await fireEvent.click(getByRole('button', { name: /edit metadata/i }));
		await fireEvent.input(
			getByTestId('architecture-meta-edit-form').querySelector(
				'#meta-display-name'
			) as HTMLInputElement,
			{ target: { value: 'A stale save' } }
		);
		let rejectUpdate!: (error: unknown) => void;
		updateMock.mockReturnValueOnce(
			new Promise<Architecture>((_resolve, reject) => {
				rejectUpdate = reject;
			})
		);
		await fireEvent.click(getByRole('button', { name: /save metadata/i }));

		const second = arch('arch-2', {
			display_name: 'Display B',
			description: 'Description B',
			version_number: 4
		});
		await rerender({ architecture: second, onUpdated, onStaleVersion });
		await tick();

		rejectUpdate(new StaleVersionError('arch-1', 2, 'stale A'));
		await tick();

		expect(onUpdated).not.toHaveBeenCalled();
		expect(onStaleVersion).not.toHaveBeenCalled();
		expect(queryByTestId('architecture-meta-edit-form')).toBeNull();
		expect(getByTestId('meta-name').textContent).toBe('Display B');
		expect(getByTestId('meta-version').textContent).toBe('4');
	});

	it('keeps same-id version refresh behavior: exits edit mode but preserves drafts', async () => {
		const onUpdated = vi.fn();
		const onStaleVersion = vi.fn();
		let current = arch('arch-1');
		const { getByRole, getByTestId, queryByTestId, rerender } = render(
			ArchitectureMetaPanel,
			{
				props: { architecture: current, onUpdated, onStaleVersion }
			}
		);

		await fireEvent.click(getByRole('button', { name: /edit metadata/i }));
		await fireEvent.input(
			getByTestId('architecture-meta-edit-form').querySelector(
				'#meta-display-name'
			) as HTMLInputElement,
			{ target: { value: 'Same-id draft' } }
		);

		current = arch('arch-1', {
			display_name: 'Server refreshed',
			version_number: 2
		});
		await rerender({ architecture: current, onUpdated, onStaleVersion });
		await tick();

		expect(queryByTestId('architecture-meta-edit-form')).toBeNull();
		expect(getByTestId('meta-name').textContent).toBe('Server refreshed');

		await fireEvent.click(getByRole('button', { name: /edit metadata/i }));
		expect(
			(getByTestId('architecture-meta-edit-form').querySelector(
				'#meta-display-name'
			) as HTMLInputElement).value
		).toBe('Same-id draft');
	});
});
