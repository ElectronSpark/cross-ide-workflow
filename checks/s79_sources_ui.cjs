'use strict';

// node checks/s79_sources_ui.cjs PATH_TO_TEST_WORKFLOW_EXE
// Only a fresh pilot. Invalid histories are browser projections, never ledger edits.
const assert = require('node:assert/strict');
const {spawn, execFileSync} = require('node:child_process');
const {randomUUID, createHash} = require('node:crypto');
const {once} = require('node:events');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const {setTimeout: delay} = require('node:timers/promises');
const {chromium} = require('playwright');

async function freePort() {
  const socket = net.createServer().listen(0, '127.0.0.1');
  await once(socket, 'listening');
  const port = socket.address().port;
  await new Promise(resolve => socket.close(resolve));
  assert(port >= 1024 && port !== 17836);
  return port;
}

async function seed(call) {
  const mutate = async (body,status = 200) => call('team',{
    request:randomUUID(), area:'design', expected:(await call('status')).team.version, body,
  },status);
  const draft = {title:'同名试样',need:'按编号核对原始材料',exclude:'无实施授权',criteria:'C1 | 只读定位'};
  for (const source of ['roadmap/S7d','roadmap/S78A','pilot/S7D','roadmap/missing','ROADMAP/S7A'])
    await mutate({...draft,source,op:'create'});
  await mutate({...draft,source:'roadmap/S7D',op:'create'},409);
  await mutate({...draft,id:1,revision:1,op:'revise',need:'第二版材料',reason:'测试按原版返回'});
  const s = await call('status');
  assert.equal(s.team.design.records.length,5);
  assert.equal(s.team.design.records[0].source,'roadmap/S7d');
  assert.equal(s.team.design.records[0].versions.length,2);
  return s;
}

