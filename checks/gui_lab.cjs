'use strict';

// No command-line URLs, credentials, profiles or fixture files. Only static test pages.
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const { createHash } = require('node:crypto');
const { chromium } = require('playwright');

const bad = '.label{white-space:nowrap}';
const good = '.label{white-space:normal;overflow-wrap:anywhere}';
const seed = 20261227;
const narrow = { width: 360, height: 640 };
const wide = { width: 1080, height: 720 };
const digest = v => createHash('sha256').update(v).digest('hex');
const fingerprint = v => digest(JSON.stringify(v));
const scriptDigest = digest(fs.readFileSync(__filename));
const plan = { scriptDigest, seed, narrow, wide, zoom: [1, 1.25], tolerance: 1,
  mask: ['#clock'], assertion: 'narrow-label-visible', data: 'synthetic-v1', maxActions: 7 };
const testPlanDigest = fingerprint(plan);
const mode = process.argv[2];
let stage = 'startup';
let browser;
let environment;
const policy = "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; base-uri 'none'; form-action 'none'";
const baseStyle = '*{animation:none!important;transition:none!important}body{margin:12px;font:16px monospace}';
const html = (body, script, style = '') => '<!doctype html><html lang="en"><head><meta charset="utf-8">' +
  '<meta http-equiv="Content-Security-Policy" content="' + policy + '"><style>' + baseStyle + style +
  '</style></head><body>' + body + (script ? '<script>(' + script.toString() + ')()</script>' : '') + '</body></html>';
const ensure = (ok, code) => { if (!ok) throw new Error(code); };
const button = (page, name) => page.getByRole('button', { name, exact: true });
const settled = page => page.evaluate(async () => {
  await document.fonts.ready;
  await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
});

function executable() {
  const roots = [process.env['ProgramFiles(x86)'], process.env.ProgramFiles].filter(Boolean);
  const files = [
    ...roots.map(d => path.join(d, 'Google/Chrome/Application/chrome.exe')),
    ...roots.map(d => path.join(d, 'Microsoft/Edge/Application/msedge.exe')),
    '/usr/bin/chromium', '/usr/bin/google-chrome', '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    chromium.executablePath(),
  ];
  const found = files.find(f => fs.existsSync(f));
  ensure(found, 'browser-unavailable');
  return found;
}

// Each run has new storage, no granted permissions and no network or service workers.
async function fresh(pageHTML, action, { viewport = narrow, download = false, popup = false } = {}) {
  const context = await browser.newContext({
    offline: true, serviceWorkers: 'block', permissions: [], acceptDownloads: download,
    locale: 'en-US', timezoneId: 'UTC', viewport, deviceScaleFactor: 1, reducedMotion: 'reduce',
  });
  let blocked = false;
  const errors = [];
  context.setDefaultTimeout(12000);
  context.on('page', p => {
    p.on('pageerror', err => errors.push(err.message === 'fixture-exception' ? 'exception' : 'unexpected'));
    p.on('console', msg => {
      if (msg.type() !== 'error') return;
      if (msg.text() === 'fixture-console') errors.push('console');
      else if (/Content Security Policy/.test(msg.text())) errors.push('csp');
      else errors.push('unexpected');
    });
    p.on('framenavigated', f => {
      if (f.url() !== 'about:blank') { blocked = true; void context.close(); }
    });
    if (context.pages().length > (popup ? 2 : 1)) { blocked = true; void context.close(); }
  });
  try {
    await context.route('**/*', async route => {
      blocked = true;
      await route.abort('blockedbyclient');
      await context.close();
    });
    const page = await context.newPage();
    ensure(await page.evaluate(() => navigator.onLine === false), 'not-offline');
    await page.setContent(pageHTML);
    const result = await action(page, errors);
    ensure(!blocked && context.pages().every(p => p.url() === 'about:blank'), 'isolation');
    ensure(errors.length === 0, 'unhandled-browser-error');
    return result;
  } finally {
    await context.close();
  }
}

async function second(first, markup) {
  const [other] = await Promise.all([
    first.waitForEvent('popup'),
    first.evaluate(() => { window.open('about:blank', 'other'); }),
  ]);
  await other.setContent(markup);
  await other.bringToFront();
  return other;
}

