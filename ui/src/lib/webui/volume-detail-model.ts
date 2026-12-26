import type { DiskQos, RelatedTask } from '#lib/bff/types.ts';

export type VolumeDetailModel = {
	state: 'ready' | 'empty' | 'error';
	currentTab: string;
	summary: {
		volume_id: string;
		name: string;
		node_id: string;
		size: string;
		capacity_bytes?: number;
		status: string;
		/** Contract §4 rule 10: the generation this detail view observed. */
		desired_generation: number;
		health: string;
		attached_vm_id: string;
		attached_vm_name: string;
		device_name?: string;
		read_only?: boolean;
		volume_kind?: string;
		storage_class?: string;
		last_task?: string;
		qos?: DiskQos | null;
	};
	sections: { id: string; label: string; count?: number }[];
	recent_tasks: RelatedTask[];
	configuration: Array<{ label: string; value: string; subtext?: string }>;
};
