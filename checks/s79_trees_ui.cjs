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
  const desktop=page.viewportSize().width>=1024 && await ui('#primaryNav .nav-toggle').count()>0;
  const navSection=id=>ui('#primaryNav .nav-toggle[aria-controls="'+id+'"]');
  const system=navSection('nav-system');
  const activeNav=ui('#primaryNav [aria-current="page"]');
  const checkActiveNav=async (name,group)=>{
    const active=activeNav.and(ui('[data-page="'+name+'"]'));
    await active.waitFor();
    assert.equal(await activeNav.count(),1);
    assert.equal(await navSection(group).getAttribute('aria-expanded'),'true');
    assert(await active.evaluate(button=>{
      const nav=button.closest('nav');
      const area=nav.getBoundingClientRect();
      const rect=button.getBoundingClientRect();
      const top=area.top+nav.clientTop;
      return rect.height>0 && rect.top>=top-1 && rect.bottom<=top+nav.clientHeight+1;
    }),name+' navigation item must be inside the sidebar viewport');
  };
  if(desktop){
    await checkActiveNav('relations','nav-knowledge');
    assert.equal(await system.getAttribute('aria-expanded'),'true');
    await system.click();
    assert.equal(await system.getAttribute('aria-expanded'),'false');
    assert(!(await ui('#primaryNav [data-page="resources"]').isVisible()));
    await ui('#primaryNav').evaluate(nav=>{nav.scrollTop=0;});
  }
  await detail.getByRole('button',{name:'资源详情'}).click();
  const selectedPool=ui('#resourcePools [data-pool="builders"][aria-pressed=true]');
  await selectedPool.waitFor();
  if(desktop){
    await checkActiveNav('resources','nav-system');
    assert.match(await ui('#pagePath').innerText(),/系统与资源 › 资源管理中心/);

    const sync=await ui('#syncTime').textContent();
    const request=await page.waitForRequest(req=>
      req.method()==='GET' && req.url()===new URL('/api/status',page.url()).href
    );
    const reply=await request.response();
    assert(reply && reply.ok());
    assert.equal(await reply.finished(),null);
    await page.waitForFunction(previous=>document.getElementById('syncTime').textContent!==previous,sync);
    await selectedPool.waitFor();
    await checkActiveNav('resources','nav-system');

    await page.goBack();
    await ui('#relations').waitFor();
    await current('resource:builders');
    assert.match(await detail.innerText(),/有效许可 1/);
    await checkActiveNav('relations','nav-knowledge');
    assert.match(await ui('#pagePath').innerText(),/分析与知识 › 工单与资源树/);
  }
};