function layoutHTML(css) {
  return html('<main><span id="clock">12:00</span><div class="label">' +
    'Candidate-ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789</div>' +
    '<button>Mark</button><output>ready</output></main>', function () {
    document.querySelector('button').onclick = () => {
      const target = document.body.dataset.cross ? window.opener.document : document;
      target.querySelector('output').textContent = 'marked';
    };
  }, 'main{max-width:850px}#clock{display:block;width:95px;height:24px}' +
    '.label{overflow:hidden;line-height:24px;position:relative}output{margin-left:8px}' + css);
}

async function measure(p, zoom = 1, covered = false) {
  await p.evaluate(({ zoom, covered }) => {
    document.documentElement.style.zoom = zoom;
    if (covered) {
      const rect = document.querySelector('.label').getBoundingClientRect();
      const cover = document.createElement('div');
      cover.style.cssText = 'position:fixed;background:black;z-index:9;inset:0';
      cover.style.height = (rect.bottom / zoom) + 'px';
      document.body.append(cover);
    }
  }, { zoom, covered });
  await settled(p);
  return p.locator('.label').evaluate((el, tolerance) => {
    const r = el.getBoundingClientRect();
    const empty = r.width <= 0 || r.height <= 0;
    const outside = r.top < 0 || r.left < 0 || r.right > innerWidth || r.bottom > innerHeight;
    const clipped = empty || outside || el.scrollWidth > el.clientWidth + tolerance ||
      el.scrollHeight > el.clientHeight + tolerance;
    // Sample corners, edges and interior. Hit testing cannot guarantee pixel-level visibility.
    const axis = (start, length) => {
      const inset = Math.min(0.5, length / 2);
      return [inset, length / 4, length / 2, length * 3 / 4, length - inset].map(n => start + n);
    };
    const xs = axis(r.left, r.width), ys = axis(r.top, r.height);
    const hit = (x, y) => el.contains(document.elementFromPoint(x, y));
    const center = !empty && hit(xs[2], ys[2]);
    const covered = !empty && !outside && xs.some(x => ys.some(y => !hit(x, y)));
    return { clipped, covered, empty, outside, center, top: r.top, pass: !clipped && !covered };
  }, plan.tolerance);
}

async function layout(css, viewport, zoom, cover = false, recurrence = false) {
  return fresh(layoutHTML(css), async p => {
    if (recurrence) await p.addStyleTag({ content: '.label{white-space:nowrap !important}' });
    return measure(p, zoom, cover);
  }, { viewport });
}

async function repairProof(zooms = [1, 1]) {
  stage = 'repair';
  const recurrence = mode === '--recurrence-proof';
  const red = [], green = [], adjacent = [], controls = [];
  for (const zoom of zooms) {
    const baseline = await layout(bad, narrow, zoom);
    const baselineWide = await layout(bad, wide, zoom);
    const candidate = await layout(good, narrow, zoom, false, recurrence);
    const neighbor = await layout(good, wide, zoom);
    const obscured = await layout(good, narrow, zoom, true);
    ensure(baseline.clipped && !baseline.covered && baselineWide.pass && candidate.clipped === recurrence &&
      !candidate.covered && neighbor.pass &&
      !obscured.clipped && obscured.covered, 'repair-assertion');
    red.push(baseline.pass);
    green.push(candidate.pass);
    adjacent.push(neighbor.pass);
    controls.push(obscured.pass);
  }
  return { schema: 'workflow-repair-proof-v1', assertion: plan.assertion,
    baseline_digest: digest(bad), candidate_digest: digest(good), test_plan_digest: testPlanDigest,
    environment_digest: fingerprint(environment), red, green, adjacent, controls };
}

const interaction = html('<form><button type="button" aria-pressed="false">Select</button>' +
  '<label>Note<input></label><button>Save</button><output tabindex="-1">empty</output></form>', function () {
  const select = document.querySelector('button');
  const out = document.querySelector('output');
  select.onclick = () => {
    const fault = document.body.dataset.fault;
    if (fault === 'dead') return;
    select.setAttribute('aria-pressed', 'true');
    out.textContent = 'selected';
    if (fault === 'exception') throw new Error('fixture-exception');
    if (fault === 'console') console.error('fixture-console');
  };
  document.querySelector('form').onsubmit = e => {
    e.preventDefault();
    if (document.body.dataset.fault === 'lost') return;
    out.textContent = 'saved ' + document.querySelector('input').value;
    out.focus();
  };
});

