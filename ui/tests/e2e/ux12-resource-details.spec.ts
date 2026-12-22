import { test, expect, type Locator, type Page } from '@playwright/test';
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

const NOW = Date.now();
const FAILED_TASK = {
	task_id: 'task-fail-1',
	status: 'Failed',
	summary: 'Start VM',
	operation: 'StartVm',
	started_unix_ms: NOW - 5_000,
	error_code: 'PLACEMENT_FAILED',
	error_message: 'No schedulable host with enough memory'
};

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
		memory: '4 GiB',
		snapshot_count: 2,
		attached_volumes: [
			{
				volume_id: 'vol-1',
				name: 'root-volume',
				size: '20 GiB',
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
		recent_tasks: [FAILED_TASK]
	}
};

const VM_MISSING = {
	summary: {
		vm_id: 'vm-missing',
		name: 'orphan-vm',
		node_id: '',
		power_state: 'running',
		desired_power_state: 'running',
		observed_power_state: null,
		power_state_source: 'desired',
		health: '',
		cpu: '',
		memory: '',
		snapshot_count: 0,
		attached_volumes: [
			{
				volume_id: 'vol-missing',
				name: '',
				size: '',
				device_name: '',
				read_only: false,
				health: ''
			}
		],
		attached_nics: [
			{
				nic_id: '',
				network_id: '',
				network_name: '',
				mac_address: '',
				ip_address: '',
				nic_model: '',
				addressing_mode: ''
			}
		],
		recent_tasks: []
	}
};

const NODE_DETAIL = {
	...mockNodeDetail,
	hostedVms: [VM_DETAIL.summary],
	recentTasks: [FAILED_TASK],
	configuration: [
		{ label: 'Host ID', value: 'node-1' },
		{ label: 'Version', value: 'v1.0.0' },
		{ label: 'CPU capacity', value: '16' },
		{ label: 'Memory capacity', value: '64 GB' },
		{ label: 'Storage backend', value: 'zfs' }
	]
};

const NETWORK_DETAIL = {
	detail: {
		network_id: 'net-1',
		name: 'default-net',
		network_class: 'bridge',
		scope: 'global',
		health: 'healthy',
		exposure: 'private',
		policy: 'allow-all',
		cidr: '10.0.0.0/24',
		gateway: '10.0.0.1',
		dhcp_enabled: true,
		ipam_mode: 'internal',
		is_default: true,
		bridge_name: 'chvbr0',
		vlan_id: null,
		uplink_iface: 'eth0',
		uplink: 'eth0',
		l2_segment_id: null,
		mtu: 1500,
		dhcp_mode: 'chv',
		migratable: true,
		untagged: true,
		role: 'tenant',
		attached_vms: [
			{
				vm_id: 'vm-1',
				display_name: 'web-server',
				runtime_status: 'running',
				ip_address: '10.0.0.2',
				mac_address: '52:54:00:12:34:56'
			}
		],
		created_at: '2026-12-11T00:00:00Z',
		last_task: 'network-created',
		alerts: 0,
		state: 'ready'
	}
};

const NETWORK_MISSING = {
	detail: {
		network_id: 'net-missing',
		name: 'incomplete-net',
		scope: '',
		health: '',
		exposure: 'private',
		policy: '',
		cidr: '',
		gateway: '',
		dhcp_enabled: false,
		ipam_mode: '',
		is_default: false,
		vlan_id: null,
		uplink_iface: null,
		uplink: null,
		l2_segment_id: null,
		mtu: 1500,
		dhcp_mode: null,
		migratable: false,
		untagged: false,
		role: null,
		attached_vms: [],
		created_at: '',
		last_task: '',
		state: 'ready'
	}
};

