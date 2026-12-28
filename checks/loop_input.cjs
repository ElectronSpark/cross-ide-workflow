// Run only through loop_input.py --browser with a fresh Pilot.
'use strict';
const assert = require('node:assert/strict');
const {chromium} = require('playwright');

async function main() {
  const port = Number(process.argv[2]);
  assert(Number.isInteger(port) && port > 1024 && port <= 65535 && port !== 17836);
  const origin = 'http://127.0.0.1:' + port;
  const browser = await chromium.launch({channel:'chrome', headless:true, chromiumSandbox:true,
    args:['--disable-background-networking','--no-proxy-server','--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1']});
  const errors = [];
  async function connect() {
    const page = await browser.newPage({serviceWorkers:'block', acceptDownloads:false, locale:'zh-CN'});
    page.setDefaultTimeout(15000);
    page.on('pageerror', error => errors.push(error.message));
    await page.route('**/*', route => {
      const req = route.request(), url = new URL(req.url());
      if (url.origin === origin) {
        if (req.method() === 'GET' && ['/', '/api/status', '/favicon.ico'].includes(url.pathname))
          return route.continue();
        if (req.method() === 'POST' && url.pathname === '/api/pair') return route.continue();
        if (req.method() === 'POST' && url.pathname === '/api/team') {
          const data = req.postDataJSON();
          if (data.area === 'command_center' && ['ask','note','analysis','transfer_note'].includes(data.body.op))
            return route.continue();
          if (!data.request && data.area.endsWith('_query')) return route.continue();
        }
      }
      return route.abort();
    });
    await page.goto(origin);
    const [pair] = await Promise.all([page.waitForResponse(origin+'/api/pair'), page.click('#pairStart')]);
    assert.equal(pair.status(), 202);
    console.log(await page.textContent('#pairCode'));
    await page.click('#commandTab');
    await page.fill('#commandQuery', '#1');
    return page;
  }
  async function submit(page, op, text, status=200) {
    if (text !== null) await page.fill('#team-text', text);
    const [reply] = await Promise.all([
      page.waitForResponse(r => r.url() === origin+'/api/team' &&
        r.request().postDataJSON().area === 'command_center'),
      page.click('#teamSubmit')
    ]);
    assert.equal(reply.request().postDataJSON().body.op, op);
    assert.equal(reply.status(), status);
    if (status === 200) await page.locator('#teamDialog').waitFor({state:'hidden'});
  }
  try {
    const author = await connect(), other = await connect();
    await author.click('#commandAnalyze');
    await other.click('#commandNote');
    await submit(other, 'note', 'private-note');
    await other.locator('#commandTurns').getByText('private-note').waitFor();
    await other.click('#commandAsk');
    await submit(other, 'ask', 'progress?');
    await submit(author, 'analysis', 'analysis draft', 409);
    await author.locator('#teamError').filter({hasText:'版本'}).waitFor();
    assert.equal(await author.inputValue('#team-text'), 'analysis draft');
    await author.click('#teamCancel');
    await author.locator('#commandTurns').getByText('progress?').waitFor();
    await author.click('#commandAnalyze');
    const preview = await author.innerText('#commandContext');
    assert(preview.includes('progress?') && !preview.includes('private-note'));
    await submit(author, 'analysis', 'analysis draft');
    await author.locator('#commandTurns [data-command-turn="3"]').waitFor();
    const note = author.locator('#commandTurns [data-command-turn="1"]');
    await note.getByRole('button', {name:'将想法 #1 转工单'}).click();
    assert.equal(await author.locator('#team-text').isEditable(), false);
    assert.equal(await author.locator('#team-job').isEditable(), false);
    assert.equal(await author.inputValue('#team-text'), 'private-note');
    await author.fill('#team-title', 'Explicit transfer');
    await submit(author, 'transfer_note', null);
    await note.getByRole('button', {name:'已登记 · 查看工单 #3'}).waitFor();
    assert.deepEqual(errors, []);
    console.log('PASS');
  } finally {
    await browser.close();
  }
}

main().catch(error => { console.error(error.message); process.exitCode = 1; });
