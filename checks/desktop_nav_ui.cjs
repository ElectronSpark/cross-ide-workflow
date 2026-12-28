'use strict';

// node checks/desktop_nav_ui.cjs [PATH_TO_TEST_WORKFLOW_EXE]
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const {chromium} = require('playwright');

const html = fs.readFileSync(path.join(__dirname, '../crates/workflow-host/src/office.html'), 'utf8');
if (process.argv[2]) assert(fs.readFileSync(process.argv[2]).includes(html), 'office.html differs from test binary');

const pages = [
  'work', 'commandCenter', 'board', 'finder', 'relations', 'inbox', 'retrieval',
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
    assert.equal(await nav.locator('button[data-page][hidden]').count(), 14);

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
      await button.click();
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

async function main() {
  const browser = await chromium.launch({
    channel: 'chrome', headless: true, chromiumSandbox: true,
    args: ['--disable-background-networking', '--no-proxy-server', '--host-resolver-rules=MAP * ~NOTFOUND']
  });
  try {
    for (const width of [1024, 1366, 1920]) await exercise(browser, width);
    console.log('Desktop navigation passed at 1024, 1366 and 1920px without host requests.');
  } finally {
    await browser.close();
  }
}

main().catch(error => { console.error(error); process.exitCode = 1; });
