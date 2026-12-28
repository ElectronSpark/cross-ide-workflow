'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const readFigures = rows => rows.evaluateAll(elements => elements.map(row => [
  row.firstElementChild.textContent, row.lastElementChild.textContent,
]));

async function verifyFigures(ui, counts, fees) {
  assert.deepEqual(await readFigures(ui('#overviewMetrics button')), [
    ['全部工单', String(counts.all)],
    ['业务在途', String(counts.active)],
    ['排队中', String(counts.queued)],
    ['验收与异常', String(counts.exceptions)],
    ['已接受', String(counts.accepted)],
  ]);
  assert.deepEqual(await readFigures(ui('#overviewCosts .ov-stat')), [
    ['执行与复核', counts.active + ' 张'],
    ['原操作待核', counts.uncertain + ' 张'],
    ['费用待核', fees],
  ]);
}

function denseSnapshot() {
  const topics = [
    '界面导航', '交付清单', '资源台账', '状态反馈', '独立复核', '排程依赖',
    '通知收件', '筛选条件', '原单回查', '停令核验', '会话恢复',
  ];
  const items = Array.from({length:88}, (_, index) => ({
    id:index + 1, group:index + 1, state:'done', phase:'work', run:2000 + index,
    title:topics[index % topics.length] + ' · 验收批次 ' + (Math.floor(index / topics.length) + 1),
    updated:1797246000 + index * 1500,
  }));
  items.push(
    {id:89, group:89, state:'running', phase:'work', run:3209, updated:1797380100,
      title:'跨页回查保留原工单与筛选条件'},
    {id:90, group:90, state:'acceptance', phase:'review', run:3194, updated:1797378000,
      title:'工作台通知分组与未读数核验'},
  );
  const titles = [
    '待办排序按队首依赖显示', '票据回收后核对原操作', '批量验证失败定位到变更',
    '资源占用和释放记录互查', '刷新后还原项目清单位置', '阻塞原因与责任岗位核对',
    '筛选视图按来源校对', '本地试合并记录查回', '项目历史追溯覆盖检查',
    '状态汇总读数与报表对照', '移动端展开与焦点顺序', '只读席的可见范围复核',
    '备份目录提示改写', '延期项保留原排程位置', '并行工作树边界复核',
    '多角色审批去重', '失败回件的重复检验', '已收件来源提示补全',
    '运行维护入口可达性', '恢复前的记录差异预演', '审计记录按原号检索',
    '任务停用后的队列回读',
  ];
  const queued = titles.map((title,index) => {
    const id = 91 + index;
    return {id, group:id, state:'queued', phase:'work', run:0, title,
      updated:1797376000 + index * 30, plan:{held:id === 104}};
  });
  items.push(...queued);

  const queue = queued.filter(job => !job.plan.held).map(({id}) => {
    const row = {job:id, phase:'work', owner:'演练主控', after:[], sprint_blocked:id >= 105};
    if (id <= 92) return {...row, reason:'原单待批', next:'核对申请与原工单的适用范围。'};
    if (id <= 94) return {...row, reason:'资源容量不足', next:'等待当前租约释放，再沿原单核查。'};
    if (id >= 105) return {...row, reason:'积压池待安排', next:'留在积压池，等待纳入后续计划。'};
    return {...row, reason:'等待前置交付', next:'等待前置工单完成核验。', after:[89]};
  });
  const requests = queued.slice(0,2).map(job => ({
    id:501 + job.id - 91, job:job.id, group:job.group, affected:[job.id],
    active:true, approval:'approval', kind:'dispatch', title:job.title, phase:'work',
    attempt:1, reason:'仅为界面演练，等待原申请核对',
  }));
  const sprintJobs = [87,88,89,90,91,92,93,94];
  const mapping = [
    ...sprintJobs.map(job => ({job, line:'member', sprint:7})),
    ...queue.filter(row => row.sprint_blocked).map(({job}) => ({job, line:'backlog', sprint:null})),
  ];

  return {
    project:'隔离模拟 · 多状态演练', mode:'pilot', version:'5.52.0-preview',
    build:'offline-demo', revision:4123, items, backlog:[], history:[],
    paused:false, busy:true, issue:'',
    executor_seat:{state:'held', occupied:1, capacity:1, run:3209, fence:4209},
    scheduler:{item:89, label:'正在制作候选', role:'制作席', owner:'演练岗位',
      action:'等待候选回件，随后复核界面上的原单与筛选条件。', waiting:21,
      progress:{run:3209, time:1797380100}},
    team:{
      version:824, planning:{version:4, groups:items.filter(job => job.state !== 'done').map(job => job.group)},
      command_center:{
        requests, answers:[], notices:[], permits:[],
        next:{
          89:{label:'制作中', text:'等待当前候选回件。'},
          90:{label:'待验收', text:'对照独验意见复核清单和未读数。'},
          91:{label:'原单待批', text:'先核对当前生效申请。'},
        },
        audit:{ok:true, head:4121, count:3, imported:0, legacy:[], operations:[
          {run:3194, job:90, event:'settled', phase:'review'},
          {id:4120, run:3201, job:88, group:88, attempt:1, time:1797370500, event:'cost_pending', phase:'review'},
          {run:3209, job:89, event:'reserved', phase:'work'},
        ]},
      },
      portfolio:{reconcile:{pending:[], conflicts:[], checks:[]}},
      gateway:{codex:{enabled:true, pending:3209, used:7, remaining:3, groups:[89]}},
      resource_center:{
        totals:{pools:3, online:2, held:1, blocked:queue.length}, queue,
        pools:[
          {name:'本机制作', band:'full', held:1, capacity:1, unit:'席'},
          {name:'独立复核', band:'free', held:0, capacity:2, unit:'席'},
          {name:'归档检查', band:'offline', held:0, capacity:1, unit:'席'},
        ],
      },
      sprint:{mapping, rows:[{
        id:7, name:'桌面交付与原件核查', state:'active', mode:'goal',
        covered:2, total:4, used:7, settled:6, pending:1, cost_pending:1, jobs:sprintJobs,
      }]},
    },
  };
}

