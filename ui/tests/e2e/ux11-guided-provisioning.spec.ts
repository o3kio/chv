import { test, expect, type Page } from '@playwright/test';
import {
	loginAsAdmin,
	mockApiResponse,
	mockHypervisorSettings,
	mockImages,
	mockNetworks,
	mockNodes,
	mockOverview,
	mockVms,
	waitForHydration
} from './helpers';

const TWO_IMAGES = {
	items: [
		{
			image_id: 'img-1',
			name: 'ubuntu-22.04',
			os: 'Linux',
			version: '22.04',
			status: 'ready',
			size: '2 GiB'
		},
		{
			image_id: 'img-2',
			name: 'debian-12',
			os: 'Linux',
			version: '12',
			status: 'ready',
			size: '1 GiB'
		}
	],
	page: { page: 1, page_size: 50, total_items: 2 },
	filters: { applied: {} }
};

const TWO_NETWORKS = {
	items: [
		{
			network_id: 'net-1',
			name: 'default-net',
			health: 'healthy',
			exposure: 'private',
			attached_vms: 2,
			dhcp_enabled: true,
			ipam_mode: 'internal',
			is_default: true
		},
		{
			network_id: 'net-2',
			name: 'lab-net',
			health: 'degraded',
			exposure: 'public',
			attached_vms: 0,
			dhcp_enabled: false,
			ipam_mode: 'static',
			is_default: false,
			uplink_iface: 'eth1'
		}
	],
	page: { page: 1, page_size: 50, total_items: 2 },
	filters: { applied: {} }
};

function nodeItem(overrides: {
	node_id: string;
	name: string;
	schedulable?: boolean;
	health?: string;
	derived_health?: string;
	cpu_threads?: number;
	memory_bytes?: number;
	cpu_committed?: number;
	memory_committed?: number;
	cpu_free?: number;
	memory_free?: number;
	storage_classes?: string[];
	network_capabilities?: string[];
}) {
	return {
		node_id: overrides.node_id,
		name: overrides.name,
		health: overrides.health ?? 'healthy',
		placement: {
			schedulable: overrides.schedulable ?? true,
			derived_health: overrides.derived_health ?? 'healthy',
			cpu_threads: overrides.cpu_threads ?? 16,
			memory_bytes: overrides.memory_bytes ?? 64 * 1024 ** 3,
			cpu_committed: overrides.cpu_committed ?? 4,
			memory_committed: overrides.memory_committed ?? 32 * 1024 ** 3,
			cpu_free: overrides.cpu_free ?? 12,
			memory_free: overrides.memory_free ?? 32 * 1024 ** 3,
			storage_classes: overrides.storage_classes ?? [],
			network_capabilities: overrides.network_capabilities ?? []
		}
	};
}

const HEALTHY_NODES = {
	items: [
		nodeItem({
			node_id: 'node-1',
			name: 'hv-01',
			storage_classes: ['local', 'ceph', 'nfs']
		})
	],
	page: { page: 1, page_size: 50, total_items: 1 },
	filters: { applied: {} }
};

const PLACEMENT_NODES = {
	items: [
		nodeItem({
			node_id: 'node-1',
			name: 'hv-01',
			storage_classes: ['local', 'ceph'],
			network_capabilities: ['vlan-uplink:eth0']
		}),
		nodeItem({
			node_id: 'node-2',
			name: 'hv-02',
			schedulable: false,
			health: 'degraded',
			derived_health: 'stale',
			cpu_threads: 8,
			memory_bytes: 16 * 1024 ** 3,
			cpu_committed: 0,
			memory_committed: 0,
			cpu_free: 8,
			memory_free: 16 * 1024 ** 3,
			storage_classes: ['local']
		}),
		nodeItem({
			node_id: 'node-3',
			name: 'hv-03',
			cpu_threads: 4,
			memory_bytes: 4 * 1024 ** 3,
			cpu_committed: 0,
			memory_committed: 0,
			cpu_free: 2,
			memory_free: 4 * 1024 ** 3,
			storage_classes: ['local']
		})
	],
	page: { page: 1, page_size: 50, total_items: 3 },
	filters: { applied: {} }
};

const INHERITED_SETTINGS = {
	...mockHypervisorSettings,
	settings: {
		...mockHypervisorSettings.settings,
		cpu_nested: true,
		serial_mode: 'Socket',
		memory_shared: false,
		iommu: false,
		profile_id: 'default'
	}
};

interface HarnessOptions {
	images?: unknown;
	networks?: unknown;
	nodes?: unknown;
	settings?: unknown;
	createResponse?: Record<string, unknown>;
}

