import { createVm } from '#lib/bff/vms.ts';
import { listImages } from '#lib/bff/images.ts';
import { listNetworks } from '#lib/bff/networks.ts';
import { listNodes } from '#lib/bff/nodes.ts';
import { getHypervisorSettings } from '#lib/bff/hypervisor-settings.ts';
import { getStoredToken } from '#lib/api/client.ts';
import { mutateWithRefresh, isMutationOutcomeError } from '#lib/stores/mutation.svelte.ts';
import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
import { normalizeMutationResponse } from '#lib/webui/operation-outcome.ts';
import { createVmOperationContext } from '#lib/webui/vm-operation-context.ts';
import { buildCreateVmPayload, type CreateVmFormValues } from '#lib/webui/create-vm-payload.ts';
import {
	DEFAULT_VM_RESOURCES,
	advertisesUnsupportedStorageClass,
	assessPlacement,
	availableStorageClasses,
	buildProvisioningReview,
	chooseImageSelection,
	chooseNetworkSelection,
	describeImageSelection,
	describeNetworkSelection,
	hasCustomUserData,
	hasFieldErrors,
	isImageReady,
	matchingPresetId,
	normalizeProvisioningImages,
	normalizeProvisioningNetworks,
	normalizeProvisioningNodes,
	validateGuestAccess,
	validateStep1,
	validateVmName,
	type CloudInitErrors,
	type HypervisorSettingsLike,
	type HypervisorSettingsState,
	type OverrideMap,
	type PrerequisiteState,
	type ProvisioningImage,
	type ProvisioningNetwork,
	type ProvisioningNode,
	type Step1FieldErrors,
	type VmPreset
} from '#lib/webui/vm-provisioning.ts';

function errorMessage(error: unknown, fallback: string): string {
	if (error instanceof Error && error.message.trim()) return error.message;
	return fallback;
}

export class CreateVmWizardController {
	step = $state(1);

	imageState = $state<PrerequisiteState<ProvisioningImage>>({
		status: 'idle',
		items: [],
		error: ''
	});
	networkState = $state<PrerequisiteState<ProvisioningNetwork>>({
		status: 'idle',
		items: [],
		error: ''
	});
	nodeState = $state<PrerequisiteState<ProvisioningNode>>({
		status: 'idle',
		items: [],
		error: ''
	});
	hypervisorState = $state<HypervisorSettingsState>({
		status: 'idle',
		settings: null,
		profileId: null,
		error: ''
	});

	name = $state('');
	imageId = $state('');
	networkId = $state('');
	placementTarget = $state('auto');
	vcpu = $state<number>(DEFAULT_VM_RESOURCES.vcpu);
	memoryMb = $state<number>(DEFAULT_VM_RESOURCES.memoryMb);
	volumeSizeGb = $state<number>(DEFAULT_VM_RESOURCES.volumeSizeGb);
	storageClass = $state('');
	userData = $state('#cloud-config\n');
	username = $state('admin');
	sshKey = $state('');
	advancedOpen = $state(false);
	hvOverrides = $state<OverrideMap>({});
	vsockEnabled = $state(false);

	submitting = $state(false);
	formError = $state('');
	nameTouched = $state(false);
	showStep1Errors = $state(false);
	confirmCloseOpen = $state(false);

	outcomeOperationId = $state<string | null>(null);
	outcomeKey = $state<string | null>(null);
	outcomeTarget = $state('');

	private initialImageId = $state('');
	private initialNetworkId = $state('');
	private imageRequest = 0;
	private networkRequest = 0;
	private nodeRequest = 0;
	private hypervisorRequest = 0;

