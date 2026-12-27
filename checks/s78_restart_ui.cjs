'use strict';

// node checks/s78_restart_ui.cjs EXE
// Fresh supervised pilot only. The browser may pair, back up and restart once.
const assert = require('node:assert/strict');
const {execFileSync, spawn} = require('node:child_process');
const {randomUUID} = require('node:crypto');
const {once} = require('node:events');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const {setTimeout: delay} = require('node:timers/promises');
const {chromium} = require('playwright');

const title = '合成排队单', draft = '隔离重启前的待导出意见';
let step = 'init';

async function exercise(browser, origin, call, inspect) {
  const page = await browser.newPage({serviceWorkers:'block', locale:'zh-CN', acceptDownloads:true});
  page.setDefaultTimeout(15000);
  const faults = [], commands = [];
  page.on('pageerror', e => faults.push(e.name));
  await page.route('**/*', route => {
    const r = route.request(), url = new URL(r.url());
    if (url.origin === origin && !url.search) {
      if (r.method() === 'GET' && ['/', '/api/status', '/favicon.ico'].includes(url.pathname))
        return route.continue();
      if (r.method() === 'POST' && url.pathname === '/api/pair') return route.continue();
      if (r.method() === 'POST' && url.pathname === '/api/command') {
        const {op} = r.postDataJSON();
        if (['backup', 'restart'][commands.length] === op) {
          commands.push(op);
          return route.continue();
        }
      }
    }
    faults.push('unexpected request');
    return route.abort();
  });
  const ui = selector => page.locator(selector), click = selector => ui(selector).click();
  const denied = () => page.waitForResponse(r => r.url() === origin + '/api/status' && r.status() === 403);
  let previous;
  async function pair() {
    const [pending] = await Promise.all([page.waitForResponse(origin + '/api/pair'), click('#pairStart')]);
    assert.equal(pending.status(), 202);
    const code = await ui('#pairCode').textContent();
    assert(/^[a-f0-9]{20}$/.test(code) && code !== previous);
    previous = code;
    await call('approve-browser', {code});
    await ui('#connectionText').filter({hasText:'已连接'}).waitFor();
    assert(await ui('#pairing').isHidden() && await ui('#network').isHidden());
    assert(await page.evaluate(() => localStorage.length === 0 && !location.hash && !location.search));
  }
  async function action(op) {
    await click('#ops [data-op="' + op + '"]');
    const [reply] = await Promise.all([page.waitForResponse(origin + '/api/command'), click('#confirm')]);
    assert.equal(reply.status(), 200);
    assert.equal(reply.request().postDataJSON().op, op);
    await ui('#modal').waitFor({state:'hidden'});
  }
  async function exported(selector) {
    const [file] = await Promise.all([page.waitForEvent('download'), click(selector)]);
    const data = JSON.parse(fs.readFileSync(await file.path(), 'utf8'));
    assert.deepEqual(Object.keys(data).sort(), ['build', 'feedback', 'time', 'version']);
    assert.deepEqual(data.feedback.filter(f => f.note), [{topic:'运行维护', vote:'需要调整', note:draft}]);
    await file.delete();
  }

  step = 'temporary pairing';
  await page.goto(origin + '/');
  await pair();
  await click('nav [data-page="feedback"]');
  await ui('#topic').selectOption({label:'运行维护'});
  await ui('#vote').selectOption({label:'需要调整'});
  await ui('#note').fill(draft);
  await click('nav [data-page="ops"]');
  step = 'offline';
  await page.context().setOffline(true);
  await click('#refresh');
  await ui('#network').filter({hasText:'不可达'}).waitFor();
  assert(await ui('#pairing').isHidden() && await ui('#ops [data-op="restart"]').isDisabled());
  await page.context().setOffline(false);
  await click('#reconnect');
  await ui('#network').waitFor({state:'hidden'});

  step = 'backup';
  await action('backup');
  const before = await inspect();
  assert.match(before.last_backup, /^snapshot-\d+$/);
  await ui('#hostFacts').filter({hasText:before.last_backup}).waitFor();
  step = 'restart';
  await Promise.all([denied(), ui('#connectionText').filter({hasText:'重启中'}).waitFor(), action('restart')]);
  await ui('#pairStart').waitFor();
  assert.equal(await ui('#connectionText').innerText(), '访问失效');
  assert.match(await ui('#network').innerText(), /403.*重新配对/);
  assert.doesNotMatch(await ui('#resultText').innerText(), /等待|重启中/);
  assert(await ui('#ops [data-op="restart"]').isDisabled());
  const help = await ui('#pairing').innerText();
  for (const part of ['三分钟', '20 位', 'pair-local.ps1', '打开工作台.html']) assert(help.includes(part));
  const restarted = await inspect();
  assert(restarted.pid !== before.pid && restarted.token !== before.token);
  assert.deepEqual(restarted.items, before.items);
  assert.equal(restarted.history.filter(row => row.message === '请求冷重启').length, 1);
  step = 'expired tab';
  await Promise.all([denied(), click('#reconnect')]);
  await page.setViewportSize({width:360, height:800});
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1));
  await exported('#pairExport');

  step = 'pair again';
  await pair();
  assert(await ui('#ops [data-op="restart"]').isEnabled());
  assert(await ui('#hostFacts dd').getByText(String(restarted.pid), {exact:true}).count() ||
    (await ui('#hostFacts dd').allTextContents()).includes(String(restarted.pid)));
  await click('nav [data-page="work"]');
  await ui('#workList button').filter({hasText:'#1'}).filter({hasText:title}).click();
  assert.equal(await ui('#workDetail h2').first().innerText(), title);
  await click('nav [data-page="feedback"]');
  await ui('#topic').selectOption({label:'运行维护'});
  assert.equal(await ui('#note').inputValue(), draft);
  assert.equal(await ui('#vote').inputValue(), '需要调整');
  await exported('#download');
  const after = await inspect();
  assert(after.pid === restarted.pid && after.revision === restarted.revision);
  assert.deepEqual(after.items, before.items);
  assert.deepEqual(commands, ['backup', 'restart']);
  assert.deepEqual(faults, []);
}

