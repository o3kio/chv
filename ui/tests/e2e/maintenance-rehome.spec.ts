import { test, expect, type Page } from '@playwright/test';
import {
	loginAsAdmin,
	mockApiResponse,
	mockImages,
	mockNetworks,
	mockNodeDetail,
	mockNodes,
	mockOverview,
	mockVms,
	waitForHydration
} from './helpers';

const EMPTY_REHOME = {
	node_id: 'node-1',
	summary: {
		unresolved_plan: false,
		unresolved_plan_id: null,
		unresolved_plan_state: null,
		blocks_maintenance_entry: false,
		plan_count: 0,
		returned_plan_count: 0,
		blocked_entry_count: 0,
		needs_attention_entry_count: 0,
		in_flight_entry_count: 0,
		non_terminal_migration_count: 0
	},
	limit: 20,
	truncated: false,
	plans: []
};

const BLOCKED_REHOME = {
	node_id: 'node-1',
	summary: {
		unresolved_plan: true,
		unresolved_plan_id: 'plan-1',
		unresolved_plan_state: 'Blocked',
		blocks_maintenance_entry: true,
		plan_count: 1,
		returned_plan_count: 1,
		blocked_entry_count: 1,
		needs_attention_entry_count: 0,
		in_flight_entry_count: 0,
		non_terminal_migration_count: 0
	},
	limit: 20,
	truncated: false,
	plans: [
		{
			plan_id: 'plan-1',
			node_id: 'node-1',
			target_node_id: 'node-2',
			state: 'Blocked',
			allow_workload_stop: false,
			requested_by: 'u-ops',
			requested_at: '2026-12-26T10:00:00Z',
			reason: 'kernel upgrade',
			operation_id: 'op-plan-1',
			refusal_code: 'MIGRATION_DEST_CAPACITY',
			refusal_reason: 'destination lacks memory headroom',
			error_message: null,
			generation: 2,
			node_empty_proof: {
				present: false,
				observed_at_ms: null,
				recorded_at: null,
				fresh_until_ms: null,
				evidence: null,
				evidence_truncated: false
			},
			cancel_requested_at: null,
			cancel_requested_by: null,
			cancel_reason: null,
			cancelled_at: null,
			cancelled_by: null,
			resolved_at: null,
			resolved_by: null,
			resolution_reason: null,
			resumed_at: null,
			resumed_by: null,
			resume_reason: null,
			updated_by: 'u-ops',
			created_at: '2026-12-26T10:00:00Z',
			updated_at: '2026-12-26T10:01:00Z',
			completed_at: null,
			entry_count: 1,
			returned_entry_count: 1,
			entries_truncated: false,
			entries: [
				{
					plan_id: 'plan-1',
					vm_id: 'vm-1',
					state: 'Blocked',
					destination_node_id: null,
					migration_id: null,
					operation_id: null,
					placement_generation: null,
					source_expected_vm_version: null,
					destination_expected_vm_version: null,
					handoff_epoch: null,
					preflight_report: { present: true, report: { eligible: false }, truncated: false },
					refusal_code: 'MIGRATION_CPU_INCOMPATIBLE',
					refusal_reason: 'cpu_baseline mismatch',
					error_message: null,
					requested_by: 'u-ops',
					updated_by: 'u-ops',
					resolved_at: null,
					resolved_by: null,
					resolution_reason: null,
					cancelled_at: null,
					cancelled_by: null,
					cancel_reason: null,
					started_at: null,
					completed_at: null,
					created_at: '2026-12-26T10:00:00Z',
					updated_at: '2026-12-26T10:00:00Z',
					generation: 1
				}
			]
		}
	]
};

async function loginAsRole(page: Page, role: string) {
	await page.context().addCookies([
		{ name: 'chv_logged_in', value: '1', domain: 'localhost', path: '/', sameSite: 'Strict' },
		{ name: 'chv_role', value: role, domain: 'localhost', path: '/', sameSite: 'Strict' }
	]);
}

