import { test, expect } from '@playwright/test';
import { loginAsAdmin, mockApiResponse, mockNodes, mockNodeDetail, mockVms } from './helpers';

test.describe('Host Management', () => {
	test.beforeEach(async ({ page }) => {
		await loginAsAdmin(page);
		await mockApiResponse(page, '**/v1/nodes', mockNodes);
		await mockApiResponse(page, '**/v1/vms', mockVms);
		await page.goto('/nodes');
	});

	test('renders host list table with mocked hosts', async ({ page }) => {
		const table = page.getByRole('table');
		await expect(table.getByRole('link', { name: 'hv-01' })).toBeVisible();
		// Enrollment is a control-plane CLI flow (`/v1/nodes/enroll`); the page
		// intentionally ships no create/enroll button until there is a real
		// enrollment UI. Assert the rendered table itself instead of a button
		// that must stay absent.
		await expect(page.getByRole('columnheader', { name: 'Host', exact: true })).toBeVisible();
		await expect(page.getByRole('columnheader', { name: 'CPU capacity', exact: true })).toBeVisible();
		await expect(page.getByRole('columnheader', { name: 'Memory capacity', exact: true })).toBeVisible();
		await expect(page.getByRole('columnheader', { name: 'Storage capacity', exact: true })).toBeVisible();
	});

	test('navigates to host detail page', async ({ page }) => {
		await mockApiResponse(page, '**/v1/nodes/get', mockNodeDetail);
		await page.getByRole('table').getByRole('link', { name: 'hv-01' }).click();
		await expect(page).toHaveURL(/nodes\/node-1/);
		await expect(page.getByText('Host summary')).toBeVisible();
		await expect(page.getByText('Host ID', { exact: true })).toBeVisible();
		// "CPU capacity" and "Memory capacity" appear in both the metric cards
		// and the Configuration card; scope each assertion so strict mode
		// verifies both surfaces.
		await expect(
			page.locator('.inventory-metrics').getByText('CPU capacity', { exact: true })
		).toBeVisible();
		await expect(
			page.locator('.inventory-metrics').getByText('Memory capacity', { exact: true })
		).toBeVisible();
		await expect(
			page.locator('aside.support-area').getByText('CPU capacity', { exact: true })
		).toBeVisible();
		await expect(
			page.locator('aside.support-area').getByText('Memory capacity', { exact: true })
		).toBeVisible();
		await expect(page.getByText('Instances on this host')).toBeVisible();
		await expect(page.getByRole('columnheader', { name: 'Allocated vCPUs', exact: true })).toBeVisible();
		await expect(page.getByText('Node ID', { exact: true })).toHaveCount(0);
	});

	test('filters host list by search query', async ({ page }) => {
		const searchInput = page.getByPlaceholder(/filter by host name or cloud/i);
		await searchInput.fill('hv-01');
		await searchInput.press('Enter');
		await expect(page.getByRole('table').getByRole('link', { name: 'hv-01' })).toBeVisible();
	});
});
