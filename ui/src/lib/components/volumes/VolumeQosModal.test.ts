import { cleanup, fireEvent, render, screen, within } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { DiskQos } from '#lib/bff/types.ts';
import VolumeQosModal from './VolumeQosModal.svelte';

const CURRENT: DiskQos = {
	max_bytes_per_sec: 1_048_576,
	max_iops: 500,
	max_bytes_burst: 2_097_152,
	max_iops_burst: 100
};

async function field(dialog: HTMLElement, label: string) {
	return within(dialog).getByLabelText(label) as HTMLInputElement;
}

describe('VolumeQosModal disk QoS fields (#1258)', () => {
	afterEach(() => cleanup());

	it('types, clears, and submits edited QoS values without crashing', async () => {
		const onSave = vi.fn();
		render(VolumeQosModal, {
			props: { open: true, volumeId: 'vol-1', currentQos: CURRENT, onSave }
		});

		const dialog = await screen.findByRole('dialog', { name: 'Edit disk QoS' });
		const bytes = await field(dialog, 'Max bandwidth (bytes/s)');
		await waitForValue(bytes, '1048576');
		expect(bytes.type).toBe('text');
		expect(bytes.getAttribute('inputmode')).toBe('numeric');
		expect(dialog.textContent).toContain('detach/re-attach');
		expect(dialog.textContent).not.toContain('next boot');

		await fireEvent.input(bytes, { target: { value: '2097152' } });
		const bytesBurst = await field(dialog, 'Bandwidth burst (bytes)');
		const iops = await field(dialog, 'Max IOPS');
		const iopsBurst = await field(dialog, 'IOPS burst');
		await fireEvent.input(bytesBurst, { target: { value: '' } });
		await fireEvent.input(iopsBurst, { target: { value: '' } });
		await fireEvent.input(iops, { target: { value: '' } });
		expect(bytes.value).toBe('2097152');
		expect(bytesBurst.value).toBe('');
		expect(iops.value).toBe('');
		expect(iopsBurst.value).toBe('');

		await fireEvent.click(within(dialog).getByRole('button', { name: 'Save QoS' }));

		expect(onSave).toHaveBeenCalledTimes(1);
		expect(onSave).toHaveBeenCalledWith({ max_bytes_per_sec: 2_097_152 });
	});

	it('clears every field and saves null', async () => {
		const onSave = vi.fn();
		render(VolumeQosModal, {
			props: { open: true, volumeId: 'vol-1', currentQos: CURRENT, onSave }
		});

		const dialog = await screen.findByRole('dialog', { name: 'Edit disk QoS' });
		const bytes = await field(dialog, 'Max bandwidth (bytes/s)');
		await waitForValue(bytes, '1048576');
		for (const label of [
			'Max bandwidth (bytes/s)',
			'Max IOPS',
			'Bandwidth burst (bytes)',
			'IOPS burst'
		]) {
			const input = await field(dialog, label);
			await fireEvent.input(input, { target: { value: '' } });
			expect(input.value).toBe('');
		}

		await fireEvent.click(within(dialog).getByRole('button', { name: 'Save QoS' }));

		expect(onSave).toHaveBeenCalledTimes(1);
		expect(onSave).toHaveBeenCalledWith(null);
	});
});

async function waitForValue(input: HTMLInputElement, expected: string) {
	const { waitFor } = await import('@testing-library/svelte');
	await waitFor(() => expect(input.value).toBe(expected));
}
