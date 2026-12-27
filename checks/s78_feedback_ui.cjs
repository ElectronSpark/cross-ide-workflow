'use strict';

// node checks/s78_feedback_ui.cjs [PATH_TO_TEST_WORKFLOW_EXE]
// Offline projection only. If supplied, the binary must embed the page under test.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const {chromium} = require('playwright');

const html = fs.readFileSync(path.join(__dirname, '../crates/workflow-host/src/office.html'), 'utf8');
if (process.argv[2]) assert(fs.readFileSync(process.argv[2]).includes(html), 'office.html differs from test binary');

async function exercise(browser, width) {
  const context = await browser.newContext({offline:true, serviceWorkers:'block', acceptDownloads:true,
    locale:'zh-CN', viewport:{width, height:800}});
  const tab = await context.newPage(), faults = [];
  tab.setDefaultTimeout(5000);
  tab.on('pageerror', error => faults.push(error.message));
  tab.on('request', request => faults.push(request.method()));
  await tab.setContent(html);
  const snapshot = {
    version:'5.test', build:'synthetic-build', project:'S78E', root:'/fixture/private',
    items:[{id:1, group:1, title:'隔离工单', detail:'合成材料不得自动导出', state:'queued', phase:'work', attempt:0}],
    team:{version:1, command_center:{notices:[], unread:0, requests:[], answers:[], turns:[], permits:[]},
      design:{records:[]}, resource_center:{version:1, seat:{name:'合成执行席'}, budget:{used:0},
        totals:{pools:0, online:0, held:0, blocked:0}, dependencies:{reverse:{}, current:[], history:[]},
        pools:[], leases:[], grants:[], incidents:[], queue:[], cycle:[], proposals:[], events:[]}}
  };
  await tab.evaluate(data => {
    state = data;
    access = 'synthetic-access';
    token = 'synthetic-token';
    online = true;
    show('pairing', false);
    notice('network', '');
    renderQueue();
    renderCommandCenter(state.team.command_center);
    renderDesign();
    renderResources();
  }, snapshot);
  const ui = selector => tab.locator(selector);
  const go = name => ui('nav [data-page="' + name + '"]').click();
  const select = label => ui('#topic').selectOption({label});
  const pending = async value => {
    assert.equal(await ui('#feedbackPending').isVisible(), value);
    assert.equal(await tab.evaluate(() => !window.dispatchEvent(new Event('beforeunload', {cancelable:true}))), value);
  };
  async function verify({topic, vote, note}) {
    assert.equal(await ui('#topic option:checked').textContent(), topic);
    assert.equal(await ui('#vote').inputValue(), vote);
    assert.equal(await ui('#note').inputValue(), note);
    assert(await tab.evaluate(() => [...document.querySelectorAll('html, #feedback, #feedback .panel, nav')]
      .every(e => e.scrollWidth <= e.clientWidth + 1)));
  }
  async function exported(selector, feedback) {
    const [file] = await Promise.all([tab.waitForEvent('download'), ui(selector).click()]);
    const data = JSON.parse(fs.readFileSync(await file.path(), 'utf8'));
    assert.equal(data.time, new Date(data.time).toISOString());
    assert.equal(file.suggestedFilename(), 'workflow-feedback-' + data.time.slice(0, 10) + '.json');
    assert.deepEqual(data, {version:snapshot.version, build:snapshot.build, time:data.time, feedback});
    await file.delete();
    await pending(false);
  }
  const pages = ['commandCenter', 'design', 'resources'];
  const expected = [
    {topic:'指挥与审批', vote:'需要调整', note:'审批意见\n保留换行'},
    {topic:'设计中心', vote:'未评议', note:'<strong>设计意见</strong>'},
    {topic:'资源管理中心', vote:'建议采用', note:'资源意见'}
  ];
  await pending(false);
  for (const [i, page] of pages.entries()) {
    await go(page);
    await pending(i > 0);
    await go('feedback');
    const {topic, vote, note} = expected[i];
    await verify({topic, vote:'未评议', note:''});
    if (!i) {
      await ui('#note').fill('  ');
      await pending(false);
      assert(await ui('#download').isDisabled());
    }
    await ui('#vote').selectOption({label:vote});
    await ui('#note').fill(note);
    await pending(true);
  }
  for (const row of expected) {
    await select(row.topic);
    await verify(row);
  }
  // History restores a manual topic choice without putting text in browser history.
  await select(expected[1].topic);
  await tab.goBack();
  await ui('#resources').waitFor();
  await tab.goForward();
  await ui('#feedback').waitFor();
  await verify(expected[1]);
  await go('ops');
  await tab.goBack();
  await ui('#feedback').waitFor();
  await verify(expected[1]);
  await tab.goForward();
  await ui('#ops').waitFor();
  await pending(true);
  const prompt = tab.waitForEvent('dialog');
  await tab.close({runBeforeUnload:true});
  const dialog = await prompt;
  assert.equal(dialog.type(), 'beforeunload');
  await dialog.dismiss();
  await go('feedback');
  await verify({topic:'运行维护', vote:'未评议', note:''});
  await exported('#download', expected);
  await select(expected[0].topic);
  await verify(expected[0]);
  await ui('#note').fill('改动');
  await pending(true);
  await ui('#note').fill(expected[0].note);
  await pending(false);
  // Pairing failure offers the same local export while the editor is hidden.
  await select('运行维护');
  await ui('#vote').selectOption({label:'暂缓'});
  await go('ops');
  await pending(true);
  await tab.evaluate(() => { denied = true; disconnected('403'); });
  await exported('#pairExport', [...expected, {topic:'运行维护', vote:'暂缓', note:''}]);
  assert.deepEqual(await tab.evaluate(() => state), snapshot);
  assert.deepEqual(faults, []);
  await context.close();
}

async function main() {
  const browser = await chromium.launch({channel:'chrome', headless:true, chromiumSandbox:true,
    args:['--disable-background-networking', '--no-proxy-server', '--host-resolver-rules=MAP * ~NOTFOUND']});
  try {
    for (const width of [1280, 360]) await exercise(browser, width);
    console.log('S78E offline feedback passed. Navigation, history, unload warning, both local exports, zero requests.');
  } finally {
    await browser.close();
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
