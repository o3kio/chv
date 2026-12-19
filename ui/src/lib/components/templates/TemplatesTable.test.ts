import { cleanup, fireEvent, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import TemplatesTable from './TemplatesTable.svelte';
import type { VMTemplate, CloudInitTemplate } from '#lib/api/types.ts';

const vmTemplates: VMTemplate[] = [
	{
		id: 'tpl-1',
		node_id: 'node-1',
		name: 'ubuntu-web',
		vcpu: 2,
		memory_mb: 2048,
		image_id: 'img-1',
		network_id: 'net-1',
		storage_pool_id: '',
		created_at: ''
	}
];
const cloudInitTemplates: CloudInitTemplate[] = [
	{ id: 'ci-1', name: 'web-init', content: '#cloud-config', variables: ['hostname'], created_at: '' }
];
const vmColumns = [
	{ key: 'name', label: 'Template' },
	{ key: 'resources', label: 'Resources' },
	{ key: 'image_name', label: 'Base image' },
	{ key: '_actions', label: '' }
];
const ciColumns = [
	{ key: 'name', label: 'Template' },
	{ key: 'variables', label: 'Variables' }
];

function props(overrides: Record<string, unknown> = {}) {
	return {
		activeTab: 'vm' as const,
		vmTemplatesStatus: 'ready' as const,
		vmTemplatesError: '',
		cloudInitTemplatesStatus: 'ready' as const,
		cloudInitTemplatesError: '',
		vmTemplates,
		cloudInitTemplates,
		images: [],
		vmColumns,
		ciColumns,
		cloneTemplate: vi.fn(),
		onRetryVMTemplates: vi.fn(),
		onRetryCloudInitTemplates: vi.fn(),
		...overrides
	};
}

afterEach(() => {
	cleanup();
});

describe('TemplatesTable per-tab errors', () => {
	it('keeps VM templates available when cloud-init scripts fail and retries that tab only', async () => {
		const onRetryCloudInitTemplates = vi.fn();
		const onRetryVMTemplates = vi.fn();
		const view = render(TemplatesTable, {
			props: props({
				cloudInitTemplatesStatus: 'error',
				cloudInitTemplatesError: 'cloud-init directory unavailable',
				onRetryCloudInitTemplates,
				onRetryVMTemplates
			})
		});

		expect(screen.getByText('ubuntu-web')).toBeTruthy();
		expect(screen.queryByRole('alert')).toBeNull();

		await view.rerender(
			props({
				activeTab: 'cloudinit' as const,
				cloudInitTemplatesStatus: 'error' as const,
				cloudInitTemplatesError: 'cloud-init directory unavailable',
				onRetryCloudInitTemplates,
				onRetryVMTemplates
			})
		);
		expect(screen.getByRole('alert').textContent).toContain(
			'Cloud-init scripts could not be loaded: cloud-init directory unavailable'
		);
		await fireEvent.click(screen.getByRole('button', { name: 'Retry cloud-init scripts' }));
		expect(onRetryCloudInitTemplates).toHaveBeenCalledTimes(1);
		expect(onRetryVMTemplates).not.toHaveBeenCalled();
	});

	it('keeps cloud-init scripts available when VM templates fail', async () => {
		const view = render(TemplatesTable, {
			props: props({
				activeTab: 'cloudinit' as const,
				vmTemplatesStatus: 'error',
				vmTemplatesError: 'templates unavailable'
			})
		});

		expect(screen.getByText('web-init')).toBeTruthy();
		expect(screen.queryByRole('alert')).toBeNull();

		await view.rerender(
			props({
				vmTemplatesStatus: 'error' as const,
				vmTemplatesError: 'templates unavailable'
			})
		);
		expect(screen.getByRole('alert').textContent).toContain(
			'Instance templates could not be loaded: templates unavailable'
		);
		expect(screen.getByRole('button', { name: 'Retry instance templates' })).toBeTruthy();
	});
});
