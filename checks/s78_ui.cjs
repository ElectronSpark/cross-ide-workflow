'use strict';

// node checks/s78_ui.cjs PATH_TO_TEST_WORKFLOW_EXE
// The only fixture is a fresh pilot. Browser access is limited to pairing and reading.
const assert = require('node:assert/strict');
const { spawn, execFileSync } = require('node:child_process');
const { randomUUID } = require('node:crypto');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const { once } = require('node:events');
const { setTimeout: delay } = require('node:timers/promises');
const { chromium } = require('playwright');

async function freePort() {
  const socket = net.createServer();
  socket.listen(0, '127.0.0.1');
  await once(socket, 'listening');
  const port = socket.address().port;
  await new Promise(resolve => socket.close(resolve));
  assert(port >= 1024 && port !== 17836);
  return port;
}

// Every title contains "1". Two unrelated jobs also mention literal search terms.
const titles = ['合成工单 1 甲', '合成工单 1 乙 #1', '合成工单 1 丙 #999', '合成工单 1 丁'];

async function seed(call, command) {
  const change = async (area, body) => call('team', {
    request:randomUUID(), expected:(await call('status')).team.version, area, body,
  });
  for (const title of titles)
    await command('new', {title, detail:'仅检查原单检索与返回路径。'});
  for (const source of ['roadmap/S78A', 'pilot/other']) {
    await change('design', {op:'create', source, title:'合成需求 ' + source,
      need:'从原需求查清单', exclude:'不启动任务', criteria:'C1 | 按当前编号定位'});
  }
  // A past link is not a current link, even when the audit text names the job.
  for (const op of ['attach', 'detach'])
    await change('portfolio', {op, plan:'S7A', group:1, reason:'历史关联 #1'});
  await change('portfolio', {op:'attach', plan:'S78A', group:1, reason:'合成关联'});
  const state = await call('status');
  const rows = state.team.portfolio.rows;
  assert.deepEqual(rows.filter(r => r.groups.includes(1)).map(r => r.id), ['S78A']);
  assert.equal(rows.find(r => r.id === 'S7A').audit.length, 2);
  return state;
}

function noDispatch(state, pilot) {
  const gate = state.team.gateway.codex;
  assert.equal(gate.enabled, false);
  assert.equal(gate.pending, null);
  assert.equal(gate.used, 0);
  assert.equal(gate.remaining, null);
  assert.equal(state.executor_seat.state, 'free');
  assert.equal(state.executor_seat.occupied, 0);
  assert.equal(state.busy, false);
  assert.deepEqual(state.items.map(j => [j.id, j.group, j.state, j.run, j.attempt]),
    titles.map((_, i) => [i + 1, i + 1, 'queued', 0, 0]));
  assert.equal(fs.readdirSync(path.join(pilot, 'runs')).length, 0);
}

async function fits(page) {
  const overflow = await page.evaluate(() => {
    const selectors = 'html, #workDetail, #workList, #columns, #teamDialog[open], #teamFields, ' +
      '#planList, #planDetail, #commandCenter, #commandFacts, #designDetail';
    return [...document.querySelectorAll(selectors)]
      .filter(e => e.clientWidth && e.scrollWidth > e.clientWidth + 1)
      .map(e => [e.id || e.tagName, e.clientWidth, e.scrollWidth]);
  });
  assert.deepEqual(overflow, [], 'horizontal overflow ' + JSON.stringify(overflow));
}

async function client(browser, origin, post, width, faults) {
  const context = await browser.newContext({
    viewport: { width, height: 800 }, serviceWorkers: 'block', permissions: [],
    locale: 'zh-CN', reducedMotion: 'reduce', acceptDownloads: false,
  });
  context.setDefaultTimeout(10000);
  await context.route('**/*', async route => {
    const r = route.request();
    const url = new URL(r.url());
    if (url.origin === origin) {
      if (r.method() === 'GET' && ['/', '/api/status', '/favicon.ico'].includes(url.pathname))
        return route.continue();
      if (r.method() === 'POST' && url.pathname === '/api/pair') return route.continue();
    }
    faults.push('unexpected request');
    return route.abort();
  });
  const page = await context.newPage();
  page.on('pageerror', error => faults.push(error.name));
  await page.goto(origin + '/');
  const [pending] = await Promise.all([
    page.waitForResponse(origin + '/api/pair'), page.locator('#pairStart').click(),
  ]);
  assert.equal(pending.status(), 202);
  const code = await page.locator('#pairCode').textContent();
  assert(/^[a-f0-9]{20}$/.test(code));
  await post('approve-browser', { code });
  await page.locator('nav [data-page="overview"]').waitFor();
  await page.locator('nav [data-page="work"]').click();
  await page.locator('#workSearch').waitFor();
  return page;
}