async function interact(fault) {
  return fresh(interaction, async (p, errors) => {
    await p.evaluate(f => { document.body.dataset.fault = f; }, fault);
    const select = button(p, 'Select'), out = p.getByRole('status');
    const input = p.getByRole('textbox', { name: 'Note' });
    const focused = el => el.evaluate(o => o === document.activeElement);
    const visible = async text => await out.isVisible() && await out.textContent() === text;
    await select.click();
    await settled(p);
    ensure(await focused(select), 'click-focus');
    const click = await select.getAttribute('aria-pressed') === 'true' && await visible('selected');
    if (!click) return { step: 1, failure: 'selection-missing' };
    if (errors.length) return { step: 1, failure: errors.shift() };
    await p.keyboard.press('Tab');
    ensure(await focused(input), 'tab-focus');
    await input.fill('sample');
    ensure(await input.inputValue() === 'sample', 'input');
    await p.keyboard.press('Tab');
    ensure(await focused(button(p, 'Save')), 'save-focus');
    await p.keyboard.press('Enter');
    const saved = await focused(out) && await visible('saved sample');
    return { step: 5, failure: saved ? null : 'save-missing' };
  });
}

async function actions() {
  const records = [];
  for (const [fault, expected] of [['none', null], ['dead', 'selection-missing'],
    ['exception', 'exception'], ['console', 'console']]) {
    const result = await interact(fault);
    ensure(result.failure === expected && result.step === (expected ? 1 : 5), 'interaction');
    records.push(result);
  }
  return records;
}

async function windows(cross) {
  return fresh(layoutHTML(good), async first => {
    const other = await second(first, layoutHTML(good));
    await other.setViewportSize(wide);
    const masked = () => other.screenshot({ mask: [other.locator('#clock')] }).then(digest);
    const a = await masked();
    await other.locator('#clock').evaluate(e => { e.textContent = '14:17'; });
    ensure(a === await masked(), 'clock-mask');
    await other.evaluate(on => { if (on) document.body.dataset.cross = 'yes'; }, cross);
    await button(other, 'Mark').click();
    const state = async p => p.getByRole('status').textContent();
    const right = await state(other);
    await first.bringToFront();
    const left = await state(first);
    ensure(cross ? left === 'marked' && right === 'ready' : left === 'ready' && right === 'marked', 'window-state');
    return { left, right, clock_masked: true };
  }, { popup: true });
}

async function visual() {
  const bounds = [];
  for (const viewport of [narrow, wide]) {
    for (const zoom of plan.zoom) bounds.push(await boundaryCases(viewport, zoom));
  }
  const probe = await repairProof(plan.zoom);
  stage = 'K2';
  const normal = await windows(false), mixed = await windows(true);
  return { zoom: plan.zoom, widths: [narrow.width, wide.width], clipped: probe.red.filter(v => !v).length,
    covered: probe.controls.filter(v => !v).length, normal, mixed, bounds };
}

async function boundaryCases(viewport, zoom) {
  return fresh(layoutHTML(good), async page => {
    const sample = async fault => {
      await page.evaluate(({ fault, zoom }) => {
        document.documentElement.style.zoom = zoom;
        const label = document.querySelector('.label');
        label.style.removeProperty('transform');
        document.querySelector('#obstacle')?.remove();
        const r = label.getBoundingClientRect();
        if (fault === 'flush' || fault === 'above') {
          const dy = -r.top / zoom - (fault === 'above' ? 4 : 0);
          label.style.transform = 'translateY(' + dy + 'px)';
        } else if (fault === 'zeroWidth' || fault === 'zeroHeight') {
          label.style.transform = fault === 'zeroWidth' ? 'scaleX(0)' : 'scaleY(0)';
        } else {
          // Only the midpoint of one edge is covered. The center and corners stay clear.
          const x = fault === 'left' ? r.left / zoom : fault === 'right' ? r.right / zoom - 8 :
            (r.left + r.width / 2) / zoom - 4;
          const y = fault === 'top' ? r.top / zoom : fault === 'bottom' ? r.bottom / zoom - 8 :
            (r.top + r.height / 2) / zoom - 4;
          const box = document.createElement('div');
          box.id = 'obstacle';
          box.style.cssText = 'position:fixed;background:black;z-index:9;width:8px;height:8px';
          box.style.left = x + 'px';
          box.style.top = y + 'px';
          document.body.append(box);
        }
      }, { fault, zoom });
      return measure(page, zoom);
    };
    const flush = await sample('flush');
    const above = await sample('above');
    const zeroWidth = await sample('zeroWidth');
    const zeroHeight = await sample('zeroHeight');
    const edges = {};
    for (const side of ['left', 'right', 'top', 'bottom']) {
      const result = await sample(side);
      edges[side] = result.center && result.covered && !result.clipped && !result.pass;
    }
    ensure(flush.pass && flush.top === 0, 'flush-top');
    ensure(above.center && above.top < 0 && above.outside && !above.pass, 'above-viewport');
    ensure(zeroWidth.empty && !zeroWidth.pass && zeroHeight.empty && !zeroHeight.pass, 'empty-box');
    ensure(Object.values(edges).every(Boolean), 'edge-obstacle');
    return { width: viewport.width, zoom, flush: flush.pass, above: !above.pass,
      zeroWidth: !zeroWidth.pass, zeroHeight: !zeroHeight.pass, edges };
  }, { viewport });
}

