'use strict';

// node checks/s78_roles_ui.cjs PATH_TO_TEST_WORKFLOW_EXE
// The HTTP fixture only manages the fresh pilot's roster. Both forms run in Chrome.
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

async function exercise(browser, origin, call, inspect) {
  async function role(id, groups, active = true) {
    await call('team', {area:'inbox', expected:(await inspect()).version, request:randomUUID(),
      body:{op:'inbox_role', role:id, groups, active}});
  }
  await role(2, ['甲组', '甲组，乙组']);
  await role(3, ['甲组', '乙组']);
  await role(4, ['乙组']);
  for (const id of [5, 6]) await role(id, ['复核']);
  await role(7, ['甲组', '空组'], false);

  const page = await browser.newPage({serviceWorkers:'block', acceptDownloads:false, locale:'zh-CN'});
  page.setDefaultTimeout(10000);
  const faults = [], posts = [];
  page.on('pageerror', error => faults.push(error.name));
  await page.route('**/*', route => {
    const r = route.request(), url = new URL(r.url());
    if (url.origin === origin) {
      if (r.method() === 'GET' && ['/', '/api/status', '/favicon.ico'].includes(url.pathname))
        return route.continue();
      if (r.method() === 'POST' && url.pathname === '/api/pair') return route.continue();
      if (r.method() === 'POST' && url.pathname === '/api/team') {
        const {area, body} = r.postDataJSON();
        if ((area === 'inbox' && body.op === 'inbox_send' && body.mode === 'each') ||
            (area === 'decisions' && body.op === 'decision_open' && body.depth === 0)) {
          posts.push(body.op);
          return route.continue();
        }
      }
    }
    faults.push('unexpected request');
    return route.abort();
  });
  const at = selector => page.locator(selector), field = name => at('#team-' + name);
  const preview = at('#rosterPreview'), submit = at('#teamSubmit'), search = at('#rosterSearch');
  const option = value => at('#rosterOptions button[data-pick-' +
    (typeof value === 'number' ? 'role' : 'group') + '="' + value + '"]');
  async function pick(name, ...values) {
    await at('#rosterField').selectOption(name);
    for (const value of values) await option(value).click();
  }
  async function invalid(name, value, reason) {
    const input = field(name), previous = await input.inputValue();
    assert(await submit.isEnabled());
    await input.fill(value);
    assert.match(await preview.innerText(), reason);
    assert(await submit.isDisabled());
    await input.fill(previous);
    assert(await submit.isEnabled());
  }
  async function save(target) {
    const [reply] = await Promise.all([page.waitForResponse(origin + '/api/team'), submit.click()]);
    assert.equal(reply.status(), 200);
    await at('#plan-target-' + target + '-1').waitFor();
    return inspect();
  }
  await page.goto(origin + '/');
  const [pending] = await Promise.all([page.waitForResponse(origin + '/api/pair'), at('#pairStart').click()]);
  assert.equal(pending.status(), 202);
  const code = await at('#pairCode').textContent();
  assert(/^[a-f0-9]{20}$/.test(code));
  await call('approve-browser', {code});
  await at('nav [data-page="decisions"]').click();
  await at('#openDecision').click();
  await at('#rosterOpen').click();
  await at('#roleList').waitFor();
  await at('#rosterOpen').waitFor({state:'detached'});

  await at('#roleList h3').filter({hasText:/^岗位 #2$/}).locator('../..').getByText('调整岗位').click();
  assert.match(await at('#teamIntro').innerText(), /原组名保持不变/);
  assert.equal(await field('groups').count(), 0);
  await at('#teamCancel').click();
  await at('#sendMessage').click();
  await field('summary').fill('重叠名单');
  await field('mode').selectOption('each');
  await at('#rosterField').selectOption('roles');
  assert(await option(7).isDisabled());
  await search.fill('3');
  assert.equal(await option(2).isVisible(), false);
  await option(3).click();
  await search.fill('');
  await pick('roles', 3);
  assert.equal(await field('roles').inputValue(), '');
  await pick('roles', 3);
  await at('#rosterField').selectOption('groups');
  assert(await option('空组').isDisabled());
  assert(await option('甲组，乙组').isDisabled());
  await invalid('groups', '甲组，乙组', /组名含分隔符/);
  await search.fill('甲');
  assert.equal(await option('乙组').isVisible(), false);
  await option('甲组').click();
  await search.fill('');
  await pick('groups', '乙组');
  assert.match(await preview.innerText(), /实际收件 3 人.*#2、#3、#4/);
  await invalid('roles', '3,7', /停用 #7/);
  await invalid('groups', '甲组,空组', /缺少有效成员的组 空组/);
  assert.deepEqual(posts, []);
  const sent = await save('inbox');
  assert.deepEqual(sent.inbox.messages.map(m => [m.roles, m.groups, m.required,
    m.recipients.filter(r => r.eligible).map(r => r.role)]), [[[3], ['乙组', '甲组'], 3, [2,3,4]]]);

  async function decision(operator) {
    await at('#openDecision').click();
    await field('question').fill('核对候选');
    await field('candidate').fill('隔离样稿');
    await field('options').fill('甲,乙');
    await pick('voters', 2, 3);
    await pick('required', 2);
    await pick('blind', 4);
    await pick('operator', 4);
    assert.match(await preview.innerText(), /岗位冲突 #4/);
    assert(await submit.isDisabled());
    await pick('operator', operator);
    assert.equal(await field('operator').inputValue(), String(operator));
    assert(await submit.isEnabled());
  }
  await page.setViewportSize({width:360, height:800});
  await at('nav [data-page="decisions"]').click();
  await decision(6);
  assert(await at('#teamDialog').evaluate(e => e.scrollWidth <= e.clientWidth + 1));
  await invalid('voters', '1,2,3', /岗位冲突 #1，主控/);
  await invalid('required', '5', /必需咨询岗位须在咨询名单内/);
  await invalid('threshold', '3', /支持门槛超过咨询人数/);
  await invalid('blind', '', /缺少咨询或两位独立复核岗位/);
  await invalid('blind', '2', /岗位冲突 #2/);
  await invalid('operator', '3', /岗位冲突 #3/);
  await invalid('operator', '7', /停用 #7/);
  await invalid('operator', '999', /岗位未登记或停用 #999/);

  // Another controller withdraws the selected seat before the normal status refresh.
  await pick('voters', 5);
  assert(await submit.isEnabled());
  await role(6, ['复核'], false);
  await preview.filter({hasText:'名册已变'}).waitFor();
  assert.match(await preview.innerText(), /缺少足额启用岗位.*停用 #6/);
  assert(await submit.isDisabled());
  assert.equal(await field('operator').inputValue(), '6');
  assert.deepEqual((await inspect()).decisions.decisions, []);
  assert.deepEqual(posts, ['inbox_send']);
  await at('#teamCancel').click();
  await at('#rosterOpen').waitFor({state:'detached'});
  await decision(5);
  const opened = await save('decisions');
  assert.deepEqual(opened.decisions.decisions.map(d => [d.voters,d.required,d.blind,d.operator,d.gate,
    d.votes,d.reviews,d.accepted]), [[[2,3],[2],4,5,'pending',{},{},null]]);
  assert.deepEqual(posts, ['inbox_send', 'decision_open']);
  assert.deepEqual(faults, []);
}

async function main() {
  assert.equal(process.argv.length, 3, 'Pass only the test host executable');
  const exe = fs.realpathSync(process.argv[2]), parent = fs.realpathSync(os.tmpdir());
  const work = fs.mkdtempSync(path.join(parent, 'workflow-s78-roles-'));
  const root = path.join(work, 'source'), home = path.join(work, 'pilot');
  const opts = {cwd:work, windowsHide:true, stdio:'ignore'};
  let host, exited, stop, browser;
  try {
    const server = net.createServer().listen(0, '127.0.0.1');
    await once(server, 'listening');
    const port = server.address().port, origin = 'http://127.0.0.1:' + port;
    await new Promise(resolve => server.close(resolve));
    assert(port >= 1024 && port !== 17836);
    fs.mkdirSync(root);
    execFileSync(exe, ['init', home, 'pilot', root, 'f'.repeat(40), String(port), exe], opts);
    const cfg = JSON.parse(fs.readFileSync(path.join(home, 'config.json'), 'utf8'));
    assert(cfg.mode === 'pilot' && cfg.root === root && cfg.codex === exe && cfg.port === port);
    assert.equal(cfg.codex_digest, createHash('sha256').update(fs.readFileSync(exe)).digest('hex'));
    host = spawn(exe, ['serve', home], opts);
    exited = once(host, 'exit');
    const headers = {'X-Workflow-Access':cfg.access, Origin:origin, 'Content-Type':'application/json'};
    async function call(api, body) {
      const res = await fetch(origin + '/api/' + api, {headers, method:body ? 'POST' : 'GET',
        body:JSON.stringify(body), redirect:'error', signal:AbortSignal.timeout(8000)});
      assert.equal(res.status, 200, 'pilot ' + api);
      return res.json();
    }
    async function inspect() {
      const s = await call('status'), gate = s.team.gateway.codex;
      assert(s.mode === 'pilot' && s.pid === host.pid && s.root === root);
      headers['X-Workflow-Token'] = s.token;
      assert.deepEqual([gate.enabled,gate.pending,gate.used,gate.remaining], [false,null,0,null]);
      assert.deepEqual([s.executor_seat.state,s.executor_seat.occupied,s.busy], ['free',0,false]);
      assert.deepEqual([s.items,s.team.command_center.permits,fs.readdirSync(path.join(home,'runs'))], [[],[],[]]);
      return s.team;
    }
    for (let i = 0; i < 100 && host.exitCode === null; i++) {
      try {
        await inspect();
        stop = () => call('command', {request:randomUUID(), op:'stop'});
        break;
      } catch (error) {
        if (error.cause?.code !== 'ECONNREFUSED') throw error;
        await delay(100);
      }
    }
    assert(stop, 'pilot not ready');
    browser = await chromium.launch({channel:'chrome', headless:true, chromiumSandbox:true,
      args:['--disable-background-networking','--no-proxy-server','--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1']});
    await exercise(browser, origin, call, inspect);
  } finally {
    try {
      await browser?.close();
    } finally {
      try {
        if (host?.pid && host.exitCode === null && !host.signalCode) {
          try { if (stop) await stop(); }
          finally {
            const fallback = setTimeout(() => host.kill(), 10000);
            try { assert.equal((await exited)[0], 0, 'pilot shutdown'); }
            finally { clearTimeout(fallback); }
          }
        }
      } finally {
        assert(path.dirname(work) === parent && path.basename(work).startsWith('workflow-s78-roles-'));
        assert.equal(fs.realpathSync(work), work);
        fs.rmSync(work, {recursive:true, maxRetries:5, retryDelay:150});
      }
    }
  }
  console.log('S78e roles passed. Three recipients, missing and conflicting seats blocked, stale roster blocked, one pending decision, zero dispatches.');
}

main().catch(error => {
  console.error(error.name, error.message.split('\n')[0], error.stack.split('\n').find(s => s.includes('s78_roles_ui.cjs')));
  process.exitCode = 1;
});
