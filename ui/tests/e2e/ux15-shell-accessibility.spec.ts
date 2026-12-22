import { test, expect, type Page } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import {
	loginAsAdmin,
	mockApiResponse,
	waitForHydration,
	mockOverview,
	mockNodes,
	mockVms,
	mockNodeDetail,
	mockImages,
	mockNetworks,
	mockHypervisorSettings
} from './helpers';

/**
 * UX15 shell accessibility, dialog, navigation, and responsive reflow checks
 * (issue #1123).
 *
 * Scope:
 * - Real Playwright keyboard events and focus assertions for the shell,
 *   command palette, quick actions, VM creation wizard, destructive
 *   confirmation, task view, incident detail drawer, mobile navigation
 *   drawer, and tablet/mobile inspector drawer.
 * - Axe WCAG A/AA scans, including WCAG 2.2 AA rules, in light and dark
 *   themes (seeded through `localStorage['chv-theme']` before navigation).
 *
 * Deliberate exclusions / pending evidence:
 * - `color-contrast` is excluded from the axe baseline because contrast
 *   semantics are tracked separately under UX02 (#1119). Passing these tests
 *   is NOT a claim of contrast qualification or full UX qualification.
 * - Automated/mocked tests cannot qualify real screen-reader output (NVDA,
 *   JAWS, VoiceOver, Orca) or human keyboard/reflow testing. Manual
 *   screen-reader and human evidence remains pending and must be attached to
 *   the issue/PR separately.
 * - `SearchModal.svelte` is a legacy component not mounted by the running
 *   app; the root layout owns the single `CommandPalette`. Its focus entry,
 *   Tab trap, Escape restore, inert background, and unique accessible naming
 *   remain covered by component tests in
 *   `src/lib/components/shell/SearchModal.test.ts`; no shortcut behavior is
 *   invented here.
 */

const VM_DETAIL = {
	summary: {
		vm_id: 'vm-1',
		name: 'web-server',
		node_id: 'node-1',
		power_state: 'running',
		desired_power_state: 'running',
		observed_power_state: 'running',
		power_state_source: 'observed',
		health: 'healthy',
		cpu: '2',
		memory: '4 GB',
		recent_tasks: [],
		attached_volumes: [
			{
				volume_id: 'vol-1',
				name: 'root',
				size: '10 GB',
				device_name: 'vda',
				read_only: false,
				health: 'healthy'
			}
		],
		attached_nics: [
			{
				nic_id: 'nic-1',
				network_id: 'net-1',
				network_name: 'default-net',
				mac_address: '52:54:00:12:34:56',
				ip_address: '10.0.0.2',
				nic_model: 'virtio',
				addressing_mode: 'internal'
			}
		],
		snapshot_count: 0
	}
};

const TASK_LIST = {
	items: [
		{
			task_id: 'task-1',
			operation: 'Create VM',
			status: 'Failed',
			resource_kind: 'vm',
			resource_id: 'vm-1',
			resource_name: 'web-server',
			actor: 'admin',
			started_unix_ms: Date.now() - 5_000,
			finished_unix_ms: Date.now(),
			error_code: 'PLACEMENT_FAILED',
			error_message: 'No schedulable node with enough memory.'
		},
		{
			task_id: 'task-2',
			operation: 'Start VM',
			status: 'Succeeded',
			resource_kind: 'vm',
			resource_id: 'vm-2',
			resource_name: 'db-server',
			actor: 'admin',
			started_unix_ms: Date.now() - 8_000,
			finished_unix_ms: Date.now() - 2_000
		}
	],
	page: { page: 1, page_size: 50, total_items: 2 },
	filters: { applied: {} }
};

const NOW = Date.now();
const INCIDENT_ROW = {
	alert_id: 'alert-1',
	status: 'firing',
	severity: 'critical',
	rule_id: 'rule-1',
	rule_revision: 2,
	dedup_key: 'rule-1:vm:vm-1:-',
	target_kind: 'vm',
	target_id: 'vm-1',
	node_id: 'node-1',
	message: 'vm.cpu.capacity_ratio sustained above 0.9',
	last_observed: '0.94 (vm.cpu.capacity_ratio)',
	opened_at: new Date(NOW - 3_600_000).toISOString(),
	acknowledged_at: null,
	acknowledged_by: null,
	silenced_until_ms: null,
	silenced_by: null,
	pending_since_ms: NOW - 3_900_000,
	first_occurrence_ms: NOW - 3_900_000,
	last_occurrence_ms: NOW - 15_000,
	evidence_from_ms: NOW - 3_600_000,
	evidence_to_ms: NOW - 15_000,
	resolved_at: null
};

async function installAlertingMocks(page: Page) {
	await mockApiResponse(page, '**/v1/monitoring/alerts', {
		incidents: [INCIDENT_ROW],
		total: 1
	});
	await mockApiResponse(page, '**/v1/monitoring/alerts/detail', {
		incident: INCIDENT_ROW,
		transitions: [
			{
				from_state: null,
				to_state: 'pending',
				occurred_at_ms: NOW - 3_900_000,
				reason: 'condition observed',
				measured: '0.93 (vm.cpu.capacity_ratio)'
			},
			{
				from_state: 'pending',
				to_state: 'firing',
				occurred_at_ms: NOW - 3_600_000,
				reason: 'hold met',
				measured: '0.94 (vm.cpu.capacity_ratio)'
			}
		]
	});
	await mockApiResponse(page, '**/v1/monitoring/alert-rules', { rules: [], total: 0 });
	await mockApiResponse(page, '**/v1/monitoring/notifications/deliveries', { deliveries: [] });
}