	readonly imageSelection = $derived(
		chooseImageSelection(this.imageState.items, this.imageId)
	);
	readonly selectedImage = $derived(
		this.imageSelection.usable.find((image) => image.image_id === this.imageId) ??
			this.imageState.items.find((image) => image.image_id === this.imageId) ??
			null
	);
	readonly imageDetails = $derived(describeImageSelection(this.selectedImage));
	readonly selectedNetwork = $derived(
		this.networkState.items.find((network) => network.network_id === this.networkId) ?? null
	);
	readonly networkInfo = $derived.by(() => {
		const info = describeNetworkSelection(this.networkId, this.networkState.items);
		if (this.networkState.status !== 'ready' || this.networkState.items.length === 0) {
			return info;
		}
		const note = chooseNetworkSelection(this.networkState.items, this.networkId).note;
		return {
			...info,
			description: note && !info.description.includes(note) ? `${info.description} ${note}` : info.description
		};
	});
	readonly storageClasses = $derived(availableStorageClasses(this.nodeState.items));
	readonly hasNfsNotice = $derived(advertisesUnsupportedStorageClass(this.nodeState.items));
	readonly matchingPreset = $derived(
		matchingPresetId({
			vcpu: this.vcpu,
			memoryMb: this.memoryMb,
			volumeSizeGb: this.volumeSizeGb
		})
	);
	readonly placementAssessment = $derived(
		assessPlacement(this.placementTarget, this.nodeState.items, {
			vcpu: this.vcpu,
			memoryMb: this.memoryMb,
			volumeSizeGb: this.volumeSizeGb,
			storageClass: this.storageClass,
			network: this.selectedNetwork
		})
	);

	readonly formValues = $derived.by((): CreateVmFormValues => ({
		name: this.name,
		imageId: this.imageId,
		networkId: this.networkId,
		placementTarget: this.placementTarget,
		vcpu: this.vcpu,
		memoryMb: this.memoryMb,
		volumeSizeGb: this.volumeSizeGb,
		userData: this.userData,
		username: this.username,
		sshKey: this.sshKey,
		hvOverrides: this.hvOverrides,
		vsockEnabled: this.vsockEnabled,
		storageClass: this.storageClass
	}));

	readonly step1Errors = $derived.by((): Step1FieldErrors =>
		validateStep1({
			values: {
				name: this.name,
				imageId: this.imageId,
				networkId: this.networkId,
				placementTarget: this.placementTarget,
				storageClass: this.storageClass,
				vcpu: this.vcpu,
				memoryMb: this.memoryMb,
				volumeSizeGb: this.volumeSizeGb
			},
			imageState: this.imageState,
			networkState: this.networkState,
			nodeState: this.nodeState,
			imageId: this.imageId,
			imageSelection: this.imageSelection,
			storageClasses: this.storageClasses,
			hvOverrides: this.hvOverrides
		})
	);
	readonly guestErrors = $derived.by((): CloudInitErrors =>
		validateGuestAccess({
			username: this.username,
			sshKey: this.sshKey,
			userData: this.userData
		})
	);

	readonly displayStep1Errors = $derived.by((): Step1FieldErrors => ({
		...this.step1Errors,
		name:
			this.showStep1Errors || this.nameTouched ? this.step1Errors.name : undefined
	}));

	readonly canProceedToStep2 = $derived(!hasFieldErrors(this.step1Errors));
	readonly canProceedToReview = $derived(Object.keys(this.guestErrors).length === 0);
	readonly isDirty = $derived(
		this.name.trim() !== '' ||
			this.step > 1 ||
			this.imageId !== this.initialImageId ||
			this.networkId !== this.initialNetworkId ||
			this.placementTarget !== 'auto' ||
			Number(this.vcpu) !== DEFAULT_VM_RESOURCES.vcpu ||
			Number(this.memoryMb) !== DEFAULT_VM_RESOURCES.memoryMb ||
			Number(this.volumeSizeGb) !== DEFAULT_VM_RESOURCES.volumeSizeGb ||
			this.storageClass !== '' ||
			this.username !== 'admin' ||
			this.sshKey.trim() !== '' ||
			hasCustomUserData(this.userData) ||
			this.vsockEnabled ||
			Object.values(this.hvOverrides).some((value) => value !== undefined)
	);
	readonly review = $derived(
		buildProvisioningReview({
			values: this.formValues,
			image: this.selectedImage,
			network: this.selectedNetwork,
			placement: this.placementAssessment,
			inheritedSettings: this.hypervisorState.settings
		})
	);
	readonly outcome = $derived(
		this.outcomeOperationId
			? operationOutcomes.byOperationId(this.outcomeOperationId)
			: operationOutcomes.byKey(this.outcomeKey)
	);

