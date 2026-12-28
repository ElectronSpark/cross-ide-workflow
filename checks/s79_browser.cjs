'use strict';
const assert=require('node:assert/strict');
const {chromium}=require('playwright');

const scenarios={
  trace:require('./s710_trace_ui.cjs'),
  overview:require('./overview_ui.cjs'),
  overview_pages:require('./overview_pages_ui.cjs'),
  batch:async({page,ui,submit})=>{
    let raw='';
    for await(const chunk of process.stdin)raw+=chunk;
    const {id}=JSON.parse(raw);
    await ui('[data-page=validation]').click();
    await ui('#batchTitle').waitFor();
    await ui('#batchInput').locator('xpath=ancestor::details/summary').click();
    await ui('#batchInput').fill(raw);
    await ui('#batchRecord').click();
    await ui('#team-reason').fill('synthetic UI test');
    await submit('integration','record');
    await page.waitForFunction(id=>state.team.integration.some(r=>r.id===id),id);
    assert.match(await ui('#batchList').innerText(),/故障跟踪/);
    await ui('#batchList button').filter({hasText:'工单 #6'}).first().click();
    await ui('#workDetail').getByText(/故障 #6/).first().waitFor();
    await ui('#workDetail [data-incident="6"]').first().click();
    await ui('#fieldFailures').getByText(/批量集成 · 工单 #6/).waitFor();
    await ui('[data-page=finder]').click();
    await ui('#proofFilters summary').click();
    await ui('#proofQuery').fill('故障 #6');
    await ui('#proofFind').click();
    await ui('#proofResults button').first().click();
    assert.equal(await ui('#batchSearch').inputValue(),id);
    assert.match(await ui('#batchList').innerText(),/本地 PR/);
    await ui('[data-page=ops]').click();
    await ui('#recoverHelp summary').click();
    assert.match(await ui('#recoverHelp').innerText(),/核验回执/);
    await ui('[data-page=work]').click();
    await ui('#workSearch').fill('#1');
    assert.match(await ui('#workDetail').textContent(),/本地 PR 1 · /);
    await ui('[data-op=new]:visible').first().click();
    await ui('#registrationOnly').waitFor();
    assert.equal(await ui('#grant').count(),0);
    await ui('#cancel').click();
  },
  race: async({page,ui})=>{
    await ui('[data-page=validation]').waitFor();
    const ver=await page.evaluate(()=>state.team.version);
    let reads=0;
    await page.route('**/api/team',async route=>{
      const req=route.request(),body=req.postDataJSON();
      if(new URL(req.url()).origin===new URL(page.url()).origin&&req.method()==='POST'&&
         body.area==='validation_query'&&body.body.op==='catalog'&&!body.request&&!body.expected&&++reads===1){
        const old=await route.fetch({maxRedirects:0});
        console.log('HOLD');
        await page.waitForFunction(v=>state.team.version!==v,ver);
        await route.fulfill({response:old});
      }else await route.fallback();
    });
    await ui('[data-page=validation]').click();
    await page.waitForFunction(v=>state.team.version!==v&&valRecord?.revision===state.team.version,ver);
    const settled=page.waitForResponse(r=>r.url()===new URL('/api/status',page.url()).href);
    await settled;
    assert.equal(reads,2);
    assert.equal(await ui('#valNotice').isVisible(),false);
    assert.equal(await ui('[data-validation]').count(),0);
  },
  overlap:async({ui,submit})=>{
    await ui('#gatewayTab').click();
    await ui('#gateway details summary').filter({hasText:'高级操作'}).click();
    await ui('#codexBudget').click();
    assert.equal(await ui('#team-overlap').inputValue(),'false');
    await ui('#team-groups').fill('1,3');
    await ui('#team-limit').fill('9');
    await ui('#team-overlap').selectOption('true');
    assert.match(await ui('#replaceScope').innerText(),/两组独立/);
    await ui('#team-evidence').fill('synthetic, two independent groups');
    await submit('gateway','codex_budget');
  },
  proposal:require('./s79_proposal_ui.cjs'),
  retrieval:require('./s79_retrieval_ui.cjs'),
  defects:require('./s79_defects_ui.cjs'),
  validate:require('./s79_validation_ui.cjs'),
  validated:require('./s79_validated_ui.cjs'),
  sprint:require('./s79_sprint_ui.cjs'),
  editor:require('./s79_editor_ui.cjs'),
  flows:require('./s79_workflow_ui.cjs'),
  topology:require('./s79_topology_ui.cjs'),
  trees:require('./s79_trees_ui.cjs'),
  views:require('./s79_saved_views_ui.cjs'),
  find:require('./s79_find_ui.cjs'),
  notices:require('./s79_notices_ui.cjs'),
  queue_links:require('./s79_queue_ui.cjs'),
  priority:require('./s79_priority_ui.cjs'),
  async registration({ui,submit}) {
    await ui('#commandTab').click();
    await ui('#commandQuery').fill('#1');
    await ui('#commandAsk').click();
    await ui('#team-text').fill('现在进展如何？');
    await submit('command_center','ask');
    const turns=ui('#commandTurns [data-command-turn]');
    await turns.first().waitFor();
    assert.equal(await turns.count(),1);
    assert.equal(await turns.first().getByRole('button',{name:/查看关联工单/}).count(),0);
    for(const expected of [200,409]) {
      await ui('#commandTask').click();
      await ui('#team-title').fill('合成转单');
      await ui('#team-text').fill('核对独立登记记录');
      const reply=await submit('command_center','task',expected);
      if(expected===200) {
        // The submit dialog closes before readStatus finishes fetching the new version.
        await ui('#commandTurns [data-command-turn="2"]').filter({hasText:'已登记 #2'}).waitFor();
      } else assert.equal(reply.error,'已有同一事项，查看关联原单 #2');
    }
    const link=ui('#commandDuplicate');
    await link.waitFor();
    assert.match(await link.innerText(),/#2\b/);
    await link.click();
    const row=ui('#workRegistration');
    await row.getByText('已登记',{exact:true}).waitFor();
    assert.match(await row.innerText(),/原单 #1/);
    assert.match(await row.innerText(),/转单记录 #2/);
    assert.doesNotMatch(await row.innerText(),/已批准|已核准|已启用|已启动/);
    await ui('#workCommand').click();
    await ui('#approvalBallot').click();
    await ui('#ballot-select-2').check();
    await ui('#team-choice-2').selectOption('approve');
    await ui('#team-reason-2').fill('仅核准未启用');
    await ui('#team-limit-2').fill('3');
    await ui('#team-minutes-2').fill('15');
    await submit('command_center','ballot');
    await ui('nav [data-page=work]').click();
    await ui('#workSearch').fill('#2');
    await ui('#workList button').first().click();
    await row.getByText('已核准',{exact:true}).waitFor();
    assert.match(await row.innerText(),/待启用/);
    assert.doesNotMatch(await row.innerText(),/已启用|已启动/);
    assert.match(await ui('#history').textContent(),/目标 2 · 已登记 1 项/);
    assert.doesNotMatch(await ui('#history').textContent(),/目标 2 · 已批准/);
  },

  async delivery({ui,submit}) {
    await ui('nav [data-page=board]').click();
    await ui('#boardQuery').fill('#2');
    const row=ui('#plan-target-board-2');
    const btn=name=>row.getByRole('button',{name,exact:true});
    const action=async(name,op,fields={})=>{
      await btn(name).click();
      for(const [key,v] of Object.entries(fields)) {
        const control=ui('#team-'+key);
        if(typeof v==='boolean')await control.selectOption(String(v));
        else await control.fill(v);
      }
      await submit('board',op);
    };
    await row.getByText('交付 0 / 1',{exact:true}).waitFor();
    assert.equal(await btn('关闭目标').count(),0);
    await action('核定适用范围','delivery_scope',{integration:true,release:false,reason:'Local integration. No publication.'});
    await action('登记实际集成凭据','delivery_evidence',{reference:'fixture:tree:1',evidence:'Synthetic merge receipt'});
    await action('登记实测凭据','delivery_evidence',{reference:'fixture:check:1',evidence:'Synthetic browser check receipt'});
    await row.getByText('交付 1 / 1',{exact:true}).waitFor();
    const revoke=async(reference,reason)=>{
      const button=row.locator('[data-delivery] .team-record').filter({hasText:reference}).getByRole('button',{name:/^撤回凭据 #\d+$/});
      const name=await button.innerText();
      await action(name,'delivery_revoke',{reason});
    };
    await revoke('fixture:tree:1','Synthetic receipt withdrawn');
    await row.getByText('交付 0 / 1',{exact:true}).waitFor();
    assert.equal(await btn('关闭目标').count(),0);
    await action('登记实际集成凭据','delivery_evidence',{reference:'fixture:tree:2',evidence:'Corrected synthetic tree'});
    assert.equal(await btn('关闭目标').count(),0);
    await action('登记实测凭据','delivery_evidence',{reference:'fixture:check:2',evidence:'Rerun corrected tree'});
    await action('关闭目标','close');
    await row.getByText('已关闭',{exact:true}).waitFor();
    await revoke('fixture:check:2','Check evidence invalidated');
    await row.getByText('关闭记录待复核',{exact:true}).waitFor();
    assert.equal(await btn('关闭目标').count(),0);
  },

  async implementation({ui,submit}) {
    await ui('nav [data-page="work"]').click();
    await ui('#implementationQueue summary').click();
    assert.match(await ui('#implementationQueue').innerText(),/待核准实施 4/);
    await ui('#implementationQueue button').first().click();
    const rows=ui('#designPlan [data-implementation]');
    const row=rows.first(), button=name=>row.getByRole('button',{name,exact:true});
    await button('核准实施').waitFor();
    assert.equal(await rows.count(),4);
    assert.match(await row.innerText(),/验收编号/);
    for(const step of ['approve','revoke','approve','create']){
      await button(({approve:'核准实施',revoke:'撤回核准',create:'建立执行单'})[step]).click();
      assert.match(await ui('#teamIntro').innerText(),/需求 #1/);
      if(step!=='create') await ui('#team-reason').fill('Synthetic implementation test '+step);
      await submit('design','implement_'+step);
    }
    await row.getByText(/2 次决定/).click();
    assert.match(await row.innerText(),/Synthetic implementation test revoke/);
    await button('执行单 #2').click();
    assert.match(await ui('#workDetail h2').innerText(),/实施 · D1-v1-C1/);
  },

  async history({ui,page}) {
    await ui('nav [data-page=plan]').click();
    await ui('#planSearch').fill('followup/S4A-BOARD');
    await ui('#planList button').filter({hasText:'S79B'}).click();
    const box=ui('#historyReview');
    assert.match(await box.innerText(),/试运行对照/);
    assert.match(await box.innerText(),/原件不符 11/);
    assert.equal(await box.locator('[data-followup]').count(),11);
    assert.equal(await box.locator('[data-old-goal]').count(),7);
    assert.equal(await box.locator('button').count(),0);
    assert(await box.evaluate(el=>el.scrollWidth<=el.clientWidth+1));
    // A positive navigation fixture only. The pilot cannot provide the original private records.
    const status=new URL('/api/status',page.url()).href;
    await page.route(status,async route=>{
      if(route.request().method()!=='GET') return route.abort();
      const response=await route.fetch(), snapshot=await response.json();
      assert.equal(snapshot.mode,'pilot');
      const view=snapshot.team.portfolio.history;
      view.items[0].status='pending';
      view.items[0].outcome='missing';
      view.goals[0].status='unlinked';
      view.counts={pending:1,conflict:10,missing:0,changed:0};
      view.outcomes={missing:1,conflict:10};
      await route.fulfill({response,json:snapshot});
    });
    await ui('#refresh').click();
    await box.getByText(/C1 \| 合成条件/).waitFor();
    await box.getByRole('button',{name:'回查需求 #9',exact:true}).click();
    await ui('#designBody').getByText('需求 #9',{exact:true}).waitFor();
    assert.equal(await ui('#designRevision').inputValue(),'1');
    await page.goBack();
    assert.equal(await ui('#planSearch').inputValue(),'followup/S4A-BOARD');
    await box.getByRole('button',{name:'回查工单 #1',exact:true}).click();
    await ui('#workDetail h2').filter({hasText:'同名样本'}).waitFor();
    await page.goBack();
    await page.unroute(status);
    await ui('#refresh').click();
    await box.getByText(/原件不符 11/).waitFor();
    assert.equal(await box.locator('button').count(),0);
  },

  async resource_need({ui,submit}){
    await ui('nav [data-page=work]').click();
    await ui('[data-filter=all]').click();
    const target=ui('#workSearch'), actions=ui('#jobRequirements');
    await target.fill('#2');
    assert.equal(await actions.locator('[data-need]').count(),1);
    assert.equal(await actions.getByRole('button',{name:/核准使用/}).count(),0);
    assert.match(await actions.innerText(),/前置 #1/);
    await target.fill('#1');
    await actions.getByRole('button',{name:/核准使用 · worker/}).click();
    assert.match(await ui('#teamIntro').innerText(),/工单 #1.*目标 #1/);
    await ui('#team-evidence').fill('Bound to first need');
    await submit('resource_center','grant_need');
    await actions.locator('[data-need]').waitFor({state:'detached'});
    const approval=ui('#workDetail').getByRole('button',{name:/核对申请 #/}).first();
    const id=(await approval.innerText()).match(/#(\d+)/)[1];
    await approval.click();
    await ui('#approvalActive [data-request="'+id+'"] [data-reply]').click();
    assert.equal(await ui('#teamFields [data-ballot]').count(),1);
    assert(await ui('#ballot-select-'+id).isChecked());
    await ui('#teamCancel').click();
  },
  async rank_dimensions({ui}){
    await ui('nav [data-page=work]').click();
    await ui('button[data-filter=all]').click();
    const select=ui('#rankFilter'), list=ui('#workList button');
    for(const [key,count] of [['suggested:P0',3],['base:P1',1],['effective:P1',1],['base:P2',63],['diff',3],['blocked',0]]){
      await select.selectOption(key);
      assert.equal(await list.count(),count,key);
    }
    await ui('#workSearch').fill('#48');
    const detail=ui('#workPriority');
    await detail.getByText('计划建议 P0',{exact:true}).waitFor();
    assert.match(await detail.innerText(),/核定基准 P1/);
    assert.match(await detail.innerText(),/当前有效 P1/);
    await ui('#workSearch').fill('#64');
    assert.match(await detail.innerText(),/计划建议 无/);
    await ui('#workSearch').fill('');
    assert.equal(await list.count(),0);
  },
  async catalog({ui, submit}) {
    await ui('nav [data-page=plan]').click();
    const box=ui('#registrationPreview');
    for(const key of ['S79A','S7.9a-03','#63','清单缺档与跨页检索']) {
      await ui('#planSearch').fill(key);
      await ui('#planList button').filter({hasText:'S79A'}).first().click();
      assert.match(await box.innerText(),/工单 #63/);
    }
    await box.getByRole('button',{name:'确认关联 3 个原目标'}).click();
    await ui('#team-reason').fill('Synthetic preview matched');
    await submit('portfolio','align');
    await box.getByText('原号已核齐').waitFor();
    await box.getByRole('button',{name:'工单 #63',exact:true}).click();
    await ui('#workDetail').getByText(/清单缺档与跨页检索/).first().waitFor();
  },
};

async function main(){
  const [port,scenario,width]=process.argv.slice(2);
  assert(/^\d+$/.test(port)&&Number(port)>1024&&Number(port)<=65535&&Number(port)!==17836);
  assert(Object.hasOwn(scenarios,scenario));
  const origin='http://127.0.0.1:'+port;
  const browser=await chromium.launch({channel:'chrome',headless:true,chromiumSandbox:true,
    args:['--disable-background-networking','--no-proxy-server','--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1']});
  try{
    const page=await browser.newPage({viewport:{width:Number(width),height:850},permissions:[],locale:'zh-CN',
      acceptDownloads:false,serviceWorkers:'block',reducedMotion:'reduce'});
    const ui=selector=>page.locator(selector), errors=[];
    let expected=null,count=0;
    const overviewRequests=[];
    page.on('pageerror',e=>errors.push(e.message));
    page.setDefaultTimeout(['registration','notices','views'].includes(scenario)?45000:15000);
    await page.route('**/*',route=>{
      const req=route.request(),url=new URL(req.url());
      if(url.origin===origin){
        if(req.method()==='GET'&&['/','/api/status','/favicon.ico'].includes(url.pathname))return route.continue();
        if(req.method()==='POST'&&url.pathname==='/api/pair')return route.continue();
        if(scenario!=='overview'&&req.method()==='POST'&&url.pathname==='/api/team'){
          const data=req.postDataJSON();
          if(['filter','view_query','relations','waits','workflow_query','validation_query','proposal_query','defect_query','retrieval_query'].includes(data.area)&&!data.request&&!data.expected)return route.continue();
        }
        if(req.method()==='POST'&&url.pathname==='/api/team'&&expected){
          const msg=req.postDataJSON();
          if(msg.area===expected.area&&msg.body.op===expected.op){
            expected=null;
            count++;
            return route.continue();
          }
        }
      }
      if(['overview','overview_pages'].includes(scenario))overviewRequests.push(req.method()+' '+url.pathname);
      return route.abort();
    });
    await page.goto(origin);
    if(scenario==='overview'){
      await ui('#pairStart').waitFor();
      assert.equal(await ui('nav [data-page="work"][aria-current="page"]').count(),1);
      assert(await ui('nav [data-page="overview"]').isHidden());
      assert(await ui('#overview').isHidden());
    }
    const [pair]=await Promise.all([page.waitForResponse(origin+'/api/pair'),ui('#pairStart').click()]);
    assert.equal(pair.status(),202);
    console.log(await ui('#pairCode').textContent());
    await ui('nav [data-page="overview"]').waitFor();
    const submit=async(area,op,want=200)=>{
      expected={area,op};
      const [response]=await Promise.all([page.waitForResponse(r=>r.url()===origin+'/api/team'&&r.request().postDataJSON().area===area),ui('#teamSubmit').click()]);
      assert.equal(response.status(),want);
      if(want===200) await ui('#teamDialog').waitFor({state:'hidden'});
      else return response.json();
    };
    await scenarios[scenario]({page,ui,submit});
    assert.deepEqual(errors,[]);
    assert.deepEqual(overviewRequests,[]);
    assert(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1));
    console.log(JSON.stringify({passed:scenario,count}));
  }finally{await browser.close()}
}
main().catch(e=>{console.error(e.message.slice(0,380),e.stack.split('\n').filter(x=>x.includes('s79_browser')).slice(-2));process.exitCode=1});
