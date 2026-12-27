'use strict';

// In-memory prototype only. Use a fresh offline context for each screen width.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

async function exercise(browser, html, viewport) {
  const context = await browser.newContext({
    viewport, offline: true, permissions: [], serviceWorkers: 'block', locale: 'zh-CN',
    reducedMotion: 'reduce', acceptDownloads: false,
  });
  context.setDefaultTimeout(5000);
  const faults = [];
  try {
    await context.route('**/*', route => { faults.push('network'); return route.abort(); });
    const page = await context.newPage();
    context.on('page', () => faults.push('popup'));
    page.on('pageerror', error => faults.push(error.message));
    page.on('console', item => { if (item.type() === 'error') faults.push(item.text()); });
    page.on('download', () => faults.push('unexpected download'));
    await page.setContent(html);
    assert.equal(await page.evaluate(() => navigator.onLine), false);
    const demo = page.locator('#demo');
    const button = key => demo.locator('[data-resource="' + key + '"]');
    const click = async (...keys) => { for (const key of keys) await button(key).click(); };
    const step = n => page.locator('#nav button').nth(n - 1).click();
    const segments = new Set();
    const check = async pattern => {
      const body = await demo.innerText();
      assert.match(body, pattern);
      for (const match of body.matchAll(/S77[A-J]/g)) segments.add(match[0]);
      assert.equal(await page.evaluate(() => [document.documentElement, ...document.querySelectorAll('#zones,#nav,#demo,.resources .ticket,.resources .focusbox')]
        .every(el => el.scrollWidth <= el.clientWidth + 1)), true, 'horizontal overflow ' + pattern);
      assert.deepEqual(faults, []);
    };
    const verify = async pattern => assert.match(await demo.locator('[role="status"]').innerText(), pattern);

    await page.getByRole('button', { name: /^资源管理中心/ }).click();
    assert.equal(await page.locator('#nav button').count(), 5);
    assert.equal(await page.locator('#spec').getAttribute('href'), 's77.md');
    assert.match(await page.locator('#standfirst').innerText(), /离线模拟.*S7d/);
    await check(/待登记 · 无容量记录/);
    await page.locator('#note').fill('R 只核一次');
    await click('submit');
    await verify(/#41 等待资源，新增预留 0.*#42 无关任务先行/);
    await click('job41');
    await check(/R 待主控登记、S1 由 #42 持有/);
    await check(/无材料自检/);
    assert.equal(await button('poolS1').count(), 3);
    await click('poolR');
    assert.equal(await page.locator('#note').inputValue(), 'R 只核一次');
    assert(await button('permit').isDisabled());
    await click('register', 'again');
    await verify(/R-add 已处理/);
    await check(/已登记，主控仍需核准使用/);
    await click('permit', 'again', 'tab2');
    await verify(/R-use 已处理/);
    await check(/S1 由 #42 持有/);
    await check(/B1 预扣 0 次 · 已结算 0 次/);
    await click('cycle');
    await verify(/#41 → #43 → #41 成环/);
    await click('docs');
    await verify(/#41 原单自动实领 OP41/);
    assert(await button('docs').isDisabled());
    await check(/前置 #41 尚未签收/);
    await click('replay');
    await verify(/OP42 已处理/);
    await check(/B1 预扣 1 次 · 已结算 0 次/);
    await step(1);
    await click('poolB1');
    await check(/工程剩余 0 次，#41 制作剩余 0 次/);
    await step(4);
    await click('lost', 'grant');
    await check(/在途待核/);
    await check(/在途 1 · 结算 0 次/);
    await click('settle');
    await check(/待自检授权/);
    assert(await button('settle').isDisabled());
    await step(5);
    await check(/OP41 原件核实/);
    assert.equal(await demo.locator('.mlog li').filter({ hasText: '原单自动实领' }).count(), 1);

    // Release while a grant, a stop order, maintenance and a stale observation all block #41.
    await click('reset', 'submit', 'detect', 'maintenance', 'fault', 'fault', 'preview');
    await check(/待核故障 1 · 本次上报 2 条/);
    await check(/同因追加证据，不重复通知/);
    await check(/1 单在途未清。禁止切换/);
    await step(4);
    await click('delegate');
    await verify(/拒绝转授/);
    await click('stop', 'grant');
    await step(1);
    await click('register', 'permit', 'tab2', 'docs');
    await check(/原单停令、委托已撤销、D1 维护中、M1 样本过期/);
    await step(4);
    await click('grant', 'stop');
    await step(5);
    await click('maintenance');
    await check(/B1 预扣 0 次/);
    await click('repair');
    await verify(/#41 原单自动实领 OP41/);
    await click('fault');
    await verify(/F2/);
    await check(/待核故障 1 · 本次上报 1 条/);

    // Request cooperative preemption only when returning D1 will satisfy the whole group.
    await click('conflict', 'submit');
    await step(4);
    assert(await button('ask').isDisabled());
    await click('tab2', 'docs', 'tab3', 'critical', 'ask');
    await verify(/拒绝抢占/);
    assert(await button('release').isDisabled());
    await click('critical', 'ask', 'seal');
    await check(/待核释放/);
    await check(/B1 预扣 0 次/);
    await click('release');
    await verify(/#41 原单自动实领 OP41/);
    await click('tab2', 'replay');
    await verify(/D1-10 已处理/);
    await click('tab3', 'lost');
    assert(await button('resume').isDisabled());
    await click('settle', 'resume', 'stale');
    await verify(/拒绝旧栅栏 10/);
    await step(1);
    await check(/当前栅栏 12/);
    await step(5);
    await check(/按 K40 复核后重新竞争/);
    assert.deepEqual([...segments].sort(), [...'ABCDEFGHIJ'].map(letter => 'S77' + letter));
    assert.equal(page.url(), 'about:blank');
    return { ...viewport, stages: 5, segments: segments.size, scenarios: 3, faults };
  } finally {
    await context.close();
  }
}

async function main() {
  const html = fs.readFileSync(path.join(__dirname, '../docs/design/index.html'), 'utf8');
  const executablePath = [
    ...[process.env.ProgramFiles, process.env['ProgramFiles(x86)']].filter(Boolean).flatMap(d =>
      ['Google/Chrome/Application/chrome.exe', 'Microsoft/Edge/Application/msedge.exe'].map(p => path.join(d, p))),
    '/usr/bin/chromium', '/usr/bin/google-chrome',
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', chromium.executablePath(),
  ].find(f => fs.existsSync(f));
  if (!executablePath) throw Error('Browser unavailable');
  const browser = await chromium.launch({ executablePath, headless: true, chromiumSandbox: true,
    args: ['--disable-background-networking', '--disable-component-update', '--disable-sync',
      '--disable-extensions', '--host-resolver-rules=MAP * ~NOTFOUND'] });
  try {
    const results = [];
    for (const viewport of [{ width: 320, height: 640 }, { width: 1280, height: 800 }]) {
      results.push(await exercise(browser, html, viewport));
    }
    console.log(JSON.stringify(results));
  } finally {
    await browser.close();
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
