'use strict';

// node checks/s79_order_ui.cjs PATH_TO_TEST_WORKFLOW_EXE
// The pilot is disposable. No browser request can enable a channel or reach an external host.
const assert = require('node:assert/strict');
const { spawn, execFileSync } = require('node:child_process');
const { randomUUID } = require('node:crypto');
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

async function client(browser, origin, call, width, log) {
  const page = await browser.newPage({viewport:{width,height:800}, serviceWorkers:'block',
    acceptDownloads:false, permissions:[], locale:'zh-CN'});
  page.setDefaultTimeout(60000);
  page.on('pageerror', error => log.errors.push(error.name));
  await page.route('**/*', route => {
    const request = route.request(), url = new URL(request.url());
    if (url.origin === origin) {
      if (request.method() === 'GET' && ['/', '/api/status', '/favicon.ico'].includes(url.pathname))
        return route.continue();
      if (request.method() === 'POST') {
        if (url.pathname === '/api/pair') return route.continue();
        const data = request.postDataJSON();
        if (url.pathname === '/api/team' && data.area === 'planning' && data.body.op === 'order') {
          log.orders.push(data);
          return route.continue();
        }
        if (url.pathname === '/api/team' && data.area==='board' && data.body.op==='move' &&
            data.body.id===3 && data.body.column==='todo' && data.body.brief==='独立复核前只交付文本候选')
          return route.continue();
        if (url.pathname==='/api/team' && log.repairs && data.area==='resource_center' &&
            data.body.op==='repair' && data.body.id===1 && data.body.verifier===4) {
          log.repairs.push(data.body);
          return route.continue();
        }
        // Inspect the proposed keys locally, never forward an activation.
        if (url.pathname === '/api/team' && data.area === 'command_center' && data.body.op === 'activate') {
          log.proposals.push(data.body.keys);
          return route.abort();
        }
        // A simulated lost backup reply must not lead to another POST.
        if (url.pathname === '/api/command' && data.op === 'backup') {
          log.backups.push(data.request);
          return route.abort();
        }
      }
    }
    log.errors.push('unexpected request');
    return route.abort();
  });
  await page.goto(origin + '/');
  const [pair] = await Promise.all([page.waitForResponse(origin+'/api/pair'),page.locator('#pairStart').click()]);
  assert.equal(pair.status(), 202);
  const code = await page.locator('#pairCode').textContent();
  assert(/^[a-f0-9]{20}$/.test(code));
  await call('approve-browser', {code});
  await page.locator('nav [data-page="overview"]').waitFor();
  await page.locator('nav [data-page="work"]').click();
  await page.locator('#planningOpen').waitFor();
  return page;
}