async function verifyDenseOverview(tab, ui) {
  await tab.setViewportSize({width:1440, height:960});
  const snapshot = denseSnapshot();
  await tab.evaluate(snapshot => {
    state = snapshot;
    access = "synthetic-overview-access";
    online = true;
    for (const button of all('#primaryNav button[data-page]')) button.hidden = false;
    connection();
    show('pairing',false);
    notice('network','');
    text('syncTime','14:35:00');
    renderHost();
    renderOverview();
  }, snapshot);

  const overview = ui('#overview');
  const nav = ui('#primaryNav button[data-page]:visible');
  assert.equal(await nav.count(), 20);
  assert.equal(await ui('#project').innerText(), '本机单项目 · 隔离模拟 · 多状态演练');
  assert.equal(await ui('#build').innerText(), '5.52.0-preview · offline-demo');
  assert.equal(await ui('#connectionText').innerText(), '执行中');
  assert.equal(await ui('#overviewHealth strong').innerText(), '执行中');
  await verifyFigures(ui, {all:112, active:1, queued:21, exceptions:1, accepted:88, uncertain:0}, '1 次');
  assert.match(await ui('#overviewFocus').innerText(), /跨页回查保留原工单与筛选条件/);
  assert.match(await ui('#overviewRecent').innerText(), /工作台通知分组与未读数核验/);
  assert.match(await ui('#overviewWait').innerText(), /原单待批/);
  assert.match(await ui('#overviewWait').innerText(), /积压池待安排/);
  assert.match(await ui('#overviewSprint').innerText(), /桌面交付与原件核查/);
  assert.match(await ui('#overviewSprint').innerText(), /2 \/ 4/);
  const capacity = Object.fromEntries(await readFigures(ui('#overviewCapacity .ov-stat')));
  assert.equal(capacity['在线资源池'], '2 / 3');
  assert.equal(capacity['占用中租约'], '1');
  assert.equal(capacity['逻辑执行席'], '使用中 · 已占 1 / 1');
  assert.equal(await ui('#overviewFlow').innerText(), '正在推进 · 1 张在途');
  assert.equal(await ui('#overviewMetrics .total small').innerText(), '挂起 1');
  assert.equal(await ui('#overviewHead').innerText(), '调度选中 #89');
  assert.deepEqual(await ui('#overviewAction button').allTextContents(), [
    '待验收 1 张', '待批 2 份', '费用待核 1 次',
  ]);
  assert.equal(await ui('#overviewFocus .ov-ticket').count(), 1);
  assert.equal(await ui('#overviewWait details[open]').count(), 0);

  const output = screenshotDirectory();
  if (output) {
    assert.equal(tab.url(), 'about:blank');
    assert(await tab.evaluate(() => !$('pairing').getClientRects().length && !access && !token));
    const publicText = await ui('body').innerText();
    assert(!/[a-f0-9]{32,}|配对此浏览器|(?:[A-Z]:[\\/]|Users[\\/])/i.test(publicText),
      'Dense screenshot must contain only public fixture labels');
    const clipped = await nav.evaluateAll(buttons => buttons.filter(button => {
      const nav = button.closest('nav');
      const top = nav.getBoundingClientRect().top + nav.clientTop;
      const item = button.getBoundingClientRect();
      return item.top < top - 1 || item.bottom > top + nav.clientHeight + 1;
    }).map(button => button.dataset.page));
    assert.deepEqual(clipped, []);
    await tab.screenshot({path:path.join(output, 'overview-dense-1440.png'), fullPage:true, animations:'disabled'});
    await overview.screenshot({path:path.join(output, 'overview-dense-content-1440.png'), animations:'disabled'});
    await tab.setViewportSize({width:1440, height:900});
    await tab.evaluate(() => scrollTo(0,0));
    await tab.screenshot({path:path.join(output, 'overview-dense-first-screen-1440.png'), animations:'disabled'});
  }

  const groups = ui('#overviewWait details[data-reason]');
  const first = groups.first();
  const next = groups.nth(1);
  const firstTicket = first.getByRole('button').first();
  const nextTicket = next.getByRole('button').first();
  await first.locator('summary').click();
  await firstTicket.waitFor();
  assert(await firstTicket.isEnabled());
  const setOnline = value => tab.evaluate(value => {
    online = value;
    renderOverview();
  }, value);
  await setOnline(false);
  assert.equal(await ui('#overviewHealth strong').innerText(), '连接中断');
  await firstTicket.waitFor();
  assert(await firstTicket.isDisabled());
  await next.locator('summary').click();
  await nextTicket.waitFor();
  assert(await nextTicket.isDisabled());
  await setOnline(true);
  assert.equal(await ui('#overviewHealth strong').innerText(), '执行中');
  await firstTicket.waitFor();
  await nextTicket.waitFor();
  assert(await firstTicket.isEnabled());
  assert(await nextTicket.isEnabled());

  await ui('#overviewAction').getByRole('button',{name:'费用待核 1 次'}).click();
  assert.equal(await ui('#auditType').inputValue(), 'run');
  assert.equal(await ui('#auditQuery').inputValue(), '3201');
  assert.match(await ui('#auditResults').innerText(), /执行席已释放 · 费用待核/);
  assert.equal(await ui('#auditResults [data-audit-job="88"]').count(), 1);
}

