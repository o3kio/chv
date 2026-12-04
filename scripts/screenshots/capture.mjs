#!/usr/bin/env node
// Capture the README screenshots from the real SvelteKit UI + real Rust BFF.
//
// Run through scripts/screenshots/run.sh so Playwright resolves from ui/.
// The script writes 1600x1000 PNGs (CSS pixels) to CHV_CAPTURE_OUT.

import { createRequire } from 'node:module';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const uiRequire = createRequire(path.resolve(here, '../../ui/package.json'));
const { chromium } = uiRequire('@playwright/test');

const BASE = process.env.CHV_CAPTURE_BASE || 'http://127.0.0.1:18081';
const USER = process.env.CHV_CAPTURE_USER || 'screenshots';
const PASS = process.env.CHV_CAPTURE_PASS || '';
const OUT = process.env.CHV_CAPTURE_OUT || path.resolve('shots');
const SKIP_CONSOLE = process.env.CHV_CAPTURE_SKIP_CONSOLE === '1';
const SHOW_RAIL = process.env.CHV_CAPTURE_SHOW_RAIL === '1';
const SHOW_BRIEFING = process.env.CHV_CAPTURE_SHOW_BRIEFING === '1';
const CAPTURE_NOW = process.env.CHV_CAPTURE_NOW || '';

if (!PASS) {
  console.error('CHV_CAPTURE_PASS is required');
  process.exit(2);
}

let fixedNow = null;
if (CAPTURE_NOW) {
  fixedNow = new Date(CAPTURE_NOW);
  if (Number.isNaN(fixedNow.getTime())) {
    console.error(`invalid CHV_CAPTURE_NOW: ${CAPTURE_NOW}`);
    process.exit(2);
  }
}

fs.mkdirSync(OUT, { recursive: true });

const STYLE = `
  *, *::before, *::after { animation: none !important; transition: none !important; caret-color: transparent !important; }
  ::-webkit-scrollbar { display: none !important; }
  .toast-container { display: none !important; }
`;

const browser = await chromium.launch();
const context = await browser.newContext({
  viewport: { width: 1600, height: 1000 },
  deviceScaleFactor: 2,
  colorScheme: 'dark',
  locale: 'en-US',
  timezoneId: 'UTC',
  reducedMotion: 'reduce'
});

await context.addInitScript(
  ({ showRail, showBriefing }) => {
    localStorage.setItem('chv-theme', 'dark');
    // The README hero uses the wide topology layout. Hiding the operation
    // rail and the fleet briefing is a normal operator preference in the
    // dashboard, not a hidden panel: both are removable via the UI. The fleet
    // briefing is hidden because its "Workload Posture" counter only counts
    // observed-known running VMs; core-managed hosts report desired state with
    // health Unknown, so the counter would contradict the accurate top
    // "Running Workloads" card. The image keeps the real 3/5 counter.
    const visible = {};
    if (!showRail) visible.pipeline = false;
    if (!showBriefing) visible.briefing = false;
    if (Object.keys(visible).length > 0) {
      localStorage.setItem(
        'chv.fleet-overview.panels.v1',
        JSON.stringify({ visible, collapsed: {} })
      );
    }
  },
  { showRail: SHOW_RAIL, showBriefing: SHOW_BRIEFING }
);

const page = await context.newPage();
if (fixedNow) {
  // Keep relative timestamps and client-side "now" labels stable across runs.
  await page.clock.setFixedTime(fixedNow);
}
const errors = [];
page.on('console', (message) => {
  if (message.type() === 'error') errors.push(message.text());
});
page.on('pageerror', (error) => errors.push(String(error)));

async function waitForText(text, timeout = 20000) {
  await page.waitForFunction(
    (needle) => document.body.innerText.toLowerCase().includes(needle.toLowerCase()),
    text,
    { timeout }
  );
}

async function prepare() {
  // Every caller has already waited for a content marker; settle fonts and
  // one paint instead of sleeping on a wall-clock timer.
  await page.evaluate(async () => {
    await document.fonts.ready;
    await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
  });
  await page.addStyleTag({ content: STYLE });
}

async function shot(name) {
  await prepare();
  const file = path.join(OUT, `${name}.png`);
  await page.screenshot({ path: file, animations: 'disabled', scale: 'css' });
  console.log(`captured ${file}`);
}

async function login() {
  await page.goto(`${BASE}/login`, { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('input#username');
  await page.getByLabel(/operator identity/i).fill(USER);
  await page.getByLabel(/access credential/i).fill(PASS);
  await page.getByRole('button', { name: /authenticate session/i }).click();
  await page.waitForURL((url) => url.pathname === '/', { timeout: 20000 });
  await waitForText('managed nodes');
}

async function listVms() {
  return page.evaluate(async () => {
    const response = await fetch('/v1/vms', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      credentials: 'include',
      body: JSON.stringify({ page: 1, page_size: 50 })
    });
    return response.ok ? response.json() : { items: [] };
  });
}

try {
  await login();
  await shot('dashboard-dark');

  const vms = await listVms();
  const items = Array.isArray(vms.items) ? vms.items : [];
  const running = items.filter((vm) => String(vm.power_state).toLowerCase() === 'running');
  const target = items.find((vm) => vm.name === 'api-01') || running[0] || items[0];
  if (!target) throw new Error('no VM found in the demo database');

  await page.goto(`${BASE}/vms/${target.vm_id}`, { waitUntil: 'domcontentloaded' });
  await waitForText(target.name);
  await shot('vm-detail-dark');

  if (!SKIP_CONSOLE) {
    await page.goto(`${BASE}/vms/${target.vm_id}?tab=console`, {
      waitUntil: 'domcontentloaded'
    });
    await page.waitForFunction(
      () => {
        const text = document.body.innerText;
        return text.includes('Connected') || text.includes('Connection blocked') || text.includes('Unreachable');
      },
      undefined,
      { timeout: 20000 }
    );
    const text = await page.locator('body').innerText();
    if (!text.includes('Connected')) {
      throw new Error(
        'the serial console did not connect; set CHV_AGENT_ADDR to a reachable agent or CHV_CAPTURE_SKIP_CONSOLE=1'
      );
    }
    await page.waitForFunction(
      () => document.body.innerText.toLowerCase().includes('login:'),
      undefined,
      { timeout: 15000 }
    ).catch(() => {});
    await page.waitForTimeout(300);
    await shot('vm-console-dark');
  }

  await page.goto(`${BASE}/architectures/demo-web-tier-draft`, {
    waitUntil: 'domcontentloaded'
  });
  await waitForText('Production Web Tier');
  await shot('architectures-dark');

  if (errors.length) {
    console.warn('browser console errors (not necessarily screenshot failures):');
    for (const error of errors.slice(0, 8)) console.warn(`  ${error}`);
  }
  console.log('capture complete');
} finally {
  await browser.close();
}
