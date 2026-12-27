'use strict';

// node checks/s78_notices_ui.cjs [PATH_TO_TEST_WORKFLOW_EXE]
// Offline browser projection. When supplied, the test binary must embed this exact page.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const html = fs.readFileSync(path.join(__dirname, '../crates/workflow-host/src/office.html'), 'utf8');
if (process.argv[2]) assert(fs.readFileSync(process.argv[2]).includes(html), 'office.html differs from test binary');

function fixture() {
  const items = [1, 41].map(id => ({id, group:1, title:'合成工单 ' + id, state:'queued',
    phase:'work', attempt:0, run:0, detail:'原工单定位'}));
  // Two orders share one goal. Interleave their records and include a grant with no job.
  const notices = Array.from({length:163}, (_, i) => {
    const id = i + 1, job = id === 14 ? null : id % 2 ? 41 : 1;
    return {id, job, read:id <= 13, group:job ? 1 : null, kind:job ? 'answer' : 'permit',
      source:id + 300, time:1700000000 + id, text:'合成通知 ' + id};
  });
  const request = {id:13, job:1, affected:[1, 41], group:1, kind:'dispatch', active:true, approval:'approval',
    phase:'work', attempt:1, run:0, title:'合成申请', key:'a'.repeat(64), reason:'未核准'};
  return {items, project:'S78C', team:{version:37,
    gateway:{epoch:1, codex:{groups:[], version:1, enabled:false, remaining:null, pending:null}},
    command_center:{notices, unread:150, requests:[request], answers:[], turns:[], permits:[]}}};
}

async function exercise(browser, width) {
  const context = await browser.newContext({viewport:{width, height:800}, offline:true,
    serviceWorkers:'block', reducedMotion:'reduce', locale:'zh-CN'});
  const faults = [];
  const tab = await context.newPage();
  tab.on('pageerror', error => faults.push(error.message));
  tab.on('request', r => faults.push(r.method()));
  tab.setDefaultTimeout(5000);
  await tab.setContent(html);
  const snapshot = fixture();
  await tab.evaluate(data => {
    state = data;
    online = true;
    show('pairing', false);
    notice('network', '');
    renderQueue();
    renderCommandCenter(state.team.command_center);
  }, snapshot);
  assert.match(await tab.locator('#counts').innerText(), /排队 2/);
  await tab.locator('#workApprovals').getByRole('button', {name:'待我批准 1'}).click();
  assert(await tab.locator('#approvalActive [data-reply="13"]').evaluate(button => button === document.activeElement));
  assert.match(await tab.locator('#jumpApproval').innerText(), /待我批准 1/);
  assert.match(await tab.locator('#jumpNotices').innerText(), /未读 150/);
  for (const [shortcut, target] of [['jumpApproval', 'approvalActive'], ['jumpPermit', 'permitPanel'],
    ['jumpNotices', 'noticePanel']]) {
    await tab.evaluate(() => scrollTo(0, 0));
    const button = tab.locator('#' + shortcut);
    assert(await button.evaluate(b => b.getBoundingClientRect().bottom <= innerHeight));
    await button.click();
    assert(await tab.locator('#' + target).evaluate(node => node === document.activeElement &&
      node.getBoundingClientRect().top < innerHeight));
  }
  assert(await tab.evaluate(() => ['approvalActive', 'permitPanel'].every(id =>
    document.getElementById(id).getBoundingClientRect().bottom <= document.getElementById('noticePanel').getBoundingClientRect().top)));
  const inbox = tab.locator('#noticeInbox'), past = tab.locator('#noticePast');
  const ids = area => area.locator('[data-notice]').evaluateAll(rows => rows.map(r => +r.dataset.notice));
  const next = area => area.getByRole('button', {name:'下一页'});
  const unread = snapshot.team.command_center.notices.filter(n => !n.read).reverse();
  const expected = [41, 1, null].flatMap(job => unread.filter(n => n.job === job).map(n => n.id));
  assert.equal(await tab.locator('#noticeUnread').textContent(), '150');
  assert.equal(await inbox.locator('[data-notice-job]').count(), 1);
  assert.match(await inbox.locator('h3').innerText(), /工单 #41/);
  assert.equal(await past.isVisible(), false);
  await tab.locator('#noticeHistory summary').click();
  await next(past).click();
  assert.equal((await ids(past)).length, 3);
  assert.equal(await past.locator('[data-read="false"], [data-notice-read]').count(), 0);
  await next(inbox).click();
  // Re-render from the same snapshot, as for a filter change or a status refresh.
  await tab.evaluate(() => renderCommandCenter(state.team.command_center));
  assert.deepEqual(await ids(inbox), expected.slice(10, 20));
  assert.equal((await ids(past)).length, 3);
  assert(await past.isVisible());
  for (const [selector, numbers] of [['#noticeRead', expected.slice(10, 20)],
    ['[data-notice-read="' + expected[10] + '"]', [expected[10]]]]) {
    await tab.locator(selector).click();
    assert.deepEqual(await tab.evaluate(() => edit.fixed), {op:'read', ids:numbers});
    await tab.locator('#teamCancel').click();
  }
  await inbox.getByRole('button', {name:'上一页'}).click();
  const seen = [];
  for (let i = 0; i < 15; i++) {
    const rows = await ids(inbox);
    assert.equal(rows.length, 10);
    seen.push(...rows);
    assert.equal(await inbox.locator('[data-read="true"]').count(), 0);
    if (i === 0) {
      const row = inbox.locator('[data-notice="163"]');
      assert.match(await row.innerText(), /来源 463/);
      await row.getByRole('button', {name:'查看原工单 #41'}).click();
      assert.equal(await tab.locator('#workDetail h2').innerText(), '合成工单 41');
      await tab.locator('#commandTab').click();
    }
    if (i < 14) await next(inbox).click();
  }
  assert.deepEqual(seen, expected);
  assert(await next(inbox).isDisabled());
  assert.equal(await inbox.locator('[data-notice="14"] button').count(), 1);
  assert.match(await inbox.locator('[data-notice-job="null"] h3').innerText(), /未指定工单/);
  assert.equal(await tab.locator('#noticeUnread').textContent(), '150');
  assert.deepEqual(await tab.evaluate(() => state), snapshot);
  assert(await tab.evaluate(() => [...document.querySelectorAll('html, #noticePanel, [data-notice]')]
    .every(e => !e.clientWidth || e.scrollWidth <= e.clientWidth + 1)));
  assert.deepEqual(faults, []);
  await context.close();
}

async function main() {
  const browser = await chromium.launch({channel:'chrome', headless:true, chromiumSandbox:true,
    args:['--disable-background-networking', '--no-proxy-server', '--host-resolver-rules=MAP * ~NOTFOUND']});
  try {
    for (const width of [1280, 360]) await exercise(browser, width);
    console.log('S78C offline browser passed. 150 unread, independent history, original IDs, no requests.');
  } finally {
    await browser.close();
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