const VOLUME_DETAIL = {
	summary: {
		volume_id: 'vol-1',
		name: 'root-volume',
		node_id: 'node-1',
		health: 'healthy',
		size: '20 GiB',
		capacity_bytes: 21474836480,
		status: 'Attached',
		desired_generation: 2,
		attached_vm_id: 'vm-1',
		attached_vm_name: 'web-server',
		device_name: 'vda',
		read_only: false,
		volume_kind: 'localdisk',
		storage_class: 'local',
		last_task: 'volume-attached',
		recent_tasks: [FAILED_TASK]
	}
};

const VOLUME_MISSING = {
	summary: {
		volume_id: 'vol-missing',
		name: '',
		node_id: '',
		health: '',
		size: '',
		status: '',
		desired_generation: 1,
		attached_vm_id: '',
		attached_vm_name: '',
		device_name: '',
		volume_kind: '',
		storage_class: '',
		last_task: '',
		recent_tasks: []
	}
};

const VOLUMES_LIST = {
	items: [
		{
			volume_id: 'vol-1',
			name: 'root-volume',
			node_id: 'node-1',
			health: 'healthy',
			size: '20 GiB',
			status: 'Attached',
			attached_vm_id: 'vm-1',
			attached_vm_name: 'web-server',
			device_name: 'vda',
			storage_class: 'local',
			volume_kind: 'localdisk',
			read_only: false,
			desired_generation: 2
		}
	],
	page: { page: 1, page_size: 50, total_items: 1 },
	filters: { applied: {} }
};

async function installDetailMocks(page: Page) {
	await loginAsAdmin(page);
	await page.addInitScript(() => {
		Object.defineProperty(navigator, 'clipboard', {
			configurable: true,
			value: {
				writeText: async (text: string) => {
					(window as unknown as { __copiedText?: string }).__copiedText = text;
				}
			}
		});
	});
	await mockApiResponse(page, '**/v1/overview', mockOverview);
	await mockApiResponse(page, '**/v1/nodes', mockNodes);
	await mockApiResponse(page, '**/v1/vms', mockVms);
	await mockApiResponse(page, '**/v1/images', mockImages);
	await mockApiResponse(page, '**/v1/networks', mockNetworks);
	await mockApiResponse(page, '**/v1/volumes', VOLUMES_LIST);
	await page.route('**/v1/nodes/get', async (route) => {
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify(NODE_DETAIL)
		});
	});
	await page.route('**/v1/vms/get', async (route) => {
		const body = route.request().postDataJSON() as { vm_id?: string };
		const payload = body?.vm_id === 'vm-missing' ? VM_MISSING : VM_DETAIL;
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify(payload)
		});
	});
	await page.route('**/v1/networks/get', async (route) => {
		const body = route.request().postDataJSON() as { network_id?: string };
		const payload = body?.network_id === 'net-missing' ? NETWORK_MISSING : NETWORK_DETAIL;
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify(payload)
		});
	});
	await page.route('**/v1/volumes/get', async (route) => {
		const body = route.request().postDataJSON() as { volume_id?: string };
		const payload = body?.volume_id === 'vol-missing' ? VOLUME_MISSING : VOLUME_DETAIL;
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify(payload)
		});
	});
	await page.route('**/v1/vms/console', async (route) => {
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify({ vm_id: 'vm-1', content: 'Booting cloud-hypervisor\nboot ok', lines: 2 })
		});
	});
	await page.route('**/console-url', async (route) => {
		await route.fulfill({
			status: 503,
			contentType: 'application/json',
			body: JSON.stringify({ message: 'console unavailable in fixture' })
		});
	});
	await page.route(/\/v1\/tasks(\?.*)?$/, async (route) => {
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify({
				items: [FAILED_TASK],
				page: { page: 1, page_size: 50, total_items: 1 },
				filters: { applied: {} }
			})
		});
	});
	await page.route(/\/v1\/tasks\/stream/, async (route) => {
		await route.fulfill({ status: 204, body: '' });
	});
}

async function gotoReady(page: Page, path: string) {
	await page.goto(path);
	await waitForHydration(page);
}

