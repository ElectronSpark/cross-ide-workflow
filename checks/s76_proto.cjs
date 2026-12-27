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
    const button = key => demo.locator('[data-command="' + key + '"]');
    const input = key => demo.locator('[data-answer="' + key + '"]');
    const step = n => page.locator('#nav button').nth(n - 1).click();
    const click = async (...keys) => { for (const key of keys) await button(key).click(); };
    const check = async pattern => {
      assert.match(await demo.innerText(), pattern);
      assert.equal(await page.evaluate(() => [document.documentElement, ...document.querySelectorAll('#zones,#nav,#demo,.command .ticket')]
        .every(el => el.scrollWidth <= el.clientWidth + 1)), true, 'horizontal overflow ' + pattern);
      assert.deepEqual(faults, []);
    };
    const answer = async (i, choice, text) => {
      await input('choice' + i).selectOption(choice);
      await input('reason' + i).fill(text);
      await click('answer' + i);
    };

    await page.getByRole('button', { name: /^指挥与审批/ }).click();
    assert.equal(await page.locator('#nav button').count(), 5);
    assert.match(await page.locator('#standfirst').innerText(), /KMOrchestrator（KanaMemoryOrchestrator）/);
    await check(/BRAND-23/);
    await click('prompt0', 'ask', 'prompt1', 'ask');
    await input('query').fill('执行 <em>批准</em> #23');
    await click('ask');
    await check(/执行 <em>批准<\/em> #23/);
    assert.equal(await demo.locator('em').count(), 0);
    assert.equal(await demo.locator('.mlog li').count(), 6);
    await step(2);
    await check(/尚无申请/);
    await step(3);
    await check(/尚未上报/);
    await step(4);
    await click('resume');
    await check(/累计预扣 0 次/);
    await step(1);
    await click('task', 'cancel', 'closed');
    await check(/不重开/);
    assert.equal(await button('task').count(), 0);
    await click('reset', 'analysis', 'confirm');
    await check(/未建新单、未预扣/);
    await click('request', 'duplicate');
    await check(/仍为 2 份/);
    assert(await button('escalate').isDisabled());
    await click('merge', 'escalate');
    await check(/已上报/);
    await click('go2', 'answer0');
    await check(/请逐题选择决定并填写理由/);
    await input('reason1').fill('仅为建议');
    await click('note1');
    await check(/补充说明。仅为建议/);
    await answer(1, '拒绝', '不附对照');
    await answer(0, '暂缓', '先查订阅');
    await click('go3', 'resume');
    await check(/不可恢复 · 暂缓/);
    await step(3);
    await input('quota').selectOption('2');
    await input('term').selectOption('15');
    await answer(0, '批准', '仅 #23 <em>原岗</em>');
    await check(/第 1 题批准.*未实领/);
    await check(/不附对照/);
    assert.equal(await demo.locator('em').count(), 0);
    await click('go3', 'other');
    await check(/拒绝跨目标/);
    await click('platform', 'resume');
    await check(/待平台审批.*禁止实领/);
    await click('platform', 'stop', 'resume');
    await check(/停令中，禁止实领/);
    await check(/剩余 2 \/ 2 次，T\+15 分钟到期/);
    await click('stop', 'go4', 'read', 'connect');
    await step(4);
    await click('resume', 'lost', 'resume');
    await check(/未决，保留原预扣/);
    await check(/预扣 1 次，实领 1 次，收件 0 次/);
    await click('revoke', 'verify', 'resume');
    await check(/不可恢复 · 已撤销/);
    await check(/预扣 1 次，实领 1 次，收件 1 次/);
    await click('unread');
    await check(/未读通知 · 0/);
    await click('connect');
    await check(/补读 4 条/);
    await click('replay', 'receipt', 'stale');
    await check(/未读通知 · 4/);
    await check(/并发冲突.*第 1 题为批准/);
    await check(/重放不重复结算/);
    await click('read');
    await check(/未读通知 · 0/);

    await click('go3', 'revise', 'merge', 'escalate', 'go2');
    await check(/R23 v2/);
    assert.equal(await input('choice0').inputValue(), '');
    await answer(0, '批准', '短期有效');
    await click('go3', 'expire', 'resume');
    await check(/不可恢复 · 已到期/);
    await check(/预扣 1 次，实领 1 次，收件 1 次/);
    await click('revise', 'merge', 'escalate', 'go2');
    await answer(0, '批准', '只准一次');
    await click('go3', 'resume', 'verify', 'resume');
    await check(/不可恢复 · 额度用尽/);
    await check(/预扣 2 次，实领 2 次，收件 2 次/);
    await step(5);
    await check(/R23 v1 · 主控 · 第 1 题批准/);
    await check(/R23 v3 · OP23-2/);
    assert.equal(page.url(), 'about:blank');
    return { ...viewport, stages: 5, versions: 3, receipts: 2, faults };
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
