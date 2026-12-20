import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';

vi.mock('$app/env/public', () => ({
	PUBLIC_CHV_API_BASE_URL: ''
}));

vi.mock('$app/navigation', () => ({
	goto: vi.fn(),
	refreshAll: vi.fn()
}));

vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn(() => 'test-token'),
	clearToken: vi.fn()
}));

vi.mock('#lib/bff/architectures.ts', async () => {
	const actual = await vi.importActual<typeof import('#lib/bff/architectures.ts')>(
		'#lib/bff/architectures.ts'
	);
	return {
		...actual,
		getNetboxConfig: vi.fn(),
		upsertNetboxConfig: vi.fn(),
		deleteNetboxConfig: vi.fn(),
		netboxDryRun: vi.fn(),
		exportNetbox: vi.fn(),
		listNetboxRuns: vi.fn(),
		getNetboxRun: vi.fn(),
		retryNetboxRun: vi.fn()
	};
});

import NetboxPanel from './NetboxPanel.svelte';
import {
	getNetboxConfig,
	listNetboxRuns,
	upsertNetboxConfig,
	StaleVersionError,
	type Architecture,
	type NetboxConfig,
	type NetboxRunSummary
} from '#lib/bff/architectures.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import { architectureNetboxStore } from '#lib/stores/architecture-netbox-store.svelte.ts';
import { toast } from '#lib/stores/toast.svelte.ts';

function arch(id: string, version = 1): Architecture {
	return {
		id,
		name: `name-${id}`,
		display_name: `Display ${id}`,
		description: null,
		environment: 'staging',
		status: 'applied',
		owner_user_id: null,
		last_validation_status: 'passed',
		last_fleet_check_status: null,
		version_number: version,
		created_at: '2026-10-08T09:00:00Z',
		updated_at: '2026-10-08T09:00:00Z',
		archived_at: null
	};
}

function config(id: string, endpoint: string): NetboxConfig {
	return {
		architecture_id: id,
		endpoint,
		token_secret_ref: `netbox-${id}`,
		token_set: true,
		retention_policy: 'mark_stale',
		enable_post_apply: true,
		custom_field_prefix: 'chv_',
		site_name: 'dc1',
		updated_at: '2026-10-08T09:00:00Z'
	};
}

const CONFIG_A = config('arch-1', 'https://netbox-a.example.internal');
const CONFIG_B = config('arch-2', 'https://netbox-b.example.internal');
const RUN_A: NetboxRunSummary = {
	id: 'netrun-a',
	architecture_id: 'arch-1',
	trigger: 'manual',
	status: 'succeeded',
	mode: 'export',
	summary: { create: 1, update: 0, no_op: 0, conflict: 0, stale: 0 },
	error_message: null,
	attempt_count: 1,
	requested_by: null,
	started_at: '2026-10-08T09:01:00Z',
	finished_at: '2026-10-08T09:01:05Z',
	created_at: '2026-10-08T09:01:00Z'
};