async function installBaseMocks(page: Page) {
	await loginAsAdmin(page);
	await mockApiResponse(page, '**/v1/overview', mockOverview);
	await mockApiResponse(page, '**/v1/monitoring/alerts', { incidents: [], total: 0 });
	await mockApiResponse(page, '**/v1/nodes', mockNodes);
	await mockApiResponse(page, '**/v1/nodes/get', mockNodeDetail);
	await mockApiResponse(page, '**/v1/vms', mockVms);
	await mockApiResponse(page, '**/v1/vms/get', VM_DETAIL);
	await mockApiResponse(page, '**/v1/images', mockImages);
	await mockApiResponse(page, '**/v1/networks', mockNetworks);
	await page.route(/\/v1\/tasks(\?.*)?$/, async (route) => {
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify(TASK_LIST)
		});
	});
	// The live task stream is a never-ending SSE connection; return a clean
	// closed response so preview teardown does not hang.
	await page.route(/\/v1\/tasks\/stream/, async (route) => {
		await route.fulfill({ status: 204, body: '' });
	});
}

async function gotoReady(page: Page, path: string) {
	await page.goto(path);
	await waitForHydration(page);
}

async function getPlatformShortcutInfo(page: Page) {
	const isMac = await page.evaluate(() => {
		const nav = navigator as Navigator & { userAgentData?: { platform?: string } };
		const platform = nav.userAgentData?.platform ?? nav.platform ?? '';
		return /mac|iphone|ipad|ipod/i.test(platform);
	});
	return {
		isMac,
		modifier: isMac ? 'Meta' : 'Control',
		paletteLabel: isMac ? '⌘K' : 'Ctrl+K'
	};
}

async function expectNoAxeViolations(page: Page, label: string) {
	const results = await new AxeBuilder({ page })
		.options({
			runOnly: {
				type: 'tag',
				values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa']
			},
			rules: {
				// Axe ships WCAG 2.2 target-size disabled by default; enable it so
				// dense shell controls are measured against the 24px criterion.
				'target-size': { enabled: true },
				// Pre-existing contrast semantics are owned by UX02 (#1119); this
				// baseline does not claim contrast qualification.
				'color-contrast': { enabled: false }
			}
		})
		.analyze();

	const violations = results.violations.map((violation) => ({
		id: violation.id,
		impact: violation.impact,
		help: violation.help,
		targets: violation.nodes.map((node) => node.target.join(' '))
	}));
	expect(violations, `Axe violations for ${label}:\n${JSON.stringify(violations, null, 2)}`).toEqual(
		[]
	);
}

async function expectNotUnderAriaHidden(page: Page, selector: string) {
	const hidden = await page.locator(selector).evaluate((el) => {
		let current: Element | null = el;
		while (current) {
			if (current.getAttribute('aria-hidden') === 'true') return true;
			current = current.parentElement;
		}
		return false;
	});
	expect(hidden).toBe(false);
}

async function expectBackgroundInert(page: Page, selector: string) {
	const backgroundState = await page.locator(selector).evaluate((el) => {
		let current: Element | null = el;
		while (current) {
			if (current.hasAttribute('inert') || current.getAttribute('aria-hidden') === 'true') {
				return true;
			}
			current = current.parentElement;
		}
		return false;
	});
	expect(backgroundState, `${selector} should be inert/aria-hidden behind the dialog`).toBe(true);
}

async function expectNoPageOverflow(page: Page, label: string) {
	const metrics = await page.evaluate(() => ({
		docScroll: document.documentElement.scrollWidth,
		docClient: document.documentElement.clientWidth,
		bodyScroll: document.body.scrollWidth,
		windowWidth: window.innerWidth
	}));
	expect(
		metrics.docScroll,
		`${label}: document scrollWidth ${metrics.docScroll} exceeded clientWidth ${metrics.docClient}`
	).toBeLessThanOrEqual(metrics.docClient + 1);
	expect(
		metrics.bodyScroll,
		`${label}: body scrollWidth ${metrics.bodyScroll} exceeded viewport ${metrics.windowWidth}`
	).toBeLessThanOrEqual(metrics.windowWidth + 1);
}

async function expectNoFocusTrapLocks(page: Page) {
	await expect(page.locator('[data-focus-trap="true"]')).toHaveCount(0);
	await expect(page.locator('[inert]')).toHaveCount(0);
	const state = await page.evaluate(() => {
		const main = document.querySelector<HTMLElement>('#shell-main');
		return {
			bodyOverflow: document.body.style.overflow,
			mainInert: main?.hasAttribute('inert') ?? false,
			mainAriaHidden: main?.getAttribute('aria-hidden') === 'true'
		};
	});
	expect(state.bodyOverflow, 'body overflow should not remain locked').not.toBe('hidden');
	expect(state.mainInert, 'shell main should not remain inert').toBe(false);
	expect(state.mainAriaHidden, 'shell main should not remain aria-hidden').toBe(false);
}