async function current(page, area) {
  await page.locator('#' + area).waitFor();
  assert.equal(await page.locator('nav [aria-current="page"]').getAttribute('data-page'), area);
  assert(!decodeURIComponent(page.url()).includes('合成需求'), 'search text in URL');
  await fits(page);
}

async function selected(page, area, id) {
  await current(page, area);
  const active = page.locator('#' + area + 'List button[aria-pressed="true"] .mono');
  assert.equal(await active.innerText(), id);
  if (area === 'design') {
    assert.equal(await page.locator('#designBody h2').first().innerText(), '合成需求 roadmap/S78A');
  } else {
    assert.equal(await page.locator('#' + area + 'Detail .mono').first().innerText(), id);
    if (area === 'work') assert.equal(await page.locator('#workDetail h2').first().innerText(), titles[0]);
  }
}

async function exact(page, query, results, expected) {
  const input = page.locator(query);
  const ids = page.locator(results);
  assert(await ids.count() > 1);
  await input.fill('#1');
  assert.deepEqual(await ids.allInnerTexts(), [expected], query + ' exact #1');
  await input.fill('#999');
  assert.equal(await ids.count(), 0, query + ' unknown job');
  if (query === '#workSearch') assert.equal(await page.locator('#workDetail #workCommand').count(), 0);
  if (query === '#planSearch') assert.equal(await page.locator('#planDetail [data-plan-job]').count(), 0);
  await input.fill('#1');
  assert.deepEqual(await ids.allInnerTexts(), [expected], query + ' after no results');
}

