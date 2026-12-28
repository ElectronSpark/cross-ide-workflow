// Test the real maintenance card on synthetic data. No pairing key, host or provider.
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright');

async function main() {
  const html = fs.readFileSync(path.join(__dirname, '../crates/workflow-host/src/office.html'), 'utf8');
  const executablePath = [
    ...[process.env.ProgramFiles, process.env['ProgramFiles(x86)']].filter(Boolean).flatMap(d =>
      ['Google/Chrome/Application/chrome.exe', 'Microsoft/Edge/Application/msedge.exe'].map(p => path.join(d, p))),
    '/usr/bin/chromium', '/usr/bin/google-chrome',
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', chromium.executablePath()
  ].find(f => fs.existsSync(f));
  if (!executablePath) throw Error('Browser unavailable');
  const browser = await chromium.launch({executablePath, headless:true, chromiumSandbox:true});
  try {
    const context = await browser.newContext({offline:true, serviceWorkers:'block', permissions:[]});
    const page = await context.newPage();
    const faults = [];
    page.on('pageerror', err => faults.push(err.name));
    await page.setContent(html);
    const result = await page.evaluate(() => {
      const open = '已开启派发', idle = '空闲', busy = '有任务在途', verify = '待核';
      const enabled = {enabled:true}, expired = {enabled:false, reason:'核准已过期'};
      const pending = {enabled:false, reason:'等待原操作回件或核对', pending:17};
      const matrix = [
        [expired, {}, '核准已过期', idle],
        [{enabled:false, reason:'入口代次已变，需重新核对'}, {}, '入口代次已变，需重新核对', idle],
        [{enabled:false, reason:'冷却中'}, {}, '冷却中', idle],
        [{enabled:false, reason:'   '}, {}, '未核准', idle],
        [{enabled:1, reason:null}, {}, '未核准', idle],
        [enabled, {}, open, idle],
        [null, {}, open, idle],
        [null, {paused:true, busy:true}, '已暂停派发', verify],
        [enabled, {busy:true, items:[{state:'running'}]}, open, busy],
        [enabled, {busy:true, items:[{state:'reviewing'}]}, open, busy],
        [enabled, {busy:true, items:[{state:'done'}]}, open, verify],
        [enabled, {paused:true}, '已暂停派发', idle],
        [pending, {busy:true}, pending.reason, verify],
        [pending, {}, pending.reason, verify],
        [{...pending, pending:0}, {}, pending.reason, verify],
        [enabled, {items:[{state:'done'}, {state:'uncertain'}]}, null, verify],
        [null, {executor_seat:{state:'conflict'}}, null, '记录冲突'],
        [pending, {executor_seat:{state:'held'}}, pending.reason, verify],
        [pending, {executor_seat:{state:'legacy'}}, pending.reason, verify],
        [pending, {executor_seat:{state:'legacy',occupied:1,capacity:1}, items:[{state:'uncertain'}]}, pending.reason, verify],
        [pending, {busy:true, executor_seat:{state:'uncertain'}}, pending.reason, verify],
        [{enabled:false,reason:'<em>已撤回</em>'}, {}, '<em>已撤回</em>', idle],
      ];
      const errors = [];
      const saved = state;
      try {
        for (const [i,[codex, extra, label, activity]] of matrix.entries()) {
          state = {project:'example', mode:'pilot', history:[], paused:false, busy:false, ...extra};
          if (codex) state.team = {gateway:{codex}};
          const before = JSON.stringify(state);
          renderHost();
          const facts = document.getElementById('hostFacts');
          const cell = Array.from(facts.querySelectorAll('dt')).find(el =>
            el.textContent === '派发状态')?.nextElementSibling;
          const text = cell?.textContent || '';
          const staleLegacy = extra.executor_seat?.state === 'legacy' && activity === verify &&
            !facts.textContent.includes('旧版原号待核');
          if (staleLegacy || JSON.stringify(state) !== before || cell?.childElementCount ||
              (label && !text.includes(label)) || (label !== open && text.includes(open)) ||
              !text.includes(activity) || (activity !== idle && text.includes(idle))) {
            errors.push(i+1);
          }
        }
      } finally {
        state = saved;
      }
      return {cases:matrix.length, errors};
    });
    console.log(JSON.stringify({...result, faults}));
    if (result.errors.length || faults.length) process.exitCode = 1;
  } finally {
    await browser.close();
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
