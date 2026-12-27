'use strict';
const assert=require('node:assert/strict');
module.exports=async({ui,page})=>{
  page.setDefaultTimeout(45000);
  await ui('nav [data-page=finder]').click();
  await ui('#findRun').click();
  await ui('#findRows [data-result="3"]').getByRole('button',{name:'树中查看'}).click();
  async function open(key){
    const item=ui('[data-wait-open="'+key+'"]');
    await item.waitFor();
    await item.focus();
    await page.keyboard.press('Enter');
    const box=ui('[data-wait-focus="'+key+'"]');
    await box.waitFor();
    assert.ok(await box.evaluate(el=>el.scrollWidth<=el.clientWidth+1));
    return box;
  }
  const graph=await open('3');
  assert.match(await graph.innerText(),/上游/);
  assert.match(await graph.innerText(),/缺资源许可/);
  assert.match(await graph.innerText(),/未证实封闭等待/);
  await graph.locator('[data-waiter="2"]').waitFor();
  if(page.viewportSize().width>950){
    await graph.locator('.wait-layout').click();
    assert.equal(await graph.locator('.wait-layout').getAttribute('aria-pressed'),'true');
  }
  await graph.locator('[data-wait-object="job:1"]').first().click();
  const one=await open('1');
  assert.match(await one.innerText(),/下游/);
  await one.locator('[data-wait-object="resource:builders"]').first().click();
  const pool=await open('builders');
  await pool.locator('[data-wait-object="job:2"]').first().click();
  const two=await open('2');
  assert.match(await two.innerText(),/缺资源许可/);
  assert.equal(await ui('#teamDialog').isVisible(),false);
};
