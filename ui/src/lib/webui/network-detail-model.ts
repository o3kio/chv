import type { NetworkDetailModel as BffNetworkDetailModel } from '#lib/bff/types.ts';

export type NetworkDetailModel = Omit<BffNetworkDetailModel, 'exposure' | 'role' | 'alerts'> & {
	exposure: 'private' | 'nat' | 'public';
	role: 'management' | 'migration' | 'storage' | 'tenant' | null;
	alerts?: number | readonly unknown[] | null;
	state: 'ready' | 'error';
	title?: string;
	description?: string;
	currentTab: string;
	sections: { id: string; label: string; count?: number }[];
};
