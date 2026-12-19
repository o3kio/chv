import type { VMTemplate, CloudInitTemplate, Image, Network, VM } from '#lib/api/types.ts';
import type { PrerequisiteStatus } from '#lib/webui/vm-provisioning.ts';

export interface TemplatesLibraryDeps {
	listVMTemplates: () => Promise<VMTemplate[]>;
	listCloudInitTemplates: () => Promise<CloudInitTemplate[]>;
	loadImages: () => Promise<Image[]>;
	loadNetworks: () => Promise<Network[]>;
	loadVms: () => Promise<VM[]>;
}

function errorMessage(error: unknown, fallback: string): string {
	if (error instanceof Error && error.message.trim()) return error.message;
	return fallback;
}

/**
 * Loads the templates library without letting a failed fetch destroy the rest
 * of the workflow. Instance templates, cloud-init templates, images, networks
 * and source instances each keep their own loading/error/ready state so each
 * surface can explain what is unavailable and retry only that fetch while
 * preserving data that already loaded.
 */
export class TemplatesLibraryController {
	vmTemplates = $state<VMTemplate[]>([]);
	cloudInitTemplates = $state<CloudInitTemplate[]>([]);
	images = $state<Image[]>([]);
	networks = $state<Network[]>([]);
	vms = $state<VM[]>([]);
	vmTemplatesStatus = $state<PrerequisiteStatus>('idle');
	vmTemplatesError = $state('');
	cloudInitTemplatesStatus = $state<PrerequisiteStatus>('idle');
	cloudInitTemplatesError = $state('');
	imagesStatus = $state<PrerequisiteStatus>('idle');
	imagesError = $state('');
	networksStatus = $state<PrerequisiteStatus>('idle');
	networksError = $state('');
	vmsStatus = $state<PrerequisiteStatus>('idle');
	vmsError = $state('');

	private readonly deps: TemplatesLibraryDeps;

	constructor(deps: TemplatesLibraryDeps) {
		this.deps = deps;
	}

	async loadAll(): Promise<void> {
		await Promise.all([
			this.loadTemplates(),
			this.loadImages(),
			this.loadNetworks(),
			this.loadVms()
		]);
	}

	async loadTemplates(): Promise<void> {
		await Promise.all([this.loadVMTemplates(), this.loadCloudInitTemplates()]);
	}

	async loadVMTemplates(): Promise<void> {
		this.vmTemplatesStatus = 'loading';
		this.vmTemplatesError = '';
		try {
			this.vmTemplates = (await this.deps.listVMTemplates()) ?? [];
			this.vmTemplatesStatus = 'ready';
		} catch (error) {
			this.vmTemplatesError = errorMessage(error, 'Could not load instance templates');
			this.vmTemplatesStatus = 'error';
		}
	}

	async loadCloudInitTemplates(): Promise<void> {
		this.cloudInitTemplatesStatus = 'loading';
		this.cloudInitTemplatesError = '';
		try {
			this.cloudInitTemplates = (await this.deps.listCloudInitTemplates()) ?? [];
			this.cloudInitTemplatesStatus = 'ready';
		} catch (error) {
			this.cloudInitTemplatesError = errorMessage(error, 'Could not load cloud-init templates');
			this.cloudInitTemplatesStatus = 'error';
		}
	}

	async loadImages(): Promise<void> {
		this.imagesStatus = 'loading';
		this.imagesError = '';
		try {
			this.images = (await this.deps.loadImages()) ?? [];
			this.imagesStatus = 'ready';
		} catch (error) {
			this.images = [];
			this.imagesError = errorMessage(error, 'Could not load images');
			this.imagesStatus = 'error';
		}
	}

	async loadNetworks(): Promise<void> {
		this.networksStatus = 'loading';
		this.networksError = '';
		try {
			this.networks = (await this.deps.loadNetworks()) ?? [];
			this.networksStatus = 'ready';
		} catch (error) {
			this.networks = [];
			this.networksError = errorMessage(error, 'Could not load networks');
			this.networksStatus = 'error';
		}
	}

	async loadVms(): Promise<void> {
		this.vmsStatus = 'loading';
		this.vmsError = '';
		try {
			this.vms = (await this.deps.loadVms()) ?? [];
			this.vmsStatus = 'ready';
		} catch (error) {
			this.vmsError = errorMessage(error, 'Could not load instances');
			this.vmsStatus = 'error';
		}
	}
}
