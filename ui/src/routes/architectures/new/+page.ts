import type { PageLoad } from './$types';
import { getStoredToken } from '#lib/api/client.ts';
import {
	listArchitectures,
	type ArchitectureSummary
} from '#lib/bff/architectures.ts';
import { isStarter } from '#lib/architectures/starter.ts';

export type NewArchitectureData = {
	starters: ArchitectureSummary[];
};

export const load: PageLoad = async () => {
	const token = getStoredToken() ?? undefined;
	try {
		const res = await listArchitectures({}, token);
		const starters = (res.architectures ?? []).filter(isStarter);
		return { starters } satisfies NewArchitectureData;
	} catch (err) {
		// Starter discovery is guidance only; the create/import form must stay usable.
		// eslint-disable-next-line no-console
		console.error('[new-architecture-loader]', err);
		return { starters: [] } satisfies NewArchitectureData;
	}
};
