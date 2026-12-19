import { cleanup, render, screen, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const liveStateMock = vi.hoisted(() => ({
	authExpired: false,
	authEpoch: 0,
	markAuthExpired: vi.fn()
}));

vi.mock('#lib/stores/live-state.svelte.ts', () => ({
	liveState: liveStateMock
}));

vi.mock('#lib/bff/monitoring.ts', () => ({
	getMonitoringHealth: vi.fn()
}));

import { getMonitoringHealth } from '#lib/bff/monitoring.ts';
import MonitoringHealthCard from './MonitoringHealthCard.svelte';

describe('MonitoringHealthCard timers and auth expiry', () => {
	beforeEach(() => {
		liveStateMock.authExpired = false;
		liveStateMock.authEpoch = 0;
		liveStateMock.markAuthExpired.mockReset();
		vi.mocked(getMonitoringHealth).mockReset();
	});

	function expireAndRelogin() {
		liveStateMock.authExpired = true;
		liveStateMock.authEpoch += 1;
		liveStateMock.authExpired = false;
		liveStateMock.authEpoch += 1;
	}

	afterEach(() => {
		cleanup();
		vi.useRealTimers();
		vi.restoreAllMocks();
	});

	it('does not schedule polling when mounted after auth expiry', async () => {
		liveStateMock.authExpired = true;
		const setIntervalSpy = vi.spyOn(window, 'setInterval');
		render(MonitoringHealthCard);
		await Promise.resolve();
		expect(getMonitoringHealth).not.toHaveBeenCalled();
		// Only the independent age clock interval is created.
		expect(setIntervalSpy).toHaveBeenCalledTimes(1);
	});

	it('ignores a monitoring response that settles after auth expiry and stops polling', async () => {
		let resolveHealth: (value: unknown) => void = () => {};
		vi.mocked(getMonitoringHealth).mockReturnValueOnce(
			new Promise((resolve) => {
				resolveHealth = resolve;
			}) as any
		);
		render(MonitoringHealthCard);
		await waitFor(() => expect(getMonitoringHealth).toHaveBeenCalledTimes(1));
		liveStateMock.authExpired = true;
		resolveHealth({
			schema_version: 1,
			available: true,
			last_ingest_at_ms: Date.now(),
			generated_at_ms: Date.now()
		});
		await Promise.resolve();
		await Promise.resolve();
		expect(screen.queryByTestId('monitoring-last-observed')).toBeNull();
		expect(screen.queryByTestId('monitoring-stale')).toBeNull();
		expect(screen.queryByText('Operational')).toBeNull();
	});

	it('ignores a monitoring failure that settles after auth expiry', async () => {
		let rejectHealth: (reason: unknown) => void = () => {};
		vi.mocked(getMonitoringHealth).mockReturnValueOnce(
			new Promise((_resolve, reject) => {
				rejectHealth = reject;
			}) as any
		);
		render(MonitoringHealthCard);
		await waitFor(() => expect(getMonitoringHealth).toHaveBeenCalledTimes(1));
		liveStateMock.authExpired = true;
		rejectHealth(new Error('network down'));
		await Promise.resolve();
		await Promise.resolve();
		expect(liveStateMock.markAuthExpired).not.toHaveBeenCalled();
		expect(screen.queryByTestId('monitoring-stale')).toBeNull();
		expect(screen.queryByText('Unreachable')).toBeNull();
	});

	it('ignores a pending success that settles after auth expiry and re-login', async () => {
		let resolveHealth: (value: unknown) => void = () => {};
		vi.mocked(getMonitoringHealth).mockReturnValueOnce(
			new Promise((resolve) => {
				resolveHealth = resolve;
			}) as any
		);
		render(MonitoringHealthCard);
		await waitFor(() => expect(getMonitoringHealth).toHaveBeenCalledTimes(1));
		expireAndRelogin();
		resolveHealth({
			schema_version: 1,
			available: true,
			last_ingest_at_ms: Date.now(),
			generated_at_ms: Date.now()
		});
		await Promise.resolve();
		await Promise.resolve();
		expect(liveStateMock.authExpired).toBe(false);
		expect(screen.queryByTestId('monitoring-last-observed')).toBeNull();
		expect(screen.queryByTestId('monitoring-stale')).toBeNull();
		expect(screen.queryByText('Operational')).toBeNull();
	});

	it('ignores a pending failure and late 401 after auth expiry and re-login', async () => {
		let rejectHealth: (reason: unknown) => void = () => {};
		vi.mocked(getMonitoringHealth).mockReturnValueOnce(
			new Promise((_resolve, reject) => {
				rejectHealth = reject;
			}) as any
		);
		const first = render(MonitoringHealthCard);
		await waitFor(() => expect(getMonitoringHealth).toHaveBeenCalledTimes(1));
		expireAndRelogin();
		rejectHealth(new Error('old session offline'));
		await Promise.resolve();
		await Promise.resolve();
		expect(liveStateMock.markAuthExpired).not.toHaveBeenCalled();
		expect(screen.queryByTestId('monitoring-stale')).toBeNull();
		expect(screen.queryByText('Unreachable')).toBeNull();
		first.unmount();

		let reject401: (reason: unknown) => void = () => {};
		vi.mocked(getMonitoringHealth).mockReturnValueOnce(
			new Promise((_resolve, reject) => {
				reject401 = reject;
			}) as any
		);
		render(MonitoringHealthCard);
		await waitFor(() => expect(getMonitoringHealth).toHaveBeenCalledTimes(2));
		expireAndRelogin();
		reject401(Object.assign(new Error('unauthorized'), { status: 401 }));
		await Promise.resolve();
		await Promise.resolve();
		expect(liveStateMock.markAuthExpired).not.toHaveBeenCalled();
		expect(liveStateMock.authExpired).toBe(false);
		expect(screen.queryByTestId('monitoring-stale')).toBeNull();
		expect(screen.queryByText('Unreachable')).toBeNull();
	});

	it('ticks its clock independently of a hung request and surfaces staleness', async () => {
		vi.useFakeTimers();
		vi.setSystemTime(2_000_000);
		vi.mocked(getMonitoringHealth).mockResolvedValueOnce({
			schema_version: 1,
			available: true,
			last_ingest_at_ms: 2_000_000,
			generated_at_ms: 2_000_000
		} as any);
		render(MonitoringHealthCard);
		await Promise.resolve();
		await tick();
		expect(screen.getByTestId('monitoring-last-observed').textContent).toContain('0s ago');

		// All later polls hang; ages and stale classification must keep advancing.
		vi.mocked(getMonitoringHealth).mockImplementation(() => new Promise(() => {}) as any);
		await vi.advanceTimersByTimeAsync(30_000);
		await tick();
		expect(screen.getByTestId('monitoring-last-observed').textContent).toContain('30s ago');
		expect(screen.queryByTestId('monitoring-stale')).toBeNull();

		await vi.advanceTimersByTimeAsync(61_000);
		await tick();
		expect(screen.getByTestId('monitoring-stale')).toBeTruthy();
		expect(screen.getByTestId('monitoring-last-observed').textContent).toContain('1m ago');
	});
});
