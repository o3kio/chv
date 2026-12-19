import { redirect } from '@sveltejs/kit';
import type { PageLoad } from './$types';

/** Legacy `/operations/{id}` links redirect to the canonical task detail route. */
export const load: PageLoad = ({ params }) => {
	const taskId = params.id?.trim();
	if (!taskId) throw redirect(307, '/tasks');
	throw redirect(307, `/tasks/${encodeURIComponent(taskId)}`);
};
