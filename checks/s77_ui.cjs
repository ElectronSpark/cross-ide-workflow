'use strict';

// node checks/s77_ui.cjs PATH_TO_TEST_WORKFLOW_EXE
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
    [[1, 'queued', 0, 0]]);
  assert.equal(fs.readdirSync(path.join(pilot, 'runs')).length, 0);
}

async function fits(page) {
  const overflow = await page.evaluate(() => {
    const selectors = 'html, #resources, #resourcePools, #resourceDetail, #resourceQueue, #resourceJob, ' +
      '#resourceGrants, #resourceLeases, #workDetail, #teamDialog[open], #teamFields';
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
      if (r.method() === 'POST' && url.pathname === '/api/team') {
        const { area, body } = r.postDataJSON();
        if (area === 'resource_center' && body.op === 'register' && body.mode === 'logical' &&
            ['bench', 'stale'].includes(body.name)) {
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
  await page.locator('#resourceTab').click();
  await page.locator('#resources').waitFor();
  return page;
}

async function navigate(page) {
  const query = page.locator('#resourceQuery');
  const build = page.locator('#resourcePools button[data-pool="build"]');
  await build.waitFor();
  await query.fill('missing-pool');
  await build.waitFor({state:'hidden'});
  await query.fill('build');
  await build.click();
  const job = page.locator('#resourceDetail button[data-resource-job="1"]').first();
  await job.waitFor();
  assert.match(await page.locator('#resourceDetail').innerText(), /build/);
  await page.locator('#resourceGrants').filter({hasText:/build/}).waitFor();
  await page.locator('#resourceLeases').filter({hasText:/暂无租约记录/}).waitFor();
  await page.locator('#resourceGrants [data-audit-target="resource-1"]').click();
  await page.locator('#auditResults [data-audit-resource="1"]').waitFor();
  const results=page.locator('#auditResults');
  assert.match(await results.innerText(),/isolated resource grant/);
  assert.equal(await page.locator('#auditType').inputValue(),'resource');
  await fits(page);
  await page.locator('#auditType').selectOption('permit');
  await page.locator('#auditSearch').click();
  assert.doesNotMatch(await results.innerText(),/isolated resource grant/);
  assert.equal(await results.locator('[data-audit-resource]').count(),0);
  await page.goBack();
  await build.waitFor();
  assert.equal(await query.inputValue(),'build');
  await fits(page);
  await job.click();
  const detail = page.locator('#workDetail');
  await detail.waitFor();
  assert.match(await detail.innerText(), /合成资源工单/);
  await fits(page);
  await detail.locator('button[data-job-resources="1"]').click();
  await page.locator('#resources').waitFor();
  assert.equal(await query.inputValue(), '#1');
  assert.match(await page.locator('#resourceJob').innerText(), /build/);
  for(const [title,id,value] of [['阶段需求','pools','build'],['池授权','pool',''],['优先级','priority','2'],['前置工单','after','']]){
    await page.locator('#resourceJob').getByRole('button',{name:title,exact:true}).click();
    await page.locator('#teamDialog[open]').waitFor();
    assert.equal(await page.locator('#team-'+id).inputValue(),value);
    await page.locator('#teamCancel').click();
    await page.locator('#teamDialog').waitFor({state:'hidden'});
  }
  await query.fill('');
  await page.locator('#resourceQueue').filter({hasText:/#\s*1\b/}).waitFor();
  await fits(page);
}

async function form(page, name, capacity) {
  await page.locator('#resourceRegister').click();
  await page.locator('#teamDialog[open]').waitFor();
  await page.locator('#team-name').fill(name);
  await page.locator('#team-capacity').fill(String(capacity));
  await page.locator('#team-unit').fill('slot');
  await page.locator('#team-evidence').fill('隔离验收 ' + name);
  await fits(page);
}

async function concurrent(desktop, phone, endpoint) {
  await Promise.all([form(desktop, 'bench', 2), form(phone, 'stale', 3)]);
  // Both forms were built from the same revision. Delay only the older POST.
  let release;
  phone.context().waitForDesktop = new Promise(resolve => { release = resolve; });
  let old;
  try {
    [old] = await Promise.all([phone.waitForRequest(endpoint), phone.locator('#teamSubmit').click()]);
    const [ok] = await Promise.all([desktop.waitForResponse(endpoint), desktop.locator('#teamSubmit').click()]);
    assert.equal(ok.status(), 200);
    const accepted = ok.request().postDataJSON(), stale = old.postDataJSON();
    assert.equal(accepted.expected, stale.expected);
    assert.notEqual(accepted.request, stale.request);
    assert.equal(accepted.body.name, 'bench');
    assert.equal(stale.body.name, 'stale');
    assert.equal((await ok.json()).result.pool, 'bench');
  } finally {
    release();
  }
  const conflict = await old.response();
  assert.equal(conflict.status(), 409);
  assert.match((await conflict.json()).error, /版本/);
  await desktop.locator('#teamDialog').waitFor({state:'hidden'});
  await phone.locator('#teamError:visible, #resultText:visible').filter({hasText:/冲突|版本已变/}).first().waitFor();
  if (await phone.locator('#teamDialog').isVisible()) {
    assert.equal(await phone.locator('#team-name').inputValue(), 'stale');
    await phone.locator('#teamCancel').click();
  }
  for (const page of [desktop, phone]) {
    await page.locator('#refresh').click();
    await page.locator('#resourceQuery').fill('');
    await page.locator('#resourcePools button[data-pool="bench"]').waitFor();
    assert.equal(await page.locator('#resourcePools button[data-pool="stale"]').count(), 0);
    await fits(page);
  }
}

async function seed(call, origin) {
  await call('command', {op:'new', request:randomUUID(), title:'合成资源工单', detail:'仅检查逻辑资源关系。'});
  const change = async body => call('team', {area:'resource_center', request:randomUUID(),
    expected:(await call('status')).team.version, body});
  const build = {op:'register', name:'build', capacity:1, unit:'slot', mode:'logical',
    online:true, evidence:'isolated builder'};
  await change(build);
  await change({op:'require', job:1, phase:'work', version:0,
    needs:[{kind:'all', pools:['build'], count:0, units:1, unit:'slot', action:'use', exclusive:false}]});
  // A logical use grant cannot open the native gateway.
  await change({op:'grant', scope:{pool:'build', generation:1, jobs:[1], phases:['work'],
    actions:['use'], units:1, delegate:false, until:Math.floor(Date.now()/1000) + 600,
    evidence:'isolated resource grant'}});

  const {seat} = await call('seat', {op:'issue', actor:4});
  assert(seat);
  const role = body => fetch(origin + '/api/team', {
    headers:{Origin:origin, 'Content-Type':'application/json', 'X-Workflow-Seat':seat},
    method:'POST', body:JSON.stringify(body), redirect:'error', signal:AbortSignal.timeout(8000),
  });
  const view = await role({area:'view'});
  assert.equal(view.status, 200);
  assert(!Object.hasOwn((await view.json()).result, 'resource_center'));
  const latest = await call('status');
  const denied = await role({area:'resource_center', request:randomUUID(), expected:latest.team.version,
    body:{...build, name:'unauthorized'}});
  assert.equal(denied.status, 409);
  await denied.text();
  const center = latest.team.resource_center;
  assert.deepEqual(center.queue.map(r => [r.job, r.phase, r.state]), [[1, 'work', 'queued']]);
  assert.deepEqual(center.dependencies.reverse.build.map(r => [r.job, r.status]), [[1, 'ready']]);
  assert.deepEqual(center.grants.map(g => [g.scope.pool, g.valid]), [['build', true]]);
  assert.deepEqual(center.leases, []);
  return latest;
}

async function main() {
  assert.equal(process.argv.length, 3, 'Pass only the test host executable');
  const exe = fs.realpathSync(process.argv[2]);
  assert(fs.statSync(exe).isFile());
  const parent = fs.realpathSync(os.tmpdir());
  const work = fs.mkdtempSync(path.join(parent, 'workflow-s77-ui-'));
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
    const before = await seed(call, origin);
    noDispatch(before, pilot);
    const faults = [];
    browser = await chromium.launch({channel:'chrome', headless:true, chromiumSandbox:true,
      args:['--disable-background-networking', '--no-proxy-server', '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1']});
    const pages = await Promise.all([1280, 360].map(width => client(browser, origin, call, width, faults)));
    await Promise.all(pages.map(navigate));
    const read = await call('status');
    noDispatch(read, pilot);
    assert.equal(read.revision, before.revision);
    assert.deepEqual(read.items, before.items);
    assert.deepEqual(read.team.resource_center, before.team.resource_center);

    await concurrent(pages[0], pages[1], origin + '/api/team');
    const after = await call('status');
    noDispatch(after, pilot);
    const center = after.team.resource_center;
    assert.equal(after.revision, before.revision + 1);
    assert.deepEqual(after.items, before.items);
    assert.equal(center.version, before.team.resource_center.version + 1);
    assert.deepEqual(center.pools.map(p => [p.name, p.capacity, p.unit, p.held]).sort(),
      [['bench', 2, 'slot', 0], ['build', 1, 'slot', 0]]);
    assert.deepEqual(center.grants, before.team.resource_center.grants);
    assert.deepEqual(center.leases, []);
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
        assert(path.dirname(work) === parent && path.basename(work).startsWith('workflow-s77-ui-'));
        assert.equal(fs.realpathSync(work), work);
        fs.rmSync(work, {recursive:true, maxRetries:5, retryDelay:150});
      }
    }
  }
  console.log('S77 UI passed. 1280px and 360px, resource and job navigation, seat isolation, read-only checks, stale HTTP 409, zero dispatches.');
}

main().catch(error => {
  // No request headers, responses, pairing codes or browser traces in diagnostics.
  console.error(error.name, error.message.split('\n')[0], error.stack.split('\n').find(s => s.includes('s77_ui.cjs')));
  process.exitCode = 1;
});
