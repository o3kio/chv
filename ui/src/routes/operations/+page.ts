import { redirect } from '@sveltejs/kit';
import type { PageLoad } from './$types';

/** Legacy `/operations` alias redirects to the canonical Tasks page. */
export const load: PageLoad = () => {
	throw redirect(307, '/tasks');
};
