'use strict';
const assert=require('node:assert/strict');

// Use only with the isolated fixture from s79_trees.setup(p).
module.exports=async({ui,page})=>{
  page.setDefaultTimeout(35000);
  const node=key=>ui('#relationTree [data-node="'+key+'"]');
  const current=async key=>node(key).and(ui('[aria-selected="true"]')).waitFor();
  const detail=ui('#relationDetail');
  const path=ui('#relationPath');
  const lookup=async action=>{
    const [r]=await Promise.all([
      page.waitForResponse(res=>res.url().endsWith('/api/team')&&res.request().postDataJSON().area==='relations'),
      action()
    ]);
    assert.equal(r.status(),200);
    const data=(await r.json()).result;
    await current(data.tree.path.at(-1));
    return data;
  };
  const initial=await lookup(()=>ui('nav [data-page=relations]').click());
  assert.deepEqual(initial.tree.path,['project','plan:S7A','goal:1','legacy:1','job:1']);
  assert.match(await path.innerText(),/S7A/);
  assert.match(await detail.innerText(),/S7-A2/);
  await ui('#relationCollapse').click();
  assert.equal(await ui('#relationTree [role=treeitem]').count(),1);
  await node('project').press('ArrowRight');
  assert.equal(await node('project').getAttribute('aria-expanded'),'true');
  await node('project').press('ArrowDown');
  assert.notEqual(await ui('#relationTree [aria-selected=true]').getAttribute('data-node'),'project');
  await ui('#relationExpand').click();
  await ui('#relationTree [data-node^="ref:"]').filter({hasText:'目标 #1'}).click();
  await current('goal:1');
  await node('job:1').click();
  await current('job:1');
  await ui('#relationTools summary').click();
  assert(await ui('#relationMove').isDisabled());
  for(const label of ['Alpha','Beta']){
    await ui('#relationGroupName').fill(label);
    await ui('#relationAddGroup').click();
  }
  await ui('#relationParent').selectOption({label:'Alpha'});
  await ui('#relationMove').click();
  assert.match(await path.innerText(),/Alpha/);
  await node('local:1').click();
  await ui('#relationParent').selectOption({label:'Beta'});
  await ui('#relationMove').click();
  assert.match(await ui('#relationLocal').innerText(),/自身或下级/);
  await ui('#relationExpand').click();
  await node('job:1').click();
  await ui('#relationAddRef').click();
  await node('local:3').click();
  await current('job:1');
  assert.match(await path.innerText(),/S7A/);
  assert.doesNotMatch(await path.innerText(),/Alpha/);
  await ui('#relationSearch').fill('#2');
  await current('job:2');
  assert.match(await path.innerText(),/未归类/);
  await ui('#relationSearch').fill('no-such-key');
  assert.equal(await path.innerText(),'');
  assert.equal(await ui('#relationTree [role=treeitem]').count(),0);
  assert.doesNotMatch(await detail.innerText(),/S7-B1/);
  await ui('#relationSearch').fill('#2');
  await detail.getByRole('button',{name:'平表中查看'}).click();
  const row=ui('#findRows [data-result="2"]');
  await row.waitFor();
  assert.equal(await ui('#findRows [data-result]').count(),1);
  const single=await lookup(()=>row.getByRole('button',{name:'树中查看'}).click());
  assert.equal(single.watermark,initial.watermark);
  assert.equal(single.total,1);
  assert.equal(await node('job:1').count(),0);
  const pools=await lookup(()=>ui('#relationPools').click());
  assert.equal(pools.total,3);
  assert.match(await ui('#relationTotals').innerText(),/slot · 总量 7 · 占用 0 · 可用 4/);
  await ui('#relationSearch').fill('compile');
  await ui('#relationTree [data-node^="ref:"]').filter({hasText:'别名 · compile'}).click();
  await current('resource:builders');
  assert.match(await detail.innerText(),/有效许可 1/);
  assert.equal(await ui('#relationSearch').inputValue(),'');
  await detail.getByRole('button',{name:'平表中查看'}).click();
  const resource=ui('#findRows [data-result="builders"]');
  await resource.waitFor();
  const again=await lookup(()=>resource.getByRole('button',{name:'树中查看'}).click());
  assert.equal(again.watermark,pools.watermark);
  assert.equal(again.total,1);
  await detail.getByRole('button',{name:'资源详情'}).click();
  await ui('#resourcePools [data-pool="builders"][aria-pressed=true]').waitFor();
};