function cardForHeading(page: Page, name: string) {
	return page
		.getByRole('heading', { name, exact: true })
		.locator('xpath=ancestor::section[1]');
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
		`${label}: document scrollWidth ${metrics.docScroll} exceeded ${metrics.docClient}`
	).toBeLessThanOrEqual(metrics.docClient + 1);
	expect(
		metrics.bodyScroll,
		`${label}: body scrollWidth ${metrics.bodyScroll} exceeded ${metrics.windowWidth}`
	).toBeLessThanOrEqual(metrics.windowWidth + 1);
}

test.describe('UX12 consistent resource details and relationships', () => {
	test.beforeEach(async ({ page }) => {
		await installDetailMocks(page);
	});

	test('instance summary links to host, volume and network details and returns without losing context', async ({
		page
	}) => {
		await gotoReady(page, '/vms/vm-1');
		await expect(page.getByRole('heading', { level: 1, name: 'web-server' })).toBeVisible();

		const tabs = page.getByRole('navigation', { name: 'Detail sections' });
		await expect(tabs.getByRole('link', { name: 'Summary' })).toHaveAttribute('aria-current', 'page');
		await expect(tabs.getByRole('link', { name: 'Console' })).toBeVisible();
		await expect(tabs.getByRole('link', { name: 'Boot log' })).toBeVisible();
		await expect(tabs.getByRole('link', { name: 'Monitoring' })).toHaveAttribute(
			'href',
			'?tab=metrics'
		);

		const collapsedRailToggle = page.getByRole('button', { name: 'Expand details' });
		await expect(collapsedRailToggle).toHaveAttribute('aria-controls', 'vm-support-rail-content');
		await expect(collapsedRailToggle).toHaveAttribute('aria-expanded', 'false');
		const supportRegion = page.locator('#vm-support-rail-content');
		await expect(supportRegion).toHaveCount(1);
		await expect(supportRegion).toBeHidden();

		const summary = cardForHeading(page, 'Instance summary');
		await expect(summary.getByRole('link', { name: 'node-1' })).toHaveAttribute(
			'href',
			'/nodes/node-1'
		);
		await expect(
			cardForHeading(page, 'Volumes').getByRole('link', { name: 'root-volume' })
		).toHaveAttribute('href', '/volumes/vol-1');
		await expect(
			cardForHeading(page, 'Networks').getByRole('link', { name: 'default-net' })
		).toHaveAttribute('href', '/networks/net-1');

		const expert = page.getByTestId('expert-disclosure').first();
		await expect(expert).not.toHaveAttribute('open', '');
		const expertSummary = expert.locator('summary');
		await expertSummary.focus();
		await page.keyboard.press('Enter');
		await expect(expert).toHaveAttribute('open', '');
		await expect(expert).toContainText('Volume attachments');
		await expect(expert).toContainText('Network interfaces');
		await expect(expert).toContainText('PLACEMENT_FAILED');
		await expert.getByRole('button', { name: 'Copy Instance ID vm-1' }).click();
		await expect(expert.getByRole('status')).toContainText('Copied');
		expect(
			await page.evaluate(() => (window as unknown as { __copiedText?: string }).__copiedText)
		).toBe('vm-1');
		await expect(expert.getByRole('link', { name: 'default-net' })).toHaveAttribute(
			'href',
			'/networks/net-1'
		);

		await summary.getByRole('link', { name: 'node-1' }).click();
		await expect(page).toHaveURL(/\/nodes\/node-1$/);
		await expect(page.getByRole('heading', { level: 1, name: 'hv-01' })).toBeVisible();
		await expect(page.getByText('Host summary')).toBeVisible();
		const hosted = cardForHeading(page, 'Instances on this host');
		await expect(hosted.getByRole('link', { name: 'web-server' })).toHaveAttribute(
			'href',
			'/vms/vm-1'
		);
		const hostAside = page.locator('aside.support-area');
		await hostAside.getByRole('button', { name: 'Copy Host ID node-1' }).click();
		expect(
			await page.evaluate(() => (window as unknown as { __copiedText?: string }).__copiedText)
		).toBe('node-1');
		const hostExpert = page.getByTestId('expert-disclosure').first();
		await hostExpert.locator('summary').click();
		await expect(hostExpert).toContainText('kvm');
		await expect(hostExpert).toContainText('Placement projection');
		await expect(hostExpert).toContainText('Not available');

		await hosted.getByRole('link', { name: 'web-server' }).click();
		await expect(page).toHaveURL(/\/vms\/vm-1$/);
		await expect(page.getByRole('heading', { level: 1, name: 'web-server' })).toBeVisible();
		await expect(
			cardForHeading(page, 'Volumes').getByRole('link', { name: 'root-volume' })
		).toBeVisible();

		await cardForHeading(page, 'Volumes')
			.getByRole('link', { name: 'root-volume' })
			.click();
		await expect(page).toHaveURL(/\/volumes\/vol-1$/);
		await expect(page.getByRole('heading', { level: 1, name: 'root-volume' })).toBeVisible();
		const volumeSummary = cardForHeading(page, 'Volume summary');
		await expect(volumeSummary.getByRole('link', { name: 'node-1' })).toHaveAttribute(
			'href',
			'/nodes/node-1'
		);
		await volumeSummary.getByRole('button', { name: 'Copy Volume ID vol-1' }).click();
		expect(
			await page.evaluate(() => (window as unknown as { __copiedText?: string }).__copiedText)
		).toBe('vol-1');
		const volumeExpert = page.getByTestId('expert-disclosure').first();
		await volumeExpert.locator('summary').click();
		await expect(volumeExpert).toContainText('localdisk');
		await expect(volumeExpert).toContainText('local');
		const volumeReadOnly = volumeExpert
			.locator('span', { hasText: /^Read only$/ })
			.first()
			.locator('xpath=..');
		await expect(volumeReadOnly).toContainText('No');
		await page.getByRole('link', { name: 'View instance' }).click();
		await expect(page).toHaveURL(/\/vms\/vm-1$/);

		await cardForHeading(page, 'Networks')
			.getByRole('link', { name: 'default-net' })
			.click();
		await expect(page).toHaveURL(/\/networks\/net-1$/);
		await expect(page.getByRole('heading', { level: 1, name: 'default-net' })).toBeVisible();
		const networkHeader = page
			.getByRole('heading', { level: 1, name: 'default-net' })
			.locator('xpath=ancestor::header[1]');
		await expect(networkHeader.locator('[data-tone]')).toHaveAttribute('data-tone', 'unknown');
		const networkSummary = cardForHeading(page, 'Network summary');
		await networkSummary.getByRole('button', { name: 'Copy Network ID net-1' }).click();
		expect(
			await page.evaluate(() => (window as unknown as { __copiedText?: string }).__copiedText)
		).toBe('net-1');
		const attached = cardForHeading(page, 'Attached instances');
		await expect(attached.getByRole('link', { name: 'web-server' })).toHaveAttribute(
			'href',
			'/vms/vm-1'
		);
		await attached.getByRole('link', { name: 'web-server' }).click();
		await expect(page).toHaveURL(/\/vms\/vm-1$/);
		await expect(page.getByRole('heading', { level: 1, name: 'web-server' })).toBeVisible();
	});

	test('network detail delete confirms, shows backend refusal, and navigates after success', async ({
		page
	}) => {
		let allowDelete = false;
		const deleteRequests: Array<{ method: string; body: unknown }> = [];
		await page.route('**/v1/networks/delete', async (route) => {
			const request = route.request();
			deleteRequests.push({ method: request.method(), body: request.postDataJSON() });
			if (!allowDelete) {
				await route.fulfill({
					status: 409,
					contentType: 'application/json',
					body: JSON.stringify({
						message: 'cannot delete network net-1: 1 VM(s) still attached',
						code: 'CONFLICT'
					})
				});
				return;
			}
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({
					accepted: true,
					task_id: null,
					network_id: 'net-1',
					summary: "Deleted network 'net-1'"
				})
			});
		});

		await gotoReady(page, '/networks/net-1');
		await expect(page.getByRole('heading', { level: 1, name: 'default-net' })).toBeVisible();

		await page.getByRole('button', { name: 'Delete', exact: true }).click();
		const dialog = page.getByRole('dialog', { name: 'Delete network "default-net"?' });
		await expect(dialog).toBeVisible();
		expect(deleteRequests).toHaveLength(0);

		await dialog.getByRole('button', { name: 'Confirm delete network default-net' }).click();
		await expect(dialog.getByTestId('network-delete-error')).toContainText(
			'cannot delete network net-1: 1 VM(s) still attached'
		);
		await expect(dialog).toBeVisible();
		await expect(page).toHaveURL(/\/networks\/net-1$/);
		expect(deleteRequests).toHaveLength(1);
		expect(deleteRequests[0]).toEqual({ method: 'POST', body: { network_id: 'net-1' } });

		await dialog.getByRole('button', { name: 'Cancel' }).click();
		await expect(dialog).toHaveCount(0);

		allowDelete = true;
		await page.getByRole('button', { name: 'Delete', exact: true }).click();
		const retryDialog = page.getByRole('dialog', { name: 'Delete network "default-net"?' });
		await expect(retryDialog).toBeVisible();
		await retryDialog.getByRole('button', { name: 'Confirm delete network default-net' }).click();
		await expect(page).toHaveURL(/\/networks$/);
		expect(deleteRequests).toHaveLength(2);
		expect(deleteRequests[1]).toEqual({ method: 'POST', body: { network_id: 'net-1' } });
	});

	test('canonical tabs restore from the URL, reject unknown tabs, and keep console and boot log reachable', async ({
		page
	}) => {
		await gotoReady(page, '/vms/vm-1?tab=tasks');
		const tabs = page.getByRole('navigation', { name: 'Detail sections' });
		await expect(tabs.getByRole('link', { name: /Tasks/ })).toHaveAttribute('aria-current', 'page');
		await expect(page.getByRole('heading', { name: 'Instance tasks' })).toBeVisible();

		await tabs.getByRole('link', { name: 'Hardware' }).click();
		await expect(page).toHaveURL(/\?tab=hardware$/);
		await expect(page.getByRole('heading', { name: 'Compute' })).toBeVisible();
		await expect(page.getByRole('heading', { name: 'Instance configuration' })).toBeVisible();
		const config = cardForHeading(page, 'Instance configuration');
		await expect(config.getByRole('link', { name: 'node-1' })).toHaveAttribute(
			'href',
			'/nodes/node-1'
		);

		await gotoReady(page, '/vms/vm-1?tab=volumes');
		await expect(
			page
				.getByRole('navigation', { name: 'Detail sections' })
				.getByRole('link', { name: 'Summary' })
		).toHaveAttribute('aria-current', 'page');
		await expect(page.getByRole('heading', { name: 'Instance summary' })).toBeVisible();

		await page
			.getByRole('navigation', { name: 'Detail sections' })
			.getByRole('link', { name: 'Console' })
			.click();
		await expect(page).toHaveURL(/\?tab=console$/);
		await expect(page.getByRole('heading', { name: 'Serial console' })).toBeVisible();
		await page
			.getByRole('navigation', { name: 'Detail sections' })
			.getByRole('link', { name: 'Boot log' })
			.click();
		await expect(page).toHaveURL(/\?tab=boot-log$/);
		await expect(page.getByRole('heading', { name: 'Serial Boot Sequence' })).toBeVisible();
		await expect(page.locator('pre.boot-log')).toContainText('boot ok');

		await gotoReady(page, '/networks/net-1?tab=monitoring');
		await expect(page.getByRole('heading', { name: 'Network monitoring' })).toBeVisible();
		await expect(page.locator('.unavailable-note')).toContainText(
			'Network-level time series are not available'
		);
		await expect(page.locator('.unavailable-note').getByText('Not available', { exact: true })).toBeVisible();

		await gotoReady(page, '/volumes/vol-1?tab=events');
		await expect(page.getByRole('heading', { name: 'Volume events' })).toBeVisible();
		await expect(page.getByText(/event history/)).toBeVisible();
		await expect(page.getByRole('link', { name: 'Open Events' })).toHaveAttribute(
			'href',
			'/events'
		);
	});

	test('missing VM, network and volume fields stay honest and never infer health', async ({
		page
	}) => {
		await gotoReady(page, '/vms/vm-missing');
		await expect(page.getByRole('heading', { level: 1, name: 'orphan-vm' })).toBeVisible();
		const vmSummary = cardForHeading(page, 'Instance summary');
		await expect(
			vmSummary.getByText(/No health signal was supplied; health is not inferred from power or lifecycle state/)
		).toBeVisible();
		await expect(
			vmSummary.getByText(/No agent observation of runtime power state was recorded/)
		).toBeVisible();
		const vmTechnical = page.getByTestId('expert-disclosure').first();
		await vmTechnical.locator('summary').click();
		await expect(vmTechnical.getByText(/does not include an observation timestamp/)).toBeVisible();
		await expect(
			vmSummary.getByText(/Control-plane desired state; not an observation/).first()
		).toBeVisible();
		await expect(
			vmSummary.getByText(/Host placement was not supplied for this instance/)
		).toBeVisible();
		await expect(vmSummary.locator('[data-tone="healthy"]')).toHaveCount(0);
		await expect(page.getByText('Health reported healthy')).toHaveCount(0);
		await expect(page.getByTestId('recorded-failures')).toHaveCount(0);
		await expect(page.getByTestId('expert-volumes').getByRole('link', { name: 'vol-missing' })).toHaveAttribute(
			'href',
			'/volumes/vol-missing'
		);
		await expect(page.getByText('Not observed', { exact: true }).first()).toBeVisible();
		await expect(page.getByText('Not available', { exact: true }).first()).toBeVisible();

		const vmRail = page.locator('aside.support-area');
		await vmRail.getByRole('button', { name: 'Expand details' }).click();
		await expect(vmRail.getByRole('button', { name: 'Minimize details' })).toHaveAttribute(
			'aria-expanded',
			'true'
		);
		await expect(page.locator('#vm-support-rail-content')).toBeVisible();
		await expect(vmRail).toContainText('Configured vCPU allocation was not supplied.');
		await expect(vmRail).toContainText('Configured memory allocation was not supplied.');

		await gotoReady(page, '/networks/net-missing');
		await expect(page.getByRole('heading', { level: 1, name: 'incomplete-net' })).toBeVisible();
		const missingNetworkHeader = page
			.getByRole('heading', { level: 1, name: 'incomplete-net' })
			.locator('xpath=ancestor::header[1]');
		const missingNetworkBadge = missingNetworkHeader.locator('[data-tone]');
		await expect(missingNetworkBadge).toHaveAttribute('data-tone', 'unknown');
		await expect(missingNetworkBadge).toContainText('private');
		await expect(missingNetworkHeader.locator('[data-tone="healthy"]')).toHaveCount(0);
		const networkSummary = cardForHeading(page, 'Network summary');
		await expect(
			networkSummary.getByText(/No network health signal was supplied; health is not inferred/)
		).toBeVisible();
		await expect(
			networkSummary.getByText(/does not report a separate control-plane desired network state/)
		).toBeVisible();
		await expect(
			networkSummary.getByText(/No agent observation of network runtime state/)
		).toBeVisible();
		await expect(
			networkSummary.getByText(/does not include an observation timestamp/)
		).toBeVisible();
		await expect(networkSummary.locator('[data-tone="healthy"]')).toHaveCount(0);
		await expect(networkSummary.locator('.text-success')).toHaveCount(0);
		const networkExpert = page.getByTestId('expert-disclosure').first();
		await networkExpert.locator('summary').click();
		await expect(networkExpert).toContainText(
			'The network detail endpoint did not report an alert count.'
		);

		await gotoReady(page, '/volumes/vol-missing');
		await expect(page.getByRole('heading', { level: 1, name: 'Not available' })).toBeVisible();
		const volumeSummary = cardForHeading(page, 'Volume summary');
		await expect(
			volumeSummary.getByText(/No volume health signal was supplied; health is not inferred/)
		).toBeVisible();
		await expect(volumeSummary.getByText(/Configured volume size was not supplied/)).toBeVisible();
		await expect(volumeSummary.getByText(/Host placement was not supplied for this volume/)).toBeVisible();
		await expect(volumeSummary.locator('[data-tone="healthy"]')).toHaveCount(0);
		await expect(page.getByText('This volume is not attached to an instance.')).toBeVisible();
		const volumeExpert = page.getByTestId('expert-disclosure').first();
		await volumeExpert.locator('summary').click();
		await expect(volumeExpert).toContainText('Storage class was not supplied by the control plane.');
		await expect(volumeExpert).toContainText(
			'Read-only flag was not supplied by the control plane.'
		);
	});

	test('task status tones use the shared vocabulary across host, instance and volume surfaces', async ({
		page
	}) => {
		const statusTasks = [
			{
				task_id: 'task-rejected',
				status: 'Rejected',
				summary: 'Rejected operation',
				operation: 'ResourceAction',
				started_unix_ms: NOW - 1_000,
				error_code: 'POLICY_REJECTED'
			},
			{
				task_id: 'task-retry',
				status: 'RetryPending',
				summary: 'Retry operation',
				operation: 'ResourceAction',
				started_unix_ms: NOW - 2_000
			},
			{
				task_id: 'task-awaiting',
				status: 'AwaitingOperatorInput',
				summary: 'Awaiting operation',
				operation: 'ResourceAction',
				started_unix_ms: NOW - 3_000
			},
			{
				task_id: 'task-succeeded',
				status: 'Succeeded',
				summary: 'Completed operation',
				operation: 'ResourceAction',
				started_unix_ms: NOW - 4_000
			}
		];

		await page.route('**/v1/nodes/get', async (route) => {
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({ ...NODE_DETAIL, recentTasks: statusTasks })
			});
		});
		await page.route('**/v1/vms/get', async (route) => {
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({
					...VM_DETAIL,
					summary: { ...VM_DETAIL.summary, recent_tasks: statusTasks }
				})
			});
		});
		await page.route('**/v1/volumes/get', async (route) => {
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({
					...VOLUME_DETAIL,
					summary: { ...VOLUME_DETAIL.summary, recent_tasks: statusTasks }
				})
			});
		});

		async function expectTaskTimelineTones(container: Locator) {
			await expect(container.getByText('Rejected', { exact: true })).toHaveAttribute(
				'data-tone',
				'failed'
			);
			await expect(container.getByText('Retry pending', { exact: true })).toHaveAttribute(
				'data-tone',
				'warning'
			);
			await expect(container.getByText('Awaiting Input', { exact: true })).toHaveAttribute(
				'data-tone',
				'warning'
			);
			await expect(container.getByText('Completed', { exact: true })).toHaveAttribute(
				'data-tone',
				'healthy'
			);
		}

		async function expectRejectedFailureTone(expert: Locator) {
			await expert.locator('summary').click();
			const failures = expert.getByTestId('recorded-failures');
			await expect(failures.getByText('Rejected', { exact: true })).toHaveAttribute(
				'data-tone',
				'failed'
			);
		}

		await gotoReady(page, '/vms/vm-1');
		await expectRejectedFailureTone(page.getByTestId('expert-disclosure').first());
		await gotoReady(page, '/vms/vm-1?tab=tasks');
		await expectTaskTimelineTones(cardForHeading(page, 'Instance tasks'));

		await gotoReady(page, '/nodes/node-1');
		await expectRejectedFailureTone(page.getByTestId('expert-disclosure').first());
		await gotoReady(page, '/nodes/node-1?tab=tasks');
		await expectTaskTimelineTones(cardForHeading(page, 'Host tasks'));

		await gotoReady(page, '/volumes/vol-1');
		await expectRejectedFailureTone(page.getByTestId('expert-disclosure').first());
		await gotoReady(page, '/volumes/vol-1?tab=tasks');
		await expectTaskTimelineTones(cardForHeading(page, 'Volume tasks'));
	});

	for (const viewport of [
		{ width: 1024, height: 768 },
		{ width: 390, height: 844 }
	]) {
		test(`detail pages and their technical details stay accessible at ${viewport.width}px`, async ({
			page
		}) => {
			await page.setViewportSize(viewport);
			const pages = [
				['/vms/vm-1', 'web-server'],
				['/nodes/node-1', 'hv-01'],
				['/networks/net-1', 'default-net'],
				['/volumes/vol-1', 'root-volume']
			] as const;

			for (const [path, heading] of pages) {
				await gotoReady(page, path);
				await expect(page.getByRole('heading', { level: 1, name: heading })).toBeVisible();
				await expect(page.locator('main#shell-main')).toBeVisible();
				await expectNoPageOverflow(page, `${path} at ${viewport.width}px`);
				const tabs = page.getByRole('navigation', { name: 'Detail sections' });
				await expect(tabs.getByRole('link', { name: 'Summary' })).toBeVisible();
				if (path.startsWith('/vms/')) {
					await expect(tabs.getByRole('link', { name: 'Console' })).toBeVisible();
					await expect(tabs.getByRole('link', { name: 'Boot log' })).toBeVisible();
					await page.getByRole('button', { name: 'Expand details' }).click();
					await expect(page.locator('aside.support-area')).toContainText('Placement');
				} else if (path.startsWith('/nodes/')) {
					await expect(page.locator('aside.support-area')).toBeVisible();
					await expect(page.locator('aside.support-area')).toContainText('Host details');
				} else if (path.startsWith('/networks/')) {
					await expect(page.locator('aside[aria-label="Network details"]')).toBeVisible();
				} else {
					await expect(page.locator('aside[aria-label="Volume details"]')).toBeVisible();
				}
			}
		});
	}

	test('tablet inspector drawer opens from a detail page, traps focus, and closes with Escape', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1024, height: 768 });
		await gotoReady(page, '/');
		const vmLink = page
			.getByRole('navigation', { name: 'Primary' })
			.getByRole('link', { name: /web-server/ });
		await vmLink.click();
		await expect(page).toHaveURL(/\/vms\/vm-1$/);
		await expect(page.getByRole('heading', { level: 1, name: 'web-server' })).toBeVisible();

		const openInspector = page.getByRole('button', { name: 'Open inspector' });
		await expect(openInspector).toBeVisible();
		await openInspector.focus();
		await page.keyboard.press('Enter');
		const drawer = page.getByRole('dialog', { name: 'Quick inspector' });
		await expect(drawer).toBeVisible();
		await expect(drawer.getByRole('button', { name: 'Close inspector' })).toBeFocused();
		await page.keyboard.press('Escape');
		await expect(drawer).toHaveCount(0);
		await expect(openInspector).toBeFocused();
		await expect(cardForHeading(page, 'Instance summary')).toBeVisible();
	});
});
