import { afterEach, describe, expect, it } from 'vitest';
import {
	ROUTE_INTENTS,
	applyRouteIntentToHref,
	currentRouteIntentHref,
	hasRouteIntent,
	pathWithoutRouteIntent,
	routeIntentHref
} from './route-intent.ts';

describe('route/query form intents', () => {
	afterEach(() => {
		window.history.replaceState({}, '', '/');
	});

	it('builds documented create/import URLs', () => {
		expect(routeIntentHref(ROUTE_INTENTS.createInstance)).toBe('/vms?create=1');
		expect(routeIntentHref(ROUTE_INTENTS.createNetwork)).toBe('/networks?create=1');
		expect(routeIntentHref(ROUTE_INTENTS.createVolume)).toBe('/volumes?create=1');
		expect(routeIntentHref(ROUTE_INTENTS.importImage)).toBe('/images?import=1');
	});

	it('preserves list filters when opening an intent on the same list page', () => {
		const current = new URL('http://localhost/vms?query=web&powerState=running');
		expect(routeIntentHref(ROUTE_INTENTS.createInstance, current)).toBe(
			'/vms?query=web&powerState=running&create=1'
		);
		expect(
			routeIntentHref(
				ROUTE_INTENTS.createInstance,
				new URL('http://localhost/vms?query=web&create=0')
			)
		).toBe('/vms?query=web&create=1');
		// Different destination pages never inherit unrelated list filters.
		expect(
			routeIntentHref(ROUTE_INTENTS.createInstance, new URL('http://localhost/nodes?query=web'))
		).toBe('/vms?create=1');
	});

	it('resolves command action hrefs with current-page filters only for matching intents', () => {
		const current = new URL('http://localhost/vms?query=web&powerState=running');
		expect(applyRouteIntentToHref('/vms?create=1', current)).toBe(
			'/vms?query=web&powerState=running&create=1'
		);
		expect(applyRouteIntentToHref('/vms', current)).toBe('/vms');
		expect(applyRouteIntentToHref('/nodes', current)).toBe('/nodes');

		window.history.replaceState({}, '', '/vms?query=web&powerState=running');
		expect(currentRouteIntentHref(ROUTE_INTENTS.createInstance)).toBe(
			'/vms?query=web&powerState=running&create=1'
		);
	});

	it('matches only the intended pathname and value', () => {
		const url = new URL('http://localhost/vms?create=1&query=web');
		expect(hasRouteIntent(url, ROUTE_INTENTS.createInstance)).toBe(true);
		expect(hasRouteIntent(new URL('http://localhost/vms?create=0'), ROUTE_INTENTS.createInstance)).toBe(
			false
		);
		expect(hasRouteIntent(new URL('http://localhost/vms'), ROUTE_INTENTS.createInstance)).toBe(false);
		expect(hasRouteIntent(new URL('http://localhost/nodes?create=1'), ROUTE_INTENTS.createInstance)).toBe(
			false
		);
	});

	it('removes only the consumed intent and preserves filters', () => {
		const url = new URL('http://localhost/vms?create=1&query=web&powerState=running');
		expect(pathWithoutRouteIntent(url, ROUTE_INTENTS.createInstance)).toBe(
			'/vms?query=web&powerState=running'
		);
		expect(
			pathWithoutRouteIntent(new URL('http://localhost/vms?create=1'), ROUTE_INTENTS.createInstance)
		).toBe('/vms');
	});
});
