import { render, cleanup } from '@testing-library/svelte';
import { describe, expect, it, afterEach, vi } from 'vitest';
import DeleteInstanceDialog from './DeleteInstanceDialog.svelte';

describe('DeleteInstanceDialog.svelte', () => {
	afterEach(() => {
		cleanup();
	});

	it('labels each dialog from its own rendered heading with unique IDs', () => {
		const props = {
			open: true,
			instanceId: 'vm-1',
			onConfirm: vi.fn(),
			onCancel: vi.fn()
		};
		render(DeleteInstanceDialog, { props: { ...props, instanceName: 'alpha' } });
		render(DeleteInstanceDialog, { props: { ...props, instanceName: 'beta' } });

		// The topmost FocusTrap marks lower dialogs inert, so inspect DOM
		// directly rather than the accessible tree to compare both IDs.
		const dialogs = Array.from(document.querySelectorAll<HTMLElement>('[role="dialog"]'));
		expect(dialogs).toHaveLength(2);
		const labelIds = dialogs.map((dialog) => dialog.getAttribute('aria-labelledby'));
		expect(labelIds.every(Boolean)).toBe(true);
		expect(new Set(labelIds).size).toBe(2);
		expect(labelIds).not.toContain('modal-title');
		expect(document.getElementById(labelIds[0]!)?.textContent).toContain('Delete instance "alpha"?');
		expect(document.getElementById(labelIds[1]!)?.textContent).toContain('Delete instance "beta"?');

		const ids = Array.from(document.querySelectorAll('[id]')).map((el) => el.id);
		expect(new Set(ids).size).toBe(ids.length);
	});
});
