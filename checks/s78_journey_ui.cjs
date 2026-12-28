'use strict';

// node checks/s78_journey_ui.cjs EXE FIXTURE_EXE
// Fresh pilot only. Pairing, status checks and shutdown use HTTP. All business writes use Chrome.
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

const marker = 'WORKFLOW_S7_SYNTHETIC_EXECUTOR_ONLY_V1';
const digest = bytes => createHash('sha256').update(bytes).digest('hex');
const gateway = s => s.team.gateway.codex;
const center = s => s.team.command_center;
const resources = s => s.team.resource_center;
let step = 'init';

async function freePort() {
  const server = net.createServer().listen(0, '127.0.0.1');
  await once(server, 'listening');
  const { port } = server.address();
  await new Promise(resolve => server.close(resolve));
  assert(port >= 1024 && port !== 17836);
  return port;
}

async function until(read, test) {
  const deadline = Date.now() + 45000;
  do {
    const state = await read();
    assert(!state.issue && !state.paused);
    assert(!state.items.some(j => ['blocked', 'uncertain', 'returned'].includes(j.state)));
    if (test(state)) return state;
    await delay(125);
  } while (Date.now() < deadline);
  throw Error('pilot deadline');
}

function verifyRuns(state, work) {
  const rows = fs.readFileSync(path.join(work, 'fixture.calls'), 'ascii').trim().split(/\r?\n/);
  const runs = rows.map(line => Number(line.split(' ')[0]));
  assert.equal(rows.length, 9);
  assert.deepEqual(runs, [...new Set(runs)].sort((a, b) => a - b));
  const dir = path.join(work, 'pilot', 'runs');
  assert.deepEqual(fs.readdirSync(dir).map(Number).sort((a, b) => a - b), runs);
  assert.deepEqual([gateway(state).used, gateway(state).remaining, gateway(state).pending], [9, 0, null]);
  assert.equal(state.executor_seat.state, 'free');
  assert.equal(state.executor_seat.fence, 9);
  const { audit, permits, answers } = center(state);
  assert(audit.ok && permits.length === 1 && answers.length === 1);
  assert.deepEqual(permits[0].answers, [answers[0].id]);
  assert.equal(audit.operations.length, 29);
  const leases = resources(state).leases;
  assert.equal(leases.length, 3);
  assert.equal(resources(state).pools[0].held, 0);
  for (const [i, run] of runs.entries()) {
    const job = i < 6 ? 1 : 2, attempt = i >= 3 && i < 6 ? 2 : 1;
    const phase = ['work', 'check', 'review'][i % 3];
    const [, recorded, thread] = rows[i].split(' ');
    assert.equal(recorded, phase);
    const ops = audit.operations.filter(o => o.run === run);
    const events = ['reserved', 'launched', 'receipt'];
    if (i === 5 || i === 8) events.push('accepted');
    assert.deepEqual(ops.map(o => o.event), events);
    for (const o of ops)
      assert.deepEqual([o.job, o.group, o.attempt, o.phase, o.permit], [job, 1, attempt, phase, permits[0].id]);
    const debit = ops[0].facts;
    assert.deepEqual([debit.fence, debit.used, debit.remaining], [i + 1, i + 1, 8 - i]);
    const result = JSON.parse(fs.readFileSync(path.join(dir, String(run), 'result.json'), 'utf8'));
    assert(result.run === run && result.thread === thread && !result.fault);
    assert(ops[1].facts.wrapper && ops[2].facts.valid && ops[2].facts.digest === digest(result.text));
    if (phase === 'work') {
      const lease = leases[i / 3];
      assert.deepEqual([lease.run, lease.job, lease.attempt, lease.phase, lease.pool, lease.state],
        [run, job, attempt, 'work', 'bench', 'released']);
    }
  }
  assert.deepEqual(state.items.map(j => [j.id, j.group, j.attempt, j.run, j.state]),
    [[1, 1, 2, runs[5], 'done'], [2, 1, 1, runs[8], 'done']]);
}

