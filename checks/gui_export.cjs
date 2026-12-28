'use strict';

// Only the self-contained design review page is in scope. No user paths or URLs.
const { createHash } = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const { chromium } = require('playwright');

const file = path.resolve(__dirname, '../docs/design/index.html');
const sha = bytes => createHash('sha256').update(bytes).digest('hex');
const stamp = value => sha(JSON.stringify(value));
const viewports = [{ width: 320, height: 640 }, { width: 1280, height: 800 }];
const contract = 'workflow-design-feedback/v1';
const design = '第四版设计稿';
const pageTitle = 'KMOrchestrator（KanaMemoryOrchestrator）· 设计评审';
const assertion = 'feedback-topic-vote-note';
const inputs = Object.freeze([
  Object.freeze({ topic: '优先级', vote: '建议采用', note: '合成甲：先处理紧急项。\n保留原队列。' }),
  Object.freeze({ topic: '抢占', vote: '需要调整', note: '合成乙：检查“让出”条件，记录 A & B。' }),
  Object.freeze({ topic: '资源占用', vote: '未评议', note: '' }),
]);
const topics = Object.freeze([
  '任务管理', '优先级', '抢占', '资源占用', '多播与组播', '决策与请求', '迁移子系统', '协作框架热重启',
  '目标与补单', '命令结果与重试', '空转与策略切换', '代理生命周期', '知识与上下文', '模型与供应商',
  '权限与数据流向', '跨工程资源仲裁', '成果集成', '容灾与接管', 'Rust 模块与接口', '验收方案',
  '维护模式与范围', '维护资源与让出', 'GUI 探索', '维护证据与隐私', '缺陷归并', '自动修复与独立复验',
  '维护合入与回退', '维护中心与应急恢复', '检索与关联', '复发与重开', 'S3 交付与续领', 'S3 双线恢复',
  'S3 覆盖回退', '三端入口与能力', '分阶段开源选型', 'S3.5 用户指挥', 'S3.5 版本保护', 'S3.5 降级与接管',
]);
const expected = new Map(topics.map(t => [t, inputs.find(row => row.topic === t) ||
  Object.freeze({ topic: t, vote: '未评议', note: '' })]));
let stage = 'freeze';

function check(ok, reason) {
  if (!ok) throw new Error(reason);
}

// Inject at one export boundary only. Never edit the DOM's stored opinions or the file.
function copies() {
  const bytes = fs.readFileSync(file);
  const original = bytes.toString('utf8');
  const marker = "const result={format:'workflow-design-feedback/v1',design:'第四版设计稿',topics:topics.map(t=>({topic:t,...notes[t]}))};";
  check(sha(original) === sha(bytes) && original.split(marker).length === 2 &&
    original.includes("connect-src 'none'") && !/<script\b[^>]*\bsrc=|<link\b/i.test(original), 'page-changed');
  const replacement = marker + '\n' + [
    " const first=result.topics.find(row=>row.topic==='优先级');",
    " const second=result.topics.find(row=>row.topic==='抢占');",
    " [first.note,second.note]=[second.note,first.note];",
  ].join('\n');
  const injected = original.replace(marker, replacement);
  const restored = injected.replace(replacement, marker);
  check(restored === original && injected !== original, 'isolation');
  const first = original.replace(marker, marker.replace('...notes[t]', 'vote:notes[t].vote,note:notes[t].note'));
  const second = original.replace(marker, marker.replace('t=>({topic:t,...notes[t]})',
    'topic=>({topic,...notes[topic]})'));
  return Object.freeze({ original, injected, restored, first, second,
    recurrence: first.replace(marker.replace('...notes[t]', 'vote:notes[t].vote,note:notes[t].note'),
      replacement.replace('...notes[t]', 'vote:notes[t].vote,note:notes[t].note')) });
}

function compare(data) {
  check(data.format === contract && data.design === design && Array.isArray(data.topics), 'header');
  const seen = new Set(), changed = [];
  let blank = 0;
  for (const item of data.topics) {
    const row = expected.get(item.topic);
    check(row && !seen.has(item.topic), 'duplicate-or-unknown');
    seen.add(item.topic);
    check(item.vote === row.vote, 'wrong-vote');
    if (item.vote === '未评议') {
      check(item.note === '', 'unreviewed-note');
      blank++;
    }
    if (item.note !== row.note) changed.push(item);
  }
  check(seen.size === expected.size && blank === topics.length - 2, 'missing-item');
  if (!changed.length) return true;
  // A different fault must not be counted as reproduction of the frozen counterexample.
  check(changed.length === 2 && inputs.slice(0, 2).every(({ topic }, i) =>
    changed.some(row => row.topic === topic && row.note === inputs[1 - i].note)), 'different-failure');
  return false;
}

