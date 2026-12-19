import { registerSessionResetListener } from './session-reset.ts';
import { browser } from '$app/env';

export type SelectionType = 'datacenter' | 'cluster' | 'node' | 'vm' | 'fleet';

export interface SelectionState {
	type: SelectionType;
	id: string | null;
	parentId: string | null;
	label: string | null;
}

class SelectionStore {
	#active = $state<SelectionState>({
		type: 'fleet',
		id: null,
		parentId: null,
		label: 'All resources'
	});

	get active() {
		return this.#active;
	}

	select(type: SelectionType, id: string | null, label: string | null = null, parentId: string | null = null) {
		this.#active = { type, id, label, parentId };
	}

	clear() {
		this.#active = {
			type: 'fleet',
			id: null,
			parentId: null,
			label: 'All resources'
		};
	}
}

export const selection = new SelectionStore();

registerSessionResetListener(() => selection.clear());
