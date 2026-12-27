'use strict';
const assert=require('node:assert/strict');
module.exports=async({page,ui,submit})=>{
  page.setDefaultTimeout(45000);
  await ui('[data-page=validation]').click();
  await ui('#valTrust').getByText('已核定',{exact:true}).waitFor();
  const preview=async()=>{
    await ui('#valPreview').click();
    await ui('#valProof').getByText('可核准',{exact:true}).waitFor();
  };
  await ui('#valJob').fill('1');
  await ui('#valTimeout').fill('600');
  await preview();
  const ok=ui('#valProof').getByRole('button',{name:'核准一次验证'});
  await ui('#valTimeout').fill('601');
  assert.equal(await ok.count(),0);
  await preview();
  await ok.click();
  await ui('#teamCancel').click();
  await ui('#teamDialog').waitFor({state:'hidden'});
  assert.equal(await ui('[data-val-approval]').count(),0);
  const authorize=async()=>{
    await ok.click();
    await ui('#team-reason').fill('Disposable verification trial');
    await submit('validation','authorize');
  };
  await authorize();
  const a=ui('[data-val-approval="1"]');
  await a.getByRole('button',{name:'撤销批准'}).click();
  await ui('#team-reason').fill('Change of approval');
  await submit('validation','revoke');
  await a.getByText('已撤销',{exact:true}).waitFor();
  await preview();
  await authorize();
  await ui('[data-val-approval="2"]').getByText('待验证',{exact:true}).waitFor();
  assert.equal(await ui('[data-validation]').count(),0);
};
