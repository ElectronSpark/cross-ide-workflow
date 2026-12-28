'use strict';
const assert=require('node:assert/strict');

// The narrow view reads the original trace after the Python harness restarts the pilot.
module.exports=async({page,ui,submit})=>{
  const width=page.viewportSize().width;
  assert([1280,360].includes(width));
  await ui('nav [data-page="work"]').click();
  await ui('#inspectTrace').click();
  await ui('#traceCheckList [data-check=goals]').getByText('有缺口').waitFor();
  const audit=ui('#traceAudit'), detail=ui('#planDetail');
  const job=detail.locator('[data-trace-job="1"]');
  const count=n=>audit.filter({hasText:new RegExp('未归类\\s*'+n+'(?!\\d)')}).waitFor();
  await count(width===1280?2:1);
  await ui('#planSearch').fill('S7A');
  await ui('#planList button').filter({has:page.getByText('S7A',{exact:true})}).click();
  if(width===1280) {
    assert.equal(await job.count(),0);
    await detail.getByRole('button',{name:'只追溯目标',exact:true}).click();
    await ui('#team-group').selectOption('1');
    await ui('#team-reason').fill('仅回查原单，不计入交付进度');
    await submit('portfolio','trace');
    await count(1);
  }
  await job.waitFor();
  assert.equal(await detail.locator('[data-plan-job="1"]').count(),0);
  assert.equal(await detail.locator('[data-trace-job="2"]').count(),0);
  assert(await audit.evaluate(el=>el.scrollWidth<=el.clientWidth+1));
  await job.click();
  await ui('#workDetail h2').filter({hasText:'合成目标 1'}).waitFor();
  assert.equal(await ui('#workSearch').inputValue(),'#1');
  await ui('#workDetail [data-plan-id="S7A"]').click();
  await job.waitFor();
  assert.equal(await ui('#planSearch').inputValue(),'S7A');
  await count(1);
};
