'use strict';
const assert=require('node:assert/strict');

module.exports=async({ui,page,submit})=>{
  page.setDefaultTimeout(30000);
  await ui('nav [data-page=defects]').click();
  const detail=ui('#defectDetail');
  const button=name=>detail.getByRole('button',{name,exact:true});
  const fields=async data=>{
    for(const [key,value] of Object.entries(data))await ui('#team-'+key).fill(value);
  };
  const loaded=async(id,version)=>{
    await ui('[data-defect-version="'+id+'-'+version+'"]').waitFor();
    return detail.innerText();
  };
  const open=async(before,id,args={})=>{
    await ui('[data-defect-open="'+before+'"]').click();
    await fields({symptom:'多加一次',input:'next(8)',expected:'9',actual:'10',cause:'偏移量错误',
      guard:'regression',adjacent:'adjacent',failed_plan:'增加固定偏移量',owner:'隔离检查岗',limit:'2',...args});
    await submit('defects','open');
    const text=await loaded(id,1);
    assert.match(text,/修前复现/);
    if(id!==1 && id!==4)
      assert.match(text,/同症候选 #1 · 未判定/);
  };
  const link=async(id,kind,why)=>{
    await button('登记对照判断').click();
    await ui('#team-other').selectOption('1');
    await ui('#team-kind').selectOption(kind);
    await fields({reason:why});
    await submit('defects','link');
    assert((await loaded(id,2)).includes(why));
  };
  if(page.viewportSize().width>600){
    await open(1,1);
    await button('登记修订核验').click();
    await ui('#team-evidence').selectOption('2');
    await fields({change:'将增量改回一',finding:'原输入和相邻检查均通过'});
    await submit('defects','record');
    const text=await loaded(1,2);
    assert.match(text,/已验证/);
    assert.match(text,/相邻回归/);
    await open(3,2,{input:'next(next(8))',cause:'重复调用',failed_plan:'嵌套两次调用'});
    await link(2,'different_cause','症状相同，调用次数不同');
    await open(4,3);
    await link(3,'recurrence','修订后再次出现相同偏移');
    await open(5,4,{symptom:'相邻断言失败',cause:'方向错误',guard:'adjacent',adjacent:'regression',
      failed_plan:'使用小于号',input:'next(4) < 4',expected:'true',actual:'false'});
    await link(4,'unrelated','同一套件中的另一条断言');
  }else{
    await loaded(4,2);
  }
  await ui('#defectSearch').fill('多加一次');
  assert.equal(await ui('[data-defect-id]').count(),3);
  await ui('#defectSearch').fill('#1');
  const first=await loaded(1,2);
  for(const value of ['已验证','已失败方案','保护用例','修前复现','修订后核验','同症异因','修订后复发','无关对照'])
    assert(first.includes(value),value);
  assert.equal(await button('登记修订核验').count(),0);
  await button('缺陷 #3').click();
  await loaded(3,2);
  await button('查看工单 #1').click();
  await ui('#workDetail').getByText('任务要求与验收标准',{exact:true}).waitFor();
  assert.equal(await ui('#workDetail h2').first().innerText(),'S7-A1');
  assert.match(await ui('#workDetail').innerText(),/candidate-S7-A1/);
};
