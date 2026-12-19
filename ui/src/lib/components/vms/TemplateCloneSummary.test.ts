import { cleanup, fireEvent, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { Image, Network, VMTemplate } from '#lib/api/types.ts';
import type { PrerequisiteStatus } from '#lib/webui/vm-provisioning.ts';
import TemplateCloneSummary from './TemplateCloneSummary.svelte';

const template: VMTemplate = {
	id: 'tpl-1',
	node_id: 'node-1',
	name: 'ubuntu-web',
	vcpu: 2,
	memory_mb: 2048,
	image_id: 'img-1',
	network_id: 'net-1',
	storage_pool_id: '',
	created_at: ''
};

function imageFixture(id: string, name: string): Image {
	return {
		id,
		name,
		os_family: 'linux',
		architecture: 'x86_64',
		format: 'qcow2',
		source_url: '',
		local_path: '',
		cloud_init_supported: false,
		status: 'ready'
	};
}

function networkFixture(id: string, name: string): Network {
	return {
		id,
		name,
		mode: 'bridge',
		bridge_name: '',
		cidr: '',
		gateway_ip: '',
		is_system_managed: false,
		status: 'ready',
		created_at: ''
	};
}

interface SummaryProps {
	template: VMTemplate;
	images: Image[];
	networks: Network[];
	imagesStatus: PrerequisiteStatus;
	imagesError: string;
	networksStatus: PrerequisiteStatus;
	networksError: string;
	onRetryImages: () => void;
	onRetryNetworks: () => void;
}

const renderSummaryProps: SummaryProps = {
	template,
	images: [],
	networks: [],
	imagesStatus: 'ready',
	imagesError: '',
	networksStatus: 'ready',
	networksError: '',
	onRetryImages: vi.fn(),
	onRetryNetworks: vi.fn()
};

function renderSummary(overrides: Partial<SummaryProps> = {}) {
	const props = { ...renderSummaryProps, ...overrides };
	const result = render(TemplateCloneSummary, { props });
	return { ...result, onRetryImages: props.onRetryImages, onRetryNetworks: props.onRetryNetworks, props };
}

describe('TemplateCloneSummary', () => {
	afterEach(() => {
		cleanup();
	});

	it('warns about referenced image and network even when the inventories are genuinely empty', async () => {
		const { onRetryImages, onRetryNetworks } = renderSummary();

		expect(
			screen.getByText(
				'Referenced image "img-1" is not available because the image inventory is empty.'
			)
		).toBeTruthy();
		expect(
			screen.getByText(
				'Referenced network "net-1" is not available because the network inventory is empty.'
			)
		).toBeTruthy();

		const imagesLink = screen.getByRole('link', { name: 'Open Images' });
		expect(imagesLink.getAttribute('href')).toBe('/images');
		expect(imagesLink.getAttribute('target')).toBe('_blank');
		expect(imagesLink.getAttribute('rel')).toBe('noopener');
		const networksLink = screen.getByRole('link', { name: 'Open Networks' });
		expect(networksLink.getAttribute('href')).toBe('/networks');

		await fireEvent.click(screen.getByRole('button', { name: 'Retry images' }));
		await fireEvent.click(screen.getByRole('button', { name: 'Retry networks' }));
		expect(onRetryImages).toHaveBeenCalledTimes(1);
		expect(onRetryNetworks).toHaveBeenCalledTimes(1);
	});

	it('distinguishes missing references from empty and found inventories', () => {
		const { rerender } = renderSummary({
			imagesStatus: 'ready',
			networksStatus: 'ready',
			images: [imageFixture('img-2', 'debian')],
			networks: [networkFixture('net-1', 'default-net')]
		});

		expect(screen.getByText('Referenced image is not in the current inventory.')).toBeTruthy();
		expect(screen.queryByText(/Referenced network is not in the current inventory/)).toBeNull();
		expect(screen.getByText('default-net')).toBeTruthy();

		rerender({
			...renderSummaryProps,
			images: [imageFixture('img-1', 'ubuntu')],
			networks: [networkFixture('net-1', 'default-net')]
		});
		expect(screen.queryByText(/not in the current inventory/)).toBeNull();
		expect(screen.getByText('ubuntu')).toBeTruthy();
	});

	it('shows loading and error states with targeted retry instead of claiming a missing reference', async () => {
		const { rerender, onRetryImages, onRetryNetworks } = renderSummary({
			imagesStatus: 'loading',
			networksStatus: 'loading'
		});
		expect(screen.getByText('Loading image inventory…')).toBeTruthy();
		expect(screen.getByText('Loading network inventory…')).toBeTruthy();
		expect(screen.queryByText(/not in the current inventory/)).toBeNull();

		const onRetryImages2 = vi.fn();
		const onRetryNetworks2 = vi.fn();
		rerender({
			...renderSummaryProps,
			imagesStatus: 'error',
			imagesError: 'image registry unavailable',
			networksStatus: 'error',
			networksError: 'network directory unavailable',
			onRetryImages: onRetryImages2,
			onRetryNetworks: onRetryNetworks2
		});
		expect(
			screen.getByText(
				'Image inventory could not be loaded: image registry unavailable. Cannot verify this reference.'
			)
		).toBeTruthy();
		expect(
			screen.getByText(
				'Network inventory could not be loaded: network directory unavailable. Cannot verify this reference.'
			)
		).toBeTruthy();
		expect(screen.queryByText(/not in the current inventory/)).toBeNull();

		await fireEvent.click(screen.getByRole('button', { name: 'Retry images' }));
		await fireEvent.click(screen.getByRole('button', { name: 'Retry networks' }));
		expect(onRetryImages2).toHaveBeenCalledTimes(1);
		expect(onRetryNetworks2).toHaveBeenCalledTimes(1);
		expect(onRetryImages).not.toHaveBeenCalled();
		expect(onRetryNetworks).not.toHaveBeenCalled();
	});
});

