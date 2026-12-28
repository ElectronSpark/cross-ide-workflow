'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const readline = require('node:readline');
const {chromium} = require('playwright');

async function saveScreenshot(panel) {
  const directory = process.env.WORKFLOW_UI_SHOTS;
  if (!directory) return;
  const output = fs.realpathSync(directory);
  assert(fs.statSync(output).isDirectory());
  const visible = await panel.page().locator('body').innerText();
  assert(!/[a-f0-9]{20,}|配对此浏览器|[A-Z]:[\\/]|(?:Users|home)[\\/]/i.test(visible),
    'Screenshot must contain only synthetic session content');
  await panel.screenshot({path:path.join(output, 'agent-sessions-1440.png'), animations:'disabled'});
  await panel.page().screenshot({path:path.join(output, 'agent-desktop-1440.png'), animations:'disabled'});
}

async function walkthrough(page, origin, parent, child, job, title, unblocks) {
  const ui = selector => page.locator(selector);
  const nav = name => ui('#primaryNav [data-page="' + name + '"]');
  const tree = ui('#agentTree');
  const branch = tree.locator('[data-agent-branch="' + parent + '"]');
  const summary = branch.locator(':scope > summary');
  const childButton = branch.locator('[data-agent-id="' + child + '"]');
  const detail = ui('#agentDetail');
  const fact = label => detail.locator('.agent-facts div').filter({
    has:page.locator('dt').filter({hasText:new RegExp('^' + label + '$')}),
  }).locator('dd');
  const refresh = async () => {
    const [response] = await Promise.all([
      page.waitForResponse(reply => reply.url() === origin + '/api/status' && reply.status() === 200),
      ui('#refresh').click(),
    ]);
    const status = await response.json();
    assert(status.mode === 'pilot' && status.paused && !status.busy);
  };

  await nav('overview').waitFor();
  assert.equal(await nav('overview').getAttribute('aria-current'), 'page');
  await nav('agents').click();
  assert.equal(await nav('agents').getAttribute('aria-current'), 'page');
  await childButton.waitFor();
  assert.match(await childButton.innerText(), /空闲/);
  await summary.focus();
  await summary.press('Enter');
  await childButton.waitFor({state:'hidden'});
  await refresh();
  await childButton.waitFor({state:'hidden'});
  assert(!(await branch.evaluate(details => details.open)));
  await summary.press('Enter');
  await childButton.waitFor();
  await childButton.click();
  assert.equal(await childButton.getAttribute('aria-pressed'), 'true');
  assert.equal(await fact('存活').innerText(), '近期有心跳');
  assert.equal(await fact('最近进展').innerText(), '未采集');
  assert.equal(await fact('数据来源').innerText(), '登记会话自报');

  console.log('READY');
  assert.equal(await unblocks, 'REFRESH');
  // Only the host polling loop can bring the new observation into this page.
  await childButton.getByText(/阻塞/).waitFor();
  assert.equal(await childButton.getAttribute('aria-pressed'), 'true');
  assert.equal(await fact('累计用量').innerText(), '240 tokens');
  assert.notEqual(await fact('最近进展').innerText(), '未采集');
  assert.equal(await fact('存活').innerText(), '近期有心跳');

  const panel = ui('#agents');
  assert.equal(await panel.locator('[data-op], [data-team]').count(), 0);
  const onlyAlerts = ui('#agentOnlyAlerts');
  await onlyAlerts.check();
  assert.match(await ui('#agentMatches').innerText(), /^1 \/ \d+$/);
  const ancestor = tree.locator('[data-agent-id="' + parent + '"]');
  assert(await ancestor.isVisible() && await ancestor.isDisabled());
  assert(await childButton.isVisible() && await childButton.isEnabled());
  assert.equal(await fact('工作树').innerText(), 'demo-tree');
  assert.equal(await fact('资源').innerText(), 'demo-slot');
  await saveScreenshot(panel);
  await onlyAlerts.uncheck();
  for (const [target, name, selector] of [
    ['resources','阶段需求','#resourceQuery'],
    ['commandCenter','指挥与审批','#commandQuery'],
    ['commandCenter','升级上报与接续','#escalationPanel'],
    ['ops','项目派发控制','#opsToggle'],
  ]) {
    const control = target === 'ops' ? ui('#agentDispatch') :
      detail.getByRole('button', {name, exact:true});
    await control.click();
    await ui(selector).waitFor();
    assert.equal(await nav(target).getAttribute('aria-current'), 'page');
    if (selector.endsWith('Query')) assert.equal(await ui(selector).inputValue(), '#' + job);
    await page.goBack();
    await childButton.waitFor();
    assert.equal(await nav('agents').getAttribute('aria-current'), 'page');
    assert.equal(await childButton.getAttribute('aria-pressed'), 'true');
  }
  await detail.getByRole('button', {name:'原工单 #' + job, exact:true}).click();
  await ui('#workDetail').getByRole('heading', {name:title, exact:true}).waitFor();
  assert.equal(await nav('work').getAttribute('aria-current'), 'page');
  assert.equal(await ui('#workSearch').inputValue(), '#' + job);
  await page.goBack();
  await childButton.getByText(/阻塞/).waitFor();
  assert.equal(await nav('agents').getAttribute('aria-current'), 'page');
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1));
}

