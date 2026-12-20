import type { NodePlacementProjection } from '#lib/bff/types.ts';

export type NodeDetailModel = {
	state: 'ready' | 'empty' | 'error';
	currentTab: string;
	summary: {
		node_id: string;
		name: string;
		cluster: string;
		state: string;
		health: string;
		version: string;
		cpu: string;
		memory: string;
		storage: string;
		network: string;
		maintenance?: boolean;
		scheduling?: boolean;
		uptime?: string;
		last_checkin?: string;
		hypervisor_capabilities?: string[];
		/** Supplied observation metadata; kept separate from fetch time. */
		placement?: NodePlacementProjection;
		/** Client receive time of the supplied observation metadata. */
		metadata_received_at_ms: number | null;
	};
	sections: { id: string; label: string; count?: number }[];
	hosted_vms: {
		vm_id: string;
		name: string;
		power_state: string;
		/** #799: CP desired projection (never an observation). */
		desired_power_state?: string;
		/** #799: real observation; null when unobserved. */
		observed_power_state?: string | null;
		/** #799: where `power_state` came from. */
		power_state_source?: 'observed' | 'authority' | 'desired' | 'unknown';
		health: string;
		cpu: string;
		memory: string;
	}[];
	recent_tasks: {
		task_id: string;
		status: string;
		summary: string;
		operation: string;
		started_unix_ms: number;
		error_code?: string | null;
		error_message?: string | null;
	}[];
	configuration: Array<{ label: string; value: string }>;
};