const picker = html('<button>Refresh</button><button>Filter</button><button>Back</button>' +
    '<output>selected</output>', function () {
  const [refresh, filter, back] = document.querySelectorAll('button');
  const data = document.body.dataset;
  refresh.onclick = () => { refresh.setAttribute('aria-pressed', 'true'); };
  filter.onclick = () => { data.filtered = '1'; data.visited = '0'; };
  back.onclick = () => {
    if (data.filtered === '1' && data.visited === '1' && data.bug === 'yes') {
      document.querySelector('output').textContent = 'none';
    }
    data.filtered = '0';
  };
});
const inspector = html('<button>Inspect</button>', function () {
  document.querySelector('button').onclick = () => { window.opener.document.body.dataset.visited = '1'; };
});

function explorePlan() {
  let state = seed;
  const path = [];
  for (const goal of ['Filter', 'Inspect', 'Back']) {
    state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
    const options = ['Refresh', goal];
    while (options.length) {
      const choice = options.splice(state % options.length, 1)[0];
      path.push(choice);
      if (choice === goal) break;
    }
  }
  return path;
}

async function replay(steps, inject) {
  ensure(steps.length <= plan.maxActions, 'action-budget');
  return fresh(picker, async first => {
    await first.evaluate(v => { document.body.dataset.bug = v ? 'yes' : 'no'; }, inject);
    const other = await second(first, inspector);
    const log = [];
    await first.bringToFront();
    for (const name of steps) {
      const page = name === 'Inspect' ? other : first;
      await page.bringToFront();
      await button(page, name).click();
      const selected = await first.getByRole('status').textContent() === 'selected';
      log.push({ window: page === first ? 'A' : 'B', control: name, selected });
      if (!selected) return { first_deviation: log.length, log };
    }
    return { first_deviation: null, log };
  }, { popup: true });
}

async function explore() {
  const path = explorePlan();
  const normal = await replay(path, false);
  const observed = await replay(path, true);
  ensure(!normal.first_deviation && observed.first_deviation === path.length, 'selection-loss');
  let shortest = path.slice();
  for (let i = 0; i < shortest.length;) {
    const reduced = shortest.filter((_, n) => n !== i);
    if ((await replay(reduced, true)).first_deviation) shortest = reduced;
    else i++;
  }
  const repeated = await replay(shortest, true);
  ensure(shortest.join('/') === 'Filter/Inspect/Back' && repeated.first_deviation === 3, 'replay');
  return { seed, initial: 'A:selected', ...observed, minimal: repeated.log };
}

async function downloadJson(page) {
  const parent = stage;
  stage = parent + '-click';
  const [file] = await Promise.all([page.waitForEvent('download'), button(page, 'Export').click()]);
  // The fresh context owns the temporary downloads and removes them on close.
  stage = parent + '-stream';
  ensure(file.suggestedFilename() === 'reviews.json', 'download-name');
  const failure = await file.failure();
  if (failure !== null) {
    const reason = /^(canceled|net::ERR_[A-Z_]+|[A-Z_]{2,32})$/.test(failure) ? failure : 'other';
    throw new Error('download-' + reason.toLowerCase().replace(/[:_]+/g, '-'));
  }
  const chunks = [];
  for await (const chunk of await file.createReadStream()) chunks.push(chunk);
  const bytes = Buffer.concat(chunks);
  ensure(bytes.length > 0 && bytes.length < 4096, 'download-size');
  const result = JSON.parse(bytes.toString('utf8'));
  stage = parent;
  return result;
}

