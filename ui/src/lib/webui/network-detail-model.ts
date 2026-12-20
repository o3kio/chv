import type { NetworkDetailModel as BffNetworkDetailModel } from '#lib/bff/types.ts';

export type NetworkDetailModel = Omit<BffNetworkDetailModel, 'exposure' | 'role'> & {
	exposure: 'private' | 'nat' | 'public';
	role: 'management' | 'migration' | 'storage' | 'tenant' | null;
	state: 'ready' | 'error';
	title?: string;
	description?: string;
	currentTab: string;
	sections: { id: string; label: string; count?: number }[];
};