async function maintenanceMocks(
	page: Page,
	options: {
		rehome?: unknown;
		rehomeFor?: () => unknown;
		mutation?: {
			status?: number;
			body: unknown;
			onAccepted?: () => void;
		};
	} = {}
) {
	await mockApiResponse(page, '**/v1/overview', mockOverview);
	await mockApiResponse(page, '**/v1/nodes/get', mockNodeDetail);
	await mockApiResponse(page, '**/v1/nodes', mockNodes);
	await mockApiResponse(page, '**/v1/maintenance', {
		windows: [],
		nodes: [],
		pending_actions: 0
	});
	await mockApiResponse(page, '**/v1/vms', mockVms);
	await mockApiResponse(page, '**/v1/images', mockImages);
	await mockApiResponse(page, '**/v1/networks', mockNetworks);
	await page.route('**/v1/nodes/node-1/rehome', async (route) => {
		const body = options.rehomeFor ? options.rehomeFor() : (options.rehome ?? EMPTY_REHOME);
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify(body)
		});
	});
	const mutations: Array<Record<string, unknown>> = [];
	if (options.mutation) {
		await page.route('**/v1/nodes/mutate', async (route) => {
			const body = route.request().postDataJSON() as Record<string, unknown>;
			mutations.push(body);
			const status = options.mutation?.status ?? 200;
			if (status >= 200 && status < 300) options.mutation?.onAccepted?.();
			await route.fulfill({
				status,
				contentType: 'application/json',
				body: JSON.stringify(options.mutation?.body ?? {})
			});
		});
	}
	return mutations;
}