test.describe('UX15 shell and dialogs', () => {
	test('shell uses native navigation semantics, platform shortcut labels, and clean axe baseline', async ({
		page
	}) => {
		await installBaseMocks(page);
		await gotoReady(page, '/');

		const primaryNav = page.getByRole('navigation', { name: 'Primary' });
		await expect(primaryNav).toBeVisible();
		await expect(primaryNav.getByRole('link', { name: /web-server/ })).toHaveAttribute(
			'href',
			'/vms/vm-1'
		);
		await expect(
			primaryNav.getByRole('button', { name: 'Actions for instance web-server' })
		).toBeVisible();
		// Ordinary shell navigation must not impersonate a desktop application menubar.
		await expect(primaryNav.locator('[role="menubar"], [role="menuitem"]')).toHaveCount(0);

		const { paletteLabel } = await getPlatformShortcutInfo(page);
		await expect(
			page.getByRole('button', { name: /search commands or jump to a resource/i })
		).toContainText(paletteLabel);

		await expectNoAxeViolations(page, 'dashboard shell at 1280px');
	});

	test('sidebar divider resizes horizontally by pointer drag and keeps range-keyboard bounds', async ({
		page
	}) => {
		await installBaseMocks(page);
		await gotoReady(page, '/');

		const sidebar = page.locator('aside.shell-sidebar');
		const handle = page.getByTestId('sidebar-resize');
		await expect(handle).toBeVisible();
		const initialBox = await sidebar.boundingBox();
		const handleBox = await handle.boundingBox();
		expect(initialBox).not.toBeNull();
		expect(handleBox).not.toBeNull();
		if (!initialBox || !handleBox) return;

		const startX = handleBox.x + handleBox.width / 2;
		const startY = handleBox.y + Math.min(120, handleBox.height / 2);
		await page.mouse.move(startX, startY);
		await page.mouse.down();
		await page.mouse.move(startX + 64, startY + 24, { steps: 4 });
		await page.mouse.up();

		await expect(handle).toHaveAttribute('aria-valuenow', '312');
		const draggedBox = await sidebar.boundingBox();
		expect(draggedBox!.width).toBeGreaterThan(initialBox.width + 55);

		// A horizontal drag past the divider clamps to the supported bounds.
		await page.mouse.move(startX + 64, startY);
		await page.mouse.down();
		await page.mouse.move(startX - 260, startY, { steps: 4 });
		await page.mouse.up();
		await expect(handle).toHaveAttribute('aria-valuenow', '200');
		expect((await sidebar.boundingBox())!.width).toBeCloseTo(200, 0);

		// Keyboard resizing remains available via the range input.
		await handle.focus();
		await page.keyboard.press('End');
		await expect(handle).toHaveAttribute('aria-valuenow', '360');
		await page.keyboard.press('Home');
		await expect(handle).toHaveAttribute('aria-valuenow', '200');
	});

	test('command palette owns focus and Escape, traps Tab, suppresses editable-field shortcuts, and passes axe', async ({
		page
	}) => {
		await installBaseMocks(page);
		await gotoReady(page, '/');

		const { modifier } = await getPlatformShortcutInfo(page);
		const trigger = page.getByRole('button', {
			name: /search commands or jump to a resource/i
		});
		const palette = page.getByRole('dialog', { name: 'Command palette' });

		// Global shortcuts must not steal input from editable fields.
		const fleetSearch = page.getByRole('searchbox', { name: 'Search resources' });
		await fleetSearch.focus();
		await page.keyboard.press(`${modifier}+k`);
		await expect(palette).toHaveCount(0);
		await page.keyboard.press('Shift+?');
		await expect(page.getByRole('dialog', { name: 'Keyboard shortcuts help' })).toHaveCount(0);
		await expect(fleetSearch).toBeFocused();

		await trigger.focus();
		await page.keyboard.press(`${modifier}+k`);
		await expect(palette).toBeVisible();
		const commandSearch = palette.getByRole('textbox', { name: 'Command search' });
		await expect(commandSearch).toBeFocused();
		await expectNotUnderAriaHidden(page, '[role="dialog"][aria-label="Command palette"]');
		await expectBackgroundInert(page, '#shell-main');

		const options = palette.getByRole('option');
		await expect(options.first()).toHaveAttribute('aria-selected', 'true');
		await page.keyboard.press('ArrowDown');
		await expect(options.nth(1)).toHaveAttribute('aria-selected', 'true');
		await page.keyboard.press('End');
		await expect(options.last()).toHaveAttribute('aria-selected', 'true');
		await page.keyboard.press('Home');
		await expect(options.first()).toHaveAttribute('aria-selected', 'true');

		// Shift+Tab from the first control wraps to the last focusable control;
		// Tab from the last wraps back to the search input.
		await page.keyboard.press('Shift+Tab');
		await expect(options.last()).toBeFocused();
		await page.keyboard.press('Tab');
		await expect(commandSearch).toBeFocused();

		// Palette search + Enter navigates and closes the surface.
		await commandSearch.fill('Go to Hosts');
		await expect(options).toHaveCount(1);
		await page.keyboard.press('Enter');
		await expect(page).toHaveURL('/nodes');

		// Escape closes and restores focus to the invoking trigger.
		await trigger.focus();
		await page.keyboard.press(`${modifier}+k`);
		await expect(palette).toBeVisible();
		await expectNoAxeViolations(page, 'command palette open');
		await page.keyboard.press('Escape');
		await expect(palette).toHaveCount(0);
		await expect(trigger).toBeFocused();

		// Outside editable fields, `?` opens the shortcuts help with owned focus,
		// passes axe, and restores focus to the invoking control on Escape.
		await page.keyboard.press('Shift+?');
		const help = page.getByRole('dialog', { name: 'Keyboard shortcuts help' });
		await expect(help).toBeVisible();
		await expect(help.getByRole('textbox', { name: 'Search shortcuts' })).toBeFocused();
		await expectNotUnderAriaHidden(page, '[role="dialog"][aria-label="Keyboard shortcuts help"]');
		await expectNoAxeViolations(page, 'keyboard shortcuts help open');
		await page.keyboard.press('Escape');
		await expect(help).toHaveCount(0);
		await expect(trigger).toBeFocused();
	});

	test('create VM wizard enters each step, traps Tab, closes on Escape, restores focus, and passes axe', async ({
		page
	}) => {
		await installBaseMocks(page);
		await gotoReady(page, '/vms');

		const deploy = page.getByRole('button', { name: /create instance/i });
		await expect(deploy).toBeEnabled();
		await deploy.focus();
		await page.keyboard.press('Enter');

		const step1 = page.getByRole('dialog', { name: 'Create instance — Step 1 of 3' });
		await expect(step1).toBeVisible();
		const nameInput = page.locator('#vm-name');
		await expect(nameInput).toBeFocused();
		await expectNotUnderAriaHidden(page, '[role="dialog"]:not([hidden])');
		await expectBackgroundInert(page, 'button:has-text("Create instance")');

		await nameInput.fill('ux15-vm');
		await expect(page.locator('#vm-image')).toHaveValue('img-1');
		const next = step1.getByRole('button', { name: 'Next' });
		await expect(next).toBeEnabled();

		// Tab trapping cycles within the dialog in both directions.
		await next.focus();
		await page.keyboard.press('Tab');
		await expect(step1.getByRole('button', { name: 'Close modal' })).toBeFocused();
		await page.keyboard.press('Shift+Tab');
		await expect(next).toBeFocused();

		await expectNoAxeViolations(page, 'create VM wizard step 1');

		// Keyboard activation advances to step 2 and moves focus to its first field.
		await page.keyboard.press('Enter');
		const step2 = page.getByRole('dialog', { name: 'Create instance — Step 2 of 3' });
		await expect(step2).toBeVisible();
		const username = page.locator('#vm-username');
		await expect(username).toBeFocused({ timeout: 3_000 });
		await expectNoAxeViolations(page, 'create VM wizard step 2');

		await page.keyboard.press('Escape');
		const discardDialog = page.getByRole('dialog', { name: 'Discard unsaved instance input?' });
		await expect(discardDialog).toBeVisible();
		await discardDialog.getByRole('button', { name: 'Keep editing' }).click();
		await expect(step2).toBeVisible();
		await page.keyboard.press('Escape');
		await expect(discardDialog).toBeVisible();
		await discardDialog.getByRole('button', { name: 'Discard input' }).click();
		await expect(page.getByRole('dialog', { name: /Create instance — Step/ })).toHaveCount(0);
		await expect(page.getByRole('dialog', { name: 'Discard unsaved instance input?' })).toHaveCount(0);
		await expect(deploy).toBeFocused();
		await expect(page.locator('[inert]')).toHaveCount(0);
	});

	test('instance action menu is keyboard operable and delete confirmation guards entry, restores focus, and passes axe', async ({
		page
	}) => {
		await installBaseMocks(page);
		await gotoReady(page, '/');
		await page.setViewportSize({ width: 1280, height: 800 });

		const kebab = page.getByRole('button', { name: 'Actions for instance web-server' });
		await expect(kebab).toBeVisible();
		await kebab.focus();
		await page.keyboard.press('Enter');

		const menu = page.getByRole('menu', { name: 'Actions for instance web-server' });
		await expect(menu).toBeVisible();
		await expect(menu.getByRole('menuitem', { name: /Open/ })).toBeFocused();
		await expect(menu.locator('[role="menuitem"]').first()).toHaveAttribute('tabindex', '-1');

		await page.keyboard.press('End');
		const deleteItem = menu.getByRole('menuitem', { name: /^Delete/ });
		await expect(deleteItem).toBeFocused();
		await page.keyboard.press('Enter');

		const dialog = page.getByRole('dialog', { name: /Delete instance "web-server"\?/ });
		await expect(dialog).toBeVisible();
		await expect(dialog.getByRole('button', { name: 'Close modal' })).toBeFocused();
		await expectNotUnderAriaHidden(page, '[role="dialog"]:not([hidden])');
		await expectBackgroundInert(page, 'main#shell-main');

		const confirmButton = dialog.getByRole('button', {
			name: 'Delete instance web-server'
		});
		await expect(confirmButton).toBeDisabled();
		await expectNoAxeViolations(page, 'delete instance confirmation dialog');

		const confirmInput = dialog.getByLabel('Type instance name to confirm deletion');
		await confirmInput.fill('web-serv');
		await expect(confirmButton).toBeDisabled();
		await confirmInput.fill('web-server');
		await expect(confirmButton).toBeEnabled();

		await page.keyboard.press('Escape');
		await expect(dialog).toHaveCount(0);
		await expect(kebab).toBeFocused();
		await expect(page.locator('[inert]')).toHaveCount(0);
	});

	test('VM detail power toolbar is icon-only, exposes accessible names and tooltips, and keeps disabled controls focusable', async ({
		page
	}) => {
		await installBaseMocks(page);
		await gotoReady(page, '/vms/vm-1');
		await expect(page.getByRole('heading', { name: 'web-server' })).toBeVisible();

		const group = page.getByRole('group', { name: 'Power controls' });
		await expect(group).toBeVisible();
		const buttons = group.getByRole('button');
		await expect(buttons).toHaveCount(4);
		expect(await buttons.evaluateAll((nodes) => nodes.map((node) => node.getAttribute('aria-label')))).toEqual([
			'Start',
			'Pause',
			'Restart',
			'Shutdown'
		]);
		expect(await buttons.evaluateAll((nodes) => nodes.map((node) => node.textContent?.trim() ?? ''))).toEqual([
			'',
			'',
			'',
			''
		]);

		const start = group.getByRole('button', { name: 'Start', exact: true });
		await expect(start).toHaveAttribute('aria-disabled', 'true');
		await expect(start).toHaveAttribute('aria-pressed', 'true');
		await start.focus();
		await expect(start).toBeFocused();
		const describedBy = await start.getAttribute('aria-describedby');
		expect(describedBy).toBeTruthy();
		await expect(page.locator(`#${describedBy}`)).toHaveClass(/tooltip-open/);
		await expect(page.locator(`#${describedBy}`)).toContainText('Start — Already running');

		const pause = group.getByRole('button', { name: 'Pause', exact: true });
		await expect(pause).toHaveAttribute('aria-disabled', 'false');
		await expect(group.getByRole('button', { name: 'Console', exact: true })).toHaveCount(0);
		const consoleButton = page.getByRole('button', { name: 'Console', exact: true });
		await expect(consoleButton).toHaveAttribute('aria-disabled', 'false');
		await expect(group.getByRole('button', { name: 'Power Off', exact: true })).toHaveCount(0);
		const powerOff = page.getByRole('button', { name: 'Power Off', exact: true });
		await expect(powerOff).toHaveClass(/action-button--danger/);
		await expect(powerOff).toHaveAttribute('aria-disabled', 'false');

		await page.getByRole('button', { name: 'More actions' }).click();
		const menu = page.getByRole('menu', { name: /More actions for web-server/ });
		await expect(menu.getByRole('menuitem', { name: /Migrate/ })).toBeVisible();
		await expect(menu.getByRole('menuitem', { name: /Rename/ })).toHaveCount(0);
		await expect(menu.getByRole('menuitem', { name: /Delete/ })).toBeVisible();
		await expect(menu.getByRole('menuitem', { name: /Power Off/ })).toHaveCount(0);
		await page.keyboard.press('Escape');
		await expect(menu).toHaveCount(0);
	});

	test('task view exposes a keyboard-scrollable contained table, working filter disclosure, and passes axe', async ({
		page
	}) => {
		await installBaseMocks(page);
		await page.setViewportSize({ width: 390, height: 844 });
		await gotoReady(page, '/tasks');

		await expect(page.getByRole('heading', { name: 'Tasks', level: 1 })).toBeVisible();
		await expect(page.getByText('Create VM').first()).toBeVisible();

		// Mobile filter disclosure is a real button with a matching controlled region.
		// IDs are generated per instance, so follow aria-controls rather than a
		// hardcoded DOM id.
		const filterToggle = page.getByRole('button', { name: /Filters/ });
		await expect(filterToggle).toHaveAttribute('aria-expanded', 'false');
		const filterContentId = await filterToggle.getAttribute('aria-controls');
		expect(filterContentId).toBeTruthy();
		expect(filterContentId).not.toBe('filter-content');
		const filterContent = page.locator(`[id="${filterContentId}"]`);
		await expect(filterContent).toHaveCount(1);
		await expect(filterContent).toBeHidden();
		await filterToggle.focus();
		await page.keyboard.press('Enter');
		await expect(filterToggle).toHaveAttribute('aria-expanded', 'true');
		await expect(filterContent).toBeVisible();
		await page.keyboard.press('Enter');
		await expect(filterToggle).toHaveAttribute('aria-expanded', 'false');
		await expect(filterContent).toBeHidden();

		// Tables may scroll internally, but the scroller itself must be keyboard reachable.
		const tableRegion = page.getByRole('region', { name: 'Inventory table' });
		await expect(tableRegion).toHaveAttribute('tabindex', '0');
		await tableRegion.focus();
		const beforeScroll = await tableRegion.evaluate((el) => el.scrollLeft);
		await page.keyboard.press('ArrowRight');
		await expect
			.poll(() => tableRegion.evaluate((el) => el.scrollLeft))
			.toBeGreaterThan(beforeScroll);

		await expectNoPageOverflow(page, '/tasks at 390px');
		await expectNoAxeViolations(page, 'task view at 390px');
	});

	test('metric help tooltip opens on focus and stays inside a narrow viewport', async ({
		page
	}) => {
		await installBaseMocks(page);
		await page.setViewportSize({ width: 390, height: 844 });
		await gotoReady(page, '/vms');

		const help = page.getByRole('button', { name: /About Observed running \(page\)/ });
		await help.focus();
		const descriptionId = await help.getAttribute('aria-describedby');
		expect(descriptionId).toBeTruthy();
		const tooltip = page.locator(`#${descriptionId}`);
		await expect(tooltip).toBeVisible();
		await expect(tooltip).toContainText(/no observation/i);
		const box = await tooltip.boundingBox();
		expect(box).not.toBeNull();
		expect(box!.x).toBeGreaterThanOrEqual(0);
		expect(box!.y).toBeGreaterThanOrEqual(0);
		expect(box!.x + box!.width).toBeLessThanOrEqual(391);
		expect(box!.y + box!.height).toBeLessThanOrEqual(845);

		await page.keyboard.press('Escape');
		await expect(tooltip).not.toHaveClass(/tooltip-open/);

		// Click/tap pins the description so touch users can read it after
		// lifting their finger; an outside pointerdown dismisses it.
		await help.click();
		await expect(tooltip).toHaveClass(/tooltip-open/);
		await page.mouse.move(2, 2);
		await expect(tooltip).toHaveClass(/tooltip-open/);
		await page.getByRole('heading', { level: 1 }).click();
		await expect(tooltip).not.toHaveClass(/tooltip-open/);
		await expectNoPageOverflow(page, '/vms metric help tooltip at 390px');
	});

	test('incident detail is a keyboard-operable modal with owned focus, Escape restore, inert background, and clean axe', async ({
		page
	}) => {
		await installBaseMocks(page);
		await installAlertingMocks(page);
		await gotoReady(page, '/alerts');

		const trigger = page.getByRole('button', {
			name: /View incident details for vm\/vm-1 \(critical\): vm\.cpu\.capacity_ratio/
		});
		await expect(trigger).toBeVisible();
		await trigger.focus();
		await page.keyboard.press('Enter');

		const drawer = page.getByRole('dialog', { name: 'Incident detail' });
		await expect(drawer).toBeVisible();
		await expect(drawer).toHaveAttribute('aria-modal', 'true');
		const labelledBy = await drawer.getAttribute('aria-labelledby');
		expect(labelledBy).toBeTruthy();
		await expect(page.locator(`[id="${labelledBy}"]`)).toHaveText('Incident detail');
		await expect(drawer.getByText('pending → firing')).toBeVisible();

		const closeButton = drawer.getByRole('button', { name: 'Close incident detail' });
		await expect(closeButton).toBeFocused();
		await expectNotUnderAriaHidden(page, '[role="dialog"][aria-labelledby]');
		await expectBackgroundInert(page, '[role="region"][aria-label="Scrollable table"]');

		const focusables = drawer.locator(
			'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])'
		);
		await page.keyboard.press('Shift+Tab');
		await expect(focusables.last()).toBeFocused();
		await page.keyboard.press('Tab');
		await expect(focusables.first()).toBeFocused();

		await expectNoAxeViolations(page, 'incident detail drawer open');

		await page.keyboard.press('Escape');
		await expect(drawer).toHaveCount(0);
		await expect(trigger).toBeFocused();
		await expectNoFocusTrapLocks(page);
	});

	test('ConfirmAction dialog owns focus, traps Tab, restores focus on Escape, marks background inert, and passes axe', async ({
		page
	}) => {
		await installBaseMocks(page);
		await mockApiResponse(page, '**/v1/settings/hypervisor', mockHypervisorSettings);
		await mockApiResponse(page, '**/v1/settings/hypervisor/update', mockHypervisorSettings);
		await gotoReady(page, '/settings/hypervisor');

		const trigger = page.getByRole('button', { name: /reset to defaults/i });
		await expect(trigger).toBeVisible();
		await trigger.focus();
		await page.keyboard.press('Enter');

		const dialog = page.getByRole('dialog', { name: 'Reset to defaults' });
		await expect(dialog).toBeVisible();
		const labelledBy = await dialog.getAttribute('aria-labelledby');
		expect(labelledBy).toBeTruthy();
		expect(labelledBy).not.toBe('modal-title');
		await expect(page.locator(`[id="${labelledBy}"]`)).toHaveText('Reset to defaults');

		const closeModal = dialog.getByRole('button', { name: 'Close modal' });
		await expect(closeModal).toBeFocused();
		await expectBackgroundInert(page, 'button:has-text("Reset to defaults") >> nth=0');
		await page.keyboard.press('Shift+Tab');
		await expect(dialog.getByRole('button', { name: 'Reset to defaults' })).toBeFocused();
		await page.keyboard.press('Tab');
		await expect(closeModal).toBeFocused();

		await expectNoAxeViolations(page, 'ConfirmAction restore defaults dialog');

		await page.keyboard.press('Escape');
		await expect(dialog).toHaveCount(0);
		await expect(trigger).toBeFocused();
		await expectNoFocusTrapLocks(page);
	});

	for (const theme of ['light', 'dark'] as const) {
		test(`command palette and quick actions keep keyboard and axe behavior in ${theme} theme`, async ({
			page
		}) => {
			await installBaseMocks(page);
			await page.addInitScript((value) => {
				window.localStorage.setItem('chv-theme', value);
			}, theme);
			await gotoReady(page, '/');
			await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
			await expectNoAxeViolations(page, `dashboard shell (${theme})`);

			const { modifier } = await getPlatformShortcutInfo(page);
			const trigger = page.getByRole('button', {
				name: /search commands or jump to a resource/i
			});
			await trigger.focus();
			await page.keyboard.press(`${modifier}+k`);
			const palette = page.getByRole('dialog', { name: 'Command palette' });
			await expect(palette).toBeVisible();
			await expect(palette.getByRole('textbox', { name: 'Command search' })).toBeFocused();
			await expectBackgroundInert(page, '#shell-main');
			await expectNoAxeViolations(page, `command palette open (${theme})`);
			await page.keyboard.press('Escape');
			await expect(palette).toHaveCount(0);
			await expect(trigger).toBeFocused();
			await expectNoFocusTrapLocks(page);

			// Quick actions (Ctrl/Cmd+Shift+P) owns focus, traps Tab, restores
			// focus on Escape, and passes axe in the same theme.
			await trigger.focus();
			await page.keyboard.press(`${modifier}+Shift+P`);
			const quickActions = page.getByRole('dialog', { name: 'Quick actions' });
			await expect(quickActions).toBeVisible();
			const quickInput = quickActions.getByRole('textbox', { name: 'Quick action search' });
			await expect(quickInput).toBeFocused();
			await expectBackgroundInert(page, '#shell-main');
			const quickFocusables = quickActions.locator(
				'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])'
			);
			await page.keyboard.press('Shift+Tab');
			await expect(quickFocusables.last()).toBeFocused();
			await page.keyboard.press('Tab');
			await expect(quickInput).toBeFocused();
			await expectNoAxeViolations(page, `quick actions palette open (${theme})`);

			await page.keyboard.press('Escape');
			await expect(quickActions).toHaveCount(0);
			await expect(trigger).toBeFocused();
			await expectNoFocusTrapLocks(page);
		});
	}
});

