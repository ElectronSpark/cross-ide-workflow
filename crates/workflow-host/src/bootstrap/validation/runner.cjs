'use strict';
// Compiled into the runner. The only real browser target is its own empty pilot.
const assert = require('node:assert/strict');
const path = require('node:path');
const fs = require('node:fs');
const [modules, chrome, target] = process.argv.slice(1);
const {chromium} = require(path.join(modules, 'playwright'));

async function main() {
  const fixture = target === 'synthetic';
  if (!fixture) assert(/^\d+$/.test(target) && +target > 1024 && +target <= 65535 && +target !== 17836);
  const origin = fixture ? null : 'http://127.0.0.1:' + target;
  const browser = await chromium.launch({
    executablePath: chrome, headless: true, chromiumSandbox: true,
    args: ['--disable-background-networking', '--no-proxy-server',
           '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1']
  });
  try {
    const page = await browser.newPage({
      viewport: {width: 1280, height: 860}, permissions: [], serviceWorkers: 'block',
      locale: 'zh-CN', javaScriptEnabled: !fixture, acceptDownloads: false
    });
    const errors = [];
    page.on('pageerror', () => errors.push('page'));
    await page.route('**/*', route => {
      const request = route.request(), url = new URL(request.url());
      if (origin && url.origin === origin && !url.search) {
        if (request.method() === 'GET' && ['/', '/favicon.ico', '/api/status'].includes(url.pathname)) {
          return route.continue();
        }
        if (request.method() === 'POST' && url.pathname === '/api/pair') return route.continue();
        if (request.method() === 'POST' && url.pathname === '/api/team') {
          const data = request.postDataJSON();
          if (data.area === 'workflow_query' && data.body?.op === 'catalog'
            && Object.keys(data).length === 2 && Object.keys(data.body).length === 1) {
            return route.continue();
          }
        }
      }
      return route.abort();
    });
    if (fixture) {
      await page.setContent(fs.readFileSync(0, 'utf8'));
      assert(await page.title());
      const key = await page.locator('button[data-page]').first().getAttribute('data-page');
      assert(/^[A-Za-z0-9_-]+$/.test(key));
      assert.equal(await page.locator('section[id="' + key + '"]').count(), 1);
      console.log('synthetic');
      return;
    }
    await page.goto(origin);
    const [pair] = await Promise.all([
      page.waitForResponse(origin + '/api/pair'), page.locator('#pairStart').click()
    ]);
    assert.equal(pair.status(), 202);
    const code = await page.locator('#pairCode').innerText();
    assert(/^[0-9a-f]{20}$/.test(code));
    console.log(code); // private pipe to this pilot's approving adapter
    for (const [id, probe] of [['sprints', '#sprintActions [data-sprint-action=draft]'],
                              ['workflows', '#wfInstances p'], ['work', '#workTitle']]) {
      await page.locator('nav [data-page=' + id + ']').click();
      await page.locator('#' + id + ' ' + probe).waitFor();
      assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1));
    }
    assert.equal(errors.length, 0);
    console.log('pilot');
  } finally {
    await browser.close();
  }
}
main().catch(() => { process.exitCode = 1; });
