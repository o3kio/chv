import type { AttachedNic, AttachedVolume, RelatedTask } from '#lib/bff/types.ts';

export type VmDetailModel = {
	state: 'ready' | 'empty' | 'error';
	currentTab: string;
	errorMessage?: string;
	summary: {
		vm_id: string;
		name: string;
		node_id: string;
		power_state: string;
		/** #799: the control-plane desired power state (projection). */
		desired_power_state?: string;
		/** P5-L4: control-plane desired-state generation; 0 when absent. */
		desired_generation?: number;
		/** #799: the observed power state; null when unobserved. */
		observed_power_state?: string | null;
		/** #799: where `power_state` came from. */
		power_state_source?: 'observed' | 'authority' | 'desired' | 'unknown';
		health: string;
		cpu: string;
		memory: string;
		attached_volumes?: AttachedVolume[];
		attached_nics?: AttachedNic[];
		snapshot_count?: number;
	};
	sections: { id: string; label: string; count?: number }[];
	recent_tasks: RelatedTask[];
	configuration: Array<{ label: string; value: string; subtext?: string }>;
	consoleUrl?: string;
};
