'use strict';

// Run against the self-contained design page. Never open a service or an IDE.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

const topics = [
  '任务管理', '优先级', '抢占', '资源占用', '多播与组播', '决策与请求', '迁移子系统', '协作框架热重启',
  '目标与补单', '命令结果与重试', '空转与策略切换', '代理生命周期', '知识与上下文', '模型与供应商',
  '权限与数据流向', '跨工程资源仲裁', '成果集成', '容灾与接管', 'Rust 模块与接口', '验收方案',
  '维护模式与范围', '维护资源与让出', 'GUI 探索', '维护证据与隐私', '缺陷归并', '自动修复与独立复验',
  '维护合入与回退', '维护中心与应急恢复', '检索与关联', '复发与重开', 'S3 交付与续领', 'S3 双线恢复',
  'S3 覆盖回退', '三端入口与能力', '分阶段开源选型', 'S3.5 用户指挥', 'S3.5 版本保护', 'S3.5 降级与接管',
];

async function download(page, button, filename) {
  const [file] = await Promise.all([page.waitForEvent('download'), button.click()]);
  assert.equal(file.suggestedFilename(), filename);
  assert.equal(await file.failure(), null);
  const chunks = [];
  for await (const chunk of await file.createReadStream()) chunks.push(chunk);
  return JSON.parse(Buffer.concat(chunks).toString('utf8'));
}

async function exercise(browser, html, viewport) {
  const context = await browser.newContext({
    viewport, offline: true, permissions: [], acceptDownloads: true, serviceWorkers: 'block',
    locale: 'zh-CN', reducedMotion: 'reduce',
  });
  context.setDefaultTimeout(10000);
  const faults = [];
  try {
    await context.route('**/*', route => { faults.push('network'); return route.abort(); });
    const page = await context.newPage();
    context.on('page', () => faults.push('new page'));
    page.on('pageerror', error => faults.push(error.message));
    page.on('console', message => { if (message.type() === 'error') faults.push(message.text()); });
    await page.setContent(html);
    assert.equal(await page.evaluate(() => navigator.onLine), false);
    const demo = page.locator('#demo');
    const button = key => demo.locator('[data-design="' + key + '"]');
    const click = key => button(key).click();
    const stage = n => page.locator('#nav button').nth(n - 1).click();
    const record = () => download(page, button('export'), 'workflow-design-studio.json');
    const oldForm = () => download(page, page.locator('#export'), 'workflow-design-feedback.json');
    const check = async pattern => {
      assert.match(await demo.innerText(), pattern);
      assert.equal(await page.evaluate(() => [document.documentElement, document.getElementById('demo')]
        .every(el => el.scrollWidth <= el.clientWidth + 1)), true, 'horizontal overflow ' + pattern);
      assert.deepEqual(faults, []);
    };

    await page.getByRole('button', { name: /^设计中心/ }).click();
    assert.equal(await page.locator('#nav button').count(), 5);
    await check(/S7d 仅设计/);
    await click('r18');
    await check(/暂缓/);
    await click('r17');
    await check(/已退回/);
    await page.locator('#vote').selectOption('需要调整');
    await page.locator('#note').fill('常规评审');
    const before = await oldForm();
    assert.deepEqual(before, {
      format: 'workflow-design-feedback/v1', design: '第四版设计稿',
      topics: topics.map(topic => topic === '三端入口与能力'
        ? { topic, vote: '需要调整', note: '常规评审' } : { topic, vote: '未评议', note: '' }),
    });
    await stage(3);
    await check(/尚无送审稿/);
    await stage(4);
    assert(await button('plan').isDisabled());
    await check(/未签认，不生成计划/);
    await stage(2);
    await check(/失联不能证明/);
    await click('option1');
    await demo.locator('[data-trial="1"]').click();
    await check(/旧资格失效/);
    const text = '提示撤权时间 <em>纯文本</em> & 保留原号\n避免双领';
    await page.locator('#designNote').fill(text);
    assert(await button('option0').isDisabled());
    await click('save');
    assert.equal(await demo.locator('em').count(), 0);
    await check(/<em>纯文本<\/em>/);
    await demo.locator('[data-trial="2"]').click();
    await check(/候选顺序与有效期/);
    await click('freeze');
    await click('author');
    await check(/拒绝自验/);
    assert(await button('sign').isDisabled());
    await click('verify');
    await check(/仍待用户签认/);
    await click('sign');
    await check(/冻结本版设计基线/);
    await click('step3');
    await click('plan');
    await check(/已生成实施与验收计划草案，未启动/);
    assert(await button('plan').isDisabled());
    const first = await record();
    assert.equal(first.format, 'workflow-design-studio/v1');
    assert.equal(first.sample, 'S7d');
    assert.equal(first.requirement, 'R-17');
    assert.equal(first.versions.length, 1);
    const v2 = first.versions[0];
    assert(v2.version === 2 && v2.signed && v2.verified && v2.option === 1);
    assert.deepEqual(v2.feedback, [{ option: 1, trial: 1, text }]);
    assert.deepEqual(v2.plan.map(row => row[0]), ['C1', 'C2']);
    assert(v2.plan.every(row => row[2] && row[3]));
    await click('step4');
    await check(/I-C2、T-C2/);
    await click('revise');
    await check(/重新选案/);
    const revised = await record();
    assert.deepEqual(revised.versions[0], v2);
    const v3 = revised.versions[1];
    assert(v3.version === 3 && !v3.verified && !v3.signed && v3.plan === null);
    await stage(4);
    assert(await button('plan').isDisabled());
    await check(/缺第二人记录/);
    await stage(2);
    await click('freeze');
    await click('verify');
    await click('sign');
    await click('step3');
    await click('plan');
    const last = await record();
    assert.deepEqual(last.versions[0], v2);
    const updated = last.versions[1].plan;
    assert.deepEqual(updated[0], v2.plan[0]);
    assert.notDeepEqual(updated[1], v2.plan[1]);
    assert.deepEqual(await oldForm(), before);
    assert.deepEqual(faults, []);
    assert.equal(page.url(), 'about:blank');
    return { ...viewport, stages: 5, versions: last.versions.length, topics: before.topics.length, faults };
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
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', chromium.executablePath()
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
