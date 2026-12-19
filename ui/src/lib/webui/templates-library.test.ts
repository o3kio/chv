import { describe, expect, it, vi } from 'vitest';
import { TemplatesLibraryController } from './templates-library.svelte.ts';

function deps() {
	return {
		listVMTemplates: vi.fn().mockResolvedValue([
			{
				id: 'tpl-1',
				name: 'web',
				vcpu: 2,
				memory_mb: 2048,
				image_id: 'img-1',
				network_id: 'net-1'
			}
		]),
		listCloudInitTemplates: vi.fn().mockResolvedValue([
			{ id: 'ci-1', name: 'base', content: '', variables: [] }
		]),
		loadImages: vi.fn().mockResolvedValue([]),
		loadNetworks: vi.fn().mockResolvedValue([]),
		loadVms: vi.fn().mockResolvedValue([])
	};
}

describe('TemplatesLibraryController', () => {
	it('keeps the template workflow available when images, networks or VMs fail to load', async () => {
		const d = deps();
		d.loadImages.mockRejectedValueOnce(new Error('image registry unavailable'));
		d.loadNetworks.mockRejectedValueOnce(new Error('network directory unavailable'));
		d.loadVms.mockRejectedValueOnce(new Error('vm list unavailable'));
		const library = new TemplatesLibraryController(d);

		await library.loadAll();

		expect(library.vmTemplatesStatus).toBe('ready');
		expect(library.cloudInitTemplatesStatus).toBe('ready');
		expect(library.vmTemplates).toHaveLength(1);
		expect(library.cloudInitTemplates).toHaveLength(1);
		expect(library.imagesStatus).toBe('error');
		expect(library.imagesError).toBe('image registry unavailable');
		expect(library.networksStatus).toBe('error');
		expect(library.networksError).toBe('network directory unavailable');
		expect(library.vmsStatus).toBe('error');
		expect(library.vmsError).toBe('vm list unavailable');
		expect(library.vms).toEqual([]);
	});

	it('retries images and networks independently without discarding loaded templates', async () => {
		const d = deps();
		d.loadImages
			.mockRejectedValueOnce(new Error('image registry unavailable'))
			.mockResolvedValueOnce([{ id: 'img-1', name: 'ubuntu' }]);
		d.loadNetworks
			.mockRejectedValueOnce(new Error('network directory unavailable'))
			.mockResolvedValueOnce([{ id: 'net-1', name: 'default' }]);
		const library = new TemplatesLibraryController(d);
		await library.loadAll();
		const templateCalls = d.listVMTemplates.mock.calls.length;

		await library.loadImages();
		expect(library.imagesStatus).toBe('ready');
		expect(library.imagesError).toBe('');
		expect(library.images).toEqual([{ id: 'img-1', name: 'ubuntu' }]);
		expect(library.networksStatus).toBe('error');
		expect(library.vmTemplates).toHaveLength(1);

		await library.loadNetworks();
		expect(library.networksStatus).toBe('ready');
		expect(library.networksError).toBe('');
		expect(library.networks).toEqual([{ id: 'net-1', name: 'default' }]);
		expect(library.vmTemplates).toHaveLength(1);
		expect(d.listVMTemplates).toHaveBeenCalledTimes(templateCalls);
	});

	it('keeps VM templates available when cloud-init templates fail and retries cloud-init independently', async () => {
		const d = deps();
		d.listCloudInitTemplates
			.mockRejectedValueOnce(new Error('cloud-init directory unavailable'))
			.mockResolvedValueOnce([{ id: 'ci-2', name: 'recovered', content: '', variables: [] }]);
		const library = new TemplatesLibraryController(d);

		await library.loadAll();

		expect(library.vmTemplatesStatus).toBe('ready');
		expect(library.vmTemplates).toHaveLength(1);
		expect(library.cloudInitTemplatesStatus).toBe('error');
		expect(library.cloudInitTemplatesError).toBe('cloud-init directory unavailable');
		expect(d.listVMTemplates).toHaveBeenCalledTimes(1);

		await library.loadCloudInitTemplates();

		expect(library.cloudInitTemplatesStatus).toBe('ready');
		expect(library.cloudInitTemplatesError).toBe('');
		expect(library.cloudInitTemplates).toEqual([
			{ id: 'ci-2', name: 'recovered', content: '', variables: [] }
		]);
		expect(library.vmTemplates).toHaveLength(1);
		expect(d.listVMTemplates).toHaveBeenCalledTimes(1);
	});

	it('keeps cloud-init templates available when VM templates fail and retries VM templates independently', async () => {
		const d = deps();
		d.listVMTemplates
			.mockRejectedValueOnce(new Error('templates unavailable'))
			.mockResolvedValueOnce([
				{ id: 'tpl-2', name: 'recovered', vcpu: 1, memory_mb: 1024, image_id: 'img-2' }
			]);
		const library = new TemplatesLibraryController(d);

		await library.loadAll();

		expect(library.cloudInitTemplatesStatus).toBe('ready');
		expect(library.cloudInitTemplates).toHaveLength(1);
		expect(library.vmTemplatesStatus).toBe('error');
		expect(library.vmTemplatesError).toBe('templates unavailable');
		expect(d.listCloudInitTemplates).toHaveBeenCalledTimes(1);

		await library.loadVMTemplates();

		expect(library.vmTemplatesStatus).toBe('ready');
		expect(library.vmTemplatesError).toBe('');
		expect(library.vmTemplates).toEqual([
			{ id: 'tpl-2', name: 'recovered', vcpu: 1, memory_mb: 1024, image_id: 'img-2' }
		]);
		expect(library.cloudInitTemplates).toHaveLength(1);
		expect(d.listCloudInitTemplates).toHaveBeenCalledTimes(1);
	});

	it('surfaces source-instance load failures distinctly from an empty inventory and retries', async () => {
		const d = deps();
		d.loadVms
			.mockRejectedValueOnce(new Error('vm list unavailable'))
			.mockResolvedValueOnce([{ id: 'vm-1', name: 'web-01' }]);
		const library = new TemplatesLibraryController(d);

		await library.loadVms();
		expect(library.vmsStatus).toBe('error');
		expect(library.vmsError).toBe('vm list unavailable');
		expect(library.vms).toEqual([]);

		await library.loadVms();
		expect(library.vmsStatus).toBe('ready');
		expect(library.vmsError).toBe('');
		expect(library.vms).toEqual([{ id: 'vm-1', name: 'web-01' }]);
	});

	it('reports template loading failures per tab with fallback messages', async () => {
		const d = deps();
		d.listVMTemplates.mockRejectedValueOnce('plain template failure');
		d.loadImages.mockRejectedValueOnce('plain image failure');
		const library = new TemplatesLibraryController(d);

		await library.loadAll();

		expect(library.vmTemplatesStatus).toBe('error');
		expect(library.vmTemplatesError).toBe('Could not load instance templates');
		expect(library.cloudInitTemplatesStatus).toBe('ready');
		expect(library.imagesStatus).toBe('error');
		expect(library.imagesError).toBe('Could not load images');
	});
});
