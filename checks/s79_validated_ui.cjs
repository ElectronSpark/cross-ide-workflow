'use strict';
const assert=require('node:assert/strict');
module.exports=async({page,ui})=>{
  page.setDefaultTimeout(45000);
  await ui('[data-page=validation]').click();
  const r=ui('[data-validation="1"]');
  await r.getByText('验证通过',{exact:true}).waitFor();
  assert.equal(await r.getByText('通过',{exact:true}).count(),9);
  assert.match(await r.innerText(),/临时资产已回收.*原工作区未变/);
  await r.locator('summary').click();
  const proof=JSON.parse(await r.locator('pre').innerText());
  assert.equal(proof.approval,2);
  assert.equal(proof.job,1);
  assert.equal(proof.steps.length,9);
  await ui('#valRefresh').click();
  await r.getByText('验证通过',{exact:true}).waitFor();
  assert.equal(await ui('[data-validation]').count(),1);
  await r.getByRole('button',{name:'查看原单 #1'}).click();
  await ui('#workDetail').waitFor();
  await ui('#workDetail').getByRole('button',{name:'查看隔离验证'}).waitFor();
  assert.equal(await ui('#workDetail [data-op=accept]').isEnabled(),true);
  await ui('#workDetail').getByRole('button',{name:'查看隔离验证'}).click();
  assert.equal(await ui('#valJob').inputValue(),'1');
  await r.getByText('验证通过',{exact:true}).waitFor();
  await ui('[data-page=finder]').click();
  await ui('#proofFilters summary').click();
  await ui('#proofKind').selectOption('validation');
  for(const q of ['passed','验证通过']){
    await ui('#proofQuery').fill(q);
    await ui('#proofFind').click();
    await ui('#proofResults').getByRole('button',{name:'验证 #1 · 工单 #1 · 验证通过',exact:true}).waitFor();
  }
  await ui('#proofResults button').click();
  await r.getByText('验证通过',{exact:true}).waitFor();
};