async function verifySyntheticFigures(page) {
  const context = await page.context().browser().newContext({
    viewport:page.viewportSize(), offline:true, serviceWorkers:'block',
  });
  try {
    const tab = await context.newPage();
    const faults = [];
    tab.on('request', request => faults.push(request.method() + ' ' + request.url()));
    tab.on('pageerror', error => faults.push(error.message));
    await context.route('**/*', route => route.abort());
    const html = fs.readFileSync(path.join(__dirname, '../crates/workflow-host/src/office.html'), 'utf8');
    await tab.setContent(html);

    const operations = [
      {run:701, event:'reserved'},
      {run:801, event:'cost_pending', time:1700000010},
      {run:711, event:'settled'},
      {run:801, event:'cost_pending', time:1700000011},
      {run:802, event:'cost_pending'},
    ];
    await tab.evaluate(operations => {
      const items = [
        ['queued',0], ['running',701], ['reviewing',703], ['uncertain',704],
        ['queued',0], ['done',712],
      ].map(([state,run], index) => ({
        id:index + 1, group:index + 1, title:'合成工单 ' + (index + 1),
        state, run, phase:'work', updated:1700000000 + index, plan:{held:index === 4},
      }));
      state = {
        items, project:'离线总览反例', mode:'pilot', version:'fixture', revision:1,
        team:{version:1, command_center:{requests:[], audit:{ok:true, head:5, operations}}},
      };
      online = true;
      show('overviewTab',true);
      page('overview');
    }, operations);

    const ui = selector => tab.locator(selector);
    const counts = {all:6, active:2, queued:1, exceptions:1, accepted:1, uncertain:1};
    const auditLinks = ui('#overviewCosts [data-audit-target]');
    const chargeRuns = () => tab.evaluate(() =>
      overviewCharges(state.team.command_center.audit)?.map(op => op.run).sort((a,b) => a - b) ?? null);
    assert.deepEqual(await chargeRuns(), [801,802]);
    await verifyFigures(ui, counts, '2 次');
    assert.deepEqual((await auditLinks.evaluateAll(links => links.map(link => link.dataset.auditTarget))).sort(),
      ['run-801','run-802']);
    assert.match(await ui('#overviewHealth strong').innerText(), /原操作待核/);

    const setAudit = audit => tab.evaluate(audit => {
      state.team.command_center.audit = audit;
      renderOverview();
    }, audit);
    await setAudit({ok:false, head:6, operations});
    assert.equal(await chargeRuns(), null);
    await verifyFigures(ui, counts, '未核实');
    assert.equal(await auditLinks.count(), 0);
    assert.equal(await ui('#overviewHealth strong').innerText(), '审计异常');

    await setAudit(null);
    assert.equal(await chargeRuns(), null);
    await verifyFigures(ui, counts, '未核实');
    assert.equal(await auditLinks.count(), 0);
    assert.match(await ui('#overviewCosts').innerText(), /未提供费用审计/);

    await setAudit({ok:true, head:7, operations:operations.filter(op => op.event !== 'cost_pending')});
    await verifyFigures(ui, counts, '0 次');
    assert.equal(await auditLinks.count(), 0);
    assert.doesNotMatch(await ui('#overviewCosts').innerText(), /释放执行席|执行席已?释放/);

    const headline = ui('#overviewHealth strong');
    await tab.evaluate(() => {
      state.items = state.items.map(item => ({...item, state:'done'}));
      state.busy = true;
      state.executor_seat = {state:'free', occupied:0, capacity:1};
      renderOverview();
    });
    assert.equal(await headline.innerText(), '原操作待核');
    await tab.evaluate(() => {
      state.busy = false;
      state.executor_seat.occupied = 1;
      renderOverview();
    });
    assert.equal(await headline.innerText(), '原操作待核');
    await tab.evaluate(() => {
      state.executor_seat.occupied = 0;
      renderOverview();
    });
    assert.equal(await headline.innerText(), '空闲');
    await tab.evaluate(() => {
      state.team.portfolio = {reconcile:{pending:[{group:1}]}};
      state.team.version += 1;
      renderOverview();
    });
    assert.equal(await headline.innerText(), '对账需核查');

    await tab.evaluate(() => {
      state.team.portfolio = null;
      document.querySelector('nav [data-page="board"]').hidden = false;
      state.team.board = {goals:[{group:1, conflict:true, closed:true}]};
      renderOverview();
    });
    assert.equal(await headline.innerText(), '交付证据冲突');
    assert.match(await ui('#overviewAction').innerText(), /交付冲突 1 项/);
    await tab.evaluate(() => {
      state.team.board.goals[0] = {group:1, closable:true, closed:false};
      renderOverview();
    });
    assert.equal(await headline.innerText(), '目标待关闭');
    assert.match(await ui('#overviewAction').innerText(), /待关目标 1 项/);
    await tab.evaluate(() => {
      state.team.board.goals[0].closed = true;
      state.items[0].state = 'queued';
      state.items[0].plan.held = true;
      state.items[1].state = 'queued';
      state.items[2].state = 'queued';
      state.items[2].plan = {held:true, cancelled:true};
      state.items[3].state = 'unknown';
      state.scheduler = {item:2, role:'主控岗', action:'等待核查'};
      renderOverview();
    });
    await verifyFigures(ui, {all:6, active:0, queued:1, exceptions:0, accepted:2, uncertain:0}, '0 次');
    assert.equal(await ui('#overviewHead').innerText(), '调度选中 #2');
    assert.equal(await ui('#overviewFocus .mono').innerText(), '#2');
    assert.equal(await ui('#overviewMetrics .total small').innerText(), '挂起 1 · 取消 1 · 其他 1');
    await verifyDenseOverview(tab, ui);
    assert.deepEqual(faults, []);
  } finally {
    await context.close();
  }
}