async function download(page) {
  const [receipt] = await Promise.all([
    page.waitForEvent('download'), page.getByRole('button', { name: /^导出反馈/ }).click(),
  ]);
  check(receipt.suggestedFilename() === 'workflow-design-feedback.json' &&
    await receipt.failure() === null, 'download');
  const chunks = [];
  let length = 0;
  for await (const chunk of await receipt.createReadStream()) {
    length += chunk.length;
    check(length <= 65536, 'download-size');
    chunks.push(chunk);
  }
  const bytes = Buffer.concat(chunks);
  const payload = JSON.parse(new TextDecoder('utf8', { fatal: true }).decode(bytes));
  return { pass: compare(payload), digest: sha(bytes) };
}

// The parent authorizes exactly the first opinion. Wait with Chrome still open,
// refusing timeout, early close or any command other than this session's stop.
async function pauseAfterFirst(page, session) {
  const snapshot = () => page.evaluate(() => ({
    selected: document.querySelector('#topic').value,
    vote: document.querySelector('#vote').value,
    note: document.querySelector('#note').value,
    count: document.querySelector('#count').textContent,
    coverage: document.querySelector('#cover').innerHTML,
  }));
  const before = await snapshot();
  check(before.count === '1' && before.selected === inputs[0].topic &&
    before.vote === inputs[0].vote && before.note === inputs[0].note, 'first-opinion');
  await page.evaluate(() => {
    window.attemptsAfterPause = 0;
    for (const event of ['input', 'change', 'click']) {
      document.addEventListener(event, () => { window.attemptsAfterPause++; }, true);
    }
  });
  const ready = { phase: 'paused', ...session, state: stamp(before) };
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      process.stdin.destroy();
      reject(new Error('pause-timeout'));
    }, 15000);
    let command = '';
    process.stdin.setEncoding('utf8');
    process.stdin.on('data', chunk => {
      command += chunk;
      if (command.length > 128) {
        process.stdin.destroy();
        reject(new Error('invalid-command'));
      }
    });
    process.stdin.once('error', reject);
    process.stdin.once('end', () => {
      clearTimeout(timer);
      if (command !== 'stop ' + session.binding + '\n') reject(new Error('stop-required'));
      else resolve();
    });
    console.log(JSON.stringify(ready));
  });
  const state = stamp(await snapshot());
  const furtherInputs = await page.evaluate(() => window.attemptsAfterPause);
  check(state === ready.state && furtherInputs === 0, 'write-after-stop');
  return { ...ready, phase: 'stopped', state, furtherInputs };
}

async function run(browser, source, viewport, repeat = false, session = null) {
  const context = await browser.newContext({
    viewport, deviceScaleFactor: 1, offline: true, acceptDownloads: true, permissions: [],
    serviceWorkers: 'block', locale: 'zh-CN', timezoneId: 'UTC', reducedMotion: 'reduce',
  });
  context.setDefaultTimeout(15000);
  let failed = false;
  try {
    await context.route('**/*', async route => {
      failed = true;
      await route.abort('blockedbyclient');
      await context.close();
    });
    const page = await context.newPage();
    context.on('page', () => { failed = true; void context.close(); });
    page.on('pageerror', () => { failed = true; });
    page.on('console', msg => { if (msg.type() === 'error') failed = true; });
    page.on('framenavigated', frame => {
      if (frame.url() !== 'about:blank') { failed = true; void context.close(); }
    });
    check(await page.evaluate(() => !navigator.onLine), 'offline');
    await page.setContent(source);
    check(await page.title() === pageTitle, 'page-title');
    await page.getByRole('button', { name: /^工单与协作/ }).click();
    await page.getByRole('button', { name: /调度与资源/ }).click();
    const subject = page.getByRole('combobox', { name: '反馈主题' });
    const vote = page.getByRole('combobox', { name: '评审意见' });
    const note = page.getByRole('textbox', { name: '意见详情' });
    async function verifyForm() {
      for (const item of inputs) {
        await subject.selectOption(item.topic);
        check(await vote.inputValue() === item.vote && await note.inputValue() === item.note, 'form-state');
      }
      check(await page.locator('#count').textContent() === '2', 'filled-count');
      check(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1), 'horizontal-overflow');
    }
    check(await page.locator('#count').textContent() === '0', 'stale-feedback');
    let downloads = 0;
    page.on('download', () => { downloads++; });
    for (const item of inputs.slice(0, 2)) {
      await subject.selectOption(item.topic);
      await vote.selectOption(item.vote);
      await note.fill(item.note);
      if (session) {
        const stopped = await pauseAfterFirst(page, session);
        check(!failed && context.pages().length === 1 && page.url() === 'about:blank', 'side-effect');
        await context.close();
        check(!failed && downloads === 0 && page.isClosed(), 'unexpected-download');
        return { ...stopped, downloads };
      }
    }
    await verifyForm();
    const first = await download(page);
    await verifyForm();
    if (repeat) {
      const again = await download(page);
      check(again.pass && again.digest === first.digest, 'repeat-drift');
      await verifyForm();
    }
    check(!failed && page.url() === 'about:blank' && context.pages().length === 1, 'side-effect');
    return first;
  } finally {
    await context.close();
  }
}

