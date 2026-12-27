'use strict';

// node checks/s76_ui.cjs PATH_TO_TEST_WORKFLOW_EXE
// The only fixture is a fresh pilot. Neither client may post a dispatch grant.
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

function noDispatch(state, pilot) {
  const gate = state.team.gateway.codex;
  assert.equal(gate.enabled, false);
  assert.equal(gate.pending, null);
  assert.equal(gate.used, 0);
  assert.equal(gate.remaining, null);
  assert.equal(state.executor_seat.state, 'free');
  assert.equal(state.executor_seat.occupied, 0);
  assert.equal(state.busy, false);
  assert.deepEqual(state.items.map(j => [j.group, j.state, j.run, j.attempt]),
    [[1, 'queued', 0, 0], [2, 'queued', 0, 0]]);
  assert.equal(fs.readdirSync(path.join(pilot, 'runs')).length, 0);
}

async function fits(page) {
  const overflow = await page.evaluate(() => {
    const elements = document.querySelectorAll(
      'html, #commandCenter, #approvalActive, [data-request], #teamDialog[open], #teamFields, [data-ballot], #noticePanel, [data-notice]');
    return [...elements].filter(e => e.clientWidth && e.scrollWidth > e.clientWidth + 1)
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
      if (r.method() === 'POST' && url.pathname === '/api/team') {
        const { area, body } = r.postDataJSON();
        if (area === 'command_center' && body.op === 'read' && Array.isArray(body.ids) &&
            body.ids.length && body.ids.every(id => Number.isSafeInteger(id) && id > 0))
          return route.continue();
        if (area === 'command_center' && body.op === 'ballot' &&
            body.answers.every(a => ['reject', 'defer', 'explain'].includes(a.choice))) {
          if (context.waitForDesktop) await context.waitForDesktop;
          return route.continue();
        }
      }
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
  await page.locator('#commandTab').click();
  await page.locator('#approvalActive [data-request]').nth(1).waitFor({state:'attached'});
  for (const summary of await page.locator('#approvalBundles details:not([open]) > summary').all())
    await summary.click();
  await fits(page);
  await page.locator('#approvalBallot').click();
  await page.locator('#teamDialog[open] [data-ballot]').nth(1).waitFor();
  assert.equal(await page.locator('[data-ballot]').count(), 2);
  return page;
}

async function select(page, id, choice, reason) {
  await page.locator('#ballot-select-' + id).check();
  await page.locator('#team-choice-' + id).selectOption(choice);
  await page.locator('#team-reason-' + id).fill(reason);
  assert(await page.locator('#team-limit-' + id).isDisabled());
  assert(await page.locator('#team-minutes-' + id).isDisabled());
}

async function noticeState(page, model) {
  await page.locator('#noticePanel').waitFor();
  await page.waitForFunction(n => document.getElementById('noticeUnread')?.textContent.trim() === String(n),
    model.unread);
  const rows = await page.locator('#noticePanel [data-notice]').evaluateAll(nodes =>
    nodes.map(e => [Number(e.dataset.notice), e.dataset.read]));
  const byId = (a, b) => a[0] - b[0];
  assert.deepEqual(rows.sort(byId), model.notices.map(n => [n.id, String(n.read)]).sort(byId));
  assert.equal(await page.locator('#noticeRead').isVisible(), model.unread > 0);
}

async function acknowledge(page, endpoint, notices) {
  await page.locator('#noticeRead').click();
  const [reply] = await Promise.all([
    page.waitForResponse(endpoint), page.locator('#teamSubmit').click(),
  ]);
  assert.equal(reply.status(), 200);
  const {body} = reply.request().postDataJSON();
  assert.equal(body.op, 'read');
  assert.deepEqual(body.ids.sort((a, b) => a - b), notices.map(n => n.id).sort((a, b) => a - b));
  assert.equal((await reply.json()).result.marked, notices.length);
  await page.locator('#teamDialog').waitFor({state:'hidden'});
}

async function offlineNotices(desktop, phone, endpoint, call, first) {
  const model = async () => (await call('status')).team.command_center;
  const initial = await model();
  assert.equal(initial.notices.filter(n => n.kind === 'request').length, 2);
  assert.equal(initial.notices.filter(n => n.kind === 'answer').length, 2);
  assert.equal(initial.unread, initial.notices.length);
  await noticeState(desktop, initial);
  await noticeState(phone, initial);

  await phone.context().setOffline(true);
  await phone.locator('#refresh').click();
  await phone.locator('#network').waitFor();
  await acknowledge(desktop, endpoint, initial.notices);
  const cleared = await model();
  assert.equal(cleared.unread, 0);
  assert(cleared.notices.every(n => n.read));
  await noticeState(desktop, cleared);

  // Only an explanation is added while the narrow client has no connection.
  await desktop.locator('#approvalBallot').click();
  await select(desktop, first, 'explain', '断线期间补充依据，原裁定保持不变');
  const [reply] = await Promise.all([
    desktop.waitForResponse(endpoint), desktop.locator('#teamSubmit').click(),
  ]);
  assert.equal(reply.status(), 200);
  await desktop.locator('#teamDialog').waitFor({state:'hidden'});
  const updated = await model();
  const fresh = updated.notices.filter(n => !n.read);
  assert.equal(updated.unread, 1);
  assert.equal(updated.notices.length, initial.notices.length + 1);
  assert.equal(fresh.length, 1);
  assert.equal(fresh[0].kind, 'answer');
  assert.equal(fresh[0].source, updated.answers.at(-1).id);
  assert(!initial.notices.some(n => n.id === fresh[0].id));
  await noticeState(desktop, updated);
  assert.equal(await phone.locator('#noticeUnread').textContent(), String(initial.unread));
  assert.equal(await phone.locator('[data-notice="' + fresh[0].id + '"]').count(), 0);

  await phone.context().setOffline(false);
  await phone.locator('#refresh').click();
  await phone.locator('#network').waitFor({state:'hidden'});
  await noticeState(phone, updated);
  assert.match(await phone.locator('[data-notice="' + fresh[0].id + '"]').innerText(), /补充说明/);
  assert.equal((await model()).unread, 1);
  await fits(phone);
  await acknowledge(phone, endpoint, fresh);
  const settled = await model();
  assert.equal(settled.unread, 0);
  assert.equal(settled.notices.length, updated.notices.length);
  assert(settled.notices.every(n => n.read));
  await noticeState(phone, settled);
  await noticeState(desktop, settled);
  await phone.locator('#noticeHistory summary').click();
  assert.equal(await phone.locator('#noticeHistory [data-read="true"]:visible').count(), settled.notices.length);
  await fits(phone);
}

async function exercise(browser, origin, post, ids) {
  const faults = [];
  const desktop = await client(browser, origin, post, 1280, faults);
  const phone = await client(browser, origin, post, 360, faults);
  const [first, second] = ids;
  await select(desktop, first, 'reject', '本轮不执行甲项');
  await select(desktop, second, 'defer', '乙项待补齐依据');
  await select(phone, first, 'explain', '保留旧表填写内容');
  await fits(phone);

  // Hold the older submission at the browser boundary. Both replies come from Rust.
  const endpoint = origin + '/api/team';
  let release;
  const hold = new Promise(resolve => { release = resolve; });
  phone.context().waitForDesktop = hold;
  const [old] = await Promise.all([phone.waitForRequest(endpoint), phone.locator('#teamSubmit').click()]);
  try {
    const [reply] = await Promise.all([desktop.waitForResponse(endpoint), desktop.locator('#teamSubmit').click()]);
    assert.equal(reply.request().postDataJSON().expected, old.postDataJSON().expected);
    assert.equal(reply.status(), 200);
    const {result} = await reply.json();
    assert.equal(result.activated, false);
    assert.equal(result.answers.length, 2);

  } finally {
    release();
  }
  const conflict = await old.response();
  await desktop.locator('#teamDialog').waitFor({state:'hidden'});
  await desktop.locator('#approvalActive [data-answer]').nth(1).waitFor({state:'attached'});
  assert.equal(conflict.status(), 409);
  await phone.locator('#teamError').filter({hasText:'版本已变'}).waitFor();
  assert.equal(await phone.locator('#team-reason-' + first).inputValue(), '保留旧表填写内容');
  await phone.waitForFunction(() => document.getElementById('teamSubmit').disabled);
  await fits(phone);
  await phone.locator('#teamCancel').click();
  await phone.locator('#approvalActive [data-answer]').nth(1).waitFor({state:'attached'});
  for (const summary of await phone.locator('#approvalBundles details:not([open]) > summary').all()) await summary.click();
  assert.match(await phone.locator('#approvalActive').innerText(), /本轮不执行甲项/);
  assert.match(await phone.locator('#approvalActive').innerText(), /乙项待补齐依据/);
  await fits(phone);
  await offlineNotices(desktop, phone, endpoint, post, first);
  assert.deepEqual(faults, []);
}

async function main() {
  assert.equal(process.argv.length, 3, 'Pass only the test host executable');
  const exe = fs.realpathSync(process.argv[2]);
  assert(fs.statSync(exe).isFile());
  const parent = fs.realpathSync(os.tmpdir());
  const work = fs.mkdtempSync(path.join(parent, 'workflow-s76-ui-'));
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
    for (const title of ['合成甲项', '合成乙项'])
      await command('new', {title, detail:'隔离问卷验收，保持排队，不核准派发。'});
    const before = await call('status');
    noDispatch(before, pilot);
    const rows = before.team.command_center.requests.filter(r => r.active);
    assert.deepEqual(rows.map(r => r.group), [1, 2]);
    browser = await chromium.launch({channel:'chrome', headless:true, chromiumSandbox:true,
      args:['--disable-background-networking', '--no-proxy-server', '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1']});
    await exercise(browser, origin, call, rows.map(r => r.id));
    const after = await call('status');
    noDispatch(after, pilot);
    assert.deepEqual(after.team.command_center.answers.map(a => [a.request, a.choice]),
      [[rows[0].id, 'reject'], [rows[1].id, 'defer'], [rows[0].id, 'explain']]);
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
        assert(path.dirname(work) === parent && path.basename(work).startsWith('workflow-s76-ui-'));
        assert.equal(fs.realpathSync(work), work);
        fs.rmSync(work, {recursive:true, maxRetries:5, retryDelay:150});
      }
    }
  }
  console.log('S76 UI passed. Mixed answers, stale HTTP 409, offline catch-up, shared read state, 360px, zero dispatches.');
}

main().catch(error => {
  // No request headers, responses, pairing codes or browser traces in diagnostics.
  console.error(error.name, error.message.split('\n')[0], error.stack.split('\n').find(s => s.includes('s76_ui.cjs')));
  process.exitCode = 1;
});