async function exercise(browser, width, origin, call) {
  const page = await browser.newPage({viewport:{width,height:800},serviceWorkers:'block',
    acceptDownloads:false,permissions:[],locale:'zh-CN',reducedMotion:'reduce'});
  const errors = [];
  const ui = selector => page.locator(selector);
  page.on('pageerror',error => errors.push(error.name));
  page.setDefaultTimeout(12000);
  let overlay = null;
  await page.route('**/*',async route => {
    const req = route.request(), url = new URL(req.url());
    if (url.origin === origin) {
      if (req.method()==='POST' && url.pathname==='/api/pair') return route.continue();
      if (req.method()==='GET' && ['/', '/api/status', '/favicon.ico'].includes(url.pathname)) {
        if (overlay && url.pathname==='/api/status') {
          const response = await route.fetch(), data = await response.json();
          overlay(data.team);
          return route.fulfill({response,json:data});
        }
        return route.continue();
      }
    }
    errors.push('unexpected request');
    return route.abort();
  });
  await page.goto(origin+'/');
  const [pair] = await Promise.all([page.waitForResponse(origin+'/api/pair'),ui('#pairStart').click()]);
  assert.equal(pair.status(),202);
  const code = await ui('#pairCode').textContent();
  assert(/^[a-f0-9]{20}$/.test(code));
  await call('approve-browser',{code});
  await ui('#designTab').click();
  const selected = async (area,id) => {
    await ui('nav [aria-current=page][data-page='+area+']').waitFor();
    const current = ui('#'+area+'List button[aria-pressed=true] .mono');
    assert.equal(await current.innerText(),id);
    assert.equal(await ui('#'+area+'Detail').evaluate(node =>
      node.scrollWidth <= node.clientWidth+1 && document.documentElement.scrollWidth <= innerWidth+1),true);
    assert.equal(page.url(),origin+'/');
  };
  await ui('#designQuery').fill('同名试样');
  assert.equal(await ui('#designList button').count(),5);
  await ui('#designList button').filter({hasText:'roadmap/S7d'}).first().click();
  await ui('#designRevision').selectOption('1');
  assert.equal(await ui('#designBody [data-plan-id="S7D"]').count(),1,'case variant must link to S7D');
  assert.equal(await ui('#designBody [data-plan-id]').count(),1);
  await ui('#designBody [data-plan-id="S7D"]').click();
  await selected('plan','S7D');
  await ui('#phase').selectOption('S7d');
  await ui('#planSearch').fill('s7d');
  await ui('#planList button').filter({has:page.getByText('S7D',{exact:true})}).click();
  await ui('#planDetail [data-design-id="1"]').click();
  await selected('design','#1');
  assert.equal(await ui('#designRevision').inputValue(),'2');
  await page.goBack();
  await selected('plan','S7D');
  assert.equal(await ui('#phase').inputValue(),'S7d');
  assert.equal(await ui('#planSearch').inputValue(),'s7d');
  await page.goBack();
  await selected('design','#1');
  assert.equal(await ui('#designRevision').inputValue(),'1');
  assert.equal(await ui('#designQuery').inputValue(),'同名试样');
  assert((await ui('#designBody').innerText()).includes('按编号核对原始材料'));
  for (const id of [2,3,4,5]) {
    await ui('#designQuery').fill('#'+id);
    await selected('design','#'+id);
    assert.deepEqual(await ui('#designBody [data-plan-id]').evaluateAll(rows=>rows.map(r=>r.dataset.planId)),
      id===2?['S78A']:[]);
  }
  await ui('#designQuery').fill('#999');
  assert.equal(await ui('#designBody h2, #designBody [data-plan-id]').count(),0);
  await ui('#designQuery').fill('同名试样');
  assert.equal(await ui('#designList button[aria-pressed=true], #designBody h2').count(),0);
  await ui('#designQuery').fill('#1');
  await ui('#designRevision').selectOption('1');
  await ui('#designBody [data-plan-id="S7D"]').click();
  // Simulate a legacy catalog with two case aliases, and a missing historical version.
  const conflict = team => {
    const plan = team.portfolio.rows.find(row=>row.id==='S7D');
    team.design.records[2].source='roadmap/S7D';
    plan.source_ids=[1,3];
    team.portfolio.rows.push({...plan,id:'s7d'});
    team.design.records[0].versions.shift();
  };
  overlay = conflict;
  await ui('#refresh').click();
  await ui('#planList button').nth(1).waitFor();
  await page.goBack();
  await ui('#designBody').getByText(/失效/).waitFor();
  assert.equal(await ui('#designBody h2, #designBody [data-plan-id]').count(),0);
  await ui('#designList button').first().click();
  assert.deepEqual(await ui('#designBody [data-plan-id]').evaluateAll(rows=>rows.map(r=>r.dataset.planId)),['S7D','s7d']);
  await ui('#designBody [data-plan-id="s7d"]').click();
  await selected('plan','s7d');
  // The reverse direction also needs an explicit choice, even for identical titles.
  const candidates = ui('#planDetail [data-design-id]');
  assert.deepEqual(await candidates.evaluateAll(rows=>rows.map(r=>r.dataset.designId)),['1','3']);
  await ui('#planDetail [data-design-id="3"]').click();
  await selected('design','#3');
  assert.equal(await ui('#designQuery').inputValue(),'#3');
  overlay = team => {
    conflict(team);
    team.design.records.splice(2,1);
  };
  await ui('#refresh').click();
  await ui('#designBody').getByText(/失效/).waitFor();
  assert.equal(await ui('#designBody h2, #designBody [data-plan-id]').count(),0);
  await page.goBack();
  await selected('plan','s7d');
  assert.deepEqual(await candidates.evaluateAll(rows=>rows.map(r=>r.dataset.designId)),['1']);
  assert.match(await ui('#planDetail').innerText(),/需求 #3 链接已失效/);
  // A vanished selected ID must never fall through to the single remaining alias.
  overlay = null;
  await ui('#refresh').click();
  await ui('#planDetail').getByText(/清单 s7d 链接已失效/).waitFor();
  assert.equal(await ui('#planDetail h2, #planDetail [data-design-id]').count(),0);
  assert.deepEqual(errors,[]);
  await page.close();
}

async function main() {
  assert.equal(process.argv.length,3,'Pass only a test host executable');
  const exe = fs.realpathSync(process.argv[2]), parent = fs.realpathSync(os.tmpdir());
  const binary = fs.readFileSync(exe);
  console.log('Test host SHA-256',createHash('sha256').update(binary).digest('hex'));
  const work = fs.mkdtempSync(path.join(parent,'workflow-s79-sources-'));
  const root = path.join(work,'source'), pilot = path.join(work,'pilot');
  const opts = {cwd:work,windowsHide:true,stdio:'ignore'};
  let host, exited, browser, stop;
  try {
    const port = await freePort(), origin = 'http://127.0.0.1:'+port;
    fs.mkdirSync(root);
    execFileSync(exe,['init',pilot,'pilot',root,'f'.repeat(40),String(port),exe],opts);
    const cfg = JSON.parse(fs.readFileSync(path.join(pilot,'config.json'),'utf8'));
    assert(cfg.mode==='pilot' && cfg.root===root && cfg.codex===exe && cfg.port===port);
    host = spawn(exe,['serve',pilot],opts);
    exited = once(host,'exit');
    const headers = {'X-Workflow-Access':cfg.access,Origin:origin,'Content-Type':'application/json'};
    async function call(api,body,status=200) {
      const response = await fetch(origin+'/api/'+api,{headers,method:body?'POST':'GET',
        body:JSON.stringify(body),redirect:'error',signal:AbortSignal.timeout(30000)});
      assert.equal(response.status,status,'pilot '+api);
      return response.json();
    }
    for(let i=0;i<100 && host.exitCode===null;i++) {
      try {
        const s = await call('status');
        assert(s.mode==='pilot' && s.pid===host.pid && s.root===root && !s.items.length);
        headers['X-Workflow-Token'] = s.token;
        stop = () => call('command',{request:randomUUID(),op:'stop'});
        break;
      } catch(error) {
        if (error.cause?.code!=='ECONNREFUSED') throw error;
        await delay(100);
      }
    }
    assert(stop,'pilot not ready');
    // Check the page embedded in this build, including when running an older comparison.
    const page = await fetch(origin+'/',{redirect:'error',signal:AbortSignal.timeout(30000)});
    assert.equal(page.status,200);
    const html = (await page.text()).replace(/<(style|script) nonce="[a-f0-9]+">/g,'<$1>');
    assert(html.includes('<script>') && binary.includes(Buffer.from(html)));
    const before = await seed(call);
    browser = await chromium.launch({channel:'chrome',headless:true,chromiumSandbox:true,
      args:['--disable-background-networking','--no-proxy-server','--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1']});
    for (const width of [1280,360]) await exercise(browser,width,origin,call);
    const after = await call('status');
    assert.equal(after.team.version,before.team.version);
    assert.deepEqual(after.team.design,before.team.design);
    assert.deepEqual(after.team.portfolio,before.team.portfolio);
    const links = after.team.portfolio.rows.filter(r=>r.source_ids.length).map(r=>[r.id,r.source_ids]);
    assert.deepEqual(links,[['S78A',[2]],['S7D',[1]]]);
    assert.equal(after.team.gateway.codex.used,0);
    assert.equal(after.executor_seat.occupied,0);
    assert.deepEqual(after.items,[]);
    assert.deepEqual(fs.readdirSync(path.join(pilot,'runs')),[]);
  } finally {
    try { await browser?.close(); }
    finally {
      try {
        if (host?.pid && host.exitCode===null && !host.signalCode) {
          try { if(stop) await stop(); }
          finally {
            const fallback=setTimeout(()=>host.kill(),30000);
            try { assert.equal((await exited)[0],0,'pilot shutdown'); }
            finally { clearTimeout(fallback); }
          }
        }
      } finally {
        assert(path.dirname(work)===parent && path.basename(work).startsWith('workflow-s79-sources-'));
        assert.equal(fs.realpathSync(work),work);
        fs.rmSync(work,{recursive:true,maxRetries:5,retryDelay:150});
      }
    }
  }
  console.log('PASS #47 pilot HTTP and 1280/360 browser navigation. Simulated alias conflict and lost version. No dispatch.');
}

main().catch(error=>{
  console.error(error.name,error.message.split('\n')[0],error.stack.split('\n').find(s=>s.includes('s79_sources_ui.cjs')));
  process.exitCode=1;
});
