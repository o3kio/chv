import { test, expect, type Page, type Route } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { loginAsAdmin } from './helpers';

/**
 * Architecture Designer Phase 3 — Layer 2 fleet-consistency check tab.
 *
 * The fleet tab is always visible (not gated by the Phase-2 canvas flag) so
 * operators can trigger a check even on a Phase-1 imported topology. We use
 * the same `page.route(...)` interception strategy as
 * `architectures-canvas.spec.ts` so this suite does not depend on the Rust
 * BFF endpoint having compiled — only on the documented wire shape.
 *
 * Wire shape under test (matches Phase 1 + the `last_fleet_check_status`
 * column added in Phase 0):
 *   - List   -> `{ architectures: [...] }`
 *   - Get    -> `{ architecture, design_graph_json, latest_yaml }`
 *   - Update body is FLAT.
 *   - check-fleet -> `{ status, inventory_snapshot_id, checked_at, findings }`.
 */

type ArchStatus = 'draft' | 'applied' | 'archived';

interface MockArch {
	id: string;
	name: string;
	display_name: string | null;
	description: string | null;
	environment: string | null;
	status: ArchStatus;
	owner_user_id: string | null;
	last_validation_status: 'unknown' | 'passed' | 'failed' | null;
	last_fleet_check_status: 'unknown' | 'passed' | 'failed' | null;
	version_number: number;
	created_at: string;
	updated_at: string;
	archived_at: string | null;
}

interface FleetFinding {
	severity: 'error' | 'warning' | 'info';
	code: string;
	message: string;
	path: string;
	resource_ref: string | null;
	blocking: boolean;
	suggestion: string | null;
}

interface FleetCheckResponse {
	status: 'valid' | 'warning' | 'invalid';
	inventory_snapshot_id: string;
	checked_at: string;
	findings: FleetFinding[];
}

class FakeBackend {
	architectures: MockArch[] = [];
	private idCounter = 0;
	fleetResponse: FleetCheckResponse;
	designGraphJson: string | null = null;
	latestYaml: string | null = null;

	constructor(initialFleet: FleetCheckResponse) {
		this.fleetResponse = initialFleet;
	}

	create(input: {
		name: string;
		description?: string | null;
		environment?: string | null;
		display_name?: string | null;
	}): MockArch {
		this.idCounter += 1;
		const now = new Date().toISOString();
		const arch: MockArch = {
			id: `arch-${this.idCounter}`,
			name: input.name,
			display_name: input.display_name ?? null,
			description: input.description ?? null,
			environment: input.environment ?? null,
			status: 'draft',
			owner_user_id: null,
			last_validation_status: null,
			last_fleet_check_status: null,
			version_number: 1,
			created_at: now,
			updated_at: now,
			archived_at: null
		};
		this.architectures.push(arch);
		return arch;
	}

	get(id: string): MockArch | undefined {
		return this.architectures.find((a) => a.id === id);
	}
}

async function installArchitectureMocks(page: Page, backend: FakeBackend) {
	const json = (route: Route, status: number, body: unknown) =>
		route.fulfill({
			status,
			contentType: 'application/json',
			body: JSON.stringify(body)
		});

	await page.route('**/v1/architectures/list', async (route) => {
		await json(route, 200, { architectures: backend.architectures });
	});

	await page.route('**/v1/architectures/create', async (route) => {
		const body = route.request().postDataJSON() as {
			name: string;
			description?: string | null;
			environment?: string | null;
			display_name?: string | null;
		};
		const arch = backend.create(body);
		await json(route, 200, { architecture: arch });
	});

	await page.route('**/v1/architectures/get', async (route) => {
		const body = route.request().postDataJSON() as { id: string };
		const arch = backend.get(body.id);
		if (!arch) {
			await json(route, 404, { message: 'not found', code: 'NOT_FOUND' });
			return;
		}
		await json(route, 200, {
			architecture: arch,
			design_graph_json: backend.designGraphJson,
			latest_yaml: backend.latestYaml
		});
	});

	await page.route('**/v1/architectures/update', async (route) => {
		// Phase 3 fleet-check spec doesn't exercise updates; pass through with
		// a no-op success so any incidental refresh stays green.
		const body = route.request().postDataJSON() as { id: string };
		const arch = backend.get(body.id);
		if (!arch) {
			await json(route, 404, { message: 'not found', code: 'NOT_FOUND' });
			return;
		}
		await json(route, 200, { architecture: arch });
	});

	await page.route('**/v1/architectures/check-fleet', async (route) => {
		await json(route, 200, backend.fleetResponse);
	});

	await page.route('**/v1/architectures/validate', async (route) => {
		await json(route, 200, {
			status: 'valid',
			summary: { errors: 0, warnings: 0, info: 0 },
			findings: []
		});
	});

	// Sidebar fetches that must not 404.
	await page.route('**/v1/nodes', async (route) =>
		json(route, 200, { items: [], page: { page: 1, page_size: 50, total_items: 0 } })
	);
	await page.route('**/v1/vms', async (route) =>
		json(route, 200, { items: [], page: { page: 1, page_size: 50, total_items: 0 } })
	);
}

