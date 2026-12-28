import { bffFetch } from './client';
import { BFFEndpoints } from './endpoints';
import type {
	ListVmsRequest,
	ListVmsResponse,
	GetVmRequest,
	GetVmResponse,
	CreateVmRequest,
	CreateVmResponse,
	MutateVmRequest,
	MutateVmResponse,
	GetVmConsoleUrlResponse,
	ResizeVmRequest,
	ResizeVmResponse,
	UpdateVmMetadataRequest,
	UpdateVmMetadataResponse
} from './types';

export async function listVms(req: ListVmsRequest, token?: string): Promise<ListVmsResponse> {
	return bffFetch<ListVmsResponse>(BFFEndpoints.listVms, {
		method: 'POST',
		body: JSON.stringify(req),
		token
	});
}

export async function getVm(req: GetVmRequest, token?: string): Promise<GetVmResponse> {
	return bffFetch<GetVmResponse>(BFFEndpoints.getVm, {
		method: 'POST',
		body: JSON.stringify(req),
		token
	});
}

export async function createVm(req: CreateVmRequest, token?: string): Promise<CreateVmResponse> {
	return bffFetch<CreateVmResponse>(BFFEndpoints.createVm, {
		method: 'POST',
		body: JSON.stringify(req),
		token
	});
}

export async function mutateVm(
	req: MutateVmRequest,
	token?: string
): Promise<MutateVmResponse> {
	return bffFetch<MutateVmResponse>(BFFEndpoints.mutateVm, {
		method: 'POST',
		body: JSON.stringify(req),
		token
	});
}

export async function deleteVm(
	req: { vm_id: string; requested_by: string },
	token?: string
): Promise<{ accepted: boolean; task_id: string; vm_id: string; summary: string }> {
	return bffFetch(BFFEndpoints.deleteVm, { method: 'POST', body: JSON.stringify(req), token });
}


export async function getVmConsoleUrl(
	vm_id: string,
	token?: string
): Promise<GetVmConsoleUrlResponse> {
	return bffFetch<GetVmConsoleUrlResponse>(`/v1/vms/${vm_id}/console-url`, {
		method: 'GET',
		token
	});
}

export async function getVmBootLog(
	vm_id: string,
	token?: string,
	signal?: AbortSignal
): Promise<{ vm_id: string; content: string; lines: number }> {
	return bffFetch(`/v1/vms/console`, {
		method: 'POST',
		body: JSON.stringify({ vm_id }),
		token,
		signal
	});
}

export async function resizeVm(
	req: ResizeVmRequest,
	token?: string
): Promise<ResizeVmResponse> {
	return bffFetch<ResizeVmResponse>(BFFEndpoints.resizeVm, {
		method: 'POST',
		body: JSON.stringify(req),
		token
	});
}

export type VmNicAttachRequest = {
	vm_id: string;
	network_id: string;
	mac_address?: string;
	attachment_id?: string;
};

export type VmNicDetachRequest = {
	vm_id: string;
	attachment_id: string;
};

export type VmNicReplaceRequest = {
	vm_id: string;
	attachment_id: string;
	network_id: string;
	mac_address?: string;
};

export type VmNicMutationResponse = {
	accepted: boolean;
	task_id: string;
	vm_id: string;
	attachment_id: string;
	nic_id: string;
	network_id: string | null;
	summary: string;
	next_refresh_path?: string | null;
};

export async function attachVmNic(
	req: VmNicAttachRequest,
	token?: string
): Promise<VmNicMutationResponse> {
	return bffFetch<VmNicMutationResponse>(BFFEndpoints.attachVmNic, {
		method: 'POST',
		body: JSON.stringify(req),
		token
	});
}

export async function detachVmNic(
	req: VmNicDetachRequest,
	token?: string
): Promise<VmNicMutationResponse> {
	return bffFetch<VmNicMutationResponse>(BFFEndpoints.detachVmNic, {
		method: 'POST',
		body: JSON.stringify(req),
		token
	});
}

export async function replaceVmNic(
	req: VmNicReplaceRequest,
	token?: string
): Promise<VmNicMutationResponse> {
	return bffFetch<VmNicMutationResponse>(BFFEndpoints.replaceVmNic, {
		method: 'POST',
		body: JSON.stringify(req),
		token
	});
}

export async function updateVmMetadata(
	req: UpdateVmMetadataRequest,
	token?: string
): Promise<UpdateVmMetadataResponse> {
	return bffFetch<UpdateVmMetadataResponse>(BFFEndpoints.updateVmMetadata, {
		method: 'POST',
		body: JSON.stringify(req),
		token
	});
}


export type VmIsoMediaAttachRequest = {
	vm_id: string;
	source_path: string;
	attachment_id?: string;
	read_only: true;
	expected_generation?: number;
	operation_id?: string;
};

export type VmIsoMediaDetachRequest = {
	vm_id: string;
	attachment_id: string;
	expected_generation?: number;
	operation_id?: string;
};

export type VmBootOrderRequest = {
	vm_id: string;
	ordered_attachment_ids: string[];
	expected_generation?: number;
	operation_id?: string;
};

export type VmIsoMediaMutationResponse = {
	accepted: boolean;
	task_id: string;
	vm_id: string;
	attachment_id?: string;
	source_path?: string;
	read_only?: boolean;
	ordered_attachment_ids?: string[];
	boot_order?: string[];
	firmware_dependent?: boolean;
	summary: string;
	next_refresh_path?: string | null;
	semantics?: string;
	stopped_vm_required?: boolean;
};

export async function attachVmIsoMedia(
	req: VmIsoMediaAttachRequest,
	token?: string
): Promise<VmIsoMediaMutationResponse> {
	return bffFetch<VmIsoMediaMutationResponse>(BFFEndpoints.attachVmIsoMedia, {
		method: 'POST',
		body: JSON.stringify(req),
		token
	});
}

export async function detachVmIsoMedia(
	req: VmIsoMediaDetachRequest,
	token?: string
): Promise<VmIsoMediaMutationResponse> {
	return bffFetch<VmIsoMediaMutationResponse>(BFFEndpoints.detachVmIsoMedia, {
		method: 'POST',
		body: JSON.stringify(req),
		token
	});
}

export async function updateVmBootOrder(
	req: VmBootOrderRequest,
	token?: string
): Promise<VmIsoMediaMutationResponse> {
	return bffFetch<VmIsoMediaMutationResponse>(BFFEndpoints.updateVmBootOrder, {
		method: 'POST',
		body: JSON.stringify(req),
		token
	});
}
