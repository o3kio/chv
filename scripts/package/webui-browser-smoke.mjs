#!/usr/bin/env node
// Browser smoke for the webui package-smoke leg (#1345).
//
// Loads the deployed UI through the default TLS edge and verifies the real
// SvelteKit inline bootstrap executes under the binary-emitted CSP: the login
// page must render and the browser must report no CSP violations or page
// errors. TLS CA validation is covered by the curl assertions in
// smoke-webui.sh; this pass only ignores certificate mismatches for the
// ephemeral smoke edge when it is reached through a published localhost port.
//
// Environment:
//   WEBUI_SMOKE_URL             Edge base URL (default https://127.0.0.1:18443)
//   WEBUI_SMOKE_TIMEOUT_MS      Visibility timeout in ms (default 30000)

import { createRequire } from 'node:module';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(here, '../..');
const uiPackageDir = path.join(repoRoot, 'ui');

if (!fs.existsSync(path.join(uiPackageDir, 'node_modules/@playwright/test'))) {
  console.error("Playwright is not installed under ui/; run 'npm ci' in ui/");
  process.exit(2);
}

const uiRequire = createRequire(path.join(uiPackageDir, 'package.json'));
const { chromium } = uiRequire('@playwright/test');

const baseUrl = (process.env.WEBUI_SMOKE_URL || 'https://127.0.0.1:18443').replace(/\/+$/, '');
const timeout = Number(process.env.WEBUI_SMOKE_TIMEOUT_MS || '30000');
if (!Number.isFinite(timeout) || timeout <= 0) {
  console.error('WEBUI_SMOKE_TIMEOUT_MS must be a positive number');
  process.exit(2);
}

const failures = [];
let browser;
try {
  browser = await chromium.launch();
  const context = await browser.newContext({
    // See header: the curl assertions verify the CHV CA; this browser pass
    // targets HTML/CSP/SvelteKit-bootstrap execution through the same edge.
    ignoreHTTPSErrors: true,
    viewport: { width: 1280, height: 800 }
  });
  const page = await context.newPage();
  const pageErrors = [];
  await page.addInitScript(() => {
    window.__webuiSmokeCspViolations = [];
    document.addEventListener('securitypolicyviolation', (event) => {
      window.__webuiSmokeCspViolations.push({
        violatedDirective: event.violatedDirective || '',
        blockedURI: event.blockedURI || ''
      });
    });
  });
  page.on('pageerror', (error) => pageErrors.push(String(error)));

  let response;
  let navigationFailed = false;
  try {
    response = await page.goto(`${baseUrl}/`, {
      waitUntil: 'domcontentloaded',
      timeout
    });
  } catch (error) {
    navigationFailed = true;
    failures.push(`navigation failed: ${error.message}`);
  }

  if (response && response.status() !== 200) {
    failures.push(`GET / returned HTTP ${response.status()}`);
  } else if (!response && !navigationFailed) {
    failures.push('GET / returned no response');
  }

  if (failures.length === 0) {
    try {
      await page.getByRole('heading', { name: /identity verification/i }).waitFor({
        state: 'visible',
        timeout
      });
    } catch (error) {
      failures.push(`login page heading did not render: ${error.message.split('\n')[0]}`);
    }
    try {
      await page.locator('label[for="username"]').waitFor({ state: 'visible', timeout });
      await page.locator('label[for="password"]').waitFor({ state: 'visible', timeout });
      await page.getByRole('button', { name: /authenticate session/i }).waitFor({
        state: 'visible',
        timeout
      });
    } catch (error) {
      failures.push(`login form did not render: ${error.message.split('\n')[0]}`);
    }
  }

  const cspViolations = await page.evaluate(
    () => window.__webuiSmokeCspViolations || []
  );
  if (cspViolations.length > 0) {
    failures.push(
      `CSP violations: ${cspViolations
        .map((v) => `${v.violatedDirective || 'unknown'} blocked ${v.blockedURI || 'unknown'}`)
        .join('; ')}`
    );
  }
  if (pageErrors.length > 0) {
    failures.push(`page errors: ${pageErrors.join('; ')}`);
  }
} catch (error) {
  failures.push(`browser smoke crashed: ${error.message}`);
} finally {
  if (browser) {
    await browser.close().catch(() => {});
  }
}

if (failures.length > 0) {
  for (const failure of failures) {
    console.error(`[webui-browser-smoke] ERROR: ${failure}`);
  }
  process.exit(1);
}

console.log(
  `[webui-browser-smoke] PASS: login page rendered through ${baseUrl} with no CSP violations`
);
