'use strict';

// node checks/desktop_nav_ui.cjs [PATH_TO_TEST_WORKFLOW_EXE]
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const {chromium} = require('playwright');

const html = fs.readFileSync(path.join(__dirname, '../crates/workflow-host/src/office.html'), 'utf8');
if (process.argv[2]) assert(fs.readFileSync(process.argv[2]).includes(html), 'office.html differs from test binary');

const pages = [
  'overview', 'agents', 'work', 'commandCenter', 'board', 'finder', 'relations', 'inbox', 'retrieval',
  'decisions', 'design', 'sprints', 'workflows', 'validation', 'defects',
  'resources', 'gateway', 'plan', 'ops', 'feedback'
];

async function exercise(browser, width) {
  const context = await browser.newContext({
    offline: true, serviceWorkers: 'block', locale: 'zh-CN', viewport: {width, height: 800}
  });
  try {
    const tab = await context.newPage();
    tab.setDefaultTimeout(5000);
    const faults = [];
    tab.on('request', request => faults.push(request.method() + ' ' + request.url()));
    tab.on('pageerror', error => faults.push(error.message));
    await tab.setContent(html);

    const nav = tab.getByRole('navigation').filter({has: tab.locator('[data-page="work"]')});
    const links = nav.locator('button[data-page]');
    const groups = nav.locator('button[aria-expanded][aria-controls]');
    const link = name => nav.locator('button[data-page="' + name + '"]');
    const visiblePages = () => nav.locator('button[data-page]:visible').evaluateAll(buttons =>
      buttons.map(button => button.dataset.page).sort());
    assert.deepEqual(await links.evaluateAll(buttons => buttons.map(button => button.dataset.page).sort()),
      [...pages].sort());
    assert.deepEqual(await visiblePages(), ['feedback', 'ops', 'plan', 'work']);
    assert.equal(await nav.locator('button[data-page][hidden]').count(), 16);
    assert.equal(await nav.locator('#nav-work button[data-page]').first().getAttribute('data-page'), 'overview');

    // Isolate navigation from the host while retaining the original button visibility mechanism.
    await tab.evaluate(() => {
      for (const button of document.querySelectorAll('nav button[data-page]')) {
        if (button.id) show(button.id, true);
        else button.hidden = false;
      }
      show('pairing', false);
    });
    assert.deepEqual(await visiblePages(), [...pages].sort());
    assert.equal(await groups.count(), 5);
    const controls = await groups.evaluateAll(buttons => buttons.map(button => {
      const id = button.getAttribute('aria-controls');
      const panel = document.getElementById(id);
      return {
        id, label: button.textContent.trim(), expanded: button.getAttribute('aria-expanded'),
        pages: [...(panel?.querySelectorAll('button[data-page]') ?? [])].map(link => link.dataset.page)
      };
    }));
    assert.equal(new Set(controls.map(group => group.id)).size, 5);
    assert(controls.every(group => group.label && group.pages.length && group.expanded === 'true'));
    assert.deepEqual(controls.flatMap(group => group.pages).sort(), [...pages].sort());

    const labelOf = button => button.evaluate(element => [...element.childNodes]
      .filter(node => node.nodeType === Node.TEXT_NODE).map(node => node.textContent.trim()).join(''));

    async function current(name) {
      assert.deepEqual(await nav.locator('[aria-current="page"]').evaluateAll(buttons =>
        buttons.map(button => button.dataset.page)), [name]);
      const button = link(name);
      assert(await button.isVisible(), name + ' current button is hidden');
      const group = controls.find(entry => entry.pages.includes(name));
      const label = await labelOf(button);
      assert(label);
      assert.equal(await tab.locator('#pagePath').textContent(), group.label + ' › ' + label);
      const edges = await button.evaluate(element => {
        const nav = element.closest('nav');
        const start = nav.getBoundingClientRect().top + nav.clientTop;
        const item = element.getBoundingClientRect();
        return {start, end: start + nav.clientHeight, top: item.top, bottom: item.bottom};
      });
      assert(edges.top >= edges.start - 1 && edges.bottom <= edges.end + 1,
        width + 'px: ' + name + ' current button is clipped ' + JSON.stringify(edges));
      assert.deepEqual(await tab.evaluate(ids => ids.filter(id => !document.getElementById(id).hidden), pages),
        [name]);
    }

    await current('work');
    await tab.evaluate(() => {
      text('planningState', '合成排程 · 队首目标 #1');
      text('schedulerState', '合成调度 · 正在等待');
      text('schedulerAction', '下一步核对当前申请');
      show('planningPanel', true);
      show('scheduler', true);
    });
    const cards = await tab.evaluate(() => {
      const bounds = id => {
        const {top, left, right} = document.getElementById(id).getBoundingClientRect();
        return {top, left, right};
      };
      return {planning: bounds('planningPanel'), scheduler: bounds('scheduler'), work: bounds('work')};
    });
    if (width >= 1366) {
      assert(Math.abs(cards.planning.top - cards.scheduler.top) <= 1 &&
        cards.planning.right <= cards.scheduler.left + 1, 'Planning and scheduler cards must share a row');
    }
    for (const id of ['planningState', 'planningHead', 'schedulerState', 'schedulerAction', 'schedulerOpen'])
      assert(await tab.locator('#' + id).isVisible(), id + ' must remain visible with both cards');
    await tab.evaluate(() => show('planningPanel', false));
    assert.equal(await tab.locator('#planningPanel').isVisible(), false);
    const scheduler = await tab.locator('#scheduler').boundingBox();
    assert(scheduler && Math.abs(scheduler.x - cards.work.left) <= 1 &&
      Math.abs(scheduler.x + scheduler.width - cards.work.right) <= 1, 'Lone scheduler must span the work area');
    assert(await tab.locator('#schedulerAction').isVisible());
    assert(await tab.locator('#schedulerOpen').isVisible());
    await tab.evaluate(() => show('scheduler', false));

    const bounds = await tab.evaluate(() => {
      const rect = element => {
        const {left, right, width} = element.getBoundingClientRect();
        return {left, right, width};
      };
      return {
        nav: rect(document.querySelector('nav:has(button[data-page])')),
        main: rect(document.querySelector('main')),
        client: document.documentElement.clientWidth
      };
    });
    assert(bounds.nav.width >= 160 && bounds.nav.width <= 220, JSON.stringify(bounds));
    assert(bounds.nav.left >= -1 && bounds.nav.left <= 24, JSON.stringify(bounds));
    assert(bounds.main.left >= bounds.nav.right - 1 && bounds.main.left <= bounds.nav.right + 24,
      JSON.stringify(bounds));
    assert(Math.abs(bounds.client - bounds.main.right) <= 24, JSON.stringify(bounds));

    for (const name of pages) {
      const button = link(name);
      // The session view rechecks eligibility on entry, even in the offline navigation fixture.
      if (name === 'agents') await tab.evaluate(() => {
        access = 'synthetic-nav';
        state = {team:{},items:[]};
      });
      await button.click();
      if (name === 'agents') await tab.evaluate(() => { access = ''; state = null; });
      await current(name);
      assert(await tab.evaluate(() => document.documentElement.scrollWidth <=
        document.documentElement.clientWidth + 1), width + 'px: ' + name + ' overflows the page');
      if (name !== 'feedback') {
        const label = await labelOf(button);
        assert.equal(await tab.locator('#topic option[value="' + name + '"]').textContent(), label);
      }
    }

    const from = controls.find(group => group.pages.includes('feedback'));
    const index = controls.findIndex(group => group !== from);
    const toggle = groups.nth(index);
    const target = controls[index].pages[0];
    await toggle.focus();
    await tab.keyboard.press('Enter');
    assert.equal(await toggle.getAttribute('aria-expanded'), 'false');
    assert.equal(await link(target).isVisible(), false);
    assert.equal(await link(target).getAttribute('hidden'), null, 'The disclosure must preserve button eligibility');
    await tab.keyboard.press('Space');
    assert.equal(await toggle.getAttribute('aria-expanded'), 'true');
    assert(await link(target).isVisible());
    await tab.keyboard.press('Enter');
    assert.equal(await toggle.getAttribute('aria-expanded'), 'false');
    // Internal cross-page links use navigate() even when the destination disclosure is closed.
    await tab.evaluate(name => navigate(name), target);
    await current(target);
    assert.equal(await toggle.getAttribute('aria-expanded'), 'true');
    await link('feedback').click();
    assert.equal(await tab.locator('#topic').inputValue(), target);
    assert(await tab.locator('#topic').isVisible());
    assert(await tab.locator('#download').isVisible());
    await tab.locator('#note').fill('桌面导航反馈');
    assert(await tab.locator('#download').isEnabled());
    await link(target).click();
    await link('feedback').click();
    await current('feedback');
    assert.equal(await tab.locator('#topic').inputValue(), target);
    assert.equal(await tab.locator('#note').inputValue(), '桌面导航反馈');
    assert.deepEqual(faults, []);
  } finally {
    await context.close();
  }
}