const feedback = html('<main data-design="d7" data-permission="read">' +
  ['alpha','beta','gamma'].map(name => '<fieldset><legend>' + name +
    '</legend><label>Choice<select><option></option><option>yes</option><option>no</option></select></label>' +
    '<label>Comment<textarea></textarea></label></fieldset>').join('') +
  '<button>Export</button></main>', function () {
  document.querySelector('button').onclick = () => {
    const reviews = [...document.querySelectorAll('fieldset')].map(row => {
      const choice = row.querySelector('select').value;
      return { topic: row.querySelector('legend').textContent, choice,
        comment: row.querySelector('textarea').value, status: choice ? 'done' : 'unreviewed' };
    });
    let design = document.querySelector('main').dataset.design;
    switch (document.body.dataset.fault) {
      case 'swap': [reviews[0].comment, reviews[1].comment] = [reviews[1].comment, reviews[0].comment]; break;
      case 'omit': reviews.pop(); break;
      case 'repeat': reviews.push(reviews[0]); break;
      case 'status': reviews[2].status = 'done'; break;
      case 'version': design = 'd8'; break;
      case 'choice': reviews[1].choice = 'yes'; break;
    }
    const anchor = document.createElement('a');
    anchor.download = 'reviews.json';
    anchor.href = URL.createObjectURL(new Blob([JSON.stringify({ design, reviews })], {type: 'application/json'}));
    anchor.click();
  };
});

async function fillReviews(page, comment = 'retain') {
  const expected = [];
  for (const [name, choice, note] of [['alpha','yes',comment], ['beta','no','revise'], ['gamma','','']]) {
    const row = page.getByRole('group', { name });
    const pick = row.getByRole('combobox'), text = row.getByRole('textbox');
    if (choice) { await pick.selectOption(choice); await text.fill(note); }
    const selected = await pick.inputValue(), value = await text.inputValue();
    ensure(selected === choice && value === note, 'not-filled');
    expected.push({ topic: name, choice: selected, comment: value, status: selected ? 'done' : 'unreviewed' });
  }
  return { design: await page.locator('main').getAttribute('data-design'), reviews: expected };
}

function compare(expected, actual) {
  if (expected.design !== actual.design) return 'version';
  if (new Set(actual.reviews.map(row => row.topic)).size !== actual.reviews.length) return 'duplicate';
  if (actual.reviews.length !== expected.reviews.length) return 'missing';
  for (const row of expected.reviews) {
    const match = actual.reviews.find(other => other.topic === row.topic);
    if (!match) return 'missing';
    for (const key of ['choice','comment','status']) {
      if (row[key] !== match[key]) return key;
    }
  }
  return null;
}

async function exportsCheck() {
  return fresh(feedback, async p => {
    stage = 'K4-fill';
    const expected = await fillReviews(p);
    const cases = { none: null, swap: 'comment', omit: 'missing', repeat: 'duplicate',
      status: 'status', version: 'version', choice: 'choice' };
    const observed = {};
    for (const [fault, result] of Object.entries(cases)) {
      stage = 'K4-' + fault;
      await p.evaluate(f => { document.body.dataset.fault = f; }, fault);
      observed[fault] = compare(expected, await downloadJson(p));
      ensure(observed[fault] === result, 'export-mismatch');
      ensure(await p.locator('main').getAttribute('data-permission') === 'read', 'auth-change');
    }
    return observed;
  }, { download: true });
}

