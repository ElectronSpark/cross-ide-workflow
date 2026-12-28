'use strict';

// node checks/coord_drag.cjs PATH_TO_WORKFLOW_EXE [EVIDENCE_PARENT]
// Uses a freshly initialized, paused pilot and real browser mouse gestures.
const assert = require('node:assert/strict');
const { execFileSync, spawn } = require('node:child_process');
const { createHash, randomUUID } = require('node:crypto');
const { once } = require('node:events');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const { setTimeout: delay } = require('node:timers/promises');
const { chromium } = require('playwright');

const hostSource = path.join(__dirname, '../crates/workflow-host/src/bootstrap/mod.rs');
const VERSION = /^const BUILD: &str = "(\d+\.\d+\.\d+)";$/m.exec(fs.readFileSync(hostSource, 'utf8'))?.[1];
assert(VERSION, 'expected the release version from the current host source');
const TITLES = ['隔离拖放原单', '隔离相邻原单'];
const viewport = {width: 1440, height: 900};

async function freePort() {
  const listener = net.createServer().listen(0, '127.0.0.1');
  await once(listener, 'listening');
  const {port} = listener.address();
  await new Promise((resolve, reject) => listener.close(error => error ? reject(error) : resolve()));
  assert(port > 1023 && port !== 17836);
  return port;
}

async function openBoard(browser, origin, call, requests, faults, label) {
  const context = await browser.newContext({serviceWorkers:'block', acceptDownloads:false,
    locale:'zh-CN', viewport});
  let release;
  let held;
  await context.route('**/*', async route => {
    const request = route.request();
    const url = new URL(request.url());
    if (url.origin === origin && request.method() === 'GET' &&
        ['/', '/api/status', '/favicon.ico'].includes(url.pathname)) {
      if (url.pathname === '/api/status' && held) {
        await held;
        // The original browser aborts its status poll when the form is submitted.
        return route.continue().catch(() => {});
      }
      return route.continue();
    }
    if (url.origin === origin && request.method() === 'POST') {
      if (url.pathname === '/api/pair') return route.continue();
      if (url.pathname === '/api/team') {
        const {area, expected, request: id, body} = request.postDataJSON();
        if (area === 'board' && body.op === 'move' && body.id === 1 &&
            ['hold', 'todo'].includes(body.column)) {
          requests.push({label, expected, id, body});
          return route.continue();
        }
      }
    }
    faults.push(label + ' unexpected request ' + request.method() + ' ' + url.pathname);
    return route.abort();
  });
  const page = await context.newPage();
  page.setDefaultTimeout(10000);
  page.on('pageerror', error => faults.push(label + ' ' + error.name));
  await page.goto(origin + '/');
  const [response] = await Promise.all([
    page.waitForResponse(origin + '/api/pair'), page.locator('#pairStart').click(),
  ]);
  assert.equal(response.status(), 202);
  const code = await page.locator('#pairCode').textContent();
  assert(/^[a-f0-9]{20}$/.test(code));
  await call('approve-browser', {code});
  await page.locator('nav [data-page="board"]').click();
  await card(page, 'todo').waitFor();
  return {page, holdStatus() {
    assert.equal(held, undefined);
    held = new Promise(resolve => { release = resolve; });
  }, releaseStatus() {
    held = undefined;
    release?.();
    release = undefined;
  }};
}

const lane = (page, column) => page.locator(`#columns [data-column="${column}"]`);
const card = (page, column) => lane(page, column).locator('.team-card').filter({
  has: page.getByRole('button', {name:TITLES[0], exact:true})
});
const dialog = page => page.locator('#teamDialog');

