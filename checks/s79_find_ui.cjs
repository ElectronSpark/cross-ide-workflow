'use strict';
const assert=require('node:assert/strict');
module.exports=async({ui,page})=>{
  const open=()=>ui('nav [data-page=finder]').click();
  const hit=async(id='#findRun',status=200)=>{
    const [response]=await Promise.all([
      page.waitForResponse(r=>r.url().endsWith('/api/team')&&r.request().postDataJSON().area==='filter'),
      ui(id).click()
    ]);
    assert.equal(response.status(),status,JSON.stringify(await response.json()).slice(0,160));
    if(status!==200)return ui('#findError').waitFor();
    await ui('#findMark').filter({hasText:/水位/}).waitFor();
    return (await response.json()).result;
  };
  const add=async(f,op,v)=>{
    await ui('#findAdd').click();
    const box=ui('.find-rule').last();
    await box.getByLabel('筛选字段').selectOption(f);
    await box.getByLabel('比较方式').selectOption(op);
    const input=box.getByLabel('比较值');
    if(typeof v==='boolean')await input.selectOption(String(v));else await input.fill(v);
  };
  const ids=()=>ui('#findRows [data-result]').evaluateAll(nodes=>nodes.map(n=>Number(n.dataset.result)));
  await open();
  await add('held','eq',false);
  await add('base','eq','2');
  await add('id','between','2,13');
  await ui('#findGroup').selectOption('state');
  await ui('#findDir').selectOption('desc');
  const result=await hit();
  assert.equal(result.total,12);
  assert.deepEqual(await ids(),[13,12,11,10,9,8,7,6,5,4]);
  assert.match(await ui('#findCounts').innerText(),/12/);
  assert.equal((await hit('#findNext')).watermark,result.watermark);
  assert.deepEqual(await ids(),[3,2]);
  assert.equal((await hit('#findPrev')).watermark,result.watermark);
  await ui('#findRows').getByRole('button',{name:'工单 #12',exact:true}).click();
  assert.equal(await ui('#workSearch').inputValue(),'#12');
  await open();
  await ui('#findClear').click();
  await add('id','eq','#13');
  await hit();
  assert.deepEqual(await ids(),[13]);
  await ui('.find-rule input').fill('999');
  assert.deepEqual(await ids(),[]);
  await hit();
  assert.match(await ui('#findSummary').textContent(),/没有/);
  assert.deepEqual(await ids(),[]);
  await ui('#findOptions > summary').click();
  await ui('#findAdvanced').check();
  await ui('#findJson').fill('{"field":"secret","op":"exists","value":true}');
  await hit('#findRun',409);
  assert.deepEqual(await ids(),[]);
  await ui('#findClear').click();
  await add('updated','ge','2020-01-01T00:00:00+08:00');
  assert.equal((await hit()).total,13);
  for(const name of ['review','ready','capacity','invalid','rank']){
    const q=await hit('[data-preset="'+name+'"]');
    assert.equal(q.total,0);
  }
  for(const kind of ['resource','plan','design','inbox','decision','knowledge']){
    await ui('#findKind').selectOption(kind);
    const q=await hit();
    assert.equal(q.kind,kind);
  }
};