async function createArchitectureAndOpen(page: Page, name: string) {
	await page.goto('/architectures/new');
	await page.locator('#arch-name').fill(name);
	await page.locator('#arch-environment').selectOption('development');
	await page.getByRole('button', { name: /create architecture/i }).click();
	await expect(page).toHaveURL(/\/architectures\/arch-1$/);
}

const HAPPY_FLEET: FleetCheckResponse = {
	status: 'valid',
	inventory_snapshot_id: 'snap-1',
	checked_at: new Date().toISOString(),
	findings: []
};

const BLOCKED_FLEET: FleetCheckResponse = {
	status: 'invalid',
	inventory_snapshot_id: 'snap-2',
	checked_at: new Date().toISOString(),
	findings: [
		{
			severity: 'error',
			code: 'INSUFFICIENT_MEMORY',
			message: 'host lacks 32GB RAM',
			path: 'instances[0]',
			resource_ref: 'instance/web',
			blocking: true,
			suggestion: 'reduce instance memory or pick a larger host'
		}
	]
};

test.describe('Architecture Designer — Phase 3 fleet check', () => {
	test('happy-path: refresh inventory shows valid status and zero findings', async ({ page }) => {
		const backend = new FakeBackend(HAPPY_FLEET);
		await loginAsAdmin(page);
		await installArchitectureMocks(page, backend);

		await createArchitectureAndOpen(page, 'fleet-happy');
		await page.getByTestId('tab-fleet').click();
		await expect(page.getByTestId('fleet-check-panel')).toBeVisible();

		// Idle state copy is visible before the first refresh.
		await expect(page.getByTestId('fleet-empty')).toBeVisible();

		await page.getByTestId('fleet-refresh-button').click();

		// After the mocked response lands the status pill renders "Valid"
		// and no findings are listed.
		await expect(page.getByTestId('fleet-status-pill')).toHaveText(/valid/i);
		await expect(page.getByTestId('fleet-count-errors')).toHaveText(/0 errors/);
		await expect(page.getByTestId('fleet-deploy-blocked-banner')).toBeHidden();

		// Axe scan after refresh — same exclusions as the canvas suite.
		const results = await new AxeBuilder({ page })
			.disableRules(['color-contrast', 'region'])
			.include('[data-testid="fleet-check-panel"]')
			.withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa'])
			.analyze();
		const blocking = results.violations.filter(
			(v) => v.impact === 'serious' || v.impact === 'critical'
		);
		expect(blocking).toEqual([]);
	});

	test('deploy-blocked: an error finding renders the blocking banner and the finding', async ({
		page
	}) => {
		const backend = new FakeBackend(BLOCKED_FLEET);
		await loginAsAdmin(page);
		await installArchitectureMocks(page, backend);

		await createArchitectureAndOpen(page, 'fleet-blocked');
		await page.getByTestId('tab-fleet').click();
		await page.getByTestId('fleet-refresh-button').click();

		// Banner surfaces with the error count and the alert role.
		const banner = page.getByTestId('fleet-deploy-blocked-banner');
		await expect(banner).toBeVisible();
		await expect(banner).toHaveText(/1 fleet error/i);
		await expect(banner).toHaveAttribute('role', 'alert');

		// Status pill flips to "Invalid".
		await expect(page.getByTestId('fleet-status-pill')).toHaveText(/invalid/i);

		// The finding row is rendered (FindingItem reuse from Phase 1).
		await expect(page.getByTestId('finding-item').first()).toBeVisible();
		await expect(page.getByTestId('finding-code').first()).toHaveText(/INSUFFICIENT_MEMORY/);
		await expect(page.getByTestId('finding-message').first()).toContainText(
			/host lacks 32GB RAM/i
		);

		// Plain-language cause + safe next step + exact diagnostic + schema evidence.
		await expect(page.getByTestId('finding-cause').first()).toContainText(
			/does not have enough available memory/i
		);
		await expect(page.getByTestId('finding-safe-step').first()).toContainText(
			/reduce instance memory or pick a larger host/i
		);
		await expect(page.getByTestId('finding-diagnostic').first()).toContainText(
			'INSUFFICIENT_MEMORY @ instances[0] · instance/web'
		);
		await expect(page.getByTestId('finding-schema-evidence').first()).toContainText(
			'CHVArchitecture'
		);
		await expect(page.getByTestId('finding-schema-evidence').first()).toContainText(
			'chv.kubedo.io/v1alpha1'
		);
		await expect(page.getByTestId('finding-schema-evidence').first()).toContainText(
			'architecture v1'
		);

		// Axe scan with errors present — banner still must not introduce
		// serious/critical violations.
		const results = await new AxeBuilder({ page })
			.disableRules(['color-contrast', 'region'])
			.include('[data-testid="fleet-check-panel"]')
			.withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa'])
			.analyze();
		const blocking = results.violations.filter(
			(v) => v.impact === 'serious' || v.impact === 'critical'
		);
		expect(blocking).toEqual([]);
	});

	test('workflow-guidance: state-aware sequence and next action advance through validation to fleet check', async ({
		page
	}) => {
		const backend = new FakeBackend(HAPPY_FLEET);
		await loginAsAdmin(page);
		await installArchitectureMocks(page, backend);

		await createArchitectureAndOpen(page, 'fleet-guidance');

		const guidance = page.getByTestId('workflow-guidance');
		await expect(guidance).toBeVisible();
		await expect(page.getByTestId('workflow-step')).toHaveCount(7);
		await expect(page.getByTestId('workflow-step-validate')).toHaveAttribute(
			'data-state',
			'current'
		);
		await expect(page.getByTestId('workflow-next-action')).toHaveText(/run validation/i);

		// Next action runs validation in-place and advances to fleet check.
		await page.getByTestId('workflow-next-action').click();
		await expect(page.getByTestId('validation-findings-panel')).toBeVisible();
		await expect(page.getByTestId('validation-empty')).toBeVisible();
		await expect(page.getByTestId('workflow-step-validate')).toHaveAttribute(
			'data-state',
			'complete'
		);
		await expect(page.getByTestId('workflow-step-fleet')).toHaveAttribute(
			'data-state',
			'current'
		);
		await expect(page.getByTestId('workflow-next-action')).toHaveText(/run fleet check/i);

		// Next action runs the fleet check and advances to plan generation.
		await page.getByTestId('workflow-next-action').click();
		await expect(page.getByTestId('fleet-check-panel')).toBeVisible();
		await expect(page.getByTestId('fleet-status-pill')).toHaveText(/valid/i);
		await expect(page.getByTestId('workflow-next-action')).toHaveText(/generate plan/i);
		await expect(page.getByTestId('workflow-alternatives')).toContainText(/yaml/i);
		await expect(page.getByTestId('workflow-open-yaml')).toBeVisible();
		await expect(page.getByTestId('workflow-open-runs')).toHaveAttribute(
			'href',
			'/architectures/arch-1/runs'
		);

		// The YAML alternative is reachable without touching the canvas.
		await page.getByTestId('workflow-open-yaml').click();
		await expect(page.getByTestId('yaml-side-panel')).toBeVisible();
		await expect(page.getByTestId('yaml-edit-button')).toBeVisible();
		await page.getByTestId('workflow-step-create').click();
		await expect(page.getByTestId('canvas-shell')).toBeVisible();
		await expect(page.getByTestId('canvas-mode-hint')).toContainText(/canvas/i);
		await expect(page.getByTestId('canvas-mode-hint')).toContainText(/inspector/i);
	});

	test('finding-links: resource and field links select canvas context and preserve schema evidence', async ({
		page
	}) => {
		const backend = new FakeBackend(BLOCKED_FLEET);
		backend.designGraphJson = JSON.stringify({
			version: '1.0',
			nodes: [
				{
					id: 'node-instance-web',
					type: 'instance',
					position: { x: 0, y: 0 },
					data: { kind: 'instance', name: 'web' }
				}
			],
			edges: []
		});
		backend.latestYaml =
			'apiVersion: chv.kubedo.io/v1alpha1\nkind: CHVArchitecture\nmetadata:\n  name: fleet-linked\n';
		await loginAsAdmin(page);
		await installArchitectureMocks(page, backend);

		await createArchitectureAndOpen(page, 'fleet-linked');
		await page.getByTestId('tab-fleet').click();
		await page.getByTestId('fleet-refresh-button').click();
		await expect(page.getByTestId('finding-item').first()).toBeVisible();

		await page.getByTestId('finding-item').first().locator('.technical-details summary').click();
		await page.getByTestId('finding-field-link').first().click();

		// Context bar keeps the exact code/path/resource and exposes the selected node.
		const bar = page.getByTestId('finding-context-bar');
		await expect(bar).toBeVisible();
		await expect(page.getByTestId('finding-context-code')).toHaveText('INSUFFICIENT_MEMORY');
		await expect(page.getByTestId('finding-context-path')).toContainText('instances[0]');
		await expect(page.getByTestId('finding-context-resource')).toContainText('instance/web');
		await expect(page.getByTestId('finding-context-node')).toContainText('node-instance-web');
		await expect(page.getByTestId('finding-context-schema')).toContainText('CHVArchitecture');

		// Selecting the finding routes back to the canvas with the node inspector.
		await expect(page.getByTestId('canvas-shell')).toBeVisible();
		await expect(page.getByTestId('canvas-inspector')).toBeVisible();
		await expect(page.getByTestId('canvas-inspector-name')).toHaveValue('web');

		// Back to findings keeps the context; clearing dismisses it.
		await page.getByTestId('finding-context-back').click();
		await expect(page.getByTestId('fleet-check-panel')).toBeVisible();
		await expect(page.getByTestId('finding-context-bar')).toBeVisible();
		await page.getByTestId('finding-context-clear').click();
		await expect(page.getByTestId('finding-context-bar')).toBeHidden();
	});

	test('finding-links-keyboard: diagnostic links preserve selection and context across YAML without a canvas', async ({
		page
	}) => {
		const backend = new FakeBackend(BLOCKED_FLEET);
		backend.designGraphJson = JSON.stringify({
			version: '1.0',
			nodes: [
				{
					id: 'node-instance-web',
					type: 'instance',
					position: { x: 0, y: 0 },
					data: { kind: 'instance', name: 'web' }
				}
			],
			edges: []
		});
		backend.latestYaml =
			'apiVersion: chv.kubedo.io/v1alpha1\nkind: CHVArchitecture\nmetadata:\n  name: fleet-keyboard\n';
		await loginAsAdmin(page);
		await installArchitectureMocks(page, backend);

		await createArchitectureAndOpen(page, 'fleet-keyboard');
		await page.getByTestId('tab-fleet').click();
		await page.getByTestId('fleet-refresh-button').click();
		await expect(page.getByTestId('finding-item').first()).toBeVisible();

		// Keyboard activation of the field link routes to the canvas with the node selected.
		await page.getByTestId('finding-item').first().locator('.technical-details summary').click();
		const fieldLink = page.getByTestId('finding-field-link').first();
		await fieldLink.focus();
		await page.keyboard.press('Enter');
		await expect(page.getByTestId('finding-context-bar')).toBeVisible();
		await expect(page.getByTestId('canvas-inspector')).toBeVisible();
		await expect(page.getByTestId('canvas-inspector-name')).toHaveValue('web');
		await expect(page.getByTestId('finding-context-node')).toContainText('node-instance-web');
		await expect(page.getByTestId('finding-context-schema')).toContainText('architecture v1');

		// Keyboard activation of "Edit YAML" keeps the linked finding context and selection.
		const openYaml = page.getByTestId('finding-context-open-yaml');
		await openYaml.focus();
		await page.keyboard.press('Enter');
		await expect(page.getByTestId('yaml-side-panel')).toBeVisible();
		await expect(page.getByTestId('finding-context-bar')).toBeVisible();
		await expect(page.getByTestId('finding-context-code')).toHaveText('INSUFFICIENT_MEMORY');
		await expect(page.getByTestId('finding-context-node')).toContainText('node-instance-web');
		await expect(page.getByTestId('finding-context-schema')).toContainText('CHVArchitecture');

		// Back to findings returns to the source tab while preserving context.
		await page.getByTestId('finding-context-back').click();
		await expect(page.getByTestId('fleet-check-panel')).toBeVisible();
		await expect(page.getByTestId('finding-context-bar')).toBeVisible();
	});
});