async function auditWalkthrough(page, run) {
  const nav = page.locator('#primaryNav [data-page=agents]');
  await nav.click();
  const selected = page.locator('#agentTree [data-agent-id="R' + run + '"]');
  await selected.click();
  const detail = page.locator('#agentDetail');
  await detail.locator('[data-audit-target="run-' + run + '"]').click();
  const audit = page.locator('#auditPanel');
  await audit.getByRole('heading', {name:'操作 #' + run + ' · 查询结果', exact:true}).waitFor();
  assert.equal(await page.locator('#auditType').inputValue(), 'run');
  assert.equal(await page.locator('#auditQuery').inputValue(), run);
  assert.match(await audit.innerText(), /回件/);
  assert.match(await audit.innerText(), /签收/);
  await page.goBack();
  await selected.waitFor();
  assert.equal(await selected.getAttribute('aria-pressed'), 'true');
}

async function resolutionWalkthrough(page, mode, run, caseId, previous) {
  await page.locator('#primaryNav [data-page=agents]').click();
  const detail = page.locator('#agentDetail');
  const selected = page.locator('#agentTree [data-agent-id="R' + run + '"]');
  const onlyAlerts = page.locator('#agentOnlyAlerts');
  const issue = page.locator('#agentIssue');
  const fact = label => detail.locator('.agent-facts div').filter({
    has:page.locator('dt').filter({hasText:new RegExp('^' + label + '$')}),
  }).locator('dd').innerText();
  await selected.waitFor();
  await onlyAlerts.check();
  const cost = mode === 'cost_pending';
  const closed = mode === 'closed';
  const suggested = mode === 'suggested';
  const needsEvidence = mode === 'needs_evidence';
  const count = async n => assert.equal(await page.locator('#agentTree [data-agent-id]').count(), n);
  await count(closed ? 0 : 1);
  await issue.selectOption(cost ? 'decision_pending' : 'cost_pending');
  await count(0);
  await issue.selectOption(cost ? 'cost_pending' : 'decision_pending');
  await count(closed ? 0 : 1);
  if (closed) {
    await onlyAlerts.uncheck();
    await count(0);
    await issue.selectOption('');
    await count(2);
  }
  await selected.click();
  assert.equal(await fact('执行'), '已结束');
  assert.equal(await fact('存活'), '原操作已终结');
  assert.equal(await fact('告警'), cost ? '费用待核' : closed ? '无' :
    needsEvidence ? '原单待补证' : '原单待裁决');
  assert.equal(await detail.locator('[data-op], [data-team]').count(), 0);
  if (cost) {
    assert.equal(await fact('执行席'), '已释放');
    assert.match(await fact('费用'), /费用待核.*供应商凭证/);
    assert.equal(await fact('最近进展'), '未采集');
    assert.equal(await fact('累计用量'), '未采集');
    await detail.locator('[data-audit-target="run-' + run + '"]').click();
    await page.locator('#auditPanel').getByText(/执行席已释放 · 费用待核/).first().waitFor();
    assert.equal(await page.locator('#auditQuery').inputValue(), run);
  } else {
    assert.equal(await fact('回件时原单'), '受阻');
    const disposition = closed ? '已处理' : needsEvidence ? '待补证' : '待裁决';
    assert.equal(await fact('升级处置'), '升级案 #' + caseId + ' · ' + disposition);
    await detail.getByRole('button', {name:'查看升级案 #' + caseId, exact:true}).click();
    const card = page.locator('#escalationList [data-escalation-case="' + caseId + '"][open]');
    await card.waitFor();
    assert((await card.innerText()).includes('#' + run + ' · 尝试'));
    const status = suggested ? '待裁决 · 建议补证' : disposition;
    assert((await card.locator('summary').innerText()).endsWith(' · ' + status));
    const group = closed ? '已处理' : needsEvidence || suggested ? '待补证、设计或复验' : '待我决定';
    assert.equal(await card.locator('..').locator('h3').innerText(), group + ' · 1');
    assert.equal(await card.locator('[data-report-run="' + run + '"] p').innerText(),
      '操作 #' + run + ' · 尝试 ' + (suggested ? 1 : 2) + ' · 制作');
  }
  await page.goBack();
  await selected.waitFor();
  assert.equal(await selected.getAttribute('aria-pressed'), 'true');
  if (needsEvidence) {
    await onlyAlerts.uncheck();
    await issue.selectOption('');
    await count(2);
    const earlier = page.locator('#agentTree [data-agent-id="R' + previous + '"]');
    await earlier.click();
    assert.equal(await fact('升级处置'), '升级案 #' + caseId + ' · 历史上报');
    assert.equal(await fact('告警'), '无');
    await detail.getByRole('button', {name:'查看升级案 #' + caseId, exact:true}).click();
    const history = page.locator('#escalationList [data-escalation-case="' + caseId +
      '"][open] [data-report-run="' + previous + '"]');
    await history.waitFor();
    assert.equal(await history.locator('p').innerText(), '操作 #' + previous + ' · 尝试 1 · 制作');
    assert(await history.evaluate(node=>document.activeElement===node));
    await page.goBack();
    await earlier.waitFor();
    assert.equal(await earlier.getAttribute('aria-pressed'), 'true');
  }
}

