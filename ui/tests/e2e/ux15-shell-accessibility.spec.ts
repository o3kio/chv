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
	mockNetworks
} from './helpers';

/**
 * UX15 shell accessibility, dialog, navigation, and responsive reflow checks
 * (issue #1123).
 *
 * Scope:
 * - Real Playwright keyboard events and focus assertions for the shell,
 *   command palette, VM creation wizard, destructive confirmation, task
 *   view, mobile navigation drawer, and tablet/mobile inspector drawer.
 * - Axe WCAG A/AA scans, including WCAG 2.2 AA rules.
 *
 * Deliberate exclusions / pending evidence:
 * - `color-contrast` is excluded from the axe baseline because contrast
 *   semantics are tracked separately under UX02 (#1119). Passing these tests
 *   is NOT a claim of contrast qualification or full UX qualification.
 * - Automated/mocked tests cannot qualify real screen-reader output (NVDA,
 *   JAWS, VoiceOver, Orca) or human keyboard/reflow testing. Manual
 *   screen-reader and human evidence remains pending and must be attached to
 *   the issue/PR separately.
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

async function installBaseMocks(page: Page) {
	await loginAsAdmin(page);
	await mockApiResponse(page, '**/v1/overview', mockOverview);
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

		const expectedShortcut = await page.evaluate(() =>
			/Mac|iPhone|iPad|iPod/i.test(navigator.platform) ? '⌘K' : 'Ctrl+K'
		);
		await expect(
			page.getByRole('button', { name: /search commands or jump to a resource/i })
		).toContainText(expectedShortcut);

		await expectNoAxeViolations(page, 'dashboard shell at 1280px');
	});

	test('command palette owns focus and Escape, traps Tab, suppresses editable-field shortcuts, and passes axe', async ({
		page
	}) => {
		await installBaseMocks(page);
		await gotoReady(page, '/');

		const trigger = page.getByRole('button', {
			name: /search commands or jump to a resource/i
		});
		const palette = page.getByRole('dialog', { name: 'Command palette' });

		// Global shortcuts must not steal input from editable fields.
		const fleetSearch = page.getByRole('searchbox', { name: 'Search fleet resources' });
		await fleetSearch.focus();
		await page.keyboard.press('Control+k');
		await expect(palette).toHaveCount(0);
		await page.keyboard.press('Shift+?');
		await expect(page.getByRole('dialog', { name: 'Keyboard shortcuts help' })).toHaveCount(0);
		await expect(fleetSearch).toBeFocused();

		await trigger.focus();
		await page.keyboard.press('Control+k');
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
		await commandSearch.fill('Go to Nodes');
		await expect(options).toHaveCount(1);
		await page.keyboard.press('Enter');
		await expect(page).toHaveURL('/nodes');

		// Escape closes and restores focus to the invoking trigger.
		await trigger.focus();
		await page.keyboard.press('Control+k');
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

		const deploy = page.getByRole('button', { name: /deploy workload/i });
		await expect(deploy).toBeEnabled();
		await deploy.focus();
		await page.keyboard.press('Enter');

		const step1 = page.getByRole('dialog', { name: 'Create VM - Step 1 of 3' });
		await expect(step1).toBeVisible();
		const nameInput = page.locator('#vm-name');
		await expect(nameInput).toBeFocused();
		await expectNotUnderAriaHidden(page, '[role="dialog"]:not([hidden])');
		await expectBackgroundInert(page, 'button:has-text("Deploy workload")');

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
		const step2 = page.getByRole('dialog', { name: 'Create VM - Step 2 of 3' });
		await expect(step2).toBeVisible();
		const username = page.locator('#vm-username');
		await expect(username).toBeFocused({ timeout: 3_000 });
		await expectNoAxeViolations(page, 'create VM wizard step 2');

		await page.keyboard.press('Escape');
		await expect(page.getByRole('dialog', { name: /Create VM - Step/ })).toHaveCount(0);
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
			name: 'Permanently delete instance web-server'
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

	test('task view exposes a keyboard-scrollable contained table, working filter disclosure, and passes axe', async ({
		page
	}) => {
		await installBaseMocks(page);
		await page.setViewportSize({ width: 390, height: 844 });
		await gotoReady(page, '/tasks');

		await expect(page.getByRole('heading', { name: 'Tasks', level: 1 })).toBeVisible();
		await expect(page.getByText('Create VM').first()).toBeVisible();

		// Mobile filter disclosure is a real button with a matching controlled region.
		const filterToggle = page.getByRole('button', { name: /Filters/ });
		const filterContent = page.locator('#filter-content');
		await expect(filterToggle).toHaveAttribute('aria-expanded', 'false');
		await expect(filterToggle).toHaveAttribute('aria-controls', 'filter-content');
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

		const openInspector = page.getByRole('button', { name: 'Open inspector' });
		await expect(openInspector).toBeVisible();
		await openInspector.focus();
		await page.keyboard.press('Enter');

		const drawer = page.getByRole('dialog', { name: 'Quick inspector' });
		await expect(drawer).toBeVisible();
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

	test('reflows without page-level horizontal overflow at 200% zoom-equivalent width (640px)', async ({
		page
	}) => {
		// 640 CSS px is the layout viewport of a 1280px desktop window at 200%
		// browser zoom; this is the reflow check for the supported widths.
		await page.setViewportSize({ width: 640, height: 800 });
		await installBaseMocks(page);

		for (const path of ['/', '/vms', '/tasks', '/vms/vm-1']) {
			await page.goto(path);
			await waitForHydration(page);
			await expect(page.locator('main#shell-main')).toBeVisible();
			await expectNoPageOverflow(page, `${path} at 200% zoom-equivalent 640px`);
		}

		await page.goto('/');
		await waitForHydration(page);
		await expectNoAxeViolations(page, 'dashboard at 200% zoom-equivalent 640px');
	});
});