	reset(): void {
		this.imageRequest += 1;
		this.networkRequest += 1;
		this.nodeRequest += 1;
		this.hypervisorRequest += 1;
		this.step = 1;
		this.imageState = { status: 'idle', items: [], error: '' };
		this.networkState = { status: 'idle', items: [], error: '' };
		this.nodeState = { status: 'idle', items: [], error: '' };
		this.hypervisorState = { status: 'idle', settings: null, profileId: null, error: '' };
		this.name = '';
		this.imageId = '';
		this.networkId = '';
		this.initialImageId = '';
		this.initialNetworkId = '';
		this.placementTarget = 'auto';
		this.vcpu = DEFAULT_VM_RESOURCES.vcpu;
		this.memoryMb = DEFAULT_VM_RESOURCES.memoryMb;
		this.volumeSizeGb = DEFAULT_VM_RESOURCES.volumeSizeGb;
		this.storageClass = '';
		this.userData = '#cloud-config\n';
		this.username = 'admin';
		this.sshKey = '';
		this.advancedOpen = false;
		this.hvOverrides = {};
		this.vsockEnabled = false;
		this.submitting = false;
		this.formError = '';
		this.nameTouched = false;
		this.showStep1Errors = false;
		this.confirmCloseOpen = false;
		this.outcomeOperationId = null;
		this.outcomeKey = null;
		this.outcomeTarget = '';
	}

	loadAll(): void {
		void this.loadImages();
		void this.loadNetworks();
		void this.loadNodes();
		void this.loadHypervisorSettings();
	}

	async loadImages(): Promise<void> {
		const request = ++this.imageRequest;
		this.imageState = { status: 'loading', items: [], error: '' };
		try {
			const response = await listImages(getStoredToken() ?? undefined);
			if (request !== this.imageRequest) return;
			const items = normalizeProvisioningImages(response.items ?? []);
			const currentValid =
				this.imageId !== '' &&
				items.some((image) => image.image_id === this.imageId && isImageReady(image));
			const selection = chooseImageSelection(items, this.imageId);
			this.imageState = { status: 'ready', items, error: '' };
			if (!currentValid) {
				this.imageId = selection.imageId;
				this.initialImageId = selection.imageId;
			}
		} catch (error) {
			if (request !== this.imageRequest) return;
			this.imageState = {
				status: 'error',
				items: [],
				error: errorMessage(error, 'Could not load images')
			};
		}
	}

	async loadNetworks(): Promise<void> {
		const request = ++this.networkRequest;
		this.networkState = { status: 'loading', items: [], error: '' };
		try {
			const response = await listNetworks(getStoredToken() ?? undefined);
			if (request !== this.networkRequest) return;
			const items = normalizeProvisioningNetworks(response.items ?? []);
			const currentValid =
				this.networkId === 'default' ||
				(this.networkId !== '' && items.some((network) => network.network_id === this.networkId));
			const selection = chooseNetworkSelection(items, this.networkId);
			this.networkState = { status: 'ready', items, error: '' };
			if (!currentValid) {
				this.networkId = selection.networkId;
				this.initialNetworkId = selection.networkId;
			}
		} catch (error) {
			if (request !== this.networkRequest) return;
			this.networkState = {
				status: 'error',
				items: [],
				error: errorMessage(error, 'Could not load networks')
			};
		}
	}

