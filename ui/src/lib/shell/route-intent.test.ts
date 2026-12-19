import { describe, expect, it } from 'vitest';
import {
	ROUTE_INTENTS,
	hasRouteIntent,
	pathWithoutRouteIntent,
	routeIntentHref
} from './route-intent.ts';

describe('route/query form intents', () => {
	it('builds documented create/import URLs', () => {
		expect(routeIntentHref(ROUTE_INTENTS.createInstance)).toBe('/vms?create=1');
		expect(routeIntentHref(ROUTE_INTENTS.createNetwork)).toBe('/networks?create=1');
		expect(routeIntentHref(ROUTE_INTENTS.createVolume)).toBe('/volumes?create=1');
		expect(routeIntentHref(ROUTE_INTENTS.importImage)).toBe('/images?import=1');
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