async function exerciseHistory(browser) {
  const context = await browser.newContext({
    offline: true, serviceWorkers: 'block', locale: 'zh-CN', viewport: {width: 1366, height: 800}
  });
  const origin = 'https://km-desktop-fixture.test';
  const access = 'a'.repeat(64);
  const jobs = [91, 92, 93].map(id => ({id, group:id, state:'queued', phase:'work', title:'合成工单 '+id}));
  const queue = ['已停派', 'Sprint 已暂停', '容量不足'].map((reason, i) => ({
    job: jobs[i].id, phase:'work', reason, owner:'主控', next:'核对原件', after:[], sprint_blocked:i<2
  }));
  const snapshot = {
    token:'synthetic-token', project:'隔离桌面测试', mode:'pilot', items:jobs, backlog:[], history:[],
    team:{version:1, board:{cards:[], links:[], goals:[]}, inbox:{roles:[], messages:[]},
      decisions:{decisions:[], knowledge:[]},
      sprint:{rows:[], events:[], mapping:[{job:91,line:'backlog'}, {job:92,line:'member'}]},
      resource_center:{version:1, seat:{name:'隔离席'}, budget:{used:0, remaining:0},
        totals:{pools:1, online:1, held:0, blocked:3}, queue, pools:[{name:'test-pool', capacity:1,
          generation:1, unit:'slot', mode:'logical', free:1, held:0, band:'free', online:true,
          available:true, aliases:[]}], cycle:[], leases:[], resumes:{}, grants:[], incidents:[],
        proposals:[], events:[], recovery:[],
        dependencies:{reverse:{}, history:[], current:[]}}}
  };
  let permit = true;
  const faults = [];
  try {
    await context.route('**/*', route => {
      const request = route.request();
      const url = new URL(request.url());
      if (request.method()==='GET' && url.origin===origin) {
        if (url.pathname==='/') return route.fulfill({contentType:'text/html; charset=utf-8',body:html});
        if (url.pathname==='/favicon.ico') return route.fulfill({status:204});
        if (url.pathname==='/api/status') {
          if (permit && request.headers()['x-workflow-access']===access) return route.fulfill({json:snapshot});
          return route.fulfill({status:403});
        }
      }
      faults.push(request.method()+' '+url.pathname);
      return route.abort();
    });
    const tab = await context.newPage();
    tab.setDefaultTimeout(5000);
    tab.on('pageerror', error => faults.push(error.message));
    const link = name => tab.locator('nav button[data-page="'+name+'"]');
    const navCurrent = name => tab.locator('nav [aria-current="page"][data-page="'+name+'"]');
    const selected = () => tab.locator('nav [aria-current="page"]').getAttribute('data-page');
    const saved = () => tab.evaluate(() => history.state);
    const resourceSummary = tab.locator('#resourceGateSummary');
    const toggleFor = name => tab.locator('nav .nav-group').filter({
      has:tab.locator('button[data-page="'+name+'"]')
    }).locator('.nav-toggle');
    const planToggle = toggleFor('plan'), resourceToggle = toggleFor('resources');

    await tab.goto(origin+'/?page=resources#resources');
    assert.equal(tab.url(), origin+'/');
    assert.equal(await selected(), 'work');
    await tab.evaluate(() => history.replaceState({page:'resources',view:1},''));
    await tab.reload();
    assert.equal(await selected(), 'work');
    assert.equal(await link('resources').isVisible(), false);
    assert.equal(await link('overview').isVisible(), false);
    assert.deepEqual(await saved(), {page:'work'});

    await tab.goto(origin+'/?fixture=1#connect='+access);
    await navCurrent('overview').waitFor();
    await link('resources').waitFor();
    await link('work').click();
    await planToggle.click();
    await resourceToggle.click();
    await tab.locator('#workSearch').fill('合成工单 91');
    await tab.locator('#workDetail button').filter({hasText:/阶段需求/}).click();
    assert.equal(await selected(), 'resources');
    assert.equal(await resourceToggle.getAttribute('aria-expanded'), 'true');
    assert.equal(await tab.url(), origin+'/');
    assert.deepEqual(await tab.locator('#resourceTotals dt').allTextContents(),
      ['资源池','在线','占用中租约','综合受阻工单']);
    assert.deepEqual(await tab.locator('#resourceTotals dd').allTextContents(), ['1','1','0','3']);
    assert.match(await resourceSummary.innerText(), /Sprint 门禁限制 2 张，其中积压池待安排 1 张/);
    assert.equal(await tab.locator('#resourceQuery').inputValue(), '#91');
    assert.equal(await tab.locator('#resourceQueue [data-rank-job]').count(), 1);
    const oldResource = await saved();
    assert.deepEqual(Object.keys(oldResource).sort(), ['page','view']);
    assert.equal(oldResource.page, 'resources');

    await tab.goBack();
    assert.equal(await selected(), 'work');
    const oldWork = await saved();
    assert.equal(await tab.locator('#workSearch').inputValue(), '合成工单 91');
    await tab.goForward();
    assert.equal(await selected(), 'resources');
    assert.equal(await tab.locator('#resourceQuery').inputValue(), '#91');

    await tab.reload();
    await tab.locator('#resources').waitFor();
    assert.equal(await selected(), 'resources');
    assert.equal(await planToggle.getAttribute('aria-expanded'), 'false');
    assert.equal(await tab.locator('#resourceQuery').inputValue(), '');
    assert.equal(await tab.locator('#resourceQueue [data-rank-job]').count(), 3);
    const fresh = await context.newPage();
    await fresh.goto(origin+'/');
    await fresh.locator('nav [aria-current="page"][data-page="overview"]').waitFor();
    assert(await fresh.locator('#overview').isVisible());
    await fresh.close();

    await tab.goBack();
    assert.equal(await selected(), 'work');
    assert.equal(await tab.locator('#workSearch').inputValue(), '');
    await tab.goForward();
    assert.equal(await selected(), 'resources');
    assert.equal(await tab.locator('#resourceQuery').inputValue(), '');
    await link('ops').click();
    const newOps = await saved();
    assert.equal(newOps.page, 'ops');
    assert(![oldWork.view,oldResource.view].includes(newOps.view));
    await tab.goBack();
    assert.equal(await selected(), 'resources');
    assert(![oldWork.view,oldResource.view].includes((await saved()).view));
    await tab.goBack();
    assert.equal(await selected(), 'work');
    await tab.goForward();
    assert.equal(await selected(), 'resources');
    await tab.goForward();
    assert.equal(await selected(), 'ops');

    await link('resources').click();
    permit = false;
    await tab.reload();
    await tab.waitForFunction(() => document.getElementById('connectionText').textContent==='访问失效');
    assert.equal(await selected(), 'work');
    assert.equal(await link('resources').isVisible(), false);
    assert.equal(await link('overview').isVisible(), false);
    assert.deepEqual(await saved(), {page:'work'});
    assert.deepEqual(faults, []);
  } finally {
    await context.close();
  }
}

async function main() {
  const browser = await chromium.launch({
    channel: 'chrome', headless: true, chromiumSandbox: true,
    args: ['--disable-background-networking', '--no-proxy-server', '--host-resolver-rules=MAP * ~NOTFOUND']
  });
  try {
    for (const width of [1024, 1366, 1920]) await exercise(browser, width);
    await exerciseHistory(browser);
    console.log('Desktop navigation passed at 1024, 1366 and 1920px; reload, history and resource totals passed with synthetic replies.');
  } finally {
    await browser.close();
  }
}

main().catch(error => { console.error(error); process.exitCode = 1; });
