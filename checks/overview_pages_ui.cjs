'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

// Pairing is handled by s79_browser. Only the original Pilot's read endpoints
// are allowed. Do not pass submit or craft form responses in this scenario.
module.exports = async ({page,ui}) => {
  const tabs = ui('#primaryNav [data-page]:not([hidden])');
  const names = await tabs.evaluateAll(nodes => nodes.map(node => node.dataset.page));
  assert.equal(new Set(names).size, 20);
  assert.equal(names.length, 20);
  const approval = ui('#overviewAction button').filter({hasText:'待批'});
  await approval.click();
  await ui('#approvalActive').waitFor();
  await page.goBack();
  await ui('#overview').waitFor();
  const snapshots = process.env.WORKFLOW_UI_SHOTS;
  let jumps = 0;
  for (const name of names) {
    await ui('#primaryNav [data-page="'+name+'"]').click();
    const section = ui('#'+name);
    await section.waitFor();
    await ui('#primaryNav [data-page="'+name+'"][aria-current=page]').waitFor();
    const id = await section.getAttribute('aria-labelledby');
    assert(await ui('#'+id).isVisible(), name+' lacks a page heading');
    // Wait for page-specific read requests to finish before measuring.
    await page.waitForLoadState('networkidle');
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1),
      name+' has horizontal overflow');
    assert.equal(await page.locator('dialog[open]').count(), 0);
    if (snapshots && page.viewportSize().width === 1440 && name !== 'ops') {
      // Local paths and pairing material are never needed for screen design.
      assert(!await ui('#pairing').isVisible());
      const safe = !/[A-Z]:[\\/]|[a-f0-9]{20,}/i.test(await page.locator('body').innerText());
      if (safe) await page.screenshot({
        path:path.join(fs.realpathSync(snapshots),'pilot-'+name+'.png'), animations:'disabled',
      });
    }
    const buttons = section.locator('.section-links button:visible');
    for (const button of await buttons.all()) {
      const target = await button.getAttribute('aria-controls');
      await button.click();
      const reached = await page.evaluate(target => {
        const node = document.getElementById(target);
        const focus = node.tagName==='DETAILS' ? node.querySelector('summary') : node;
        const rect = focus.getBoundingClientRect();
        return document.activeElement===focus && rect.bottom>54 && rect.top<innerHeight;
      },target);
      assert(reached, name+' did not reach '+target);
      jumps++;
    }
    if (name === 'work') {
      const title = ui('#workDetail h2').first();
      await title.waitFor();
      const hint = await page.evaluate(() => state.team.command_center.next[1].text);
      await ui('#workSearch').fill('#1');
      assert((await ui('#workDetail').innerText()).includes(hint));
      assert(await ui('#dispatchHint').isHidden());
      await ui('#workSearch').fill('#2');
      assert((await ui('#dispatchReason').innerText()).includes(hint));
      assert(await ui('#dispatchHint').isVisible());
      await ui('#workSearch').fill('');
    }
  }
  assert(jumps>=22,'Too few in-page navigation links');
  await ui('#primaryNav [data-page="overview"]').click();
  await ui('#overview').waitFor();
};
