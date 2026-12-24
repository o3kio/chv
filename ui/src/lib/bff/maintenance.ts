import { bffFetch } from './client';
import { BFFEndpoints } from './endpoints';
import type {
	CancelMaintenanceWindowRequest,
	CancelMaintenanceWindowResponse,
	CreateMaintenanceWindowRequest,
	CreateMaintenanceWindowResponse,
	GetMaintenanceResponse
} from './types';

export async function getMaintenance(token?: string): Promise<GetMaintenanceResponse> {
	return bffFetch(BFFEndpoints.getMaintenance, {
		method: 'POST',
		body: JSON.stringify({}),
		token
	});
}

export async function createMaintenanceWindow(
	req: CreateMaintenanceWindowRequest,
	token?: string
): Promise<CreateMaintenanceWindowResponse> {
	return bffFetch<CreateMaintenanceWindowResponse>(BFFEndpoints.createMaintenanceWindow, {
		method: 'POST',
		body: JSON.stringify(req),
		token
	});
}

export async function cancelMaintenanceWindow(
	req: CancelMaintenanceWindowRequest,
	token?: string
): Promise<CancelMaintenanceWindowResponse> {
	return bffFetch<CancelMaintenanceWindowResponse>(BFFEndpoints.cancelMaintenanceWindow, {
		method: 'POST',
		body: JSON.stringify(req),
		token
	});
}