async function journey(browser, origin, call, work) {
  const context = await browser.newContext({ viewport:{width:1280, height:850}, serviceWorkers:'block',
    permissions:[], locale:'zh-CN', reducedMotion:'reduce', acceptDownloads:false });
  context.setDefaultTimeout(20000);
  const faults = [];
  const allowed = { command_center:['ask', 'ballot', 'activate'], resource_center:['register', 'require', 'grant'], board:['close'] };
  await context.route('**/*', route => {
    const req = route.request(), url = new URL(req.url());
    if (url.origin === origin) {
      if (req.method() === 'GET' && ['/', '/api/status', '/favicon.ico'].includes(url.pathname))
        return route.continue();
      if (req.method() === 'POST') {
        if (url.pathname === '/api/pair') return route.continue();
        const data = req.postDataJSON();
        if (url.pathname === '/api/command' && ['new', 'return', 'accept'].includes(data.op)) return route.continue();
        if (url.pathname === '/api/team' && allowed[data.area]?.includes(data.body.op) &&
            (data.body.op !== 'activate' || data.body.limit === 9)) return route.continue();
      }
    }
    faults.push('unexpected request');
    return route.abort();
  });
  const page = await context.newPage();
  page.on('pageerror', e => faults.push(e.name));
  const ui = selector => page.locator(selector);
  const click = selector => ui(selector).click();
  const status = () => call('status');
  const log = path.join(work, 'fixture.calls'), release = path.join(work, 'release-first');
  async function fit(width) {
    await page.setViewportSize({width, height:850});
    const overflow = await page.evaluate(() => [...document.querySelectorAll(
      'html,#workApprovals,#workDetail,#commandCenter,#approvalActive,#teamDialog[open],#teamFields,#modal[open],#resourceJob'
    )].filter(e => e.clientWidth && e.scrollWidth > e.clientWidth + 1).map(e => e.id || e.tagName));
    assert.deepEqual(overflow, []);
  }
  async function submit(op, command = false) {
    step = op;
    const endpoint = origin + (command ? '/api/command' : '/api/team');
    let received = false;
    const [reply, fresh] = await Promise.all([
      page.waitForResponse(endpoint).then(r => { received = true; return r; }),
      page.waitForResponse(r => received && r.url() === origin + '/api/status'),
      click(command ? '#confirm' : '#teamSubmit'),
    ]);
    assert.equal(reply.status(), 200);
    const sent = reply.request().postDataJSON();
    assert.equal((command ? sent : sent.body).op, op);
    assert.equal(fresh.status(), 200);
    await fresh.finished();
    await ui(command ? '#modal' : '#teamDialog').waitFor({state:'hidden'});
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
    return (await reply.json()).result;
  }
  async function quiet() {
    const s = await status();
    assert(!s.busy && !s.paused && !s.issue && !gateway(s).enabled && gateway(s).pending === null);
    assert.equal(gateway(s).used, 0);
    assert.equal(s.executor_seat.state, 'free');
    assert.deepEqual(s.items.map(j => [j.id, j.group, j.state, j.run, j.attempt]),
      [[1, 1, 'queued', 0, 0], [2, 1, 'queued', 0, 0]]);
    assert(!center(s).permits.length && !resources(s).leases.length && !fs.existsSync(log));
    assert.equal(fs.readdirSync(path.join(work, 'pilot', 'runs')).length, 0);
    return center(s);
  }

  step = 'pair';
  await page.goto(origin + '/');
  const [pending] = await Promise.all([page.waitForResponse(origin + '/api/pair'), click('#pairStart')]);
  assert.equal(pending.status(), 202);
  const code = await ui('#pairCode').textContent();
  assert(/^[a-f0-9]{20}$/.test(code));
  await call('approve-browser', { code });
  await ui('#connectionText').filter({hasText:'已连接'}).waitFor();
  await click('nav [data-page="work"]');
  await click('#work [data-op="new"]');
  await ui('#title').fill('两项合成验收');
  await ui('#detail').fill('- S7-A1\n- S7-A2');
  await ui('#registrationOnly').waitFor();
  await fit(360);
  await submit('new', true);
  const original = await quiet();
  assert.equal(original.requests.length, 1);
  const [request] = original.requests;
  assert(request.active && request.kind === 'dispatch' && request.job === 1 && request.group === 1);
  assert.deepEqual(request.affected, [1, 2]);

  // One logical slot for each production attempt, independent of the dispatch permit.
  await fit(1280);
  assert.equal(await ui('#workTitle').innerText(), '工单中心');
  for (const [filter, count] of [['approval',2],['queued',2],['live',0],['mine',0],['all',2]]) {
    await click('[data-filter="'+filter+'"]');
    assert.equal(await ui('#workList button').count(), count);
    if (filter === 'approval') assert.match(await ui('#workMatches').innerText(), /待批申请 1 份/);
  }
  await quiet();
  await click('#resourceTab');
  await click('#resourceRegister');
  await ui('#team-name').fill('bench');
  await ui('#team-evidence').fill('隔离逻辑池');
  await submit('register');
  for (const id of [1, 2]) {
    await ui('#resourceQuery').fill('#' + id);
    const job = ui('#resourceJob');
    await job.getByRole('button', {name:'阶段需求', exact:true}).click();
    await ui('#team-pools').fill('bench');
    await submit('require');
    await job.getByRole('button', {name:'池授权', exact:true}).click();
    await ui('#team-pool').selectOption('bench');
    await ui('#team-evidence').fill('仅本单制作');
    await submit('grant');
  }
  step = 'approval navigation';
  await click('[data-page="work"]');
  await ui('#counts').filter({hasText:/排队\s*2/}).waitFor();
  const hint = original.next[1].text;
  assert.match(hint, /未领取.*待我批准.*下一步/);
  assert(original.next[1].owner && hint.includes(original.next[1].owner));
  await ui('#workSearch').fill('#1');
  await ui('#workDetail').filter({hasText:hint}).waitFor();
  assert(await ui('#dispatchHint').isHidden());
  await ui('#workSearch').fill('#2');
  await ui('#dispatchReason').filter({hasText:hint}).waitFor();
  await ui('#workSearch').fill('');
  await ui('#workDetail').filter({hasText:hint}).waitFor();
  await fit(360);
  await ui('#workApprovals button').filter({hasText:/待我批准\s*1/}).click();
  const application = ui('#approvalActive [data-request="' + request.id + '"]');
  await application.waitFor();
  assert.equal(await ui('#commandJob').inputValue(), '1');
  assert.match(await application.innerText(), /未领取/);
  assert.equal(Number(await ui('#noticeUnread').textContent()), original.unread);
  assert.equal((await quiet()).unread, original.unread);
  for (const text of ['现在进展如何？', '下一步要我做什么？']) {
    await click('#commandAsk');
    assert.equal(await ui('#team-job').inputValue(), '1');
    await ui('#team-text').fill(text);
    await submit('ask');
    const answer = ui('#commandTurns [data-command-turn]').filter({hasText:text}).locator('.answer');
    await answer.waitFor();
    assert((await answer.innerText()).includes(hint));
    assert.doesNotMatch(await answer.innerText(), /操作号?\s*#?0\b|第\s*0\s*次|本地可查进度/);
  }
  const asked = await quiet();
  assert.deepEqual(asked.turns.map(t => [t.job, t.kind, t.linked]), [[1, 'ask', null], [1, 'ask', null]]);
  assert.equal(asked.unread, original.unread);
  await click('#jumpApproval');
  await click('#approvalBallot');
  assert.equal(await ui('[data-ballot]').count(), 1);
  await ui('#ballot-select-' + request.id).check();
  await ui('#team-choice-' + request.id).selectOption('approve');
  await ui('#team-reason-' + request.id).fill('仅本目标两项及一次修订');
  await ui('#team-limit-' + request.id).fill('9');
  await ui('#team-minutes-' + request.id).fill('15');
  await fit(360);
  const ballot = await submit('ballot');
  assert.equal(ballot.activated, false);
  await click('[data-page="work"]');
  await ui('#workApprovals').filter({hasText:/待启用\s*1/}).waitFor();
  await fit(1280);
  await ui('#workApprovals button').filter({hasText:/已批准待启用\s*1/}).click();
  await click('#permitActivate');
  assert.equal(await ui('#team-scope').inputValue(), '1');
  await ui('#team-limit').fill('9');
  await ui('#team-evidence').fill('已核对隔离宿主与合成执行器');
  await ui('#permitConfirmed').check();
  await fit(360);
  assert.deepEqual((await quiet()).answers.map(a => [a.request, a.choice, a.limit]), [[request.id, 'approve', 9]]);
  await submit('activate');
  await click('[data-page="work"]');

  for (const [id, attempt, used] of [[1, 1, 3], [1, 2, 6], [2, 1, 9]]) {
    step = 'job ' + id + ' attempt ' + attempt;
    if (id === 1) {
      const held = await until(status, s => s.busy && s.items[0].attempt === attempt &&
        fs.existsSync(log) && fs.readFileSync(log, 'ascii').trim().split(/\r?\n/).length === used - 2);
      const run = held.items[0].run;
      assert.deepEqual(gateway(held).groups, [1]);
      assert.equal(gateway(held).used, used - 2);
      assert(held.executor_seat.state === 'held' && held.executor_seat.run === run && gateway(held).pending === run);
      assert.deepEqual(resources(held).leases.filter(l => l.state === 'held').map(l => l.run), [run]);
      assert.equal(held.items[1].run, 0);
      fs.writeFileSync(release, '');
    }
    const ready = await until(status, s => s.items[id - 1].state === 'acceptance' && s.items[id - 1].attempt === attempt);
    assert.equal(gateway(ready).used, used);
    if (id === 1) assert.equal(ready.items[1].run, 0);
    else assert.equal(ready.items[0].state, 'done');
    await click('#refresh');
    if (used === 6) {
      await click('[data-page="overview"]');
      await ui('#overviewAction button').filter({hasText:'待验收 1 张'}).click();
      assert.equal(await ui('#workSearch').inputValue(),'#' + id);
      await ui('#workSearch').fill('');
    }
    await ui('#workList button').filter({hasText:'#' + id}).filter({hasText:'待验收'}).click();
    await ui('#workDetail').filter({hasText:'candidate-S7-A' + id}).waitFor();
    await fit(used === 6 ? 1280 : 360);
    if (used === 3) {
      fs.unlinkSync(release);
      await click('#workDetail [data-op="return"]');
      await ui('#reason').fill('请复核首项的合成候选并再次提交');
      await submit('return', true);
    } else {
      await click('#workDetail [data-op="accept"]');
      await submit('accept', true);
    }
  }
  step = 'goal pending closure';
  await ui('#workApprovals').filter({hasText:/待关目标\s*1/}).waitFor();
  const signed = await status();
  const [goal] = signed.team.board.goals;
  assert(goal.group === 1 && goal.closable && !goal.closed);
  assert.deepEqual(goal.covered, [1, 2]);
  verifyRuns(signed, work);
  await fit(1280);
  await click('[data-page="board"]');
  await ui('#boardQuery').fill('#999');
  assert.equal(await ui('#plan-target-board-1').count(),0);
  await click('[data-page="overview"]');
  await ui('#overviewAction button').filter({hasText:/待关目标\s*1/}).click();
  await ui('#plan-target-board-1').waitFor();
  await page.goBack();
  await ui('#overview').waitFor();
  await page.goBack();
  await ui('#board').waitFor();
  assert.equal(await ui('#boardQuery').inputValue(),'#999');
  await click('[data-page="work"]');
  await ui('#workApprovals button').filter({hasText:/待关目标\s*1/}).click();
  const row = ui('#plan-target-board-1');
  await row.getByRole('button', {name:'关闭目标', exact:true}).click();
  await fit(360);
  await submit('close');
  await row.filter({hasText:'已关闭'}).waitFor();
  const closed = await status();
  assert(closed.team.board.goals[0].closed);
  await click('[data-page="overview"]');
  assert.doesNotMatch(await ui('#overviewAction').innerText(), /待关目标/);
  verifyRuns(closed, work);
  assert.deepEqual(faults, []);
}

async function main() {
  assert.equal(process.argv.length, 4);
  const exe = fs.realpathSync(process.argv[2]), fixture = fs.realpathSync(process.argv[3]);
  const bytes = fs.readFileSync(fixture), build = digest(fs.readFileSync(exe));
  assert(bytes.includes(marker) && digest(bytes) !== build, 'Use a compiled checks/s7_fixture.rs');
  console.log('host', build, 'fixture', digest(bytes));
  const parent = fs.realpathSync(os.tmpdir());
  const work = fs.mkdtempSync(path.join(parent, 'workflow-s7-pilot-'));
  const root = path.join(work, 'source'), pilot = path.join(work, 'pilot');
  const opts = {cwd:work, windowsHide:true, stdio:'ignore', env:{...process.env, WORKFLOW_S7_TEST_ROOT:work}};
  let host, exited, browser, stop;
  try {
    const port = await freePort(), origin = 'http://127.0.0.1:' + port;
    fs.mkdirSync(root);
    fs.writeFileSync(path.join(work, 'fixture-only'), marker);
    execFileSync(exe, ['init', pilot, 'pilot', root, 'f'.repeat(40), String(port), fixture], opts);
    const cfg = JSON.parse(fs.readFileSync(path.join(pilot, 'config.json'), 'utf8'));
    assert(cfg.mode === 'pilot' && cfg.root === root && cfg.codex === fixture && cfg.port === port);
    host = spawn(exe, ['serve', pilot], opts);
    exited = once(host, 'exit');
    const headers = {'X-Workflow-Access':cfg.access, Origin:origin, 'Content-Type':'application/json'};
    async function call(api, body) {
      const res = await fetch(origin + '/api/' + api, {headers, method:body ? 'POST' : 'GET',
        body:JSON.stringify(body), redirect:'error', signal:AbortSignal.timeout(15000)});
      assert.equal(res.status, 200, api);
      return res.json();
    }
    let initial;
    for (let i = 0; i < 150 && host.exitCode === null; i++) {
      try { initial = await call('status'); break; }
      catch (error) {
        if (error.cause?.code !== 'ECONNREFUSED') throw error;
        await delay(100);
      }
    }
    assert(initial && initial.mode === 'pilot' && initial.pid === host.pid && initial.root === root);
    assert(initial.build === build.slice(0, 12) && !initial.items.length);
    headers['X-Workflow-Token'] = initial.token;
    stop = () => call('command', {op:'stop', request:randomUUID()});
    browser = await chromium.launch({channel:'chrome', headless:true, chromiumSandbox:true,
      args:['--disable-background-networking', '--no-proxy-server', '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1']});
    await journey(browser, origin, call, work);
  } finally {
    fs.writeFileSync(path.join(work, 'release-first'), '');
    try { await browser?.close(); }
    finally {
      try {
        if (host?.pid && host.exitCode === null && !host.signalCode) {
          const fallback = setTimeout(() => host.kill(), 20000);
          try { if (stop) await stop(); else host.kill(); }
          finally {
            try { assert.equal((await exited)[0], 0, 'pilot shutdown'); }
            finally { clearTimeout(fallback); }
          }
        }
      } finally {
        assert(path.dirname(work) === parent && path.basename(work).startsWith('workflow-s7-pilot-'));
        assert.equal(fs.realpathSync(work), work);
        fs.rmSync(work, {recursive:true, maxRetries:5, retryDelay:150});
      }
    }
  }
  console.log('S78C/E Chrome 1280/360 passed. Two jobs, one approval, three work leases, nine synthetic calls, two acceptances, one closure.');
}

main().catch(error => {
  const site = error.stack?.match(/s78_journey_ui\.cjs:\d+:\d+/)?.[0];
  console.error(step, error.name, site);
  process.exitCode = 1;
});