function screenshotDirectory() {
  const directory = process.env.WORKFLOW_UI_SHOTS;
  if (!directory) return null;
  const output = fs.realpathSync(directory);
  assert(fs.statSync(output).isDirectory(), 'WORKFLOW_UI_SHOTS must be an existing directory');
  return output;
}

async function saveOverview(overview, hasWork, width) {
  const output = screenshotDirectory();
  if (!output) return;
  const filename = 'overview-' + (hasWork ? 'with-work' : 'empty') + '-' + width + '.png';
  await overview.screenshot({path:path.join(output, filename), animations:'disabled'});
}

// The s79_browser driver pairs with a disposable Pilot and rejects unexpected requests.
module.exports = async ({page,ui}) => {
  const overview = ui('#overview');
  const current = name => ui('nav button[data-page="' + name + '"][aria-current="page"]');
  const resourceGroup = ui('nav button[aria-controls="nav-system"]');
  const statusURL = new URL('/api/status', page.url()).href;
  const readStatus = async action => {
    const [response] = await Promise.all([
      page.waitForResponse(reply => reply.url() === statusURL && reply.status() === 200),
      action(),
    ]);
    const snapshot = await response.json();
    assert.equal(snapshot.mode, 'pilot');
    return snapshot;
  };
  const showOverview = async () => {
    await current('overview').waitFor();
    await overview.getByRole('heading', {name:'项目总览', exact:true, level:1}).waitFor();
  };
  const businessState = snapshot => ({
    revision:snapshot.revision,
    teamVersion:snapshot.team.version,
    paused:snapshot.paused,
    busy:snapshot.busy,
    items:snapshot.items,
    requests:snapshot.team.command_center.requests,
    gateway:snapshot.team.gateway.codex,
  });

  await showOverview();
  assert.equal(await current('overview').innerText(), '总览');
  assert.equal(await ui('#pagePath').textContent(), '工作台 › 总览');
  assert(await ui('#work').isHidden());
  assert(await ui('#pairing').isHidden());

  const before = await readStatus(() => ui('#refresh').click());
  assert.equal(before.busy, false);
  assert.equal(before.team.gateway.codex.pending, null);
  const version = await ui('#overviewVersion').innerText();
  assert(version.includes(before.version) && version.endsWith('记录 ' + before.revision));
  for (const id of ['Health','Metrics','Focus','Wait','Sprint','Capacity','Costs','Recent'])
    await ui('#overview' + id).waitFor();
  const items = before.items;
  const active = items.filter(item => ['running','reviewing'].includes(item.state));
  const counts = {
    all:items.length,
    active:active.length,
    queued:items.filter(item => item.state === 'queued' && !item.plan?.cancelled && !item.plan?.held).length,
    exceptions:items.filter(item => ['acceptance','returned','blocked','uncertain'].includes(item.state)).length,
    accepted:items.filter(item => item.state === 'done').length,
    uncertain:items.filter(item => item.state === 'uncertain').length,
  };
  const audit = before.team.command_center.audit;
  assert.equal(audit.ok, true);
  const fees = new Set(audit.operations.filter(op => op.event === 'cost_pending').map(op => op.run));
  await verifyFigures(ui, counts, fees.size + ' 次');
  const totals = before.team.resource_center.totals;
  const capacity = Object.fromEntries(await readFigures(ui('#overviewCapacity .ov-stat')));
  assert.equal(capacity['在线资源池'], totals.online + ' / ' + totals.pools);
  assert.equal(capacity['占用中租约'], String(totals.held));
  await overview.getByText('暂无 Sprint').waitFor();
  if (items.length === 0) await ui('#overviewFocus').getByText('暂无工单').waitFor();
  assert.equal(await overview.locator('[data-op], [data-team]').count(), 0);

  const waiting = items.filter(item => !['done','running','reviewing'].includes(item.state));
  if (waiting.length) {
    const group = ui('#overviewWait details[data-reason]').first();
    await group.locator('summary').click();
    const ticket = group.getByRole('button').first();
    await ticket.waitFor();
    const id = await ticket.locator('.mono').innerText();
    const item = waiting.find(item => '#' + item.id === id);
    assert(item, 'Waiting group must link to an original waiting ticket');
    assert.equal(await ticket.locator('.ov-copy strong').innerText(), item.title);
    await readStatus(() => ui('#refresh').click());
    assert(await group.evaluate(details => details.open));
    await saveOverview(overview, true, page.viewportSize().width);

    await ticket.click();
    await current('work').waitFor();
    assert.equal(await ui('#workSearch').inputValue(), '#' + item.id);
    await ui('#workDetail').getByRole('heading', {name:item.title, level:2, exact:true}).waitFor();
    await page.goBack();
    await showOverview();
  } else {
    await ui('#overviewWait').getByText('暂无待处理工单。', {exact:true}).waitFor();
    await saveOverview(overview, items.length > 0, page.viewportSize().width);
  }

  assert.equal(await resourceGroup.getAttribute('aria-expanded'), 'true');
  await resourceGroup.click();
  assert.equal(await resourceGroup.getAttribute('aria-expanded'), 'false');
  assert(await ui('nav button[data-page="resources"]').isHidden());
  await readStatus(() => ui('#refresh').click());
  await showOverview();
  await page.reload();
  await showOverview();
  assert.equal(await resourceGroup.getAttribute('aria-expanded'), 'false');

  const go = name => overview.getByRole('button', {name, exact:true}).click();
  await go('查看全部工单');
  await current('work').waitFor();
  await ui('#work').getByRole('heading', {name:'工单中心', exact:true, level:1}).waitFor();
  for (const item of before.items)
    await ui('#workList button').filter({hasText:item.title}).first().waitFor();
  await page.goBack();
  await showOverview();

  await go('查看资源');
  await current('resources').waitFor();
  assert.equal(await resourceGroup.getAttribute('aria-expanded'), 'true');
  await page.goBack();
  await showOverview();
  await page.goForward();
  await current('resources').waitFor();
  await ui('nav button[data-page="overview"]').click();
  await showOverview();

  const after = await readStatus(() => ui('#refresh').click());
  assert.deepEqual(businessState(after), businessState(before));
  await verifySyntheticFigures(page);
};