async function gesture(page, from, to) {
  await page.bringToFront();
  const source = card(page, from).locator('.mono').first();
  const target = lane(page, to).getByRole('heading');
  await source.scrollIntoViewIfNeeded();
  await target.scrollIntoViewIfNeeded();
  const a = await source.boundingBox(), b = await target.boundingBox();
  assert(a && b, 'drag source and destination must both be visible');
  const x = a.x + a.width / 2, y = a.y + a.height / 2;
  const tx = b.x + b.width / 2, ty = b.y + b.height / 2;
  // Observe incoming browser events without synthesizing events or changing the drop effect.
  await page.evaluate(() => {
    const events = new Map();
    const names = ['dragstart', 'dragover', 'drop', 'dragend'];
    function capture(event) {
      const column = event.target.closest?.('[data-column]')?.dataset.column;
      if (column) events.set(`${event.type}:${column}`, {
        type:event.type, column, effect:event.dataTransfer.dropEffect, trusted:event.isTrusted
      });
    }
    for (const name of names) document.addEventListener(name, capture, {passive:true});
    window.readTrialDrag = () => {
      for (const name of names) document.removeEventListener(name, capture);
      delete window.readTrialDrag;
      return [...events.values()];
    };
  });
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x + 8, y + 8, {steps:4});
  await page.mouse.move(tx, ty, {steps:12});
  await page.mouse.move(tx + 2, ty + 2);
  await page.mouse.up();
  return page.evaluate(() => window.readTrialDrag());
}

async function draft(page, from, to) {
  await gesture(page, from, to);
  await dialog(page).waitFor();
  assert.equal(await page.locator('#teamTitle').textContent(), '移动工单 #1');
  assert.equal(await page.locator('#team-column').inputValue(), to);
}

async function submit(page, want) {
  const [response] = await Promise.all([
    page.waitForResponse(response => new URL(response.url()).pathname === '/api/team'),
    page.locator('#teamSubmit').click(),
  ]);
  const reply = await response.json();
  assert.equal(response.status(), want);
  assert.equal(reply.ok, want === 200);
  await dialog(page).waitFor({state:'hidden'});
  return want === 200 ? reply.result : reply.error;
}

async function reloadBoard(page, expectedColumn) {
  await page.reload();
  await card(page, expectedColumn).waitFor();
  assert.equal(await page.locator('nav [aria-current="page"]').getAttribute('data-page'), 'board');
}

function facts(s) {
  return {revision:s.revision, teamVersion:s.team.version, cards:s.team.board.cards,
    goals:s.team.board.goals, links:s.team.board.links, gate:s.team.gateway.codex,
    items:s.items.map(({id, group, title, detail, state, attempt, run, task}) =>
      ({id, group, title, detail, state, attempt, run, task}))};
}

