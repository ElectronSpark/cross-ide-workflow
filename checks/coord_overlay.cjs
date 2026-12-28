'use strict';

// #99: node checks/coord_overlay.cjs EXISTING_EVIDENCE_DIRECTORY
// Run the original sampled predicate beside visual and real input evidence.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { createHash } = require('node:crypto');
const { chromium } = require('playwright');

const viewports = [{ width: 360, height: 640 }, { width: 1080, height: 720 }];
const zooms = [1, 1.25];
const cases = {
  none: { visuallyCovered: false, pointerOperable: true, hit: 'activate' },
  between: { visuallyCovered: true, pointerOperable: false, hit: 'obstacle' },
  passthrough: { visuallyCovered: true, pointerOperable: true, hit: 'activate' },
  subtree: { visuallyCovered: true, pointerOperable: false, hit: 'obstacle' },
};
const digest = bytes => createHash('sha256').update(bytes).digest('hex');

const fixture = `<!doctype html><html lang="en"><head><meta charset="utf-8">
  <meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">
  <style>
    * { animation: none !important; transition: none !important; }
    body { margin: 20px; color: #243654; background: #fff; font: 16px monospace; }
    #label { position: relative; width: 216px; height: 96px; margin-top: 20px; }
    #activate { display: block; width: 100%; height: 100%; border: 0;
      background: #dbeafe; color: inherit; font: inherit; }
    #result { display: block; margin-top: 12px; }
    #obstacle { position: fixed; z-index: 10; background: #792341; }
  </style></head><body>
  <main><h1>Synthetic label fixture</h1><div id="label" class="label">
    <button type="button" id="activate">Mark</button>
  </div><output id="result">ready</output></main></body></html>`;

function executable() {
  const roots = [process.env['ProgramFiles(x86)'], process.env.ProgramFiles].filter(Boolean);
  const files = [
    ...roots.map(dir => path.join(dir, 'Google/Chrome/Application/chrome.exe')),
    ...roots.map(dir => path.join(dir, 'Microsoft/Edge/Application/msedge.exe')),
    '/usr/bin/chromium', '/usr/bin/google-chrome',
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    chromium.executablePath(),
  ];
  const result = files.find(file => fs.existsSync(file));
  assert.ok(result, 'browser-unavailable');
  return result;
}

async function fresh(browser, viewport, action) {
  const context = await browser.newContext({
    viewport, deviceScaleFactor: 1, offline: true, serviceWorkers: 'block', permissions: [],
    acceptDownloads: false, locale: 'en-US', timezoneId: 'UTC', reducedMotion: 'reduce',
  });
  let unexpectedNetwork = false;
  let unexpectedNavigation = false;
  let pageErrors = 0;
  try {
    await context.route('**/*', async route => {
      unexpectedNetwork = true;
      await route.abort('blockedbyclient');
    });
    const page = await context.newPage();
    page.on('pageerror', () => { pageErrors += 1; });
    page.on('console', message => { if (message.type() === 'error') pageErrors += 1; });
    page.on('framenavigated', frame => { if (frame.url() !== 'about:blank') unexpectedNavigation = true; });
    await page.setContent(fixture);
    assert.equal(await page.evaluate(() => navigator.onLine), false);
    const result = await action(page);
    assert.ok(!unexpectedNetwork && !unexpectedNavigation && pageErrors === 0);
    assert.deepEqual(context.pages().map(page => page.url()), ['about:blank']);
    return result;
  } finally {
    await context.close();
  }
}

async function configure(page, kind, zoom) {
  return page.evaluate(async ({ kind, zoom }) => {
    document.documentElement.style.zoom = String(zoom);
    await document.fonts.ready;
    const label = document.querySelector('#label');
    const button = document.querySelector('#activate');
    const result = document.querySelector('#result');
    const box = label.getBoundingClientRect();
    const x = box.left + box.width * (kind === 'between' ? 0.375 : 0.5);
    const y = box.top + box.height / 2;
    const clicks = [];
    window.fixtureClicks = clicks;
    document.addEventListener('click', event => {
      clicks.push({ target: event.target.id, trusted: event.isTrusted });
    }, { capture: true });
    button.addEventListener('click', () => { result.textContent = 'marked'; });

    const cover = kind === 'none' ? null : document.createElement('div');
    if (cover) {
      cover.id = 'obstacle';
      cover.style.left = `${x / zoom - 4}px`;
      cover.style.top = `${y / zoom - 4}px`;
      cover.style.width = '8px';
      cover.style.height = '8px';
      if (kind === 'passthrough') cover.style.pointerEvents = 'none';
      (kind === 'subtree' ? label : document.body).append(cover);
    }
    await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));

    // Match the old lab's 5 × 5 samples and ancestor criterion exactly.
    const axis = (start, size) => {
      const inset = Math.min(0.5, size / 2);
      return [inset, size / 4, size / 2, size * 3 / 4, size - inset].map(n => start + n);
    };
    const describe = el => el ? { id: el.id, tag: el.tagName.toLowerCase() } : null;
    const samples = axis(box.left, box.width).flatMap(px => axis(box.top, box.height).map(py => {
      const hit = document.elementFromPoint(px, py);
      return { x: px, y: py, hit: describe(hit), insideLabel: label.contains(hit) };
    }));
    const stack = document.elementsFromPoint(x, y);
    return {
      viewport: { width: innerWidth, height: innerHeight, devicePixelRatio },
      target: { selector: '#label', rect: box.toJSON() },
      trigger: { selector: '#activate', rect: button.getBoundingClientRect().toJSON() },
      cover: cover ? { rect: cover.getBoundingClientRect().toJSON(),
        pointerEvents: getComputedStyle(cover).pointerEvents, insideLabel: label.contains(cover) } : null,
      probe: { x, y, first: describe(stack[0]), stack: stack.map(describe) },
      sampledCovered: samples.some(sample => !sample.insideLabel),
      samples,
    };
  }, { kind, zoom });
}