async function exercise(browser, origin, call, team, command, inspect) {
  const log = {orders:[], proposals:[], backups:[], errors:[]};
  const desktop = await client(browser, origin, call, 1280, log);
  const phone = await client(browser, origin, call, 360, log);
  const ui = id => desktop.locator('#'+id);
  const before = await inspect();
  assert.deepEqual(before.team.planning.groups,[1,3,4]);
  assert.equal(before.team.planning.version,0);
  assert.equal(before.team.planning.blocked,'');
  // An exact search cannot restrict the submitted scope, even on the narrow client.
  await phone.locator('#workSearch').fill('#2');
  await phone.locator('#planningOpen').click();
  assert.equal(await phone.locator('#planningJobs li').count(),3);
  assert.match(await phone.locator('#planningJobs').innerText(),/原单 #3 · 已挂起/);
  await phone.locator('#team-groups').fill('1,4,3');
  await phone.locator('#team-reason').fill('窄屏保留的旧版草稿');
  await phone.locator('#planningConfirmed').check();
  assert(await phone.locator('#teamSubmit').isEnabled());
  assert(await phone.locator('#teamDialog').evaluate(node => node.scrollWidth <= node.clientWidth + 1));
  await ui('planningOpen').click();
  assert.equal(await ui('team-groups').inputValue(),'1, 3, 4');
  for (const [groups,hint] of [['1,3,4','相同'], ['4,1','遗漏目标 #3'], ['1,4,4,3','重复目标 #4'],
    ['4,2,3','非未完组号 #2'], ['3,1,4','原单 #3 等待 #2'], ['4,1,3','调整原因']]) {
    await ui('team-groups').fill(groups);
    assert((await ui('planningWarning').innerText()).includes(hint),hint);
    assert(await ui('teamSubmit').isDisabled());
  }
  await ui('team-reason').fill('第一次核对');
  await ui('planningConfirmed').check();
  await ui('team-groups').fill('4，1，3');
  assert(!(await ui('planningConfirmed').isChecked()));
  await ui('planningConfirmed').check();
  await ui('team-reason').fill('独立项目提前，保留原单与挂起状态');
  assert(!(await ui('planningConfirmed').isChecked()));
  assert.match(await ui('planningPreview').innerText(),/#1 → #4/);
  assert.deepEqual(log.orders,[]);
  assert.equal((await inspect()).team.version,before.team.version);
  await ui('planningConfirmed').check();
  const [reply] = await Promise.all([desktop.waitForResponse(origin+'/api/team'),ui('teamSubmit').click()]);
  assert.equal(reply.status(),200);
  assert.equal((await reply.json()).result.dispatched,false);
  assert.equal(log.orders.length,1);
  assert.equal(log.orders[0].expected,before.team.version);
  assert.deepEqual(log.orders[0].body,{op:'order',version:0,groups:[4,1,3],reason:'独立项目提前，保留原单与挂起状态'});
  await ui('planningState').filter({hasText:'队首目标 #4'}).waitFor();
  await phone.locator('#planningWarning').filter({hasText:'版本已变'}).waitFor();
  assert(await phone.locator('#teamSubmit').isDisabled());
  assert.equal(await phone.locator('#team-groups').inputValue(),'1,4,3');
  assert.equal(await phone.locator('#team-reason').inputValue(),'窄屏保留的旧版草稿');
  await phone.locator('#teamCancel').click();
  assert.equal(await phone.locator('#workSearch').inputValue(),'#2');
  const after = await inspect();
  assert.deepEqual(after.team.planning.groups,[4,1,3]);
  assert.equal(after.team.planning.version,1);
  assert.equal(after.items[2].plan.held,true);
  assert.equal(after.scheduler.item,4);
  assert.deepEqual(await desktop.locator('#workList button .mono').allTextContents(),['#4','#1','#2','#3']);
  await ui('planningHead').click();
  assert.equal(await ui('workSearch').inputValue(),'#4');
  await ui('gatewayTab').click();
  await desktop.locator('#gateway details summary').filter({hasText:'高级操作'}).click();
  await ui('codexBudget').click();
  assert.equal(await ui('team-groups').inputValue(),'4');
  await ui('teamCancel').click();
  const keys = [4,1].map(group => after.team.command_center.requests.find(r=>r.active && r.group===group).key);
  assert(!before.team.command_center.requests.some(r=>keys.includes(r.key)));
  await team('command_center',{op:'ballot',answers:[...keys].reverse().map(key=>({
    key,choice:'approve',limit:3,until:Math.floor(Date.now()/1000)+1800,reason:'仅隔离核对顺序，禁止实际启用',
  }))});
  await ui('commandTab').click();
  await ui('permitActivate').click();
  assert.deepEqual(await desktop.locator('#team-scope option').allTextContents(),['#4','#4、#1']);
  await ui('team-scope').selectOption('2');
  await ui('team-limit').fill('3');
  await ui('team-evidence').fill('仅本页截获，不送达服务');
  await ui('permitConfirmed').check();
  await ui('teamSubmit').click();
  await ui('teamError').filter({hasText:'回执未确认'}).waitFor();
  assert.deepEqual(log.proposals,[keys]);
  await ui('teamCancel').click();
  await desktop.locator('nav [data-page=board]').click();
  await ui('boardQuery').fill('#3');
  const card = desktop.locator('#columns [data-column=hold] .team-card');
  await card.getByRole('button',{name:'移动',exact:true}).click();
  await ui('team-column').selectOption('todo');
  await ui('team-brief').fill('独立复核前只交付文本候选');
  const [move] = await Promise.all([desktop.waitForResponse(origin+'/api/team'),ui('teamSubmit').click()]);
  assert.equal(move.status(),200);
  const released = (await inspect()).items[2];
  assert.equal(released.plan.held,false);
  assert.equal(released.detail,before.items[2].detail);
  assert.equal(released.plan.brief,'独立复核前只交付文本候选');
  await command('pause');
  await phone.locator('#planningHold').filter({hasText:'停令'}).waitFor();
  await phone.locator('#planningOpen').click();
  assert(await phone.locator('#teamSubmit').isDisabled());
  assert(await phone.locator('#team-groups').isHidden());
  await phone.locator('#teamCancel').click();
  await desktop.locator('nav [data-page="ops"]').click();
  await desktop.locator('#ops [data-op="backup"]').click();
  await ui('confirm').click();
  await ui('resultText').filter({hasText:'backups/receipt-'}).waitFor();
  assert((await ui('resultText').innerText()).includes('backups/receipt-'+log.backups[0]));
  await desktop.waitForResponse(origin+'/api/status');
  assert.equal(log.backups.length,1);
  assert.equal(log.orders.length,1);
  assert.deepEqual(log.errors,[]);
  assert.deepEqual((await inspect()).team.planning.groups,[4,1,3]);
}

async function checkVerifier(browser,origin,call,team,command,inspect){
  await command('resume');
  await team('resource_center',{op:'register',name:'builder',mode:'logical',unit:'slot',capacity:1,online:true,evidence:'isolated test'});
  await team('resource_center',{op:'fault',pool:'builder',generation:1,cause:'offline',evidence:'isolated test'});
  for (const role of [4,5]) {
    await team('inbox',{op:'inbox_role',role,active:true,groups:['review']});
    await call('seat',{op:role===4?'issue':'observe',actor:role});
  }
  const log={errors:[],repairs:[]};
  const page=await client(browser,origin,call,1040,log);
  await page.locator('#resourceTab').click();
  const detail=page.locator('#resourceDetail');
  await detail.getByRole('button',{name:'提请复验 #1',exact:true}).click();
  const pick=page.locator('#team-verifier');
  assert.deepEqual(await pick.locator('option').allTextContents(),['请选择岗位','岗位 4']);
  await pick.selectOption('4');
  await page.locator('#team-evidence').fill('isolated trial');
  const [reply]=await Promise.all([page.waitForResponse(origin+'/api/team'),page.locator('#teamSubmit').click()]);
  assert.equal(reply.status(),200);
  const ticket=(await reply.json()).result.ticket;
  assert(ticket>0);
  await detail.getByText('岗位 4 持票 '+ticket,{exact:false}).first().waitFor();
  await call('seat',{op:'revoke',actor:4});
  await detail.getByText('暂无可指派',{exact:false}).first().waitFor();
  assert.equal(await detail.getByRole('button',{name:'提请复验 #1',exact:true}).count(),0);
  assert.equal(log.repairs.length,1);
  assert.deepEqual(log.errors,[]);
  assert.deepEqual((await inspect()).team.repair_verifiers,[]);
  console.log('PASS browser: writable seat only, bound ticket and immediate removal on revocation.');
}

async function main() {
  assert.equal(process.argv.length,3,'Pass only a test host executable');
  const exe = fs.realpathSync(process.argv[2]);
  assert(fs.statSync(exe).isFile());
  const parent = fs.realpathSync(os.tmpdir());
  const work = fs.mkdtempSync(path.join(parent,'workflow-s79-order-'));
  const root = path.join(work,'source'), pilot = path.join(work,'pilot');
  const opts = {cwd:work, windowsHide:true, stdio:'ignore'};
  let host, exited, browser, stop;
  try {
    const port = await freePort(), origin = 'http://127.0.0.1:'+port;
    fs.mkdirSync(root);
    execFileSync(exe,['init',pilot,'pilot',root,'f'.repeat(40),String(port),exe],opts);
    const cfg = JSON.parse(fs.readFileSync(path.join(pilot,'config.json'),'utf8'));
    assert(cfg.mode==='pilot' && cfg.root===root && cfg.codex===exe && cfg.port===port);
    host = spawn(exe,['serve',pilot],opts);
    exited = once(host,'exit');
    const headers = {'X-Workflow-Access':cfg.access, Origin:origin, 'Content-Type':'application/json'};
    async function call(api, body) {
      const res = await fetch(origin+'/api/'+api,{headers,method:body?'POST':'GET',body:JSON.stringify(body),
        redirect:'error',signal:AbortSignal.timeout(60000)});
      assert.equal(res.status,200,'pilot '+api+' '+(body?.body?.op||body?.op||''));
      return res.json();
    }
    const command = (op,fields) => call('command',{request:randomUUID(),op,...fields});
    const team = async (area,body) => call('team',{request:randomUUID(),expected:(await call('status')).team.version,area,body});
    async function inspect() {
      const s = await call('status');
      const g = s.team.gateway.codex;
      assert.deepEqual([g.enabled,g.pending,g.used,g.remaining],[false,null,0,null]);
      assert.deepEqual([s.executor_seat.state,s.executor_seat.occupied,s.busy],['free',0,false]);
      assert.deepEqual(s.team.command_center.permits,[]);
      assert.deepEqual(s.items.map(j=>[j.id,j.group]),[[1,1],[2,1],[3,3],[4,4]]);
      assert(s.items.every(j=>j.state==='queued' && !j.run && !j.attempt));
      assert.deepEqual(fs.readdirSync(path.join(pilot,'runs')),[]);
      assert.deepEqual(fs.readdirSync(root),[]);
      return s;
    }
    for (let i=0;i<100 && host.exitCode===null;i++) {
      try {
        const s = await call('status');
        assert(s.mode==='pilot' && s.pid===host.pid && s.root===root && !s.items.length);
        headers['X-Workflow-Token'] = s.token;
        stop = () => command('stop');
        break;
      } catch (error) {
        if (error.cause?.code!=='ECONNREFUSED') throw error;
        await delay(100);
      }
    }
    assert(stop,'pilot not ready');
    await command('new',{title:'多项目标',detail:'分组核对\n- 第一项\n- 第二项'});
    for (const title of ['含前置的挂起目标','独立目标']) await command('new',{title,detail:'隔离排程核对'});
    await team('resource_center',{op:'depend',job:3,after:[2],reason:'核对跨组前置'});
    await team('board',{op:'move',id:3,version:(await inspect()).items[2].plan.version,column:'hold'});
    browser = await chromium.launch({channel:'chrome',headless:true,chromiumSandbox:true,
      args:['--disable-background-networking','--no-proxy-server','--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1']});
    await exercise(browser,origin,call,team,command,inspect);
    if ((await inspect()).team.repair_verifiers) await checkVerifier(browser,origin,call,team,command,inspect);
  } finally {
    try { await browser?.close(); }
    finally {
      try {
        if (host?.pid && host.exitCode===null && !host.signalCode) {
          try { if (stop) await stop(); }
          finally {
            const fallback = setTimeout(()=>host.kill(),60000);
            try { assert.equal((await exited)[0],0,'pilot shutdown'); }
            finally { clearTimeout(fallback); }
          }
        }
      } finally {
        assert(path.dirname(work)===parent && path.basename(work).startsWith('workflow-s79-order-'));
        assert.equal(fs.realpathSync(work),work);
        fs.rmSync(work,{recursive:true,maxRetries:5,retryDelay:150});
      }
    }
  }
  console.log('S79 order UI passed. Four tickets, three goals, one signed change, stale draft, hold, stop gate, proposed keys and simulated backup reply loss. Zero dispatches.');
}

main().catch(error=>{
  console.error(error.name,error.message.split('\n')[0],error.stack.split('\n').find(s=>s.includes('s79_order_ui.cjs')));
  process.exitCode=1;
});
