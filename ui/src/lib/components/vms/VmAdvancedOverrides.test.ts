import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import VmAdvancedOverrides from './VmAdvancedOverrides.svelte';

const settingsState = {
	status: 'ready' as const,
	error: '',
	settings: {
		cpu_nested: true,
		memory_shared: false,
		iommu: false,
		serial_mode: 'Socket'
	},
	profileId: 'default'
};

function renderOverrides(overrides: Record<string, unknown> = {}) {
	render(VmAdvancedOverrides, {
		props: {
			advancedOpen: false,
			hvOverrides: { iommu: true },
			vsockEnabled: false,
			settingsState,
			errors: {
				memory_shared: 'Shared memory must be On when IOMMU is enabled for this instance.'
			},
			submitting: false,
			...overrides
		}
	});
}

describe('VmAdvancedOverrides', () => {
	afterEach(() => {
		cleanup();
	});

	it('keeps collapsed override errors visible and offers an accessible review/focus path', async () => {
		renderOverrides();

		const toggle = screen.getByRole('button', {
			name: /Advanced options — Hypervisor overrides/
		});
		expect(toggle.getAttribute('aria-expanded')).toBe('false');
		expect(toggle.getAttribute('aria-describedby')).toBe('advanced-overrides-error-summary');
		const summary = document.getElementById('advanced-overrides-error-summary');
		expect(summary?.getAttribute('role')).toBe('alert');
		expect(summary?.textContent).toContain(
			'Shared memory must be On when IOMMU is enabled for this instance.'
		);

		await fireEvent.click(screen.getByRole('button', { name: 'Review advanced options' }));
		await waitFor(() => expect(toggle.getAttribute('aria-expanded')).toBe('true'));
		const control = document.getElementById('override-memory_shared');
		expect(control).toBeTruthy();
		await waitFor(() => expect(document.activeElement).toBe(control));
		expect(control?.getAttribute('aria-invalid')).toBe('true');
		expect(control?.getAttribute('aria-describedby')).toBe('override-error-memory_shared');
		expect(document.getElementById('override-error-memory_shared')?.textContent).toBe(
			'Shared memory must be On when IOMMU is enabled for this instance.'
		);
	});

	it('renders no collapsed error summary when overrides are valid', () => {
		renderOverrides({ hvOverrides: {}, errors: {} });
		expect(document.getElementById('advanced-overrides-error-summary')).toBeNull();
		const toggle = screen.getByRole('button', {
			name: /Advanced options — Hypervisor overrides/
		});
		expect(toggle.getAttribute('aria-describedby')).toBeNull();
	});
});