// Compare all CSS pixels inside the same control against the isolated clean image.
// This fixture keeps fonts, content and geometry constant. Keep the actual PNGs
// so a changed pixel is independently inspectable as an overlay.
async function visualDiff(page, reference, observed, rect) {
  return page.evaluate(async ({ reference, observed, rect }) => {
    const load = bytes => createImageBitmap(new Blob([Uint8Array.from(bytes)], { type: 'image/png' }));
    const getPixels = image => {
      const canvas = document.createElement('canvas');
      canvas.width = image.width;
      canvas.height = image.height;
      const context = canvas.getContext('2d', { willReadFrequently: true });
      context.drawImage(image, 0, 0);
      return context;
    };
    const [clean, captured] = await Promise.all([load(reference), load(observed)]);
    if (clean.width !== captured.width || clean.height !== captured.height) throw new Error('different-image-size');
    const left = Math.ceil(rect.left);
    const top = Math.ceil(rect.top);
    const width = Math.floor(rect.right) - left;
    const height = Math.floor(rect.bottom) - top;
    const a = getPixels(clean).getImageData(left, top, width, height).data;
    const b = getPixels(captured).getImageData(left, top, width, height).data;
    clean.close();
    captured.close();
    let changed = 0;
    let minX = width, minY = height, maxX = -1, maxY = -1;
    for (let i = 0; i < a.length; i += 4) {
      if (a[i] === b[i] && a[i + 1] === b[i + 1] && a[i + 2] === b[i + 2] && a[i + 3] === b[i + 3]) continue;
      const offset = i / 4;
      const x = offset % width;
      const y = Math.floor(offset / width);
      changed += 1;
      minX = Math.min(minX, x);
      minY = Math.min(minY, y);
      maxX = Math.max(maxX, x);
      maxY = Math.max(maxY, y);
    }
    return { changed, within: { left, top, width, height },
      bounds: changed ? { left: left + minX, top: top + minY, right: left + maxX, bottom: top + maxY } : null };
  }, { reference: [...reference], observed: [...observed], rect });
}

async function runCase(browser, directory, viewport, zoom, kind, reference) {
  return fresh(browser, viewport, async page => {
    const projected = await configure(page, kind, zoom);
    const name = `${viewport.width}x${viewport.height}-${zoom}-${reference ? kind : 'reference'}.png`;
    const png = await page.screenshot({ path: path.join(directory, name), animations: 'disabled' });
    const visual = await visualDiff(page, reference ?? png, png, projected.target.rect);
    await page.mouse.click(projected.probe.x, projected.probe.y);
    const clicked = await page.evaluate(() => ({
      events: window.fixtureClicks,
      result: document.querySelector('#result').textContent,
      focused: document.activeElement.id,
    }));
    const expected = cases[kind];
    const pointerOperable = clicked.result === 'marked';
    const visuallyCovered = visual.changed > 0;
    return { png, record: {
      kind, zoom, ...projected, screenshot: { file: name, sha256: digest(png) },
      reference: reference ? digest(reference) : null, visual, visuallyCovered, pointerOperable, clicked, expected,
      pass: !projected.sampledCovered && visuallyCovered === expected.visuallyCovered
        && pointerOperable === expected.pointerOperable && projected.probe.first?.id === expected.hit
        && clicked.events.length === 1 && clicked.events[0].trusted && clicked.events[0].target === expected.hit,
    } };
  });
}

async function main() {
  assert.equal(process.argv.length, 3, 'expected one existing evidence directory');
  const parent = fs.realpathSync(process.argv[2]);
  assert.ok(fs.statSync(parent).isDirectory(), 'evidence directory required');
  const directory = fs.mkdtempSync(path.join(parent, 'coord-overlay-'));
  const executablePath = executable();
  const browser = await chromium.launch({ executablePath, headless: true, chromiumSandbox: true,
    args: ['--disable-background-networking', '--disable-component-update', '--disable-sync',
      '--disable-extensions', '--disable-domain-reliability', '--host-resolver-rules=MAP * ~NOTFOUND'] });
  const records = [];
  const references = [];
  try {
    for (const viewport of viewports) {
      for (const zoom of zooms) {
        const clean = await runCase(browser, directory, viewport, zoom, 'none');
        references.push(clean.record);
        for (const kind of Object.keys(cases)) {
          const observed = await runCase(browser, directory, viewport, zoom, kind, clean.png);
          records.push(observed.record);
        }
      }
    }
  } finally {
    const receipt = { schema: 'workflow-overlay-check-v1', job: 99,
      browser: browser.version(), fixture_sha256: digest(fixture),
      script_sha256: digest(fs.readFileSync(__filename)), references, records };
    fs.writeFileSync(path.join(directory, 'evidence.json'), JSON.stringify(receipt, null, 2) + '\n', { flag: 'wx' });
    await browser.close();
  }
  const passed = records.filter(record => record.pass).length;
  console.log(JSON.stringify({ evidence: path.join(directory, 'evidence.json'), passed, total: records.length }));
  assert.ok(references.every(record => record.pass), 'reference-control-failed');
  assert.equal(passed, viewports.length * zooms.length * Object.keys(cases).length, 'overlay-evidence-mismatch');
}

main().catch(error => {
  console.error(error.message);
  process.exitCode = 1;
});