async function navigate(page) {
  await exact(page, '#workSearch', '#workList button .mono', '#1');
  await page.locator('#workList button').click();
  await selected(page, 'work', '#1');
  // Leave the work list on a different job so the plan must override the stale filter.
  await page.locator('#workSearch').fill('#3');
  await page.locator('#workList button').click();
  assert.equal(await page.locator('#workDetail h2').first().innerText(), titles[2]);

  await page.locator('nav [data-page="board"]').click();
  await current(page, 'board');
  await exact(page, '#boardQuery', '#columns .team-card .team-link', titles[0]);
  assert.match(await page.locator('#columns .team-card .mono').first().innerText(), /^#1\b/);
  await page.locator('#linkCard').click();
  await page.locator('#teamDialog[open]').waitFor();
  const target = page.locator('#team-to');
  assert.equal(await target.inputValue(), '');
  assert(await target.evaluate(el => el.required && (el.disabled || !el.validity.valid)));
  await fits(page);
  await page.locator('#teamCancel').click();
  await page.locator('#teamDialog').waitFor({state:'hidden'});

  await page.locator('nav [data-page="plan"]').click();
  await current(page, 'plan');
  await exact(page, '#planSearch', '#planList button .mono', 'S78A');
  await page.locator('#planList button').click();
  await selected(page, 'plan', 'S78A');
  await page.locator('#planDetail button[data-plan-job="1"]').click();
  await selected(page, 'work', '#1');
  await page.locator('#workDetail #workCommand').click();
  await current(page, 'commandCenter');
  assert.equal(await page.locator('#commandJob').inputValue(), '1');
  assert.equal(await page.locator('#commandFacts strong').first().innerText(), titles[0]);
  await page.goBack();
  await selected(page, 'work', '#1');
  await page.goBack();
  await selected(page, 'plan', 'S78A');

  assert.equal(await page.locator('#planSearch').inputValue(), '#1');

  // Make the wrong plan current before navigating directly from the design source.
  await page.locator('#planSearch').fill('S7A');
  await page.locator('#planList button').filter({has:page.getByText('S7A', {exact:true})}).click();
  await selected(page, 'plan', 'S7A');
  await page.locator('#designTab').click();
  await page.locator('#designQuery').fill('合成需求');
  await page.locator('#designList button').filter({hasText:'roadmap/S78A'}).click();
  await selected(page, 'design', '#1');
  await page.locator('#designDetail button[data-plan-id="S78A"]').click();
  await selected(page, 'plan', 'S78A');
  await page.goBack();
  await selected(page, 'design', '#1');
  assert.equal(await page.locator('#designQuery').inputValue(), '合成需求');
}

async function main() {
  assert.equal(process.argv.length, 3, 'Pass only the test host executable');
  const exe = fs.realpathSync(process.argv[2]);
  assert(fs.statSync(exe).isFile());
  const parent = fs.realpathSync(os.tmpdir());
  const work = fs.mkdtempSync(path.join(parent, 'workflow-s78-ui-'));
  const root = path.join(work, 'source'), pilot = path.join(work, 'pilot');
  const opts = {cwd:work, windowsHide:true, stdio:'ignore'};
  let host, exited, browser, stop;
  try {
    const port = await freePort();
    const origin = 'http://127.0.0.1:' + port;
    fs.mkdirSync(root);
    execFileSync(exe, ['init', pilot, 'pilot', root, 'f'.repeat(40), String(port), exe], opts);
    const cfg = JSON.parse(fs.readFileSync(path.join(pilot, 'config.json'), 'utf8'));
    assert(cfg.mode === 'pilot' && cfg.root === root && cfg.codex === exe && cfg.port === port);
    host = spawn(exe, ['serve', pilot], opts);
    exited = once(host, 'exit');
    const headers = {'X-Workflow-Access':cfg.access, Origin:origin, 'Content-Type':'application/json'};
    async function call(api, body) {
      const res = await fetch(origin + '/api/' + api, {
        headers, method:body ? 'POST' : 'GET', body:JSON.stringify(body),
        redirect:'error', signal:AbortSignal.timeout(8000),
      });
      assert.equal(res.status, 200, 'pilot ' + api);
      return res.json();
    }
    let initial;
    for (let i = 0; i < 100 && host.exitCode === null; i++) {
      try { initial = await call('status'); break; }
      catch (error) {
        if (error.cause?.code !== 'ECONNREFUSED') throw error;
        await delay(100);
      }
    }
    assert(initial && initial.mode === 'pilot' && initial.pid === host.pid && initial.root === root);
    headers['X-Workflow-Token'] = initial.token;
    const command = (op, fields) => call('command', {request:randomUUID(), op, ...fields});
    stop = () => command('stop');
    assert.equal(initial.items.length, 0);
    assert(initial.team.portfolio.rows.some(row => row.id === 'S78A'), 'pilot missing S78A');
    const before = await seed(call, command);
    noDispatch(before, pilot);
    const faults = [];
    browser = await chromium.launch({channel:'chrome', headless:true, chromiumSandbox:true,
      args:['--disable-background-networking', '--no-proxy-server', '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1']});
    const pages = await Promise.all([1280, 360].map(width => client(browser, origin, call, width, faults)));
    await Promise.all(pages.map(navigate));
    const after = await call('status');
    noDispatch(after, pilot);
    assert.equal(after.revision, before.revision);
    assert.equal(after.team.version, before.team.version);
    assert.deepEqual(after.items, before.items);
    assert.deepEqual(after.team.portfolio, before.team.portfolio);
    assert.deepEqual(after.team.design, before.team.design);
    assert.deepEqual(faults, []);
  } finally {
    try {
      await browser?.close();
    } finally {
      try {
        if (host?.pid && host.exitCode === null && !host.signalCode) {
          try {
            if (stop) await stop();
          } finally {
            const fallback = setTimeout(() => host.kill(), 10000);
            try { assert.equal((await exited)[0], 0, 'test host shutdown'); }
            finally { clearTimeout(fallback); }
          }
        }
      } finally {
        assert(path.dirname(work) === parent && path.basename(work).startsWith('workflow-s78-ui-'));
        assert.equal(fs.realpathSync(work), work);
        fs.rmSync(work, {recursive:true, maxRetries:5, retryDelay:150});
      }
    }
  }
  console.log('S78a UI passed. 1280px and 360px, exact job search, blank link target, current links, navigation and Back, zero dispatches.');
}

main().catch(error => {
  // No request headers, responses, pairing codes or browser traces in diagnostics.
  console.error(error.name, error.message.split('\n')[0], error.stack.split('\n').find(s => s.includes('s78_ui.cjs')));
  process.exitCode = 1;
});
