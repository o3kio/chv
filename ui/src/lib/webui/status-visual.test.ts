import { describe, expect, it } from 'vitest';
import { resolveStatusVisual } from './status-visual.ts';

describe('resolveStatusVisual', () => {
	it('reserves the filled green Play for observed Running power', () => {
		expect(resolveStatusVisual('power', 'running', 'observed')).toMatchObject({ icon: 'play', label: 'Running', tone: 'healthy' });
		expect(resolveStatusVisual('power', 'running', 'desired')).toMatchObject({ icon: 'help', label: 'Running (desired)', tone: 'unknown' });
	});

	it('keeps observed power, health, and task meanings separate', () => {
		expect(resolveStatusVisual('power', 'stopped')).toMatchObject({ icon: 'square', tone: 'unknown' });
		expect(resolveStatusVisual('health', 'degraded')).toMatchObject({ icon: 'alert', tone: 'degraded' });
		expect(resolveStatusVisual('task', 'running')).toMatchObject({ icon: 'progress', tone: 'degraded' });
		expect(resolveStatusVisual('task', 'succeeded')).toMatchObject({ icon: 'complete', tone: 'healthy' });
	});

	it('normalizes backend camel-case task states into readable labels and tones', () => {
		expect(resolveStatusVisual('task', 'RetryPending')).toMatchObject({ label: 'Retry pending', icon: 'pending', tone: 'warning' });
		expect(resolveStatusVisual('task', 'AwaitingOperatorInput')).toMatchObject({ label: 'Awaiting operator input', icon: 'pending', tone: 'warning' });
	});

	it('canonicalizes task aliases through shared task metadata', () => {
		expect(resolveStatusVisual('task', 'error')).toMatchObject({ icon: 'alert', tone: 'failed' });
		expect(resolveStatusVisual('task', 'stale')).toMatchObject({ icon: 'cancelled', tone: 'warning' });
		expect(resolveStatusVisual('task', 'superseded')).toMatchObject({ icon: 'cancelled', tone: 'warning' });
	});

	it('uses a neutral question mark for missing or unrecognized evidence', () => {
		expect(resolveStatusVisual('power', null, 'unknown')).toMatchObject({ icon: 'help', label: 'Not observed', tone: 'unknown' });
		expect(resolveStatusVisual('health', 'new-health-state').icon).toBe('help');
	});

	it('keeps a failed authority report visible without treating authority Running as observed', () => {
		expect(resolveStatusVisual('power', 'failed', 'authority')).toMatchObject({ icon: 'alert', tone: 'failed' });
		expect(resolveStatusVisual('power', 'running', 'authority').icon).toBe('help');
	});
});
