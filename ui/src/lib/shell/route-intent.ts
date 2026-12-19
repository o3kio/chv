/**
 * Route/query intents that open a real form without performing a mutation.
 *
 * Selection of a command only navigates to one of these documented URLs. The
 * destination page owns the modal and the user still has to review and submit
 * the form explicitly. Existing list routes without the query remain plain
 * inventory views.
 */
export interface RouteIntentDefinition {
	pathname: string;
	param: string;
	value: string;
}

export const ROUTE_INTENTS = {
	createInstance: { pathname: '/vms', param: 'create', value: '1' },
	createNetwork: { pathname: '/networks', param: 'create', value: '1' },
	createVolume: { pathname: '/volumes', param: 'create', value: '1' },
	importImage: { pathname: '/images', param: 'import', value: '1' }
} as const satisfies Record<string, RouteIntentDefinition>;

export type RouteIntentName = keyof typeof ROUTE_INTENTS;

export function routeIntentHref(intent: RouteIntentDefinition): string {
	const params = new URLSearchParams({ [intent.param]: intent.value });
	return `${intent.pathname}?${params.toString()}`;
}

interface RouteIntentUrl {
	pathname: string;
	searchParams: {
		get(name: string): string | null;
		toString(): string;
	};
}

export function hasRouteIntent(url: RouteIntentUrl, intent: RouteIntentDefinition): boolean {
	return url.pathname === intent.pathname && url.searchParams.get(intent.param) === intent.value;
}

/** Remove a consumed intent while preserving unrelated query/filter params. */
export function pathWithoutRouteIntent(
	url: RouteIntentUrl,
	intent: RouteIntentDefinition
): string {
	const params = new URLSearchParams(url.searchParams.toString());
	if (params.get(intent.param) === intent.value) params.delete(intent.param);
	const query = params.toString();
	return query ? `${url.pathname}?${query}` : url.pathname;
}
