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

		expect(library.loading).toBe(false);
		expect(library.error).toBe('');
		expect(library.vmTemplates).toHaveLength(1);
		expect(library.cloudInitTemplates).toHaveLength(1);
		expect(library.imagesStatus).toBe('error');
		expect(library.imagesError).toBe('image registry unavailable');
		expect(library.networksStatus).toBe('error');
		expect(library.networksError).toBe('network directory unavailable');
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

	it('reports template loading failures separately from prerequisite statuses', async () => {
		const d = deps();
		d.listVMTemplates.mockRejectedValueOnce(new Error('templates unavailable'));
		d.loadImages.mockRejectedValueOnce('plain image failure');
		const library = new TemplatesLibraryController(d);

		await library.loadAll();

		expect(library.loading).toBe(false);
		expect(library.error).toBe('templates unavailable');
		expect(library.imagesStatus).toBe('error');
		expect(library.imagesError).toBe('Could not load images');
	});
});
