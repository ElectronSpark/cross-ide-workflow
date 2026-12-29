'use strict';

// node checks/s78_forms_ui.cjs PATH_TO_TEST_WORKFLOW_EXE
// The import requires selfhost mode. Both its empty source and its ledger are new.
const assert = require('node:assert/strict');
const { spawn, execFileSync } = require('node:child_process');
const { createHash, randomUUID } = require('node:crypto');
const { once } = require('node:events');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const { setTimeout: delay } = require('node:timers/promises');
const { chromium } = require('playwright');

async function freePort() {
  const socket = net.createServer().listen(0, '127.0.0.1');
  await once(socket, 'listening');
  const port = socket.address().port;
  await new Promise(resolve => socket.close(resolve));
  assert(port >= 1024 && port !== 17836);
  return port;
}

async function client(browser, origin, call, faults) {
  const page = await browser.newPage({serviceWorkers:'block', acceptDownloads:false, locale:'zh-CN'});
  page.setDefaultTimeout(10000);
  page.on('pageerror', error => faults.push(error.name));
  await page.route('**/*', route => {
    const r = route.request(), url = new URL(r.url());
    if (url.origin === origin) {
      if (r.method() === 'GET' && ['/', '/api/status', '/favicon.ico'].includes(url.pathname))
        return route.continue();
      if (r.method() === 'POST') {
        if (url.pathname === '/api/pair') return route.continue();
        const data = r.postDataJSON();
        if (url.pathname === '/api/command' && ['import','new','pause'].includes(data.op))
          return route.continue();
        if (url.pathname === '/api/team' && data.area === 'command_center' &&
            ['task','ask'].includes(data.body.op)) return route.continue();
      }
    }
    faults.push('unexpected request');
    return route.abort();
  });
  await page.goto(origin + '/');
  const [pending] = await Promise.all([
    page.waitForResponse(origin + '/api/pair'), page.locator('#pairStart').click(),
  ]);
  assert.equal(pending.status(), 202);
  const code = await page.locator('#pairCode').textContent();
  assert(/^[a-f0-9]{20}$/.test(code));
  await call('approve-browser', {code});
  await page.locator('#commandTab').waitFor();
  return page;
}

async function submit(page, op, status = 200) {
  const team = ['task','ask'].includes(op);
  const [reply] = await Promise.all([
    page.waitForResponse(team ? '**/api/team' : '**/api/command'),
    page.locator(team ? '#teamSubmit' : '#confirm').click(),
  ]);
  const data = reply.request().postDataJSON();
  assert.equal((team ? data.body : data).op, op);
  assert.equal(reply.status(), status);
  if (status === 200)
    await page.locator(team ? '#teamDialog' : '#modal').waitFor({state:'hidden'});
  return data;
}

async function snapshot(page, inspect) {
  const before = await inspect(0);
  assert.equal(before.backlog.length, 0);
  const extra = before.team.portfolio.rows.map(r => r.id);
  assert(extra.includes('S78D'));
  await page.locator('nav [data-page="plan"]').click();
  const button = page.locator('#import');
  assert.match(await button.innerText(), /内置快照/);
  await button.click();
  const preview = await page.locator('#description').innerText();
  for (const part of [before.version, 'bootstrap.json', '新增 40 项', '已存在 0 项', '增量 ' + extra.length + ' 项'])
    assert(preview.includes(part), 'missing snapshot detail ' + part);
  await page.locator('#cancel').click();
  const cancelled = await inspect(0);
  assert.equal(cancelled.revision, before.revision);
  assert.equal(cancelled.team.version, before.team.version);
  assert.deepEqual(cancelled.backlog, []);
  await button.click();
  await submit(page, 'import');
  await button.waitFor({state:'hidden'});
  const after = await inspect(0);
  assert.equal(after.backlog.length, 40);
  assert.deepEqual(after.team.command_center.requests, []);
  const rows = after.team.portfolio.rows.map(r => r.id);
  assert.deepEqual(rows, [...after.backlog.map(r => r.id), ...extra]);
  assert.equal(new Set(rows).size, rows.length);
  const overview = await page.locator('#planOverview').innerText();
  assert(overview.includes('历史快照 40 项') && overview.includes('增量 ' + extra.length + ' 项'));
  assert(overview.includes('bootstrap.json') && overview.includes(before.version));
  await page.locator('nav [data-page="work"]').click();
}

