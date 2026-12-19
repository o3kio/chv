import { test, expect } from '@playwright/test';
import {
	loginAsAdmin,
	mockApiResponse,
	mockSettings,
	mockHypervisorSettings,
	mockUsageWithQuota
} from './helpers';

test.describe('Settings', () => {
	test.beforeEach(async ({ page }) => {
		await loginAsAdmin(page);
		await mockApiResponse(page, '**/v1/settings', mockSettings);
	});

	test('settings page loads and shows infrastructure environment', async ({ page }) => {
		await page.goto('/settings');
		await expect(page.getByRole('heading', { name: 'Settings', exact: true })).toBeVisible();
		await expect(page.getByRole('heading', { name: 'Environment', exact: true })).toBeVisible();
		await expect(page.getByText('v0.1.0').first()).toBeVisible();
	});

	test('hypervisor settings page loads with toggles', async ({ page }) => {
		await mockApiResponse(page, '**/v1/settings/hypervisor', mockHypervisorSettings);
		await page.goto('/settings/hypervisor');
		await expect(page.getByRole('heading', { name: 'Hypervisor settings', exact: true })).toBeVisible();
		await expect(page.getByRole('heading', { name: 'CPU', exact: true })).toBeVisible();
	});

	test('navigates from Settings to the Quotas page', async ({ page }) => {
		await mockApiResponse(page, '**/v1/usage', mockUsageWithQuota);
		await mockApiResponse(page, '**/v1/users', { items: [], count: 0 });
		await page.goto('/settings');
		await expect(page.getByRole('heading', { name: 'Settings', exact: true })).toBeVisible();

		await page.getByRole('link', { name: 'Quotas', exact: true }).click();

		await expect(page).toHaveURL(/\/quotas$/);
		await expect(page.getByRole('heading', { name: 'Quotas', exact: true })).toBeVisible();
		await expect(page.getByText('vCPU quota used')).toBeVisible();
		const memoryBlock = page.locator('.quota-block').filter({ hasText: 'Memory (GB)' });
		await expect(memoryBlock.getByText('8 GB', { exact: true })).toBeVisible();
		await expect(memoryBlock.getByText('64 GB', { exact: true })).toBeVisible();
		const storageBlock = page.locator('.quota-block').filter({ hasText: 'Storage (GB)' });
		await expect(storageBlock.getByText('20 GB', { exact: true })).toBeVisible();
		await expect(storageBlock.getByText('500 GB', { exact: true })).toBeVisible();
	});
});