test.describe('Maintenance re-home/drain integration', () => {
	test.beforeEach(async ({ page }) => {
		await loginAsAdmin(page);
	});

	test('shows read-only persisted re-home status and truthful non-claims on demand', async ({
		page
	}) => {
		await maintenanceMocks(page, { rehome: BLOCKED_REHOME });
		await page.goto('/maintenance');
		await waitForHydration(page);
		await expect(page.getByText(/Windows are coordination records/i)).toBeVisible();
		await expect(
			page.getByText(/no automatic evacuation or HA\s+failover/i)
		).toBeVisible();
		await expect(
			page.getByText(/plan cancel, resume, or retry controls are\s+not exposed/i)
		).toBeVisible();

		const status = page.getByTestId('rehome-status-node-1');
		await expect(status).toContainText('Load persisted re-home plan and drain evidence');
		await expect(status).not.toContainText('plan-1');

		await page.getByRole('button', { name: 'Re-home status for hv-01' }).click();
		await expect(status).toContainText('Unresolved plan plan-1 (Blocked).');
		await expect(status).toContainText('Enter maintenance is blocked for this host');
		await expect(status).toContainText('unresolved plan (plan-1 · Blocked)');
		await expect(status).toContainText('Reason: kernel upgrade');
		await expect(status).toContainText('Target host: node-2');
		await expect(status).toContainText('MIGRATION_DEST_CAPACITY');
		await expect(status.getByTestId('rehome-entry')).toContainText('vm-1 · Blocked');
		await expect(status.getByTestId('rehome-entry')).toContainText('MIGRATION_CPU_INCOMPATIBLE');
		await expect(status).toContainText('never predicts or optimistically applies');
		await expect(status.getByRole('button', { name: /cancel|resume|retry/i })).toHaveCount(0);
	});

	test('viewer can read re-home status while host actions stay gated', async ({ page }) => {
		await loginAsRole(page, 'viewer');
		await maintenanceMocks(page, { rehome: BLOCKED_REHOME });
		await page.goto('/maintenance');
		await waitForHydration(page);
		await expect(page.getByText('Requires operator or admin role')).toHaveCount(2);
		await expect(page.getByRole('button', { name: /Drain host/ })).toBeDisabled();
		await expect(page.getByRole('button', { name: /Enter maintenance/ })).toBeDisabled();
		const rehome = page.getByRole('button', { name: 'Re-home status for hv-01' });
		await expect(rehome).toBeEnabled();
		await rehome.click();
		await expect(page.getByTestId('rehome-status-node-1')).toContainText(
			'Unresolved plan plan-1 (Blocked).'
		);
	});

	test('enter-maintenance dialog surfaces blocked plan and cancel does not mutate', async ({
		page
	}) => {
		const mutations = await maintenanceMocks(page, {
			rehome: BLOCKED_REHOME,
			mutation: { body: { accepted: true, task_id: 't1', node_id: 'node-1', summary: 'ok' } }
		});
		await page.goto('/maintenance');
		await waitForHydration(page);
		await page.getByRole('button', { name: 'Enter maintenance' }).click();
		const dialog = page.getByRole('dialog');
		await expect(dialog).toBeVisible();
		await expect(dialog).toContainText('blocks Enter maintenance');
		await expect(dialog).toContainText('plan-1 · Blocked');
		await dialog.getByRole('button', { name: 'Cancel', exact: true }).click();
		await expect(dialog).toHaveCount(0);
		expect(mutations).toHaveLength(0);
		await expect(page.getByTestId('rehome-status-node-1')).toContainText(
			'Unresolved plan plan-1 (Blocked).'
		);
		await page.getByRole('button', { name: 'Remove host' }).click();
		const removeDialog = page.getByRole('dialog');
		await expect(removeDialog).toBeVisible();
		await expect(removeDialog).not.toContainText('blocks Enter maintenance');
		await expect(removeDialog).not.toContainText('Checking persisted re-home status');
		await removeDialog.getByRole('button', { name: 'Cancel', exact: true }).click();
		await expect(removeDialog).toHaveCount(0);
	});

	test('DRAIN_BLOCKED refusal keeps the dialog, typed error, and persisted plan', async ({
		page
	}) => {
		const mutations = await maintenanceMocks(page, {
			rehome: BLOCKED_REHOME,
			mutation: {
				status: 409,
				body: {
					error: 'DRAIN_BLOCKED',
					code: 'DRAIN_BLOCKED',
					message:
						'node node-1 cannot enter maintenance while unresolved re-home plan plan-1; cancel or resolve the re-home plan/migration explicitly'
				}
			}
		});
		await page.goto('/maintenance');
		await waitForHydration(page);
		await page.getByRole('button', { name: 'Enter maintenance' }).click();
		const dialog = page.getByRole('dialog');
		await expect(dialog).toContainText('blocks Enter maintenance');
		await dialog.getByLabel(/Force maintenance while instances may still run/i).check();
		await dialog.getByPlaceholder(/kernel upgrade/i).fill('kernel upgrade');
		await dialog.getByRole('button', { name: 'Enter maintenance', exact: true }).click();

		await expect.poll(() => mutations.length).toBe(1);
		expect(mutations[0]).toMatchObject({
			node_id: 'node-1',
			action: 'enter_maintenance',
			allow_workload_stop: false,
			force: true,
			reason: 'kernel upgrade'
		});
		await expect(dialog.getByRole('alert')).toContainText('DRAIN_BLOCKED');
		await expect(dialog.getByRole('alert')).toContainText('unresolved re-home plan plan-1');
		await expect(dialog).toBeVisible();
		await dialog.getByRole('button', { name: 'Cancel', exact: true }).click();
		await expect(page.getByTestId('rehome-status-node-1')).toContainText('Blocked');
		await expect(page.getByTestId('rehome-status-node-1')).toContainText('plan-1');
		await expect(page.getByTestId('rehome-status-node-1')).toContainText(
			'Enter maintenance is blocked for this host'
		);
		await expect(page.getByText('node-1 · In maintenance')).toHaveCount(0);
	});

	test('accepted drain refreshes persisted re-home status instead of predicting plan state', async ({
		page
	}) => {
		let currentRehome: unknown = EMPTY_REHOME;
		const mutations = await maintenanceMocks(page, {
			rehomeFor: () => currentRehome,
			mutation: {
				body: {
					accepted: true,
					task_id: 'task-drain-1',
					node_id: 'node-1',
					summary: 'Drain accepted'
				},
				onAccepted: () => {
					currentRehome = BLOCKED_REHOME;
				}
			}
		});
		await page.goto('/maintenance');
		await waitForHydration(page);
		await page.getByRole('button', { name: 'Drain host' }).click();
		const dialog = page.getByRole('dialog');
		await expect(page.getByTestId('rehome-status-node-1')).toContainText(
			'No unresolved re-home plan'
		);
		await dialog
			.getByLabel(
				/On core-managed hosts, stop opt-in explicitly stops only preflight-refused or Blocked instances/i
			)
			.check();
		await dialog.getByRole('button', { name: 'Drain host', exact: true }).click();

		await expect.poll(() => mutations.length).toBe(1);
		expect(mutations[0]).toMatchObject({
			node_id: 'node-1',
			action: 'drain',
			allow_workload_stop: true,
			force: false,
			reason: ''
		});
		await expect(page.getByTestId('rehome-status-node-1')).toContainText(
			'Unresolved plan plan-1 (Blocked).'
		);
	});
});