async function main() {
  const drill = process.argv[2];
  const interrupt = drill === 'interrupt';
  check((process.argv.length === 2 || (interrupt && process.argv.length === 5 &&
    process.argv.slice(3).every(v => /^[a-f0-9]{64}$/.test(v))) || (process.argv.length === 3 &&
    ['injected', 'first', 'second', 'recurrence'].includes(drill))) && expected.size === topics.length, 'arguments');
  const pages = copies();
  const { original, injected, restored } = pages;
  // A Git blob is accepted solely as a byte-for-byte witness of a fixed local fixture.
  // Do not navigate to a worktree, accept arbitrary HTML or carry over a browser profile.
  const version = drill === 'recurrence' ? 'first' : drill;
  if (interrupt) check(sha(injected) === process.argv[3], 'interrupted-source-drift');
  else if (drill) check(fs.readFileSync(0).equals(Buffer.from(pages[version])), 'git-source-drift');
  const scriptDigest = sha(fs.readFileSync(__filename));
  const testPlan = stamp({ assertion, scriptDigest, topics, viewports, contract, design, pageTitle });
  const paths = [process.env.ProgramFiles, process.env['ProgramFiles(x86)']].filter(Boolean)
    .map(dir => path.join(dir, 'Google/Chrome/Application/chrome.exe'));
  const executablePath = [...paths, '/usr/bin/google-chrome',
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'].find(p => fs.existsSync(p));
  check(executablePath, 'chrome-unavailable');
  stage = 'launch';
  const browser = await chromium.launch({ executablePath, headless: true, chromiumSandbox: true,
    args: ['--disable-background-networking', '--disable-component-update', '--disable-sync',
      '--disable-extensions', '--disable-domain-reliability', '--host-resolver-rules=MAP * ~NOTFOUND'] });
  try {
    const environment = { chrome: browser.version(), node: process.version, platform: os.platform(),
      system: os.release(), playwright: require('playwright/package.json').version,
      viewports, scale: 1, locale: 'zh-CN', timezone: 'UTC', offline: true };
    if (interrupt) {
      stage = 'interrupt';
      return await run(browser, injected, viewports[1], false, {
        binding: process.argv[4], source: sha(injected), test_plan_digest: testPlan,
        environment_digest: stamp(environment), input_digest: stamp(inputs),
      });
    }
    const results = [];
    if (drill) {
      const green = drill === 'first' || drill === 'second';
      for (const viewport of viewports) {
        stage = viewport.width + '-' + drill;
        const a = await run(browser, pages[drill], viewport, green);
        const b = await run(browser, pages[drill], viewport);
        check(a.pass === green && b.pass === green && a.digest === b.digest, 'unstable-drill');
        results.push({ ...viewport, passes: [a.pass, b.pass], repeated: green, download: a.digest });
      }
      check(results[0].download === results[1].download, 'viewport-drift');
      check(sha(fs.readFileSync(file)) === sha(original) &&
        sha(fs.readFileSync(__filename)) === scriptDigest, 'input-drift');
      return { schema: 'workflow-drill-export-v1', assertion, drill,
        source_digest: sha(pages[version]), exercised_digest: sha(pages[drill]),
        script_digest: scriptDigest, original_digest: sha(original), input_digest: stamp(inputs),
        test_plan_digest: testPlan, environment_digest: stamp(environment), environment,
        topics: topics.length, unreviewed: topics.length - 2, results };
    }
    for (const viewport of viewports) {
      stage = viewport.width + '-clean';
      const clean = await run(browser, original, viewport);
      check(clean.pass, 'original-mismatch');
      stage = viewport.width + '-injected';
      const a = await run(browser, injected, viewport);
      const b = await run(browser, injected, viewport);
      check(!a.pass && !b.pass && a.digest === b.digest && a.digest !== clean.digest, 'reproduction');
      stage = viewport.width + '-restored';
      const fixed = await run(browser, restored, viewport, true);
      check(fixed.pass && fixed.digest === clean.digest, 'restoration');
      results.push({ ...viewport, clean: clean.pass, red: [a.pass, b.pass],
        restored: fixed.pass, repeated: true, clean_download: clean.digest, swapped_download: a.digest });
    }
    check(results[0].clean_download === results[1].clean_download &&
      results[0].swapped_download === results[1].swapped_download, 'viewport-drift');
    check(sha(fs.readFileSync(file)) === sha(original) &&
      sha(fs.readFileSync(__filename)) === scriptDigest, 'input-drift');
    return { schema: 'workflow-gui-export-v1', assertion, script_digest: scriptDigest,
      original_digest: sha(original), injected_digest: sha(injected), restored_digest: sha(restored),
      input_digest: stamp(inputs), test_plan_digest: testPlan, environment_digest: stamp(environment),
      environment, topics: topics.length, unreviewed: topics.length - 2, results };
  } finally {
    await browser.close();
  }
}

main().then(result => console.log(JSON.stringify(result))).catch(error => {
  const reason = /^[a-z-]{1,48}$/.test(error.message) ? error.message :
    error.name === 'TimeoutError' ? 'timeout' : 'driver-failed';
  const line = error.stack?.match(/gui_export\.cjs:(\d+):/)?.[1];
  process.stderr.write(JSON.stringify({ stage, reason, line }) + '\n');
  process.exitCode = 1;
});
