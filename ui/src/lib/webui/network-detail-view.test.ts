import { describe, expect, it } from 'vitest';
import {
	networkAlertsPresentation,
	networkExposureRowTone,
	networkExposureTone
} from './network-detail-view.ts';

describe('network-detail-view', () => {
	it('never maps private or missing exposure to a healthy tone', () => {
		expect(networkExposureTone('private')).toBe('unknown');
		expect(networkExposureTone('')).toBe('unknown');
		expect(networkExposureTone(null)).toBe('unknown');
		expect(networkExposureTone(undefined)).toBe('unknown');
		expect(networkExposureTone('unrecognized')).toBe('unknown');
		expect(networkExposureTone('nat')).toBe('warning');
		expect(networkExposureTone('public')).toBe('degraded');
		expect(
			['private', 'nat', 'public', '', null, undefined, 'unrecognized'].some(
				(value) => networkExposureTone(value) === 'healthy'
			)
		).toBe(false);
	});

	it('keeps summary row tones consistent with header exposure tones', () => {
		expect(networkExposureRowTone('private')).toBe('neutral');
		expect(networkExposureRowTone('')).toBe('neutral');
		expect(networkExposureRowTone('unrecognized')).toBe('neutral');
		expect(networkExposureRowTone('nat')).toBe('warning');
		expect(networkExposureRowTone('public')).toBe('degraded');
	});

	it('reports missing alert counts honestly while preserving explicit zero and values', () => {
		expect(networkAlertsPresentation(undefined)).toEqual({
			value: 'Not available',
			subtext: 'The network detail endpoint did not report an alert count.'
		});
		expect(networkAlertsPresentation(null)).toEqual({
			value: 'Not available',
			subtext: 'The network detail endpoint did not report an alert count.'
		});
		expect(networkAlertsPresentation(0)).toEqual({
			value: '0',
			subtext: 'No alerts reported.'
		});
		expect(networkAlertsPresentation([])).toEqual({
			value: '0',
			subtext: 'No alerts reported.'
		});
		expect(networkAlertsPresentation(3)).toEqual({
			value: '3',
			subtext: 'Reported by the network detail endpoint.'
		});
		expect(networkAlertsPresentation([{}, {}])).toEqual({
			value: '2',
			subtext: 'Reported by the network detail endpoint.'
		});
	});
});
