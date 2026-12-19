import { test, expect } from '@playwright/test';
import { loginAsAdmin, setupCommonMocks, navigateClientSide } from './helpers';

test.describe('Dashboard View', () => {
	test.beforeEach(async ({ page }) => {
		await loginAsAdmin(page);
		await setupCommonMocks(page);
		await page.goto('/');
	});

	test('shows overview shell and data-backed sections', async ({ page }) => {
		await expect(
			page.getByRole('navigation', { name: 'Primary' }).getByRole('link', { name: 'Overview', exact: true })
		).toBeVisible();
		await expect(page.getByRole('heading', { name: 'Overview', exact: true })).toBeVisible();
		await expect(page.locator('.cockpit-metrics').getByText('Hosts', { exact: true })).toBeVisible();
		await expect(page.getByRole('heading', { name: 'Summary', exact: true })).toBeVisible();
		await expect(page.getByRole('heading', { name: 'Needs attention', exact: true })).toBeVisible();
		// The control plane does not report aggregate CPU/memory/storage usage
		// on the overview contract, so dead usage cards must not render.
		await expect(page.getByText('Host CPU usage')).toHaveCount(0);
		await expect(page.getByText('Host memory usage')).toHaveCount(0);
		await expect(page.getByRole('heading', { name: 'Resource usage', exact: true })).toHaveCount(0);
	});

	test('displays overview metrics after client load', async ({ page }) => {
		// Navigate away and back to trigger client-side universal load
		await navigateClientSide(page, '/vms');
		await navigateClientSide(page, '/');
		await expect(page.getByRole('heading', { name: 'Overview', exact: true })).toBeVisible();
		await expect(page.locator('.cockpit-metrics').getByText('Hosts', { exact: true })).toBeVisible();
		// #799: the dashboard reports observations and the CP projection
		// separately — never a single unqualified "Running Workloads".
		await expect(page.getByText('Observed Running')).toBeVisible();
		await expect(page.getByText('Desired Running')).toBeVisible();
		await expect(page.getByRole('heading', { name: 'Summary', exact: true })).toBeVisible();
	});
});