async function setupProvisioningHarness(page: Page, options: HarnessOptions = {}) {
	let createPayload: Record<string, unknown> | null = null;
	await mockApiResponse(page, '**/v1/overview', mockOverview);
	await mockApiResponse(page, /\/v1\/vms$/, mockVms);
	await mockApiResponse(page, /\/v1\/images$/, options.images ?? mockImages);
	await mockApiResponse(page, /\/v1\/networks$/, options.networks ?? mockNetworks);
	await mockApiResponse(page, /\/v1\/nodes$/, options.nodes ?? mockNodes);
	await mockApiResponse(
		page,
		/\/v1\/settings\/hypervisor$/,
		options.settings ?? mockHypervisorSettings
	);
	await page.route(/\/v1\/vms\/create$/, async (route) => {
		createPayload = JSON.parse(route.request().postData() ?? '{}');
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify(
				options.createResponse ?? {
					accepted: true,
					task_id: 'task-guided-ok',
					vm_id: 'vm-guided',
					recorded_status: 'succeeded',
					summary: 'CreateVm'
				}
			)
		});
	});
	return {
		getCreatePayload: () => createPayload
	};
}

async function openWizard(page: Page) {
	await page.getByRole('button', { name: /create instance/i }).click();
	const step1 = page.getByRole('dialog', { name: 'Create instance — Step 1 of 3' });
	await expect(step1).toBeVisible();
	return step1;
}

async function gotoVms(page: Page) {
	await page.goto('/vms');
	await waitForHydration(page);
	await expect(page.getByRole('button', { name: /create instance/i })).toBeVisible();
}