async function create(page, inspect, first, parts) {
  const unique = [...new Set(parts)];
  const prefix = '隔离核对 ' + first;
  await page.locator('#work [data-op="new"]').click();
  await page.locator('#title').fill(prefix);
  await page.locator('#detail').fill(prefix + '\n- ' + parts.join('\n- '));
  const count = await page.locator('#detailCount').innerText();
  assert(count.includes('预计 ' + unique.length + ' 项') && count.includes('合并'));
  await inspect(first - 1);
  await page.locator('#registrationOnly').waitFor();
  assert.equal(await page.locator('#routineMode').inputValue(), '');
  assert.equal('routine' in await submit(page, 'new'), false);
  const total = first - 1 + unique.length;
  await page.locator('#workList button').nth(total - 1).waitFor();
  const state = await inspect(total);
  assert.deepEqual(state.items.slice(first - 1).map(j => [j.id, j.group, j.detail]),
    unique.map((part, i) => [first + i, first, prefix + '\n' + part]));
}

async function draft(page, text) {
  await page.locator('#commandTask').click();
  assert.equal(await page.locator('#team-job').inputValue(), '1');
  await page.locator('#team-title').fill('关联核查');
  await page.locator('#team-text').fill(text);
}

async function transfer(page, inspect) {
  await page.locator('#commandTab').click();
  await page.locator('#commandQuery').fill('#1');
  await draft(page, '合成的独立核查项');
  await submit(page, 'task');
  await page.locator('#commandTurns [data-command-turn]').waitFor();
  const first = await inspect(3);
  assert.deepEqual(first.team.command_center.turns.map(t => [t.job, t.linked]), [[1, 3]]);
  await draft(page, '合成的独立核查项');
  await submit(page, 'task', 409);
  const link = page.locator('#teamError #commandDuplicate');
  assert.match(await link.innerText(), /#3\b/);
  await link.click();
  await page.locator('#workSearch').waitFor();
  assert.equal(await page.locator('#workSearch').inputValue(), '#3');
  assert.equal(await page.locator('#workDetail h2').first().innerText(), '关联核查');
  const repeat = await inspect(3);
  assert.deepEqual(repeat.team.command_center.turns, first.team.command_center.turns);
}

async function routine(page, inspect) {
  const mode = page.locator('#routineMode'), consent = page.locator('#routineConsent');
  const detail = page.locator('#detail'), terms = page.locator('#routineTerms');
  const open = async () => {
    await page.locator('#work [data-op="new"]').click();
    assert.equal(await mode.inputValue(), '');
    assert(await consent.isDisabled() && !await consent.isChecked());
    await page.locator('#title').fill('单目标候选');
    await detail.fill('只交付文本说明');
  };
  await open();
  await mode.selectOption('simple');
  assert.match(await terms.innerText(), /DeepSeek V4 Pro.*付费.*Codex Sol/);
  assert(await consent.evaluate(el => el.required));
  await page.locator('#confirm').click();
  assert(await page.locator('#modal').isVisible());
  await consent.check();
  await mode.selectOption('complex');
  assert(!await consent.isChecked());
  assert.match(await terms.innerText(), /Codex Astra.*不申请 DeepSeek/);
  await consent.check();
  await detail.fill('仅一项\n- 子项');
  assert(!await consent.isChecked());
  assert.match(await detail.evaluate(el => el.validationMessage), /单目标/);
  await consent.check();
  await page.locator('#confirm').click();
  assert(await page.locator('#modal').isVisible());
  await inspect(8);
  await detail.fill('仅一项');
  await consent.check();
  await page.locator('#title').fill('更新标题');
  assert(!await consent.isChecked());
  await consent.check();
  await page.locator('#cancel').click();
  for (const [i, level] of ['simple','complex',''].entries()) {
    await open();
    await mode.selectOption(level || 'simple');
    await consent.check();
    if (!level) {
      await mode.selectOption('');
      assert(await consent.isDisabled() && !await consent.isChecked());
      await page.locator('#registrationOnly').waitFor();
    }
    const body = await submit(page, 'new');
    assert.equal(body.routine, level || undefined);
    const s = await inspect(9+i);
    const j = s.items.at(-1);
    assert.equal(j.origin, level ? 'KM-R1/'+level+'/'+j.id : 'Web · 目标 '+j.id);
    assert.deepEqual(s.team.command_center.answers, []);
  }
}

async function pause(page, other, inspect) {
  await page.locator('#commandTab').click();
  await page.locator('#commandQuery').fill('#1');
  await draft(page, '停派前的未提交草稿');
  await other.locator('nav [data-page="work"]').click();
  await other.locator('#togglePause').click();
  await submit(other, 'pause');
  await page.locator('#commandHold').filter({hasText:'暂停'}).waitFor();
  assert(await page.locator('#teamSubmit').isDisabled());
  assert.equal(await page.locator('#team-text').inputValue(), '停派前的未提交草稿');
  assert.equal(await page.locator('#team-title').inputValue(), '关联核查');
  await page.locator('#teamCancel').click();
  for (const id of ['commandAnalyze','commandTask']) assert(await page.locator('#' + id).isDisabled());
  await page.locator('#commandAsk').click();
  await page.locator('#team-text').fill('现在进展如何？');
  await submit(page, 'ask');
  await page.locator('#commandTurns [data-command-turn]').nth(1).waitFor();
  const after = await inspect(11);
  assert.equal(after.paused, true);
  assert.deepEqual(after.team.command_center.turns.map(t => [t.kind,t.job,t.linked]),
    [['task',1,3],['ask',1,null]]);
}

async function main() {
  assert.equal(process.argv.length, 3, 'Pass only the test host executable');
  const exe = fs.realpathSync(process.argv[2]);
  assert(fs.statSync(exe).isFile());
  const parent = fs.realpathSync(os.tmpdir());
  const work = fs.mkdtempSync(path.join(parent, 'workflow-s78-forms-'));
  const root = path.join(work, 'source'), home = path.join(work, 'instance');
  const opts = {cwd:work, windowsHide:true, stdio:'ignore'};
  let host, exited, browser, stop;
  try {
    const port = await freePort(), origin = 'http://127.0.0.1:' + port;
    fs.mkdirSync(root);
    execFileSync(exe, ['init', home, 'selfhost', root, 'f'.repeat(40), String(port), exe], opts);
    const cfg = JSON.parse(fs.readFileSync(path.join(home, 'config.json'), 'utf8'));
    assert(cfg.mode === 'selfhost' && cfg.root === root && cfg.codex === exe && cfg.port === port);
    assert.equal(cfg.codex_digest, createHash('sha256').update(fs.readFileSync(exe)).digest('hex'));
    host = spawn(exe, ['serve', home], opts);
    exited = once(host, 'exit');
    const headers = {'X-Workflow-Access':cfg.access, Origin:origin, 'Content-Type':'application/json'};
    async function call(api, body) {
      const res = await fetch(origin + '/api/' + api, {
        headers, method:body ? 'POST' : 'GET', body:JSON.stringify(body),
        redirect:'error', signal:AbortSignal.timeout(8000),
      });
      assert.equal(res.status, 200, 'test host ' + api);
      return res.json();
    }
    async function inspect(count) {
      const s = await call('status');
      assert(s.mode === 'selfhost' && s.pid === host.pid && s.root === root);
      const gate = s.team.gateway.codex;
      assert.deepEqual([gate.enabled, gate.pending, gate.used, gate.remaining], [false, null, 0, null]);
      assert.deepEqual([s.executor_seat.state, s.executor_seat.occupied, s.busy], ['free', 0, false]);
      assert.deepEqual(s.team.command_center.permits, []);
      assert.equal(s.items.length, count);
      assert(s.items.every(j => j.state === 'queued' && j.run === 0 && j.attempt === 0));
      assert.deepEqual(fs.readdirSync(path.join(home, 'runs')), []);
      assert.deepEqual(fs.readdirSync(root), []);
      return s;
    }
    for (let i = 0; i < 100 && host.exitCode === null; i++) {
      try {
        headers['X-Workflow-Token'] = (await inspect(0)).token;
        stop = () => call('command', {request:randomUUID(), op:'stop'});
        break;
      } catch (error) {
        if (error.cause?.code !== 'ECONNREFUSED') throw error;
        await delay(100);
      }
    }
    assert(stop, 'test host not ready');
    browser = await chromium.launch({channel:'chrome', headless:true, chromiumSandbox:true,
      args:['--disable-background-networking', '--no-proxy-server', '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1']});
    const faults = [];
    const page = await client(browser, origin, call, faults);
    await snapshot(page, inspect);
    await create(page, inspect, 1, ['A','A','B']);
    await transfer(page, inspect);
    await create(page, inspect, 4, ['A','A','B','C','D','E']);
    await routine(page, inspect);
    await pause(page, await client(browser, origin, call, faults), inspect);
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
        assert(path.dirname(work) === parent && path.basename(work).startsWith('workflow-s78-forms-'));
        assert.equal(fs.realpathSync(work), work);
        fs.rmSync(work, {recursive:true, maxRetries:5, retryDelay:150});
      }
    }
  }
  console.log('S78d forms passed. Snapshot, 11 jobs, explicit routine consent, duplicate #3, paused draft and query, zero dispatches.');
}

main().catch(error => {
  console.error(error.name, error.message.split('\n')[0], error.stack.split('\n').find(s => s.includes('s78_forms_ui.cjs')));
  process.exitCode = 1;
});
