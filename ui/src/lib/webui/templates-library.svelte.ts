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
 * Loads the templates library without letting a failed prerequisite fetch
 * (images, networks, or the source VM list) destroy the template workflow.
 * Each prerequisite keeps its own loading/error/ready state so the clone modal
 * can explain exactly what is unavailable and retry only that fetch.
 */
export class TemplatesLibraryController {
	vmTemplates = $state<VMTemplate[]>([]);
	cloudInitTemplates = $state<CloudInitTemplate[]>([]);
	images = $state<Image[]>([]);
	networks = $state<Network[]>([]);
	vms = $state<VM[]>([]);
	loading = $state(true);
	error = $state('');
	imagesStatus = $state<PrerequisiteStatus>('idle');
	imagesError = $state('');
	networksStatus = $state<PrerequisiteStatus>('idle');
	networksError = $state('');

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
		this.loading = true;
		this.error = '';
		try {
			const [vmTemps, cloudTemps] = await Promise.all([
				this.deps.listVMTemplates(),
				this.deps.listCloudInitTemplates()
			]);
			this.vmTemplates = vmTemps ?? [];
			this.cloudInitTemplates = cloudTemps ?? [];
		} catch (error) {
			this.error = errorMessage(error, 'Could not load templates and images');
		} finally {
			this.loading = false;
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
		try {
			this.vms = (await this.deps.loadVms()) ?? [];
		} catch {
			this.vms = [];
		}
	}
}