async function main() {
  const [port, parent, child, job, title] = process.argv.slice(2);
  assert(/^\d+$/.test(port) && Number(port) > 1024 && Number(port) <= 65535 && Number(port) !== 17836);
  const resolution = ['cost_pending','suggested','needs_evidence','decision_pending','closed'].includes(parent);
  if (parent === 'audit' || resolution) {
    assert(/^[1-9]\d*$/.test(child));
    if (resolution && parent !== 'cost_pending') assert(/^[1-9]\d*$/.test(job));
    if (parent === 'needs_evidence') assert(/^[1-9]\d*$/.test(title) && title !== child);
  }
  else {
    assert([parent, child].every(value => /^A[1-9]\d*$/.test(value)));
    assert(/^[1-9]\d*$/.test(job));
  }
  const origin = 'http://127.0.0.1:' + port;
  const control = readline.createInterface({input:process.stdin});
  const unblocks = new Promise(resolve => control.once('line', resolve));
  let browser;
  try {
    browser = await chromium.launch({channel:'chrome', headless:true, chromiumSandbox:true,
      args:['--disable-background-networking','--no-proxy-server',
        '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1']});
    const page = await browser.newPage({viewport:{width:1440,height:900}, permissions:[], locale:'zh-CN',
      acceptDownloads:false, serviceWorkers:'block', reducedMotion:'reduce'});
    page.setDefaultTimeout(15_000);
    const denied = [];
    let faults = 0;
    page.on('pageerror', () => faults++);
    await page.route('**/*', route => {
      const request = route.request();
      const url = new URL(request.url());
      if (url.origin === origin) {
        if (request.method() === 'GET' && ['/', '/api/status', '/api/agents', '/favicon.ico'].includes(url.pathname))
          return route.continue();
        if (request.method() === 'POST' && url.pathname === '/api/pair')
          return route.continue();
        if (request.method() === 'POST' && url.pathname === '/api/team') {
          const body = request.postDataJSON();
          if (['filter','view_query','relations','waits','workflow_query','validation_query',
            'proposal_query','defect_query','retrieval_query'].includes(body.area) &&
            !body.request && !body.expected)
            return route.continue();
        }
      }
      denied.push(request.method() + ' ' + url.pathname);
      return route.abort();
    });
    await page.goto(origin);
    const [response] = await Promise.all([
      page.waitForResponse(origin + '/api/pair'),
      page.locator('#pairStart').click(),
    ]);
    assert.equal(response.status(), 202);
    const pair = await page.locator('#pairCode').textContent();
    assert(/^[a-f0-9]{20}$/.test(pair));
    // Captured only by the Python test process for this disposable browser.
    console.log(pair);
    if (parent === 'audit') await auditWalkthrough(page, child);
    else if (resolution) await resolutionWalkthrough(page, parent, child, job, title);
    else await walkthrough(page, origin, parent, child, job, title, unblocks);
    assert.equal(faults, 0);
    assert.deepEqual(denied, []);
    console.log('PASS');
  } finally {
    control.close();
    if (browser) await browser.close();
  }
}

main().catch(error => {
  // Exclude DOM dumps, URL query strings, request bodies and browser credentials.
  console.error('Agent browser check failed:', error.name,
    error.stack?.split('\n').filter(line => /^\s+at\s/.test(line) && line.includes('agent_sessions_ui.cjs')).slice(0, 3).join('\n'));
  process.exitCode = 1;
});