	async loadNodes(): Promise<void> {
		const request = ++this.nodeRequest;
		this.nodeState = { status: 'loading', items: [], error: '' };
		try {
			const response = await listNodes(
				{ page: 1, page_size: 200, filters: {} },
				getStoredToken() ?? undefined
			);
			if (request !== this.nodeRequest) return;
			this.nodeState = {
				status: 'ready',
				items: normalizeProvisioningNodes(response.items ?? []),
				error: ''
			};
		} catch (error) {
			if (request !== this.nodeRequest) return;
			this.nodeState = {
				status: 'error',
				items: [],
				error: errorMessage(error, 'Could not load host placement data')
			};
		}
	}

	async loadHypervisorSettings(): Promise<void> {
		const request = ++this.hypervisorRequest;
		this.hypervisorState = {
			...this.hypervisorState,
			status: 'loading',
			error: ''
		};
		try {
			const response = await getHypervisorSettings(getStoredToken() ?? undefined);
			if (request !== this.hypervisorRequest) return;
			const settings = (response?.settings ?? null) as HypervisorSettingsLike | null;
			this.hypervisorState = {
				status: 'ready',
				settings,
				profileId: settings?.profile_id ?? null,
				error: ''
			};
		} catch (error) {
			if (request !== this.hypervisorRequest) return;
			this.hypervisorState = {
				status: 'error',
				settings: null,
				profileId: null,
				error: errorMessage(error, 'Could not load inherited hypervisor settings')
			};
		}
	}

	validateName(): boolean {
		this.nameTouched = true;
		return validateVmName(this.name) === '';
	}

	applyPreset(preset: VmPreset): void {
		this.vcpu = preset.vcpu;
		this.memoryMb = preset.memoryMb;
		this.volumeSizeGb = preset.volumeSizeGb;
	}

	goNext(): void {
		this.formError = '';
		if (this.step === 1) {
			this.showStep1Errors = true;
			if (!this.canProceedToStep2) return;
			this.step = 2;
			return;
		}
		if (this.step === 2) {
			if (!this.canProceedToReview) return;
			this.step = 3;
		}
	}

	back(): void {
		this.formError = '';
		if (this.step > 1) this.step -= 1;
	}

	attemptClose(): boolean {
		if (!this.isDirty || this.outcome) return true;
		this.confirmCloseOpen = true;
		return false;
	}

	confirmDiscard(): void {
		this.confirmCloseOpen = false;
	}

	/** Returns true when the create completed synchronously and the modal should close. */
	async submit(): Promise<boolean> {
		if (this.submitting) return false;
		this.showStep1Errors = true;
		this.nameTouched = true;
		this.formError = '';
		if (hasFieldErrors(this.step1Errors)) {
			this.formError = 'Fix the highlighted Basics fields before creating the instance.';
			this.step = 1;
			return false;
		}
		if (Object.keys(this.guestErrors).length > 0) {
			this.formError = 'Fix the highlighted Guest access fields before creating the instance.';
			this.step = 2;
			return false;
		}
		this.submitting = true;
		this.outcomeOperationId = null;
		this.outcomeKey = null;
		this.outcomeTarget = this.name.trim();
		const payload = buildCreateVmPayload(this.formValues);
		const operation = createVmOperationContext(this.name);
		try {
			const result = await mutateWithRefresh(
				() => createVm(payload, getStoredToken() ?? undefined),
				{
					patterns: ['vms:'],
					successMessage: 'Instance created',
					errorMessage: 'Could not create instance',
					operation
				}
			);
			const normalized = normalizeMutationResponse(result, operation);
			if (normalized.disposition === 'operation' && normalized.operation) {
				this.outcomeOperationId = normalized.operation.operationId;
				return false;
			}
			return normalized.disposition === 'synchronous';
		} catch (error) {
			if (isMutationOutcomeError(error)) {
				if (error.outcomePhase === 'rejected') {
					this.formError = error.message;
				} else {
					this.outcomeKey = error.outcomeKey ?? null;
					this.outcomeOperationId = error.operationId ?? null;
					if (!this.outcomeKey && !this.outcomeOperationId) this.formError = error.message;
				}
			} else {
				this.formError = errorMessage(error, 'Could not create instance');
			}
			return false;
		} finally {
			this.submitting = false;
		}
	}
}