async function main() {
  assert.equal(process.argv.length, 3);
  const exe = fs.realpathSync(process.argv[2]);
  const socket = net.createServer().listen(0, '127.0.0.1');
  await once(socket, 'listening');
  const {port} = socket.address();
  await new Promise(resolve => socket.close(resolve));
  assert(port >= 1024 && port !== 17836);
  const origin = 'http://127.0.0.1:' + port, parent = fs.realpathSync(os.tmpdir());
  const work = fs.mkdtempSync(path.join(parent, 'workflow-s78-restart-'));
  const root = path.join(work, 'source'), pilot = path.join(work, 'pilot');
  const opts = {cwd:work, windowsHide:true, stdio:'ignore'};
  let host, exited, browser;
  const headers = {Origin:origin, 'Content-Type':'application/json'};
  async function call(api, body) {
    const reply = await fetch(origin + '/api/' + api, {headers, method:body ? 'POST' : 'GET',
      body:JSON.stringify(body), redirect:'error', signal:AbortSignal.timeout(8000)});
    assert.equal(reply.status, 200);
    return reply.json();
  }
  async function inspect(count = 1) {
    for (let i = 0; i < 100 && host.exitCode === null; i++) {
      try {
        const s = await call('status'), gate = s.team.gateway.codex;
        assert(s.mode === 'pilot' && s.root === root && s.pid !== host.pid && s.token);
        assert(!s.busy && !gate.enabled && !gate.used && !gate.pending && !s.team.command_center.permits.length);
        assert(s.executor_seat.state === 'free' && !fs.readdirSync(path.join(pilot, 'runs')).length);
        assert.equal(s.items.length, count);
        if (count) assert(s.items[0].id === 1 && s.items[0].state === 'queued' && !s.items[0].attempt);
        headers['X-Workflow-Token'] = s.token;
        return s;
      } catch (error) {
        if (error.cause?.code !== 'ECONNREFUSED') throw error;
        await delay(100);
      }
    }
    throw Error('pilot unavailable');
  }
  try {
    fs.mkdirSync(root);
    execFileSync(exe, ['init', pilot, 'pilot', root, 'f'.repeat(40), String(port), exe], opts);
    const cfg = JSON.parse(fs.readFileSync(path.join(pilot, 'config.json'), 'utf8'));
    assert(cfg.mode === 'pilot' && cfg.root === root && cfg.codex === exe && cfg.port === port);
    headers['X-Workflow-Access'] = cfg.access;
    host = spawn(exe, ['start', pilot], opts);
    exited = once(host, 'exit');
    await inspect(0);
    await call('command', {op:'new', request:randomUUID(), title, detail:'仅核对原单，保持排队。'});
    await inspect();
    browser = await chromium.launch({channel:'chrome', headless:true, chromiumSandbox:true,
      args:['--disable-background-networking', '--no-proxy-server', '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1']});
    await exercise(browser, origin, call, inspect);
  } finally {
    try {
      await browser?.close();
    } finally {
      if (host?.pid && host.exitCode === null && !host.signalCode) {
        const fallback = setTimeout(() => host.kill(), 20000);
        try {
          const s = await call('status');
          assert(s.mode === 'pilot' && s.root === root && !s.busy);
          headers['X-Workflow-Token'] = s.token;
          await call('command', {op:'stop', request:randomUUID()});
          assert.equal((await exited)[0], 0);
        } finally {
          clearTimeout(fallback);
          if (host.exitCode === null && !host.signalCode) {
            host.kill();
            await exited;
          }
        }
      }
      assert(path.dirname(work) === parent && path.basename(work).startsWith('workflow-s78-restart-'));
      assert.equal(fs.realpathSync(work), work);
      fs.rmSync(work, {recursive:true, maxRetries:5, retryDelay:150});
    }
  }
  console.log('S78D UI passed. Offline, backup, restart, HTTP 403, same-tab pairing, draft exports, one queued job, zero dispatches.');
}

main().catch(error => {
  // Keep local paths, pairing codes and credentials out of diagnostics.
  console.error(step, error.name, error.stack?.match(/s78_restart_ui\.cjs:\d+:\d+/)?.[0]);
  process.exitCode = 1;
});
