import { defineConfig, devices } from '@playwright/test';

const externalBaseUrl = process.env.PLAYWRIGHT_BASE_URL;
const previewPort = Number(process.env.PLAYWRIGHT_PORT ?? 4173);
const previewHost = process.env.PLAYWRIGHT_HOST ?? 'localhost';
const baseURL = externalBaseUrl ?? `http://${previewHost}:${previewPort}`;
const previewArgs: string[] = [];
if (process.env.PLAYWRIGHT_PORT) previewArgs.push(`--port ${previewPort}`);
if (process.env.PLAYWRIGHT_HOST) previewArgs.push(`--host ${previewHost}`);
const previewCommand = `npm run build && npm run preview${previewArgs.length ? ` -- ${previewArgs.join(' ')}` : ''}`;

export default defineConfig({
	...(externalBaseUrl
		? {}
		: {
				webServer: {
					command: previewCommand,
					port: previewPort,
					reuseExistingServer: !process.env.CI,
					timeout: 120000
				}
			}),
	testDir: 'tests/e2e',
	testMatch: /(.+\.)?(test|spec)\.[jt]s/,
	retries: process.env.CI ? 2 : 0,
	workers: process.env.CI ? 1 : undefined,
	reporter: 'html',
	use: {
		baseURL,
		trace: 'on-first-retry',
		// Set BFF_BASE_URL so that the node server processes it correctly if needed
		extraHTTPHeaders: {}
	},
	projects: [
		{
			name: 'chromium',
			use: { ...devices['Desktop Chrome'] }
		}
	]
});
