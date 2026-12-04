#!/usr/bin/env node
// Compose the GitHub social preview card from the committed README assets.
//
// The card is deterministic on a given host and font set: it only reads the
// real wordmark and the real dashboard capture from docs/assets/readme/,
// renders them with Playwright at a fixed 1280x640 viewport, and writes
// docs/assets/readme/social-preview.png. Other hosts can differ in text
// rasterization.
//
// Run from any cwd:
//   node scripts/screenshots/social-preview.mjs

import { createRequire } from 'node:module';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(here, '../..');
const assetsDir = path.join(repoRoot, 'docs/assets/readme');
const wordmarkPath = path.join(assetsDir, 'chv-wordmark.svg');
const dashboardPath = path.join(assetsDir, 'dashboard-dark.png');
const outPath = path.join(assetsDir, 'social-preview.png');

const uiRequire = createRequire(path.resolve(here, '../../ui/package.json'));
if (!fs.existsSync(path.join(repoRoot, 'ui/node_modules/@playwright/test'))) {
  console.error("Playwright is not installed under ui/; run 'npm ci' in ui/");
  process.exit(1);
}
const { chromium } = uiRequire('@playwright/test');

for (const asset of [wordmarkPath, dashboardPath]) {
  if (!fs.existsSync(asset)) {
    console.error(`missing required asset: ${asset}`);
    process.exit(1);
  }
}

const wordmark = fs.readFileSync(wordmarkPath, 'utf8');
const dashboard = fs.readFileSync(dashboardPath).toString('base64');

const html = `<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <title>CHV social preview</title>
    <style>
      *, *::before, *::after {
        box-sizing: border-box;
        animation: none !important;
        transition: none !important;
        caret-color: transparent !important;
      }
      html, body {
        margin: 0;
        padding: 0;
        width: 1280px;
        height: 640px;
        overflow: hidden;
        background: #0d1117;
      }
      body {
        color: #e6edf3;
        font-family: ui-sans-serif, system-ui, -apple-system, "Segoe UI", "Noto Sans", Helvetica, Arial, sans-serif;
        -webkit-font-smoothing: antialiased;
      }
      .card {
        position: relative;
        width: 1280px;
        height: 640px;
        background:
          radial-gradient(880px 460px at 79% 16%, rgba(143, 90, 42, 0.32), transparent 64%),
          radial-gradient(680px 420px at 4% 110%, rgba(210, 153, 34, 0.09), transparent 70%),
          #0d1117;
      }
      .card::before {
        content: "";
        position: absolute;
        inset: 0;
        background-image: radial-gradient(rgba(255, 255, 255, 0.055) 1px, transparent 1px);
        background-size: 26px 26px;
        -webkit-mask-image: radial-gradient(760px 520px at 22% 40%, #000 0%, transparent 78%);
        mask-image: radial-gradient(760px 520px at 22% 40%, #000 0%, transparent 78%);
        pointer-events: none;
      }
      .copy {
        position: absolute;
        left: 72px;
        top: 62px;
        width: 540px;
        height: 516px;
        display: flex;
        flex-direction: column;
        z-index: 2;
      }
      .wordmark {
        width: 360px;
        display: block;
      }
      .wordmark svg {
        display: block;
        width: 100%;
        height: auto;
      }
      .rule {
        width: 56px;
        height: 4px;
        margin-top: 74px;
        border-radius: 999px;
        background: linear-gradient(90deg, #8f5a2a, #d29922);
      }
      h1 {
        margin: 22px 0 0;
        font-size: 52px;
        line-height: 1.1;
        font-weight: 650;
        letter-spacing: -1.4px;
        color: #e6edf3;
      }
      h1 span {
        display: block;
      }
      .status {
        margin-top: auto;
        display: flex;
        align-items: center;
        gap: 10px;
        font-size: 16px;
        line-height: 1.4;
        letter-spacing: 0.1px;
        color: #8b949e;
        white-space: nowrap;
      }
      .dot {
        width: 8px;
        height: 8px;
        flex: none;
        border-radius: 50%;
        background: #d29922;
        box-shadow: 0 0 0 4px rgba(210, 153, 34, 0.14);
      }
      .status strong {
        color: #e6b877;
        font-weight: 600;
      }
      .sep {
        color: #484f58;
      }
      .shot {
        position: absolute;
        left: 604px;
        top: 84px;
        width: 744px;
        height: 514px;
        z-index: 1;
        border: 1px solid #30363d;
        border-radius: 14px;
        overflow: hidden;
        background: #010409;
        box-shadow:
          0 34px 90px rgba(0, 0, 0, 0.62),
          0 2px 10px rgba(0, 0, 0, 0.45),
          inset 0 0 0 1px rgba(255, 255, 255, 0.025);
      }
      .shot img {
        display: block;
        width: 100%;
        height: 100%;
        object-fit: cover;
        object-position: 38% 0%;
      }
      .shot::after {
        content: "";
        position: absolute;
        inset: 0;
        pointer-events: none;
        border-radius: inherit;
        box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.06);
      }
    </style>
  </head>
  <body>
    <div class="card">
      <div class="copy">
        <div class="wordmark">${wordmark}</div>
        <div class="rule"></div>
        <h1><span>Control plane for</span><span>Cloud Hypervisor</span></h1>
        <div class="status">
          <span class="dot"></span>
          <strong>Technical Preview</strong>
          <span class="sep">&middot;</span>
          <span>Single host</span>
          <span class="sep">&middot;</span>
          <span>Apache-2.0</span>
        </div>
      </div>
      <div class="shot">
        <img src="data:image/png;base64,${dashboard}" alt="CHV dashboard showing a single host and its workloads" />
      </div>
    </div>
  </body>
</html>`;

const browser = await chromium.launch();
try {
  const context = await browser.newContext({
    viewport: { width: 1280, height: 640 },
    deviceScaleFactor: 1,
    colorScheme: 'dark',
    reducedMotion: 'reduce',
    locale: 'en-US',
    timezoneId: 'UTC'
  });
  const page = await context.newPage();
  await page.setContent(html, { waitUntil: 'load' });
  await page.evaluate(async () => {
    await document.fonts.ready;
    await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
  });
  await page.screenshot({
    path: outPath,
    type: 'png',
    animations: 'disabled',
    fullPage: false
  });
} finally {
  await browser.close();
}

console.log(outPath);