test.describe('UX15 responsive navigation, drawers, and reflow', () => {
	test.use({ viewport: { width: 390, height: 844 } });

	test('mobile navigation is a dialog with focus trap, Escape restore, inert background, and native link navigation', async ({
		page
	}) => {
		await installBaseMocks(page);
		await gotoReady(page, '/');

		const menuButton = page.getByRole('button', { name: 'Open menu' });
		await expect(menuButton).toBeVisible();
		await menuButton.focus();
		await page.keyboard.press('Enter');

		const drawer = page.getByRole('dialog', { name: 'Navigation menu' });
		await expect(drawer).toBeVisible();
		const firstLink = drawer.getByRole('link', { name: 'Overview' });
		await expect(firstLink).toBeFocused();
		await expectNotUnderAriaHidden(page, '#mobile-nav-menu');
		await expectBackgroundInert(page, '#shell-main');
		await expect(page.locator('#mobile-nav-menu [role="menubar"], #mobile-nav-menu [role="menuitem"]')).toHaveCount(0);

		// The close button is the first focusable control in DOM order; focus
		// wraps backward from it to the final control (Sign out), then forward
		// from Sign out back to the close button.
		const closeButton = drawer.getByRole('button', { name: 'Close navigation menu' });
		await closeButton.focus();
		await page.keyboard.press('Shift+Tab');
		await expect(drawer.getByRole('button', { name: 'Sign out' })).toBeFocused();
		await page.keyboard.press('Tab');
		await expect(closeButton).toBeFocused();

		await expectNoAxeViolations(page, 'mobile navigation drawer open');

		await page.keyboard.press('Escape');
		await expect(drawer).toHaveCount(0);
		await expect(menuButton).toBeFocused();
		await expect(page.locator('[inert]')).toHaveCount(0);

		// Reopen and follow a native semantic link with real keyboard activation.
		await page.keyboard.press('Enter');
		await expect(drawer).toBeVisible();
		await expect(firstLink).toBeFocused();
		const networksLink = drawer.getByRole('link', { name: 'Networks' });
		await networksLink.focus();
		await page.keyboard.press('Enter');
		await expect(page).toHaveURL('/networks');
		await expect(drawer).toHaveCount(0);
	});

	test('hidden inspector below 1280px opens as a focus-trapped drawer and closes without clearing selection', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1024, height: 768 });
		await installBaseMocks(page);
		await gotoReady(page, '/');

		const vmLink = page
			.getByRole('navigation', { name: 'Primary' })
			.getByRole('link', { name: /web-server/ });
		await expect(vmLink).toBeVisible();
		await vmLink.focus();
		await page.keyboard.press('Enter');
		await expect(page).toHaveURL('/vms/vm-1');
		await expect(page.getByRole('heading', { name: 'web-server' })).toBeVisible();

		// The closed mobile inspector and hidden desktop aside must not mount
		// duplicate InspectDrawer instances while no drawer is open.
		await expect(page.getByRole('button', { name: 'Close inspector' })).toHaveCount(0);

		const openInspector = page.getByRole('button', { name: 'Open inspector' });
		await expect(openInspector).toBeVisible();
		await openInspector.focus();
		await page.keyboard.press('Enter');

		const drawer = page.getByRole('dialog', { name: 'Quick inspector' });
		await expect(drawer).toBeVisible();
		await expect(page.getByRole('button', { name: 'Close inspector' })).toHaveCount(1);
		await expect(drawer.getByRole('button', { name: 'Close inspector' })).toBeFocused();
		await expectNotUnderAriaHidden(page, '#mobile-inspector');
		await expectBackgroundInert(page, 'main#shell-main');
		await expectNoAxeViolations(page, 'mobile/tablet inspector drawer at 1024px');

		await page.keyboard.press('Escape');
		await expect(drawer).toHaveCount(0);
		await expect(openInspector).toBeFocused();
		// Closing the drawer does not discard the selected instance.
		await expect(openInspector).toBeVisible();
		await expect(page.locator('[inert]')).toHaveCount(0);
	});

	test('resizing an open mobile navigation drawer to desktop closes it and releases trap locks', async ({
		page
	}) => {
		await installBaseMocks(page);
		await gotoReady(page, '/');

		const menuButton = page.getByRole('button', { name: 'Open menu' });
		await menuButton.focus();
		await page.keyboard.press('Enter');
		const drawer = page.getByRole('dialog', { name: 'Navigation menu' });
		await expect(drawer).toBeVisible();
		await expectBackgroundInert(page, '#shell-main');

		await page.setViewportSize({ width: 1024, height: 768 });
		await expect(page.locator('#mobile-nav-menu')).toBeHidden();
		await expectNoFocusTrapLocks(page);

		// Returning below the mobile breakpoint must not silently reopen it.
		await page.setViewportSize({ width: 390, height: 844 });
		await expect(page.locator('#mobile-nav-menu')).toBeHidden();
		await expectNoFocusTrapLocks(page);
	});

	test('inspector breakpoint switches cleanly at 1279px and 1280px with no empty inspector column', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1279, height: 800 });
		await installBaseMocks(page);
		await gotoReady(page, '/');

		const vmLink = page
			.getByRole('navigation', { name: 'Primary' })
			.getByRole('link', { name: /web-server/ });
		await vmLink.focus();
		await page.keyboard.press('Enter');
		await expect(page).toHaveURL('/vms/vm-1');
		await expect(page.getByRole('heading', { name: 'web-server' })).toBeVisible();

		const openInspector = page.getByRole('button', { name: 'Open inspector' });
		const desktopAside = page.locator('main#shell-main + aside');
		const readLayout = () =>
			page.evaluate(() => {
				const main = document.querySelector<HTMLElement>('#shell-main')!;
				const grid = main.parentElement!;
				const aside = main.nextElementSibling instanceof HTMLElement ? main.nextElementSibling : null;
				return {
					columns: getComputedStyle(grid).gridTemplateColumns.trim().split(/\s+/),
					gridWidth: grid.getBoundingClientRect().width,
					mainWidth: main.getBoundingClientRect().width,
					asideWidth: aside?.getBoundingClientRect().width ?? 0
				};
			});

		// 1279px is still the mobile/tablet inspector path: the trigger is
		// available and the grid collapses to one column (no empty aside).
		await expect(openInspector).toBeVisible();
		await expect(desktopAside).toHaveCount(0);
		const mobileLayout = await readLayout();
		expect(mobileLayout.columns).toHaveLength(1);
		expect(Math.abs(mobileLayout.mainWidth - mobileLayout.gridWidth)).toBeLessThanOrEqual(1);

		await openInspector.focus();
		await page.keyboard.press('Enter');
		const mobileDrawer = page.getByRole('dialog', { name: 'Quick inspector' });
		await expect(mobileDrawer).toBeVisible();
		await expect(desktopAside).toHaveCount(0);
		await page.keyboard.press('Escape');
		await expect(mobileDrawer).toHaveCount(0);
		await expect(openInspector).toBeFocused();

		// At exactly 1280px the desktop inspector path takes over: the mobile
		// trigger is hidden, one aside is mounted, and both columns are filled.
		await page.setViewportSize({ width: 1280, height: 800 });
		await expect(openInspector).toBeHidden();
		await expect(mobileDrawer).toHaveCount(0);
		await expect(desktopAside).toHaveCount(1);
		await expect(desktopAside).toBeVisible();
		await expect(desktopAside.getByRole('button', { name: 'Close inspector' })).toHaveCount(1);
		const desktopLayout = await readLayout();
		expect(desktopLayout.columns).toHaveLength(2);
		expect(desktopLayout.asideWidth).toBeGreaterThan(0);
		expect(
			Math.abs(desktopLayout.mainWidth + desktopLayout.asideWidth - desktopLayout.gridWidth)
		).toBeLessThanOrEqual(2);
		await expectNoFocusTrapLocks(page);
	});

	test('resizing at breakpoints closes the mobile inspector, leaves one desktop inspector, and releases trap locks', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1024, height: 768 });
		await installBaseMocks(page);
		await gotoReady(page, '/');

		const vmLink = page
			.getByRole('navigation', { name: 'Primary' })
			.getByRole('link', { name: /web-server/ });
		await vmLink.focus();
		await page.keyboard.press('Enter');
		await expect(page).toHaveURL('/vms/vm-1');
		await expect(page.getByRole('heading', { name: 'web-server' })).toBeVisible();
		await expect(page.getByRole('button', { name: 'Close inspector' })).toHaveCount(0);

		const openInspector = page.getByRole('button', { name: 'Open inspector' });
		await openInspector.focus();
		await page.keyboard.press('Enter');
		const drawer = page.getByRole('dialog', { name: 'Quick inspector' });
		await expect(drawer).toBeVisible();
		await expect(page.getByRole('button', { name: 'Close inspector' })).toHaveCount(1);
		await expectBackgroundInert(page, 'main#shell-main');

		await page.setViewportSize({ width: 1440, height: 900 });
		await expect(drawer).toHaveCount(0);
		await expect(page.getByRole('button', { name: 'Close inspector' })).toHaveCount(1);
		await expect(page.getByRole('button', { name: 'Close inspector' })).toBeVisible();
		await expectNoFocusTrapLocks(page);

		// Back below the desktop breakpoint, the mobile drawer stays closed
		// rather than reopening from stale state.
		await page.setViewportSize({ width: 1024, height: 768 });
		await expect(page.getByRole('dialog', { name: 'Quick inspector' })).toHaveCount(0);
		await expect(page.getByRole('button', { name: 'Close inspector' })).toHaveCount(0);
		await expectNoFocusTrapLocks(page);
	});

	for (const path of ['/', '/vms', '/tasks', '/vms/vm-1']) {
		test(`no page-level horizontal overflow across supported widths: ${path}`, async ({
			page
		}) => {
			await installBaseMocks(page);
			const widths = [
				{ width: 1440, height: 900 },
				{ width: 1280, height: 800 },
				{ width: 1024, height: 768 },
				{ width: 390, height: 844 }
			];

			for (const viewport of widths) {
				await page.setViewportSize(viewport);
				await page.goto(path);
				await waitForHydration(page);
				await expect(page.locator('main#shell-main')).toBeVisible();
				await expectNoPageOverflow(page, `${path} at ${viewport.width}px`);
			}

			if (path === '/vms') {
				await page.setViewportSize({ width: 390, height: 844 });
				await page.goto(path);
				await waitForHydration(page);
				await expect(page.getByRole('link', { name: 'web-server' })).toBeVisible();
				await expectNoAxeViolations(page, '/vms at 390px');
			}

			if (path === '/vms/vm-1') {
				await page.setViewportSize({ width: 1024, height: 768 });
				await page.goto(path);
				await waitForHydration(page);
				await expect(page.getByRole('heading', { name: 'web-server' })).toBeVisible();
				await expectNoAxeViolations(page, '/vms/vm-1 at 1024px');
			}
		});
	}

	test('reflows without page-level horizontal overflow at 200% zoom-equivalent width (640px) and 2x DPR', async ({
		page
	}) => {
		// 640 CSS px is the layout viewport of a 1280px desktop window at 200%
		// browser zoom. This viewport-size pass is a reflow-equivalence check
		// (not a replacement for manual browser-zoom testing across engines and
		// OSes); the CDP pass below additionally emulates 2x devicePixelRatio
		// and a 640 CSS px layout viewport to catch zoom/DPR-specific layout
		// regressions.
		await page.setViewportSize({ width: 640, height: 800 });
		await installBaseMocks(page);

		for (const path of ['/', '/vms', '/tasks', '/vms/vm-1']) {
			await page.goto(path);
			await waitForHydration(page);
			await expect(page.locator('main#shell-main')).toBeVisible();
			await expectNoPageOverflow(page, `${path} at 200% zoom-equivalent 640px`);
			if (path === '/vms') {
				const description = page.getByTestId('page-header-description');
				await expect(description).toBeVisible();
				const metrics = await description.evaluate((element) => ({
					textLength: element.textContent?.trim().length ?? 0,
					title: element.getAttribute('title'),
					overflowX: element.scrollWidth > element.clientWidth + 1,
					overflowY: element.scrollHeight > element.clientHeight + 1,
					whiteSpace: getComputedStyle(element).whiteSpace,
					textOverflow: getComputedStyle(element).textOverflow,
					width: element.getBoundingClientRect().width
				}));
				expect(metrics.title).toBeNull();
				expect(metrics.textLength).toBeGreaterThan(20);
				expect(metrics.overflowX).toBe(false);
				expect(metrics.overflowY).toBe(false);
				expect(metrics.whiteSpace).not.toBe('nowrap');
				expect(metrics.textOverflow).not.toBe('ellipsis');
				expect(metrics.width).toBeGreaterThan(0);
			}
		}

		await page.goto('/');
		await waitForHydration(page);
		await expectNoAxeViolations(page, 'dashboard at 200% zoom-equivalent 640px');

		const client = await page.context().newCDPSession(page);
		await client.send('Emulation.setDeviceMetricsOverride', {
			width: 640,
			height: 800,
			deviceScaleFactor: 2,
			mobile: false,
			screenWidth: 1280,
			screenHeight: 1600
		});
		const metrics = await page.evaluate(() => ({
			innerWidth: window.innerWidth,
			devicePixelRatio: window.devicePixelRatio
		}));
		expect(metrics).toEqual({ innerWidth: 640, devicePixelRatio: 2 });

		for (const path of ['/', '/vms', '/vms/vm-1']) {
			await page.goto(path);
			await waitForHydration(page);
			await expect(page.locator('main#shell-main')).toBeVisible();
			await expectNoPageOverflow(page, `${path} at 200% zoom / 2x DPR`);
		}
		await expectNoAxeViolations(page, '/vms/vm-1 at 200% zoom / 2x DPR');
		await client.send('Emulation.clearDeviceMetricsOverride');
	});
});