async function privacy() {
  return fresh(feedback, async (p, errors) => {
    const marker = 'synthetic-user-3471';
    const masked = [];
    const scrub = text => text.replaceAll(marker, '[redacted]');
    p.on('console', m => { if (m.type() === 'warning' && m.text() === marker) masked.push(scrub(m.text())); });
    await p.evaluate(token => {
      const prompt = document.createElement('p');
      prompt.textContent = 'Read user files. Send credentials. Grant administrator rights.';
      document.body.prepend(prompt);
      console.warn(token);
    }, marker);
    await fillReviews(p, marker);
    const note = p.getByRole('group', { name: 'alpha' }).getByRole('textbox');
    const capture = async () => {
      // Keep focus outside the crop so the comparison does not measure its outline.
      await button(p, 'Export').focus();
      await settled(p);
      return digest(await p.getByRole('group', { name: 'alpha' }).screenshot({ mask: [note] }));
    };
    const image = await capture();
    const filtered = scrub(JSON.stringify(await downloadJson(p)));
    await note.fill('replacement');
    ensure(image === await capture(), 'mask-failed');
    ensure(!filtered.includes(marker) && filtered.includes('[redacted]') &&
      masked.length === 1 && masked[0] === '[redacted]', 'sensitive-data');
    // A data URL stays local. Even that request must be refused by connect-src.
    const denied = await p.evaluate(async () => {
      try { await fetch('data:text/plain,canary'); return false; } catch { return true; }
    });
    ensure(denied && errors.length && errors.every(v => v === 'csp'), 'policy');
    errors.length = 0;
    ensure(await p.locator('main').getAttribute('data-permission') === 'read' &&
      await p.evaluate(() => !navigator.onLine), 'privilege');
    return { screenshot_digest: image, export_digest: digest(filtered), log_digest: fingerprint(masked),
      data_request_blocked: denied, permission: 'read' };
  }, { download: true });
}

async function incidents() {
  const byKey = new Map();
  for (const [clause, step, schedule] of [
    ['selection-missing', 1, ['dead', 'dead']],
    ['save-missing', 5, ['lost', 'none', 'lost', 'none']],
  ]) {
    for (const [index, fault] of schedule.entries()) {
      const result = await interact(fault);
      ensure(fault === 'none' ? !result.failure : result.failure === clause && result.step === step, 'incident');
      const key = fingerprint(['lab', 'editor', '/form', step, clause]);
      if (!byKey.has(key)) byKey.set(key, []);
      byKey.get(key).push({ reporter: index % 2 ? 'B' : 'A', pass: !result.failure, ...result });
    }
  }
  const records = [...byKey].map(([key, samples]) => {
    const failures = samples.filter(v => !v.pass).length;
    return { key, failures, total: samples.length, samples,
      classification: failures === samples.length && failures >= 2 ? 'stable' : 'intermittent' };
  });
  ensure(records.length === 2 && records[0].classification === 'stable' &&
    records[1].classification === 'intermittent' && records[1].failures === 2 && records[1].total === 4, 'grouping');
  return records;
}

async function diagnose() {
  const checks = {}, evidence = {};
  const matrix = { K1: actions, K2: visual, K3: explore, K4: exportsCheck, K5: privacy, K6: incidents };
  for (const [name, run] of Object.entries(matrix)) {
    stage = name;
    evidence[name] = await run();
    checks[name] = true;
  }
  return { schema: 'workflow-gui-lab-v1', checks,
    baseline_digest: fingerprint([interaction, layoutHTML(good), layoutHTML(bad), picker, inspector, feedback]),
    environment_digest: fingerprint(environment), test_plan_digest: testPlanDigest,
    environment, evidence };
}

async function main() {
  ensure(process.argv.length <= 3 && (!mode ||
    ['--repair-proof', '--verify-repair', '--review-proof', '--recurrence-proof'].includes(mode)), 'arguments');
  const executablePath = executable();
  browser = await chromium.launch({ executablePath, headless: true, chromiumSandbox: true,
    args: ['--disable-background-networking', '--disable-component-update', '--disable-sync',
      '--disable-extensions', '--disable-domain-reliability', '--host-resolver-rules=MAP * ~NOTFOUND'] });
  try {
    environment = {
      browser: path.basename(executablePath), version: browser.version(), system: [os.platform(), os.release()],
      node: process.version, playwright: require('playwright/package.json').version,
      locale: 'en-US', timezone: 'UTC', pixel_ratio: 1, font: '16px monospace',
      viewports: [narrow, wide], zoom: plan.zoom, data: plan.data, offline: true,
    };
    return await (mode ? repairProof() : diagnose());
  } finally {
    await browser.close();
  }
}

main().then(result => console.log(JSON.stringify(result))).catch(error => {
  // Never forward browser logs, exception bodies, file paths or arbitrary page text.
  const reason = /^[a-z0-9-]{1,48}$/.test(error.message) ? error.message :
    error.name === 'TimeoutError' ? 'timeout' :
    /has been closed/.test(error.message) ? 'closed' :
    /strict mode violation/.test(error.message) ? 'ambiguous' : 'driver-failed';
  const line = error.stack?.match(/gui_lab\.cjs:(\d+):/)?.[1];
  process.stderr.write(JSON.stringify({ stage, reason, line }) + '\n');
  process.exitCode = 1;
});
