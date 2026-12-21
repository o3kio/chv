import { test, expect } from '@playwright/test';
import {
	loginAsAdmin,
	mockApiResponse,
	mockVms,
	mockImages,
	mockNetworks,
	mockNodes,
	waitForHydration
} from './helpers';

test.describe('Instance Management', () => {
	test.beforeEach(async ({ page }) => {
		await loginAsAdmin(page);
		await mockApiResponse(page, '**/v1/vms', mockVms);
		await mockApiResponse(page, '**/v1/images', mockImages);
		await mockApiResponse(page, '**/v1/networks', mockNetworks);
		await mockApiResponse(page, '**/v1/nodes', mockNodes);
		await page.goto('/vms');
		await waitForHydration(page);
	});

	test('renders instance list table with mocked instances', async ({ page }) => {
		await expect(page.getByRole('link', { name: 'web-server', exact: true })).toBeVisible();
		await expect(page.getByRole('link', { name: 'db-server', exact: true })).toBeVisible();
		await expect(page.getByRole('button', { name: /create instance/i })).toBeVisible();
	});

	test('filters instance list by search query', async ({ page }) => {
		// Wait for a data-driven row before interacting: the initial SPA
		// navigation must settle first — a fill that lands while the router
		// is still mid-navigation gets its goto() dropped (a pre-existing
		// flake, reproducible on the pre-migration toolchain as well).
		await expect(page.getByRole('link', { name: 'web-server', exact: true })).toBeVisible();
		const searchInput = page.getByPlaceholder(/name or host/i);
		await searchInput.fill('web');
		await page.waitForURL(/query=web/, { timeout: 10000 });
		await expect(page.getByRole('link', { name: 'web-server', exact: true })).toBeVisible();
	});

	test('clears primary search without a redundant active-filter chip', async ({ page }) => {
		await expect(page.getByRole('link', { name: 'web-server', exact: true })).toBeVisible();
		const searchInput = page.getByPlaceholder(/name or host/i);
		await searchInput.fill('web');
		await page.waitForURL(/query=web/, { timeout: 10000 });
		// The primary search box stays visible in the toolbar, so search-only
		// input does not render a duplicate chip or Clear all control.
		await expect(page.getByRole('button', { name: /clear all/i })).toHaveCount(0);
		await expect(page.getByText('Name: web')).toHaveCount(0);
		await searchInput.fill('');
		await expect(page).not.toHaveURL(/query=web/);
	});

	test('opens create instance modal and validates name', async ({ page }) => {
		await page.getByRole('button', { name: /create instance/i }).click();
		await expect(page.getByText(/create instance — step 1 of 3/i)).toBeVisible();
		const nameInput = page.locator('#vm-name');
		await nameInput.fill('bad_name!');
		await nameInput.blur();
		await expect(page.getByText(/name must contain only lowercase/i)).toBeVisible();
	});

	test('create instance modal pre-selects first image and network', async ({ page }) => {
		await page.getByRole('button', { name: /create instance/i }).click();
		await expect(page.locator('#vm-image')).toHaveValue('img-1');
		await expect(page.locator('#vm-network')).toHaveValue('net-1');
	});

	test('create instance placement options include free memory context', async ({ page }) => {
		await page.getByRole('button', { name: /create instance/i }).click();
		await expect(page.locator('#vm-placement option[value="node-1"]')).toHaveText(
			'hv-01 (12 free vCPUs, 32 GB free memory)'
		);
	});
});
