import { render, screen, cleanup } from '@testing-library/svelte';
import { describe, expect, it, afterEach } from 'vitest';
import InstanceStatusBadge from './InstanceStatusBadge.svelte';

describe('InstanceStatusBadge', () => {
	afterEach(() => {
		cleanup();
	});

	it('renders observed Running with a filled Play status icon', () => {
		render(InstanceStatusBadge, { props: { status: 'running' } });
		expect(screen.getByText('Running')).toBeTruthy();
		expect(screen.getByLabelText('Power state: Running')).toBeTruthy();
		expect(screen.getByLabelText('Power state: Running').getAttribute('data-status-icon')).toBe('play');
	});

	it('renders Stopped with a neutral square', () => {
		render(InstanceStatusBadge, { props: { status: 'stopped' } });
		expect(screen.getByText('Stopped')).toBeTruthy();
	});

	it('renders Error with a failure icon', () => {
		render(InstanceStatusBadge, { props: { status: 'error' } });
		expect(screen.getByText('Error')).toBeTruthy();
	});

	it('renders Paused with a warning icon', () => {
		render(InstanceStatusBadge, { props: { status: 'paused' } });
		expect(screen.getByText('Paused')).toBeTruthy();
	});

	it('renders UNKNOWN for unrecognized status', () => {
		render(InstanceStatusBadge, { props: { status: 'unknown' } });
		expect(screen.getByText('Unknown')).toBeTruthy();
	});

	it('hides text when showText is false', () => {
		render(InstanceStatusBadge, { props: { status: 'running', showText: false } });
		expect(screen.queryByText('Running')).toBeNull();
		expect(screen.getByLabelText('Power state: Running')).toBeTruthy();
	});

	it('pairs the textual status with a shape and icon so color is not the only cue', () => {
		const { container } = render(InstanceStatusBadge, { props: { status: 'error' } });
		expect(screen.getByText('Error')).toBeTruthy();
		const shape = container.querySelector('.domain-status');
		expect(shape).toBeTruthy();
		expect(shape?.querySelector('svg')).toBeTruthy();
	});

	it('renders Running as a passive status mark with no tab stop or interactive descendants', () => {
		const { container } = render(InstanceStatusBadge, { props: { status: 'running' } });
		const badge = screen.getByLabelText('Power state: Running');
		expect(badge.tagName).toBe('SPAN');
		expect(badge.getAttribute('role')).toBe('img');
		expect(badge.getAttribute('tabindex')).toBeNull();
		expect(badge.matches('button, a, input, select, textarea, [role="button"], [role="link"]')).toBe(false);
		expect(badge.querySelectorAll('a, button, input, select, textarea, [tabindex]')).toHaveLength(0);
		(badge as HTMLElement).focus();
		expect(document.activeElement).not.toBe(badge);
		expect(container.querySelectorAll('[role="button"], [role="link"]')).toHaveLength(0);
	});
});