async function main() {
  assert(process.argv.length === 3 || process.argv.length === 4,
    'Pass the isolated test executable and optionally an existing evidence parent directory');
  const exe = fs.realpathSync(process.argv[2]);
  assert(fs.statSync(exe).isFile());
  const temp = fs.realpathSync(os.tmpdir());
  const evidence = fs.mkdtempSync(path.join(fs.realpathSync(process.argv[3] || temp), 'workflow-91-evidence-'));
  const work = fs.mkdtempSync(path.join(temp, 'workflow-91-pilot-'));
  const root = path.join(work, 'source'), home = path.join(work, 'instance');
  const evidenceFile = path.join(evidence, 'result.json');
  const record = {requirement:9, workOrder:91, version:VERSION,
    binarySha256:createHash('sha256').update(fs.readFileSync(exe)).digest('hex'), viewport,
    outcome:'running', stages:{}, requests:[]};
  const save = () => fs.writeFileSync(evidenceFile, JSON.stringify(record, null, 2) + '\n');
  save();
  console.log('Evidence directory:', evidence);
  let host, exited, browser, first, second;
  try {
    const port = await freePort(), origin = 'http://127.0.0.1:' + port;
    const opts = {cwd:work, windowsHide:true, stdio:'ignore'};
    fs.mkdirSync(root);
    execFileSync(exe, ['init', home, 'pilot', root, 'f'.repeat(40), String(port), exe], opts);
    const config = JSON.parse(fs.readFileSync(path.join(home, 'config.json'), 'utf8'));
    assert(config.format === 1 && config.mode === 'pilot' && config.root === root && config.port === port);
    host = spawn(exe, ['serve', home], opts);
    exited = once(host, 'exit');
    const headers = {Origin:origin, 'X-Workflow-Access':config.access, 'Content-Type':'application/json'};
    async function call(api, body) {
      const response = await fetch(origin + '/api/' + api, {headers, redirect:'error',
        method:body ? 'POST' : 'GET', body:JSON.stringify(body), signal:AbortSignal.timeout(10000)});
      assert.equal(response.status, 200, 'pilot endpoint ' + api);
      return response.json();
    }
    async function inspect(count) {
      const s = await call('status');
      assert.equal(s.version, VERSION);
      assert(s.mode === 'pilot' && s.root === root && s.pid === host.pid);
      assert.equal(s.items.length, count);
      assert.deepEqual([s.busy, s.executor_seat.state, s.executor_seat.occupied], [false, 'free', 0]);
      const gate = s.team.gateway.codex;
      assert.deepEqual([gate.enabled, gate.pending, gate.used, gate.remaining], [false, null, 0, null]);
      assert.deepEqual(s.team.command_center.permits, []);
      assert(s.items.every(j => j.state === 'queued' && j.task === 0 && j.run === 0 && j.attempt === 0));
      assert.deepEqual(fs.readdirSync(path.join(home, 'runs')), []);
      return s;
    }
    for (let i = 0; i < 100 && host.exitCode === null; i++) {
      try {
        headers['X-Workflow-Token'] = (await inspect(0)).token;
        break;
      } catch (error) {
        if (error.cause?.code !== 'ECONNREFUSED') throw error;
        await delay(100);
      }
    }
    assert(/^[a-f0-9]{64}$/.test(headers['X-Workflow-Token']), 'pilot did not start');
    const command = (op, fields = {}) => call('command', {op, request:randomUUID(), ...fields});
    await command('pause');
    for (const title of TITLES) await command('new', {title, detail:title + '。仅检查可见看板拖放与原件'});
    const before = await inspect(2);
    assert.equal(before.paused, true);
    assert.deepEqual(before.team.board.cards.map(c => [c.id, c.column]), [[1, 'todo'], [2, 'todo']]);
    record.build = before.build;
    record.stages.before = facts(before);
    save();

    browser = await chromium.launch({channel:'chrome', headless:true, chromiumSandbox:true,
      args:['--disable-background-networking', '--no-proxy-server', '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1']});
    const faults = [];
    first = await openBoard(browser, origin, call, record.requests, faults, 'A');
    second = await openBoard(browser, origin, call, record.requests, faults, 'B');
    const a = first.page, b = second.page;

    record.stages.illegal = [];
    for (const column of ['active', 'review', 'acceptance']) {
      const events = await gesture(a, 'todo', column);
      const notice = await a.locator('#result').isVisible() ? await a.locator('#resultText').textContent() : null;
      record.stages.illegal.push({column, events, notice});
      save();
      assert(events.some(event => event.type === 'dragstart' && event.column === 'todo' && event.trusted),
        `Chromium did not start the drag to ${column}`);
      assert(events.some(event => event.type === 'dragover' && event.column === column &&
        event.effect === 'none' && event.trusted), `Chromium did not reach the forbidden column ${column}`);
      assert.equal(await dialog(a).isVisible(), false);
      await card(a, 'todo').waitFor();
      await a.screenshot({path:path.join(evidence, `illegal-${column}.png`)});
      if (notice) await a.locator('#dismiss').click();
    }
    await draft(a, 'todo', 'hold');
    await a.locator('#teamCancel').click();
    await dialog(a).waitFor({state:'hidden'});
    assert.deepEqual(record.requests, []);
    assert.deepEqual(facts(await inspect(2)), facts(before));
    record.stages.illegalAndCancel = 'Three forbidden columns and a cancelled legal move retained the original';
    save();

    await draft(a, 'todo', 'hold');
    await draft(b, 'todo', 'hold');
    second.holdStatus();
    assert.equal(await a.locator('#boardSummary').textContent(), await b.locator('#boardSummary').textContent());
    await b.screenshot({path:path.join(evidence, 'same-version-draft-B.png')});
    const win = await submit(a, 200);
    assert.deepEqual([win.op, win.from, win.column, win.version],
      ['move', 'todo', 'hold', before.team.board.cards[0].version + 1]);
    const refused = await submit(b, 409);
    assert.match(refused, /版本冲突/);
    assert.equal(record.requests.length, 2);
    const [winner, loser] = record.requests;
    assert.deepEqual([winner.label, loser.label], ['A', 'B']);
    assert.notEqual(winner.id, loser.id);
    assert.equal(winner.expected, before.team.version);
    assert.equal(loser.expected, winner.expected);
    assert.deepEqual(loser.body, winner.body);
    await b.screenshot({path:path.join(evidence, 'stale-conflict-B.png')});
    second.releaseStatus();
    const won = await inspect(2);
    assert.equal(won.team.board.cards[0].column, 'hold');
    assert.deepEqual(won.team.board.cards[0].moves, [win]);
    assert.deepEqual(won.team.board.cards[1], before.team.board.cards[1]);
    assert.deepEqual(facts(won).items, facts(before).items);
    record.stages.conflict = {winner:200, staleLoser:409, rejection:refused, status:facts(won)};
    save();

    await reloadBoard(a, 'hold');
    await reloadBoard(b, 'hold');
    await b.screenshot({path:path.join(evidence, 'reload-B-original.png')});
    await draft(b, 'hold', 'todo');
    const restoration = await submit(b, 200);
    assert.deepEqual([restoration.op, restoration.from, restoration.column, restoration.version],
      ['move', 'hold', 'todo', win.version + 1]);
    const after = await inspect(2);
    assert.equal(after.paused, true);
    assert.equal(after.team.board.cards[0].column, 'todo');
    assert.deepEqual(after.team.board.cards[0].moves, [win, restoration]);
    assert.deepEqual(after.team.board.cards[1], before.team.board.cards[1]);
    assert.deepEqual(facts(after).items, facts(before).items);
    assert.deepEqual(after.team.board.goals, before.team.board.goals);
    assert.deepEqual(after.team.board.links, before.team.board.links);
    assert.deepEqual(after.team.gateway.codex, before.team.gateway.codex);
    assert.equal(record.requests.length, 3);
    await reloadBoard(a, 'todo');
    await a.screenshot({path:path.join(evidence, 'restored-A-original.png')});
    assert.deepEqual(faults, []);
    record.stages.restored = facts(after);
    record.outcome = 'passed';
  } catch (error) {
    record.outcome = 'failed';
    record.failure = error.message.split('\n')[0];
    if (first) await first.page.screenshot({path:path.join(evidence, 'failure-A.png'),timeout:3000}).catch(() => {});
    if (second) await second.page.screenshot({path:path.join(evidence, 'failure-B.png'),timeout:3000}).catch(() => {});
    throw error;
  } finally {
    save();
    second?.releaseStatus();
    try {
      await browser?.close();
    } finally {
      if (host?.pid && host.exitCode === null && !host.signalCode) {
        host.kill();
        await exited;
      }
      assert(path.dirname(work) === temp && path.basename(work).startsWith('workflow-91-pilot-'));
      assert.equal(fs.realpathSync(work), work);
      fs.rmSync(work, {recursive:true, maxRetries:5, retryDelay:150});
    }
  }
  console.log('S4A-BOARD #91: illegal drops and cancel, one same-version winner, stale 409, both reloads, and restored original. Zero dispatches.');
}

main().catch(error => {
  console.error(error.name, error.message.split('\n')[0], error.stack?.split('\n').find(s => s.includes('coord_drag.cjs')));
  process.exitCode = 1;
});
