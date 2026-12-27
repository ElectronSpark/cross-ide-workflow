'use strict';
const assert=require('node:assert/strict');
module.exports=async function views({page,ui,submit}) {
  const panel=ui('#savedFilter');
  const action=label=>panel.getByRole('button',{name:label,exact:true});
  const row=panel.locator('[data-view="1"]');
  const ownerAction=label=>row.getByRole('button',{name:label,exact:true});
  const version=n=>row.getByText('#1 · 版本 '+n,{exact:true}).waitFor();
  await ui('[data-page="finder"]').click();
  await ui('#findKind').selectOption('inbox');
  await ui('#findRun').click();
  await ui('#findSummary').filter({hasText:/共 11 项/}).waitFor();
  await action('保存视图').click();
  await ui('#team-name').fill('通知存档');
  await submit('saved_views','save');
  await version(1);
  await ui('[data-page="work"]').click();
  assert.equal(await panel.locator('[data-view]').count(),0);
  await ui('[data-page="finder"]').click();
  await version(1);
  await ownerAction('共享').click();
  await ui('#team-recipient').fill('2');
  await submit('saved_views','share');
  await version(2);
  await row.getByText('岗位 2 · 已共享').waitFor();
  await ui('#findClear').click();
  await ownerAction('打开').click();
  await ui('#findSummary').filter({hasText:/共 11 项/}).waitFor();
  assert.equal(await ui('#findKind').inputValue(),'inbox');
  for(const format of ['json','csv']) {
    const [file,response]=await Promise.all([
      page.waitForEvent('download'),
      page.waitForResponse(r=>r.url().endsWith('/api/team')&&r.request().postDataJSON().body?.op==='export'),
      action('导出 '+format.toUpperCase()).click(),
    ]);
    assert.equal(response.status(),200);
    const payload=(await response.json()).result;
    assert.equal(payload.total,11);
    assert.equal(payload.format,format);
    assert.equal(file.suggestedFilename(),'workflow-inbox-v'+payload.version+'.'+format);
    assert(!payload.content.includes('NOT-IN-ANY-REPORT')&&!payload.content.includes('X-Workflow-'));
    if(format==='json'){
      const data=JSON.parse(payload.content);
      assert.equal(data.rows.length,11);
      assert.deepEqual(data.view,{id:1,version:2});
    }else{
      assert(payload.content.includes("\"'=test\""));
    }
  }
  await ownerAction('撤销共享').click();
  await submit('saved_views','revoke');
  await version(3);
  assert.equal(await ownerAction('撤销共享').count(),0);
  await ownerAction('打开').click();
  await action('导出 JSON').waitFor();
  await ownerAction('更新').click();
  await ui('#team-name').fill('修订视图');
  await submit('saved_views','replace');
  await version(4);
  await row.getByText('修订视图').waitFor();
  assert(await panel.evaluate(el=>el.scrollWidth<=el.clientWidth+1));
};