describe('NetboxPanel architecture isolation', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
		vi.spyOn(toast, 'success').mockImplementation(() => {});
		vi.spyOn(toast, 'error').mockImplementation(() => {});
		vi.spyOn(liveState, 'invalidateAndRefresh').mockResolvedValue(undefined);
		architectureNetboxStore.reset();
	});

	afterEach(() => {
		cleanup();
		architectureNetboxStore.reset();
	});

	it('never renders a prior architecture state when a fresh panel fails to load B', async () => {
		vi.mocked(getNetboxConfig).mockResolvedValueOnce(CONFIG_A);
		vi.mocked(listNetboxRuns).mockResolvedValueOnce([RUN_A]);
		await architectureNetboxStore.loadConfig('arch-1');
		await architectureNetboxStore.loadRuns('arch-1');
		expect(architectureNetboxStore.config).toEqual(CONFIG_A);
		expect(architectureNetboxStore.runs).toEqual([RUN_A]);

		let rejectConfig!: (error: unknown) => void;
		let resolveRuns!: (runs: NetboxRunSummary[]) => void;
		vi.mocked(getNetboxConfig).mockReturnValueOnce(
			new Promise((_resolve, reject) => (rejectConfig = reject))
		);
		vi.mocked(listNetboxRuns).mockReturnValueOnce(
			new Promise((resolve) => (resolveRuns = resolve))
		);

		const { getByTestId, queryByTestId, queryByText } = render(NetboxPanel, {
			props: { architecture: arch('arch-2', 2), onStaleVersion: vi.fn() }
		});

		await waitFor(() => expect(getByTestId('netbox-config-loading')).toBeTruthy());
		await tick();
		expect(queryByTestId('netbox-endpoint-input')).toBeNull();
		expect(queryByText(CONFIG_A.endpoint)).toBeNull();
		expect(queryByTestId('netbox-run-row')).toBeNull();
		expect(queryByText('netrun-a')).toBeNull();
		expect(architectureNetboxStore.config).toBeNull();
		expect(architectureNetboxStore.runs).toEqual([]);

		rejectConfig(new Error('B config failed'));
		resolveRuns([]);
		await waitFor(() => expect(getByTestId('netbox-config-error-banner')).toBeTruthy());
		const errorBanner = getByTestId('netbox-config-error-banner');
		expect(errorBanner.textContent).toContain('B config failed');
		expect(queryByText(CONFIG_A.endpoint)).toBeNull();
		const endpointInput = getByTestId('netbox-endpoint-input') as HTMLInputElement;
		expect(endpointInput.value).toBe('');
		expect(endpointInput.value).not.toBe(CONFIG_A.endpoint);
		expect((getByTestId('netbox-secret-ref-input') as HTMLInputElement).value).toBe(
			'netbox-arch-2'
		);
		expect(getByTestId('netbox-config-expected-version').textContent).toContain('2');
		expect(queryByTestId('netbox-run-row')).toBeNull();
		await waitFor(() => expect(getByTestId('netbox-runs-empty')).toBeTruthy());

		vi.mocked(upsertNetboxConfig).mockResolvedValueOnce(CONFIG_B);
		await fireEvent.input(getByTestId('netbox-endpoint-input'), {
			target: { value: 'https://netbox-b-new.example.internal' }
		});
		await fireEvent.submit(getByTestId('netbox-config-form'));
		await waitFor(() => expect(upsertNetboxConfig).toHaveBeenCalled());
		expect(upsertNetboxConfig).toHaveBeenLastCalledWith(
			expect.objectContaining({
				id: 'arch-2',
				expected_version: 2,
				endpoint: 'https://netbox-b-new.example.internal',
				token_secret_ref: 'netbox-arch-2'
			}),
			'test-token'
		);
		expect(upsertNetboxConfig).not.toHaveBeenCalledWith(
			expect.objectContaining({
				id: 'arch-2',
				endpoint: CONFIG_A.endpoint
			}),
			expect.anything()
		);
	});

	it('keeps A hidden while B loading is delayed, then renders B config and runs', async () => {
		vi.mocked(getNetboxConfig).mockResolvedValueOnce(CONFIG_A);
		vi.mocked(listNetboxRuns).mockResolvedValueOnce([RUN_A]);
		await architectureNetboxStore.loadConfig('arch-1');
		await architectureNetboxStore.loadRuns('arch-1');

		let resolveConfig!: (value: NetboxConfig | null) => void;
		let resolveRuns!: (runs: NetboxRunSummary[]) => void;
		vi.mocked(getNetboxConfig).mockReturnValueOnce(
			new Promise((resolve) => (resolveConfig = resolve))
		);
		vi.mocked(listNetboxRuns).mockReturnValueOnce(
			new Promise((resolve) => (resolveRuns = resolve))
		);
		const RUN_B: NetboxRunSummary = {
			...RUN_A,
			id: 'netrun-b',
			architecture_id: 'arch-2',
			summary: { create: 0, update: 2, no_op: 0, conflict: 0, stale: 0 }
		};
		const { getByTestId, queryByTestId, queryByText } = render(NetboxPanel, {
			props: { architecture: arch('arch-2', 4), onStaleVersion: vi.fn() }
		});

		await waitFor(() => expect(getByTestId('netbox-config-loading')).toBeTruthy());
		expect(queryByTestId('netbox-endpoint-input')).toBeNull();
		expect(queryByText(CONFIG_A.endpoint)).toBeNull();
		expect(queryByText('netrun-a')).toBeNull();

		resolveConfig(CONFIG_B);
		resolveRuns([RUN_B]);
		await waitFor(() =>
			expect((getByTestId('netbox-endpoint-input') as HTMLInputElement).value).toBe(
				CONFIG_B.endpoint
			)
		);
		expect(getByTestId('netbox-config-expected-version').textContent).toContain('4');
		expect(queryByText(CONFIG_A.endpoint)).toBeNull();
		await waitFor(() =>
			expect(getByTestId('netbox-run-row').textContent).toContain('2 update')
		);
		expect(getByTestId('netbox-run-row').textContent).not.toContain('1 create');
	});

	it('drops a deferred stale-version conflict from A after switching to B', async () => {
		vi.mocked(getNetboxConfig).mockImplementation(async (id: string) =>
			id === 'arch-1' ? CONFIG_A : CONFIG_B
		);
		vi.mocked(listNetboxRuns).mockResolvedValue([]);
		const onStaleVersion = vi.fn();
		const { getByTestId, queryByTestId, rerender } = render(NetboxPanel, {
			props: { architecture: arch('arch-1', 3), onStaleVersion }
		});
		await waitFor(() =>
			expect((getByTestId('netbox-endpoint-input') as HTMLInputElement).value).toBe(
				CONFIG_A.endpoint
			)
		);

		let rejectSave!: (error: unknown) => void;
		vi.mocked(upsertNetboxConfig).mockReturnValueOnce(
			new Promise((_resolve, reject) => (rejectSave = reject))
		);
		await fireEvent.submit(getByTestId('netbox-config-form'));
		await waitFor(() =>
			expect(upsertNetboxConfig).toHaveBeenCalledWith(
				expect.objectContaining({ id: 'arch-1', expected_version: 3 }),
				'test-token'
			)
		);

		await rerender({ architecture: arch('arch-2', 7), onStaleVersion });
		await waitFor(() =>
			expect((getByTestId('netbox-endpoint-input') as HTMLInputElement).value).toBe(
				CONFIG_B.endpoint
			)
		);
		expect(getByTestId('netbox-config-expected-version').textContent).toContain('7');

		rejectSave(new StaleVersionError('arch-1', 3, 'stale A', 'PLAN_EXPIRED'));
		await waitFor(() => expect(toast.error).toHaveBeenCalled());
		await tick();

		expect(onStaleVersion).not.toHaveBeenCalled();
		expect(architectureNetboxStore.config).toEqual(CONFIG_B);
		expect((getByTestId('netbox-endpoint-input') as HTMLInputElement).value).toBe(
			CONFIG_B.endpoint
		);
		expect(getByTestId('netbox-config-expected-version').textContent).toContain('7');
		expect(queryByTestId('stale-version-banner')).toBeNull();
	});

	it('drops a deferred save success from A without overwriting B config or drafts', async () => {
		vi.mocked(getNetboxConfig).mockImplementation(async (id: string) =>
			id === 'arch-1' ? CONFIG_A : CONFIG_B
		);
		vi.mocked(listNetboxRuns).mockResolvedValue([]);
		const onStaleVersion = vi.fn();
		const { getByTestId, rerender } = render(NetboxPanel, {
			props: { architecture: arch('arch-1', 3), onStaleVersion }
		});
		await waitFor(() =>
			expect((getByTestId('netbox-endpoint-input') as HTMLInputElement).value).toBe(
				CONFIG_A.endpoint
			)
		);

		let resolveSave!: (value: NetboxConfig) => void;
		vi.mocked(upsertNetboxConfig).mockReturnValueOnce(
			new Promise((resolve) => (resolveSave = resolve))
		);
		await fireEvent.submit(getByTestId('netbox-config-form'));
		await waitFor(() => expect(upsertNetboxConfig).toHaveBeenCalled());

		await rerender({ architecture: arch('arch-2', 7), onStaleVersion });
		await waitFor(() =>
			expect((getByTestId('netbox-endpoint-input') as HTMLInputElement).value).toBe(
				CONFIG_B.endpoint
			)
		);

		resolveSave({ ...CONFIG_A, endpoint: 'https://saved-a.example.internal' });
		await waitFor(() => expect(liveState.invalidateAndRefresh).toHaveBeenCalled());
		await tick();

		expect(architectureNetboxStore.config).toEqual(CONFIG_B);
		expect((getByTestId('netbox-endpoint-input') as HTMLInputElement).value).toBe(
			CONFIG_B.endpoint
		);
		expect(onStaleVersion).not.toHaveBeenCalled();
	});
});