test.describe('UX11 guided and recoverable instance provisioning', () => {
	test.beforeEach(async ({ page }) => {
		await loginAsAdmin(page);
	});

	test('healthy creation shows deliberate selections, effective overrides, exact review and submitted payload without persisting secrets', async ({
		page
	}) => {
		const consoleMessages: string[] = [];
		page.on('console', (message) => consoleMessages.push(message.text()));
		const harness = await setupProvisioningHarness(page, {
			images: TWO_IMAGES,
			networks: TWO_NETWORKS,
			nodes: HEALTHY_NODES,
			settings: INHERITED_SETTINGS
		});
		await gotoVms(page);
		const step1 = await openWizard(page);

		// Several ready images require an explicit choice; the default network is visible.
		await expect(page.locator('#vm-image')).toHaveValue('');
		await expect(step1.getByText(/no image is preselected when several are ready/i)).toBeVisible();
		await expect(page.locator('#vm-network')).toHaveValue('net-1');
		await expect(step1.getByText(/Marked as the default network/)).toBeVisible();

		// Network exposure, health and unattached state are explained from real data.
		await page.locator('#vm-network').selectOption('net-2');
		await expect(step1.getByText(/Unattached — 0 instances attached/)).toBeVisible();
		await expect(step1.getByText(/Exposure: public/)).toBeVisible();
		await expect(step1.getByText(/Selected network health is degraded/)).toBeVisible();
		await page.locator('#vm-network').selectOption('net-1');

		await page.locator('#vm-name').fill('guided-01');
		await page.locator('#vm-image').selectOption('img-2');
		await expect(
			step1.getByRole('button', { name: /Compute/ })
		).toContainText('4 vCPU · 8 GB memory · 40 GB boot volume');
		await step1.getByRole('button', { name: /Compute/ }).click();
		await expect(page.locator('#vm-vcpu')).toHaveValue('4');
		await expect(page.locator('#vm-memory')).toHaveValue('8192');
		await expect(page.locator('#vm-disk-size')).toHaveValue('40');
		await page.locator('#vm-memory').fill('6144');
		await expect(step1.getByText(/Custom resources/)).toBeVisible();

		// Invalid resources produce field-level feedback and block Next.
		await page.locator('#vm-vcpu').fill('0');
		await expect(step1.getByText(/vCPUs must be a whole number of at least 1/)).toBeVisible();
		await expect(step1.getByRole('button', { name: 'Next', exact: true })).toBeDisabled();
		await page.locator('#vm-vcpu').fill('4');

		// Only advertised, supported storage classes are offered.
		await expect(page.locator('#vm-storage-class option[value="nfs"]')).toHaveCount(0);
		await expect(step1.getByText(/NFS boot volumes require an export linkage/)).toBeVisible();
		await page.locator('#vm-storage-class').selectOption('ceph');

		// Automatic placement explains least-allocated policy and allocatable resources.
		await expect(step1.getByText(/Automatic — least allocated \(1 eligible host\)/)).toBeVisible();
		await expect(
			step1.getByText(/Current eligible hosts: hv-01: 12 allocatable vCPU, 32 GB allocatable memory/)
		).toBeVisible();
		await page.locator('#vm-placement').selectOption('node-1');
		await expect(step1.getByText(/Pinned to hv-01/)).toBeVisible();
		await expect(step1.getByText(/Host allocatable resources: 12 vCPU, 32 GB memory/)).toBeVisible();

		// Advanced options expose inherited/effective values and consequences.
		await step1.getByRole('button', { name: /Advanced options — Hypervisor overrides/ }).click();
		await expect(step1.getByText(/Inherited from global hypervisor settings \(profile default\)/)).toBeVisible();
		await expect(step1.locator('#override-cpu_nested option[value=""]')).toHaveText(
			'Inherit global (On)'
		);
		await expect(step1.getByText('Effective: On (inherited global).')).toBeVisible();
		await step1.locator('#override-cpu_nested').selectOption('false');
		await expect(step1.getByText('Effective: Off (instance override).')).toBeVisible();
		await expect(
			step1.getByText(/Exposes hardware virtualization extensions to the guest/)
		).toBeVisible();
		await step1.locator('#override-iommu').selectOption('true');
		await expect(
			step1.getByText('Shared memory must be On when IOMMU is enabled for this instance.')
		).toBeVisible();
		await expect(step1.getByRole('button', { name: 'Next', exact: true })).toBeDisabled();

		// Collapsing the expert panel keeps the error visible and offers a focus path.
		await step1.getByRole('button', { name: /Advanced options — Hypervisor overrides/ }).click();
		await expect(step1.locator('#advanced-options-toggle')).toHaveAttribute('aria-expanded', 'false');
		const advancedSummary = step1.locator('#advanced-overrides-error-summary');
		await expect(advancedSummary).toBeVisible();
		await expect(advancedSummary).toContainText(
			'Shared memory must be On when IOMMU is enabled for this instance.'
		);
		await expect(step1.locator('#advanced-options-toggle')).toHaveAttribute(
			'aria-describedby',
			'advanced-overrides-error-summary'
		);
		await step1.getByRole('button', { name: 'Review advanced options' }).click();
		await expect(step1.locator('#advanced-options-toggle')).toHaveAttribute('aria-expanded', 'true');
		await expect(page.locator('#override-memory_shared')).toBeFocused();
		await expect(page.locator('#override-memory_shared')).toHaveAttribute(
			'aria-describedby',
			'override-error-memory_shared'
		);

		await step1.locator('#override-memory_shared').selectOption('true');
		await expect(
			step1.getByText('Shared memory must be On when IOMMU is enabled for this instance.')
		).toHaveCount(0);
		await step1.locator('#override-serial_mode').selectOption('Pty');
		await step1.getByLabel('Vsock monitoring transport').check();
		await expect(step1.getByRole('button', { name: 'Next', exact: true })).toBeEnabled();

		// Accidental close warns and keeping editing preserves entered values.
		await page.keyboard.press('Escape');
		const discardDialog = page.getByRole('dialog', { name: 'Discard unsaved instance input?' });
		await expect(discardDialog).toBeVisible();
		await discardDialog.getByRole('button', { name: 'Keep editing' }).click();
		await expect(discardDialog).toHaveCount(0);
		await expect(step1).toBeVisible();
		await expect(page.locator('#vm-name')).toHaveValue('guided-01');

		await step1.getByRole('button', { name: 'Next', exact: true }).click();
		const step2 = page.getByRole('dialog', { name: 'Create instance — Step 2 of 3' });
		await expect(step2).toBeVisible();
		await page.locator('#vm-username').fill('deploy');
		const sshKey = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITest deploy@laptop';
		await page.locator('#vm-ssh-key').fill(sshKey);
		await page.locator('#vm-userdata').fill('#cloud-config\npackages:\n  - nginx\n');
		await expect(step2.getByRole('button', { name: 'Next', exact: true })).toBeEnabled();
		await step2.getByRole('button', { name: 'Next', exact: true }).click();

		const review = page.getByRole('dialog', { name: 'Create instance — Step 3 of 3' });
		await expect(review.getByRole('heading', { name: 'Review configuration' })).toBeVisible();
		await expect(review).toContainText('guided-01');
		await expect(review).toContainText('debian-12');
		await expect(review).toContainText('default-net');
		await expect(review).toContainText('Exposure: private');
		await expect(review).toContainText('Pinned to hv-01');
		await expect(review).toContainText('4 vCPUs · 6 GB (6144 MB) allocated memory');
		await expect(review).toContainText('40 GB · storage class: ceph');
		await expect(review).toContainText('deploy via cloud-init');
		await expect(review).toContainText('1 public key');
		await expect(review).toContainText('ssh-ed25519 (deploy@laptop)');
		await expect(review).toContainText('Cloud-init user deploy with SSH public key and custom cloud-init');
		const cloudInitDetails = review.locator('.review-code-disclosure');
		await expect(cloudInitDetails).not.toHaveAttribute('open', '');
		await cloudInitDetails.locator('summary').click();
		await expect(cloudInitDetails).toHaveAttribute('open', '');
		await expect(review.locator('pre')).toBeVisible();
		await expect(review.locator('pre')).toContainText('name: deploy');
		await expect(review.locator('pre')).toContainText(sshKey);
		await expect(review.locator('pre')).toContainText('nginx');
		await expect(review).toContainText('4 instance overrides');
		await expect(review).toContainText('Nested virtualization: Off');
		await expect(review).toContainText('· instance override · Inherited: On');
		await expect(review).toContainText('Inherited: On');
		await expect(review).toContainText('Vsock monitoring');
		await expect(review).toContainText('Enabled');

		const beforeSubmitStorage = await page.evaluate(() => ({
			localStorage: JSON.stringify(window.localStorage),
			sessionStorage: JSON.stringify(window.sessionStorage),
			cookies: document.cookie,
			href: window.location.href
		}));
		for (const value of [
			beforeSubmitStorage.localStorage,
			beforeSubmitStorage.sessionStorage,
			beforeSubmitStorage.cookies,
			beforeSubmitStorage.href
		]) {
			expect(value).not.toContain('AAAAC3NzaC1lZDI1NTE5AAAAITest');
			expect(value).not.toContain('nginx');
			expect(value).not.toContain('#cloud-config');
		}

		await review.getByRole('button', { name: 'Create instance', exact: true }).click();
		const outcome = page.getByTestId('operation-outcome');
		await expect(outcome).toHaveAttribute('data-phase', 'terminal-success');
		await expect(outcome).toContainText(/Completed/i);
		await expect(page.getByTestId('operation-reference')).toHaveText('task-guided-ok');
		await expect(outcome).toContainText('The operation completed successfully. No retry is needed.');
		await expect(page.getByTestId('operation-reference')).toHaveCount(1);

		const payload = harness.getCreatePayload();
		expect(payload).toMatchObject({
			name: 'guided-01',
			image_id: 'img-2',
			network_id: 'net-1',
			node_id: 'node-1',
			placement: { policy: 'explicit' },
			vcpu: 4,
			memory_mb: 6144,
			volume_size_gb: 40,
			storage_class: 'ceph',
			requested_by: 'webui',
			vsock_enabled: true
		});
		expect(payload?.hypervisor_overrides).toEqual({
			cpu_nested: false,
			memory_shared: true,
			iommu: true,
			serial_mode: 'Pty'
		});
		const cloudInit = String(payload?.cloud_init_userdata ?? '');
		expect(cloudInit).toContain('name: deploy');
		expect(cloudInit).toContain(sshKey);
		expect(cloudInit).toContain('packages:');
		expect(cloudInit).toContain('nginx');

		const afterSubmitStorage = await page.evaluate(() => ({
			localStorage: JSON.stringify(window.localStorage),
			sessionStorage: JSON.stringify(window.sessionStorage),
			cookies: document.cookie,
			href: window.location.href
		}));
		for (const value of [
			afterSubmitStorage.localStorage,
			afterSubmitStorage.sessionStorage,
			afterSubmitStorage.cookies,
			afterSubmitStorage.href
		]) {
			expect(value).not.toContain('AAAAC3NzaC1lZDI1NTE5AAAAITest');
			expect(value).not.toContain('nginx');
			expect(value).not.toContain('#cloud-config');
		}
		for (const message of consoleMessages) {
			expect(message).not.toContain('AAAAC3NzaC1lZDI1NTE5AAAAITest');
			expect(message).not.toContain('nginx');
		}

		await page.getByRole('button', { name: 'Close', exact: true }).click();
		await expect(page.getByRole('dialog')).toHaveCount(0);
	});

	test('missing prerequisites show loading/empty states with retry and setup links while preserving input', async ({
		page
	}) => {
		await setupProvisioningHarness(page, {
			images: {
				items: [
					{
						image_id: 'img-importing',
						name: 'ubuntu-importing',
						status: 'importing'
					}
				],
				page: { page: 1, page_size: 50, total_items: 1 },
				filters: { applied: {} }
			},
			networks: {
				items: [],
				page: { page: 1, page_size: 50, total_items: 0 },
				filters: { applied: {} }
			},
			nodes: {
				items: [],
				page: { page: 1, page_size: 50, total_items: 0 },
				filters: { applied: {} }
			}
		});
		await gotoVms(page);
		const modal = await openWizard(page);
		await page.locator('#vm-name').fill('preserve-me');

		await expect(modal.getByText(/No ready images are available/)).toBeVisible();
		await expect(modal.getByText(/Not ready: ubuntu-importing \(importing\)/)).toBeVisible();
		await expect(modal.getByRole('button', { name: 'Retry images' })).toBeVisible();
		const imagesLink = modal.getByRole('link', { name: 'Go to Images' });
		await expect(imagesLink).toHaveAttribute('href', '/images');
		await expect(imagesLink).toHaveAttribute('target', '_blank');
		await expect(imagesLink).toHaveAttribute('rel', 'noopener');

		await expect(modal.getByText(/No networks exist/)).toBeVisible();
		await expect(modal.getByRole('button', { name: 'Retry networks' })).toBeVisible();
		const networksLink = modal.getByRole('link', { name: 'Open Networks' });
		await expect(networksLink).toHaveAttribute('href', '/networks');
		await expect(networksLink).toHaveAttribute('target', '_blank');
		await expect(networksLink).toHaveAttribute('rel', 'noopener');
		await page.locator('#vm-network').selectOption('default');
		await expect(page.locator('#vm-network')).toHaveValue('default');
		await expect(modal.getByText(/Explicit auto-create default network/)).toBeVisible();

		await expect(modal.getByText(/No hosts are enrolled for placement/)).toBeVisible();
		await expect(modal.getByText(/No host currently advertises a storage class/)).toBeVisible();
		await expect(modal.getByRole('button', { name: 'Retry hosts' })).toBeVisible();
		const nodesLink = modal.getByRole('link', { name: 'Open Nodes' });
		await expect(nodesLink).toHaveAttribute('href', '/nodes');
		await expect(nodesLink).toHaveAttribute('target', '_blank');
		await expect(nodesLink).toHaveAttribute('rel', 'noopener');

		await expect(modal.getByRole('button', { name: 'Next', exact: true })).toBeDisabled();
		await expect(page.locator('#vm-name')).toHaveValue('preserve-me');
	});

	test('NFS-only host inventory explains the unsupported storage class distinctly from an empty inventory', async ({
		page
	}) => {
		await setupProvisioningHarness(page, {
			nodes: {
				items: [
					nodeItem({
						node_id: 'node-1',
						name: 'hv-01',
						storage_classes: ['nfs']
					})
				],
				page: { page: 1, page_size: 50, total_items: 1 },
				filters: { applied: {} }
			}
		});
		await gotoVms(page);
		const modal = await openWizard(page);
		await expect(
			modal.getByText(
				/Hosts advertise only NFS storage, which is not selectable in this guided flow/
			)
		).toBeVisible();
		await expect(modal.getByText(/No host currently advertises a storage class/)).toHaveCount(0);
		await expect(modal.getByText(/NFS boot volumes require an export linkage/)).toHaveCount(0);
		await expect(page.locator('#vm-storage-class option[value="nfs"]')).toHaveCount(0);
	});

	test('targeted prerequisite retry recovers each failed request while preserving entered values', async ({
		page
	}) => {
		let imageCalls = 0;
		let networkCalls = 0;
		let nodeCalls = 0;
		let hypervisorCalls = 0;
		const ok = async (route: import('@playwright/test').Route, body: unknown) => {
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify(body)
			});
		};
		const unavailable = async (route: import('@playwright/test').Route, message: string) => {
			await route.fulfill({
				status: 503,
				contentType: 'application/json',
				body: JSON.stringify({ message, code: 'UNAVAILABLE' })
			});
		};
		await mockApiResponse(page, '**/v1/overview', mockOverview);
		await mockApiResponse(page, /\/v1\/vms$/, mockVms);
		await page.route(/\/v1\/images$/, async (route) => {
			imageCalls += 1;
			if (imageCalls === 1) return unavailable(route, 'image registry unavailable');
			return ok(route, mockImages);
		});
		await page.route(/\/v1\/networks$/, async (route) => {
			networkCalls += 1;
			if (networkCalls === 1) return unavailable(route, 'network directory unavailable');
			return ok(route, mockNetworks);
		});
		await page.route(/\/v1\/nodes$/, async (route) => {
			const requestBody = JSON.parse(route.request().postData() ?? '{}');
			// The shell sidebar separately fetches inventory with page_size 100;
			// only the wizard's page_size 200 load is targeted by this retry test.
			if (requestBody.page_size !== 200) return ok(route, mockNodes);
			nodeCalls += 1;
			if (nodeCalls === 1) return unavailable(route, 'node inventory unavailable');
			return ok(route, mockNodes);
		});
		await page.route(/\/v1\/settings\/hypervisor$/, async (route) => {
			hypervisorCalls += 1;
			if (hypervisorCalls === 1) return unavailable(route, 'settings store unavailable');
			return ok(route, mockHypervisorSettings);
		});

		await gotoVms(page);
		const modal = await openWizard(page);
		await page.locator('#vm-name').fill('keep-me');
		await expect(modal.getByText(/Images could not be loaded: image registry unavailable/)).toBeVisible();
		await expect(modal.getByText(/Networks could not be loaded: network directory unavailable/)).toBeVisible();
		await expect(modal.getByText(/Host placement data could not be loaded: node inventory unavailable/)).toBeVisible();

		await modal.getByRole('button', { name: 'Retry images' }).click();
		await expect(page.locator('#vm-image')).toHaveValue('img-1');
		await expect(page.locator('#vm-name')).toHaveValue('keep-me');
		await expect(modal.getByText(/Networks could not be loaded/)).toBeVisible();
		await expect(modal.getByText(/Host placement data could not be loaded/)).toBeVisible();

		await modal.getByRole('button', { name: 'Retry networks' }).click();
		await expect(page.locator('#vm-network')).toHaveValue('net-1');
		await expect(page.locator('#vm-name')).toHaveValue('keep-me');
		await expect(modal.getByText(/Host placement data could not be loaded/)).toBeVisible();

		await modal.getByRole('button', { name: 'Retry hosts' }).click();
		await expect(page.locator('#vm-placement option[value="node-1"]')).toHaveText(
			'hv-01 (12 free vCPUs, 32 GB free memory)'
		);
		await expect(page.locator('#vm-name')).toHaveValue('keep-me');
		await expect(modal.getByText(/Host placement data could not be loaded/)).toHaveCount(0);

		await modal.getByRole('button', { name: /Advanced options — Hypervisor overrides/ }).click();
		await expect(
			modal.getByText(/Inherited hypervisor settings could not be loaded: settings store unavailable/)
		).toBeVisible();
		const settingsLink = modal.getByRole('link', { name: 'Open hypervisor settings' });
		await expect(settingsLink).toHaveAttribute('href', '/settings/hypervisor');
		await expect(settingsLink).toHaveAttribute('target', '_blank');
		await expect(settingsLink).toHaveAttribute('rel', 'noopener');
		await modal.getByRole('button', { name: 'Retry settings' }).click();
		await expect(modal.getByText(/Inherited from global hypervisor settings/)).toBeVisible();
		await expect(modal.getByText(/settings store unavailable/)).toHaveCount(0);
		await expect(page.locator('#vm-name')).toHaveValue('keep-me');
		await expect(modal.getByRole('button', { name: 'Next', exact: true })).toBeEnabled();

		expect(imageCalls).toBe(2);
		expect(networkCalls).toBe(2);
		expect(nodeCalls).toBe(2);
		expect(hypervisorCalls).toBe(2);
	});

	test('auto and pinned placement explain allocatable resources and incompatible or unschedulable targets', async ({
		page
	}) => {
		await setupProvisioningHarness(page, {
			nodes: PLACEMENT_NODES
		});
		await gotoVms(page);
		const modal = await openWizard(page);
		await page.locator('#vm-name').fill('placement-01');

		await expect(page.locator('#vm-placement')).toHaveValue('auto');
		await expect(modal.getByText(/Automatic — least allocated \(2 eligible hosts\)/)).toBeVisible();
		await expect(
			modal.getByText(/Automatic placement uses policy least-allocated/)
		).toBeVisible();
		await expect(page.locator('#vm-placement option[value="node-1"]')).toHaveText(
			'hv-01 (12 free vCPUs, 32 GB free memory)'
		);
		const unschedulableOption = page.locator('#vm-placement option[value="node-2"]');
		await expect(unschedulableOption).toBeDisabled();
		await expect(unschedulableOption).toContainText('hv-02 (unavailable: not schedulable');
		await expect(modal.getByText(/Unavailable or incompatible hosts/)).toBeVisible();
		await expect(
			modal.getByText(/hv-02 \(node-2\): not schedulable \(health: stale;/)
		).toBeVisible();

		await page.locator('#vm-placement').selectOption('node-3');
		await expect(modal.getByText(/Pinned to hv-03/)).toBeVisible();
		await expect(modal.getByText(/Host allocatable resources: 2 vCPU, 4 GB memory/)).toBeVisible();
		await expect(modal.getByRole('button', { name: 'Next', exact: true })).toBeEnabled();

		await page.locator('#vm-vcpu').fill('4');
		await expect(
			modal.getByText(/Cannot pin to hv-03: requested 4 vCPU exceeds 2 free vCPU \(0 committed of 4\)\./)
		).toBeVisible();
		await expect(page.locator('#vm-placement option[value="node-3"]')).toBeDisabled();
		await expect(modal.getByRole('button', { name: 'Next', exact: true })).toBeDisabled();

		await page.locator('#vm-placement').selectOption('auto');
		await expect(modal.getByText(/Automatic — least allocated \(1 eligible host\)/)).toBeVisible();
		await expect(
			modal.getByText(/Current eligible hosts: hv-01: 12 allocatable vCPU, 32 GB allocatable memory/)
		).toBeVisible();
		await page.locator('#vm-storage-class').selectOption('ceph');
		await expect(modal.getByRole('button', { name: 'Next', exact: true })).toBeEnabled();

		await page.locator('#vm-placement').selectOption('node-1');
		await expect(modal.getByText(/Pinned to hv-01/)).toBeVisible();
		await expect(modal.getByText(/Host allocatable resources: 12 vCPU, 32 GB memory/)).toBeVisible();
		await expect(modal.getByRole('button', { name: 'Next', exact: true })).toBeEnabled();
	});

	test('network class and uplink placement matches advertised host capabilities and explains refusals', async ({
		page
	}) => {
		const classNetwork = {
			items: [
				{
					network_id: 'net-vlan',
					name: 'vlan-200',
					health: 'healthy',
					exposure: 'private',
					attached_vms: 1,
					dhcp_enabled: true,
					ipam_mode: 'internal',
					is_default: true,
					network_class: 'vlan-access',
					vlan_id: 200,
					uplink_iface: 'eth1',
					l2_segment_id: 'rack-a/leaf1',
					mtu: 1500,
					dhcp_mode: 'chv',
					role: 'tenant',
					migratable: false,
					untagged: false
				}
			],
			page: { page: 1, page_size: 50, total_items: 1 },
			filters: { applied: {} }
		};
		const classNodes = {
			items: [
				nodeItem({
					node_id: 'node-legacy',
					name: 'hv-legacy',
					storage_classes: ['local'],
					network_capabilities: []
				}),
				nodeItem({
					node_id: 'node-wrong-class',
					name: 'hv-wrong-class',
					storage_classes: ['local'],
					network_capabilities: ['bridge', 'vlan-uplink:eth1']
				}),
				nodeItem({
					node_id: 'node-wrong-uplink',
					name: 'hv-wrong-uplink',
					storage_classes: ['local'],
					network_capabilities: ['vlan-access', 'vlan-uplink:eth0']
				}),
				nodeItem({
					node_id: 'node-ready',
					name: 'hv-vlan',
					storage_classes: ['local'],
					network_capabilities: ['vlan-access', 'vlan-uplink:eth1']
				})
			],
			page: { page: 1, page_size: 50, total_items: 4 },
			filters: { applied: {} }
		};
		await setupProvisioningHarness(page, { networks: classNetwork, nodes: classNodes });
		await gotoVms(page);
		const modal = await openWizard(page);
		await page.locator('#vm-name').fill('vlan-placement');
		await expect(page.locator('#vm-network')).toHaveValue('net-vlan');

		await expect(modal.getByText(/Automatic — least allocated \(1 eligible host\)/)).toBeVisible();
		await expect(modal.getByText(/Current eligible hosts: hv-vlan:/)).toBeVisible();
		await expect(
			modal.getByText(
				/hv-legacy \(node-legacy\): host is a legacy bridge-only host and cannot offer network class vlan-access/
			)
		).toBeVisible();
		await expect(
			modal.getByText(/hv-legacy \(node-legacy\):.*does not advertise uplink eth1 required by the selected network \(advertised: none\)/)
		).toBeVisible();
		await expect(
			modal.getByText(
				/hv-wrong-class \(node-wrong-class\): does not advertise network class vlan-access \(advertised: bridge, vlan-uplink:eth1\)/
			)
		).toBeVisible();
		await expect(
			modal.getByText(
				/hv-wrong-uplink \(node-wrong-uplink\): does not advertise uplink eth1 required by the selected network \(advertised: vlan-access, vlan-uplink:eth0\)/
			)
		).toBeVisible();
		await expect(page.locator('#vm-placement option[value="node-wrong-class"]')).toBeDisabled();
		await expect(page.locator('#vm-placement option[value="node-wrong-uplink"]')).toBeDisabled();
		await expect(page.locator('#vm-placement option[value="node-ready"]')).toContainText(
			'hv-vlan'
		);
		await expect(modal.getByRole('button', { name: 'Next', exact: true })).toBeEnabled();
		await page.locator('#vm-placement').selectOption('node-ready');
		await expect(modal.getByText(/Pinned to hv-vlan/)).toBeVisible();
	});

	test('invalid resources, SSH keys and contradictory cloud-init get field-level feedback', async ({
		page
	}) => {
		await setupProvisioningHarness(page);
		await gotoVms(page);
		const step1 = await openWizard(page);
		await page.locator('#vm-name').fill('invalid-01');
		await page.locator('#vm-vcpu').fill('0');
		await expect(step1.getByText(/vCPUs must be a whole number of at least 1/)).toBeVisible();
		await expect(step1.getByRole('button', { name: 'Next', exact: true })).toBeDisabled();
		await page.locator('#vm-vcpu').fill('2');
		await expect(step1.getByRole('button', { name: 'Next', exact: true })).toBeEnabled();
		await step1.getByRole('button', { name: 'Next', exact: true }).click();

		const step2 = page.getByRole('dialog', { name: 'Create instance — Step 2 of 3' });
		await expect(step2).toBeVisible();
		const next = step2.getByRole('button', { name: 'Next', exact: true });
		await page.locator('#vm-ssh-key').fill('-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n');
		await expect(
			step2.getByText(/SSH private keys must never be entered/).first()
		).toBeVisible();
		await expect(page.locator('#vm-ssh-key')).toHaveAttribute('aria-invalid', 'true');
		await expect(next).toBeDisabled();

		await page.locator('#vm-ssh-key').fill('');
		await page.locator('#vm-userdata').fill('#cloud-config\npackages: [');
		await expect(step2.getByText(/Cloud-init user data is not valid YAML/).first()).toBeVisible();
		await expect(page.locator('#vm-userdata')).toHaveAttribute('aria-invalid', 'true');
		await expect(next).toBeDisabled();

		await page.locator('#vm-userdata').fill('#cloud-config\nusers:\n  - name: other\n');
		await expect(
			step2.getByText(/conflicts with the generated Guest access user/).first()
		).toBeVisible();
		await expect(next).toBeDisabled();

		await page.locator('#vm-userdata').fill('#cloud-config\npackages:\n  - nginx\n');
		await expect(step2.getByText(/conflicts with the generated Guest access user/)).toHaveCount(0);
		await expect(page.locator('#vm-userdata')).toHaveAttribute('aria-invalid', 'false');
		await expect(next).toBeEnabled();
		await next.click();

		const review = page.getByRole('dialog', { name: 'Create instance — Step 3 of 3' });
		await expect(review.getByRole('heading', { name: 'Review configuration' })).toBeVisible();
		const cloudInitDetails = review.locator('.review-code-disclosure');
		await cloudInitDetails.locator('summary').click();
		await expect(cloudInitDetails).toHaveAttribute('open', '');
		await expect(review.locator('pre')).toBeVisible();
		await expect(review.locator('pre')).toContainText('packages:');
		await expect(review.locator('pre')).toContainText('nginx');
	});

	test('accepted create hands off one operation reference and keeps safe diagnostics when the operation fails', async ({
		page
	}) => {
		let releaseStream!: (body: string) => void;
		const streamBody = new Promise<string>((resolve) => {
			releaseStream = resolve;
		});
		await page.route(/\/v1\/tasks\/stream/, async (route) => {
			const body = await streamBody;
			await route.fulfill({
				status: 200,
				headers: {
					'content-type': 'text/event-stream',
					'cache-control': 'no-cache'
				},
				body
			});
		});
		await mockApiResponse(page, /\/v1\/tasks$/, {
			items: [],
			page: { page: 1, page_size: 50, total_items: 0 },
			filters: { applied: {} }
		});
		await mockApiResponse(page, /\/v1\/tasks\/get$/, { message: 'task not found' }, 404);
		await setupProvisioningHarness(page, {
			createResponse: {
				accepted: true,
				task_id: 'task-guided-fail',
				vm_id: 'vm-guided-fail',
				summary: "Creating VM 'fail-01'",
				next_refresh_path: '/api/v1/tasks/task-guided-fail'
			}
		});
		await gotoVms(page);
		const step1 = await openWizard(page);
		await page.locator('#vm-name').fill('fail-01');
		await expect(step1.getByRole('button', { name: 'Next', exact: true })).toBeEnabled();
		await step1.getByRole('button', { name: 'Next', exact: true }).click();
		const step2 = page.getByRole('dialog', { name: 'Create instance — Step 2 of 3' });
		await expect(step2).toBeVisible();
		await step2.getByRole('button', { name: 'Next', exact: true }).click();
		const review = page.getByRole('dialog', { name: 'Create instance — Step 3 of 3' });
		await expect(review.getByRole('heading', { name: 'Review configuration' })).toBeVisible();
		await review.getByRole('button', { name: 'Create instance', exact: true }).click();

		const notice = page.getByTestId('operation-outcome');
		await expect(notice).toHaveAttribute('data-phase', 'accepted-running');
		await expect(page.getByTestId('operation-reference')).toHaveCount(1);
		await expect(page.getByTestId('operation-reference')).toHaveText('task-guided-fail');
		await expect(page.getByTestId('operation-guidance')).toContainText(
			'accepted but not complete'
		);
		await expect(page.getByTestId('operation-guidance')).toContainText(
			'Wait for a terminal result before retrying'
		);
		await expect(notice).toContainText(/pending/i);
		await expect(notice).toContainText(/The guest is not running until the task completes/);
		await expect(page.getByTestId('operation-link')).toHaveAttribute(
			'href',
			'/tasks/task-guided-fail'
		);

		releaseStream(
			`data: ${JSON.stringify({
				items: [
					{
						task_id: 'task-guided-fail',
						status: 'Failed',
						summary: 'CreateVm',
						resource_kind: 'vm',
						resource_id: 'vm-guided-fail',
						error_code: 'AGENT_REJECTED',
						error_message: 'cloud-hypervisor failed to start guest',
						event_unix_ms: Date.now()
					}
				]
			})}\n\n`
		);

		await expect(notice).toHaveAttribute('data-phase', 'terminal-failure');
		await expect(notice).toContainText(/Failed/i);
		await expect(page.getByTestId('operation-reference')).toHaveCount(1);
		await expect(page.getByTestId('operation-reference')).toHaveText('task-guided-fail');
		await expect(page.getByTestId('operation-error-code')).toHaveText('AGENT_REJECTED');
		await expect(page.getByTestId('operation-error-message')).toHaveText(
			'cloud-hypervisor failed to start guest'
		);
		await expect(page.getByTestId('operation-guidance')).toContainText(
			'Review the recorded cause and target'
		);
		await expect(page.getByTestId('operation-guidance')).toContainText(
			'confirm no duplicate resource exists before retrying'
		);
		await expect(notice).toContainText('fail-01');
		await expect(page.getByTestId('operation-link')).toHaveAttribute(
			'href',
			'/tasks/task-guided-fail'
		);
		await expect(page.locator('.toast--success')).toHaveCount(0);

		await page.getByRole('button', { name: 'Close', exact: true }).click();
		await expect(page.getByRole('dialog')).toHaveCount(0);
	});
});
