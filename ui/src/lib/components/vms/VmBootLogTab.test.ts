import { cleanup, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import VmBootLogTab from './VmBootLogTab.svelte';

describe('VmBootLogTab', () => {
	afterEach(() => cleanup());

	it('shows the loading placeholder only while no content exists', () => {
		render(VmBootLogTab, { props: { bootLogLoading: true, bootLog: '' } });
		expect(screen.getByText('Loading boot sequence records...')).toBeTruthy();
	});

	it('renders existing content during silent background polls without a refresh indicator', () => {
		render(VmBootLogTab, { props: { bootLogLoading: true, bootLog: 'boot line 1' } });
		expect(screen.getByText('boot line 1')).toBeTruthy();
		expect(screen.queryByText(/Refreshing boot sequence records/)).toBeNull();
		expect(screen.queryByRole('status')).toBeNull();
	});
});
