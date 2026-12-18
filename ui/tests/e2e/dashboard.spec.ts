import { test, expect } from '@playwright/test';
import { loginAsAdmin, setupCommonMocks, navigateClientSide } from './helpers';

test.describe('Dashboard View', () => {
	test.beforeEach(async ({ page }) => {
		await loginAsAdmin(page);
		await setupCommonMocks(page);
		await page.goto('/');
	});

	test('shows overview shell', async ({ page }) => {
		await expect(
			page.getByRole('navigation', { name: 'Primary' }).getByRole('link', { name: 'Overview', exact: true })
		).toBeVisible();
	});

	test('displays overview metrics after client load', async ({ page }) => {
		// Navigate away and back to trigger client-side universal load
		await navigateClientSide(page, '/vms');
		await navigateClientSide(page, '/');
		await expect(page.locator('.cockpit-metrics').getByText('Hosts', { exact: true })).toBeVisible();
		// #799: the dashboard reports observations and the CP projection
		// separately — never a single unqualified "Running Workloads".
		await expect(page.getByText('Observed Running')).toBeVisible();
		await expect(page.getByText('Desired Running')).toBeVisible();
	});
});
