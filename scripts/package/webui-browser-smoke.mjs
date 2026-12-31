#!/usr/bin/env node
// Browser smoke for the webui package-smoke leg (#1345).
//
// Loads the deployed UI through the default TLS edge and verifies the real
// SvelteKit inline bootstrap executes under the binary-emitted CSP: the login
// page must render and the browser must report no CSP violations or page
// errors. It also opens a same-origin wss://<edge>/ws/vms/.../console
// WebSocket under that CSP and asserts the browser reports no
// securitypolicyviolation for connect-src; an expected auth/route rejection
// (error/close before open) is acceptable, a CSP block is not. The probe does
// not weaken connect-src 'self' (no wss: additions). TLS CA validation is
// covered by the curl assertions in smoke-webui.sh; this pass only ignores
// certificate mismatches for the ephemeral smoke edge when it is reached
// through a published localhost port.
//
// Environment:
//   WEBUI_SMOKE_URL             Edge base URL (default https://127.0.0.1:18443)
//   WEBUI_SMOKE_TIMEOUT_MS      Visibility timeout in ms (default 30000)
//   WEBUI_SMOKE_WS_TIMEOUT_MS   Console WSS probe bound in ms (default 5000)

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
const wsTimeout = Number(process.env.WEBUI_SMOKE_WS_TIMEOUT_MS || '5000');
if (!Number.isFinite(wsTimeout) || wsTimeout <= 0) {
  console.error('WEBUI_SMOKE_WS_TIMEOUT_MS must be a positive number');
  process.exit(2);
}

const consoleProbePath = '/ws/vms/smoke-node/smoke-vm/console';
const isConnectSrcViolation = (violation) =>
  /(?:^|[\s;])connect-src(?:$|[\s;])/i.test(violation?.violatedDirective || '');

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

  // 1a-ws. Same-origin console WebSocket under the emitted CSP. An invalid
  // ticket / unconfigured relay route is expected to fail the handshake; a
  // connect-src CSP violation is a failure. Keep connect-src 'self' intact.
  let wsProbe = null;
  let wsProbeViolationStart = -1;
  if (!navigationFailed) {
    wsProbeViolationStart = await page.evaluate(
      () => (window.__webuiSmokeCspViolations || []).length
    );
    try {
      wsProbe = await page.evaluate(
        async ({ probePath, probeTimeoutMs }) => {
          const scheme = location.protocol === 'https:' ? 'wss:' : 'ws:';
          const url = `${scheme}//${location.host}${probePath}`;
          const result = {
            url,
            attempted: false,
            outcome: 'not-started',
            error: '',
            closeCode: null,
            connectSrcViolation: null
          };
          let done = false;
          let socket;
          let timer;
          let resolveSettled;
          const settled = new Promise((resolve) => {
            resolveSettled = resolve;
          });
          const finish = (outcome, detail) => {
            if (done) return;
            done = true;
            clearTimeout(timer);
            result.outcome = outcome;
            if (detail) result.error = detail;
            resolveSettled();
          };
          const onViolation = (event) => {
            const directive = event.violatedDirective || event.effectiveDirective || '';
            if (!/(?:^|[\s;])connect-src(?:$|[\s;])/i.test(directive)) return;
            result.connectSrcViolation = {
              violatedDirective: directive,
              blockedURI: event.blockedURI || ''
            };
            finish('csp-violation');
          };
          document.addEventListener('securitypolicyviolation', onViolation);
          timer = setTimeout(() => finish('timeout'), probeTimeoutMs);
          try {
            result.attempted = true;
            // Same invalid-token shape as the curl /ws/ assertion in
            // smoke-webui.sh; the browser offers it via Sec-WebSocket-Protocol.
            socket = new WebSocket(url, ['invalid.smoke.token']);
            socket.addEventListener('open', () => finish('open'));
            socket.addEventListener('error', () => finish('error'));
            socket.addEventListener('close', (event) => {
              result.closeCode = event.code;
              finish('close');
            });
          } catch (error) {
            result.attempted = true;
            finish('constructor-error', String(error));
          }
          try {
            await settled;
            // Let any queued securitypolicyviolation event dispatch before the
            // caller reads the violation log.
            await new Promise((resolve) => setTimeout(resolve, 50));
          } finally {
            clearTimeout(timer);
            document.removeEventListener('securitypolicyviolation', onViolation);
            if (socket && socket.readyState !== WebSocket.CLOSED) {
              try {
                socket.close();
              } catch {
                // Best-effort cleanup; the probe outcome is already recorded.
              }
            }
          }
          return result;
        },
        { probePath: consoleProbePath, probeTimeoutMs: wsTimeout }
      );
    } catch (error) {
      failures.push(
        `console WebSocket probe failed to run: ${error.message.split('\n')[0]}`
      );
    }
    if (wsProbe) {
      if (!wsProbe.attempted) {
        failures.push('console WebSocket probe did not attempt a connection');
      } else if (wsProbe.outcome === 'constructor-error') {
        failures.push(
          `console WebSocket probe could not open ${wsProbe.url}: ${wsProbe.error}`
        );
      } else if (wsProbe.outcome === 'open') {
        failures.push(
          `console WebSocket probe to ${wsProbe.url} unexpectedly opened with an invalid ticket`
        );
      } else if (wsProbe.outcome === 'timeout') {
        failures.push(
          `console WebSocket probe to ${wsProbe.url} did not settle within ${wsTimeout}ms`
        );
      }
    }
  }

  const cspViolations = await page.evaluate(
    () => window.__webuiSmokeCspViolations || []
  );
  const probeViolations =
    wsProbeViolationStart >= 0 ? cspViolations.slice(wsProbeViolationStart) : [];
  const probeConnectViolations = probeViolations.filter(isConnectSrcViolation);
  const otherCspViolations =
    wsProbeViolationStart >= 0
      ? cspViolations.filter((violation, index) => {
          return !(index >= wsProbeViolationStart && isConnectSrcViolation(violation));
        })
      : cspViolations;
  if (probeConnectViolations.length > 0 || wsProbe?.connectSrcViolation) {
    const blocked =
      probeConnectViolations.length > 0
        ? probeConnectViolations
        : [wsProbe.connectSrcViolation];
    failures.push(
      `console WebSocket connect-src CSP violations: ${blocked
        .map((v) => `${v.violatedDirective || 'unknown'} blocked ${v.blockedURI || 'unknown'}`)
        .join('; ')}`
    );
  }
  if (otherCspViolations.length > 0) {
    failures.push(
      `CSP violations: ${otherCspViolations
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

const wsOutcome = wsProbe
  ? `${wsProbe.outcome}${wsProbe.closeCode !== null ? ` (close ${wsProbe.closeCode})` : ''}`
  : 'not-run';
console.log(
  `[webui-browser-smoke] PASS: login page rendered through ${baseUrl} ` +
    `with no CSP violations; same-origin console WSS probe settled: ${wsOutcome}`
);
