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
    const button = key => demo.locator('[data-wb="' + key + '"]');
    const input = key => demo.locator('[data-wb-input="' + key + '"]');
    const select = (key, value) => demo.locator('[data-wb-select="' + key + '"]').selectOption(String(value));
    const click = async (...keys) => { for (const key of keys) await button(key).click(); };
    const step = n => page.locator('#nav button').nth(n - 1).click();
    const segments = new Set();
    const issues = new Set();
    async function check(pattern) {
      const body = await demo.innerText();
      assert.match(body, pattern);
      const header = await demo.locator('.mactive').innerText();
      segments.add(header.match(/S78[A-E]/)[0]);
      for (const issue of header.match(/\b\d{2}\b/g)) issues.add(issue);
      const overflow = await page.evaluate(() =>
        [document.documentElement, ...document.querySelectorAll('#zones,#nav,#demo,.workbench .ticket,.workbench .mctrl')]
          .filter(el => el.scrollWidth > el.clientWidth + 1).map(el => el.id || el.className));
      assert.deepEqual(overflow, [], 'horizontal overflow ' + pattern);
      assert.deepEqual(faults, []);
    }
    await page.getByRole('button', { name: /^工作台与恢复/ }).click();
    assert.equal(await page.locator('#nav button').count(), 5);
    assert.equal(await page.locator('#spec').getAttribute('href'), 's78.md');
    assert.match(await page.locator('#standfirst').innerText(), /离线模拟.*S7d/);

    // A · Exact IDs, a missing ID, multiple hits, reverse lookup and object-bound history.
    for (let area = 0; area < 4; area++) {
      await click('entry' + area);
      for (const n of [1, 41, 999]) {
        await input('query').fill('#' + n);
        assert.equal(await demo.locator('.wb-hits button').count(), +(n !== 999));
        await check(n === 999 ? /未选择办理对象/ : new RegExp('当前工单 #' + n + ' ·'));
      }
    }
    await input('query').fill('S77J');
    await check(/命中 2 \/ 41/);
    assert.equal(await button('ask').count(), 0);
    await click('job41');
    await check(/第二张单未选/);
    await select('other', 1);
    await check(/关联确认 · #41 与 #1/);
    await click('receipt40', 'receipt41', 'defect');
    await check(/同因确认另办，不自动重开/);
    await input('query').fill('S7.7f');
    await click('ask');
    await check(/就 #36 提问/);
    assert.match(page.url(), /#s78\/ask\/36$/);
    await click('history');
    await check(/就 #1 提问/);
    await click('back');
    await input('query').waitFor();
    assert.equal(await input('query').inputValue(), 'S7.7f');
    await check(/当前工单 #36/);

    // B · Policy gaps and capacity waits have different remedies. Never skip B.
    await step(2);
    await check(/新配置拒绝保存/);
    await click('policy1');
    await check(/原范围冲突.*暂停相关新领/);
    await click('cycle');
    await check(/拒绝 Y → X → Y/);
    await check(/占用 0 \/ 2/);
    await click('capacity');
    await check(/整组可申请/);
    await check(/首个未批准目标 B 之后/);
    await click('approveB');
    await check(/B、C 可按就绪顺序重新评估/);
    await click('policy0', 'correct');
    await check(/A 可按原顺序办理/);
    await click('pool1');
    await check(/资源许可 2 · #41/);
    await check(/操作 390 → 申请 #13 → 通道授权 25/);
    await click('proof2');
    await check(/通道授权 2 · #29/);
    await click('proof1');
    await check(/通道授权 25 · #41/);
    for (const round of [0, 1, 2]) {
      await click('round' + round);
      const tags = await demo.locator('.wb-list .pill').allTextContents();
      const held = round ? '本次已持有' : '可申请';
      assert.deepEqual(tags, [held, round === 2 ? '跳过' : held, round === 2 ? held : '跳过']);
      if (round) await check(/受阻 0.*bench 独占挡住/);
    }
    await click('pool2');
    for (const reason of [1, 2, 3]) {
      await select('guard', reason);
      assert(await button('next').isDisabled());
      await check(/保留原票/);
    }
    await select('guard', 0);
    await click('next', 'refuse');
    await check(/#40 · P4 · 栅栏 10/);
    for (const [scene, redo] of [[0, 0], [1, 2], [2, 3]]) {
      await select('changed', scene);
      await click('next', 'next', 'lost');
      await check(/回执未决.*禁止重放/);
      assert(await button('next').isDisabled());
      await click('lost', 'next', 'stale');
      await check(/拒绝旧栅栏 10/);
      await check(/P1 · 栅栏 11/);
      await click('next', 'stop');
      assert(await button('next').isDisabled());
      await click('stop', 'next');
      await check(/#40 · P4 · 栅栏 12/);
      await click('next');
      await check(new RegExp('重做 ' + redo + ' / 4 项'));
      const rows = demo.locator('.ticket').last().locator('.wb-list li');
      assert.equal(await rows.filter({ hasText: '重做' }).count(), redo);
      assert.match(await rows.last().innerText(), /独立对照\s*复用/);
      await click('restart');
    }

    // C · Acknowledging one notice is independent of answering or enabling a request.
    await step(3);
    await check(/未读 150 \/ 150/);
    await click('more', 'read', 'status', 'todo');
    await check(/未读 150 \/ 150/);
    await check(/未领取/);
    await check(/新增执行单 0/);
    await click('mark', 'stat0', 'advance');
    await check(/已批准 · 未领取 · 启动 0/);
    assert(await button('stat0').isDisabled());
    await click('todo', 'stat1', 'advance');
    await check(/首单制作中，次单排队/);
    await click('stat3', 'advance', 'stat4', 'advance');
    await check(/目标待关闭/);
    await click('task', 'advance');
    await check(/目标已关闭/);
    assert.equal(await button('task').count(), 0);
    await click('todo');
    await check(/目标已关闭\s*无需后续办理/);
    await check(/未读 149 \/ 150/);

    // D · A draft is never sent on reconnect. The snapshot has a separate preview.
    await step(4);
    await check(/3 行 → 2 项/);
    const draft = 'A\nA\nB\nC\nD\nE';
    await input('draft').fill(draft + '\nF');
    assert(await button('create').isDisabled());
    await input('draft').fill(draft);
    await check(/6 行 → 5 项/);
    await click('pause', 'repeat');
    assert(await button('create').isDisabled());
    await click('job3');
    await check(/当前工单 #3/);
    await step(4);
    await click('pause', 'preview', 'cancel', 'preview');
    await check(/31 → 71 条/);
    for (const link of [1, 2, 3]) {
      await select('link', link);
      assert(await button('create').isDisabled());
      assert(await button('import').isDisabled());
    }
    await check(/临时配对失效 · 403/);
    await click('pair');
    assert.equal(await input('draft').inputValue(), draft);
    await click('import', 'create');
    await check(/执行单和授权均新增 0/);
    await check(/同一预览已建 5 单/);

    // E · Untrusted feedback is text. Only the manually entered fields reach the preview.
    await step(5);
    const expected = [];
    for (const [id, topic] of [[1, '指挥与审批'], [5, '设计中心'], [6, '资源管理中心']]) {
      const note = '<span>意见 ' + id + '</span>';
      await select('topic', id);
      await input('opinion').fill(note);
      expected.push({ topic, note });
    }
    await step(1);
    await step(5);
    await click('json');
    assert.deepEqual(JSON.parse(await demo.locator('pre').textContent()), expected);
    await click('seat0', 'seat1');
    await check(/预期收件 3 人 · 已去重/);
    await check(/制作人 #2 与独验冲突/);
    await click('seat0');
    await check(/两席符合示例资格/);
    await click('seat1', 'seat3', 'roster');
    await check(/缺独立席 #4/);
    await input('findSeat').fill('丙岗');
    assert.equal(await button('seat0').count(), 0);
    await click('seat4');
    await check(/主控不能代签/);
    assert.deepEqual([...segments], [...'ABCDE'].map(letter => 'S78' + letter));
    assert.deepEqual([...issues].sort(), Array.from({ length: 13 }, (_, i) => String(i + 1).padStart(2, '0')));
    assert.equal(page.url().split('#')[0], 'about:blank');
    return { ...viewport, stages: segments.size, issues: issues.size, recovery: [0, 2, 3], faults };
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
