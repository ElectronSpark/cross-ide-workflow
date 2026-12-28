// Windows Desktop's own Node runtime loads its pinned DSH packages without launching a UI.
import { createRequire } from 'node:module'
import { dirname,join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { readFileSync,realpathSync,readdirSync } from 'node:fs'
import { homedir } from 'node:os'
import { paidProbe,readProbe,model,provider } from './probe.mjs'
import { observe,productionPort } from './seat.mjs'

async function run() {
  const [mode,operation]=process.argv.slice(2)
  const receipts=join(import.meta.dirname,'receipts')
  if (mode==='receipt') return readProbe(receipts,operation)
  if (!['test','status','paid'].includes(mode)) throw Error()
  const root=dirname(process.execPath)
  const sdk=createRequire(join(root,'resources','app.asar','dsh','package.json'))
  const lib=id=>import(pathToFileURL(sdk.resolve('@deepseek-ai/'+id)).href)
  const profile=createRequire(join(import.meta.dirname,'home','profiles','km89','package.json'))
  const entry=profile.resolve('dsh-km-orchestrator')
  if (realpathSync(entry)!==realpathSync(join(import.meta.dirname,'plugin','index.mjs'))) throw Error()
  const plugin=await import(pathToFileURL(entry).href)
  const {Context}=await lib('cordis')
  const ctx=new Context()
  const mounted=[]
  async function mount(id,config) {
    const mod=typeof id==='string'?await lib(id):id
    const fiber=ctx.plugin(mod.default??mod,config)
    mounted.push(fiber)
    await fiber
  }
  async function call(name) {
    const packet=await ctx.tools.execute({calls:[{type:'tool-call',id:'check-'+name,
      name,arguments:'{}'}],signal:AbortSignal.timeout(10000)})
    const answer=packet.results[0]?.result
    if (!answer || answer.isError || packet.results.length!==1) throw Error()
    return JSON.parse(answer.value)
  }
  try {
    for(const n of ['session-data-persisted','session-projection','system-prompt','tools','tool-registry-native'])
      await mount('dsh-'+n)
    const input=mode==='test'?{}:JSON.parse(readFileSync(0,'utf8').trim())
    const seat=input.seat
    await mount(plugin.bind(signal=>observe({seat,port:productionPort,signal})))
    const tools=ctx.tools.getAll().map(t=>t.name).sort()
    if (tools.join()!==[...plugin.toolNames].sort().join()) throw Error()
    const discovery=await call('km_capabilities')
    const offline=await call('km_offline_check')
    const status=await call('km_status')
    if (!discovery.ok || !offline.ok || !offline.simulated) throw Error()
    if(mode==='test') {
      if(status.error!=='unbound') throw Error()
      await mounted.pop().dispose()
      if(ctx.tools.getAll().length) throw Error()
      return {ok:true,tools,offline,unloaded:true}
    }
    if (!status.ok) return status
    if (mode==='status') return {ok:true,discovery,status,offline}
    const permit=input.permit
    const allowed=()=>permit?.approved===true && permit.job===89 && permit.project==='workflow-35' &&
      permit.operation===operation && /^[0-9a-f]{32}$/.test(operation) &&
      permit.model===model && permit.actor===status.actor && permit.version===status.version &&
      permit.expiresAt>Date.now() && permit.expiresAt<=Date.now()+90000
    if (status.paused || !allowed()) return {ok:false,error:'not_approved'}
    if (readdirSync(receipts).length) return readProbe(receipts,operation)
    // Compose only the logged-in account route. No API-key fallback, retry,
    // agent loop, session log, file tools or snapshot in the model request.
    await mount('dsh-credentials-local',{path:join(homedir(),'.dsh','.credentials.yaml')})
    await mount('dsh-authorization')
    await mount('dsh-deepseek-account',{desktopPlatform:'win32'})
    if ((await ctx.deepseekAccount.getState()).status!=='credential-stored')
      return {ok:false,error:'sign_in_required'}
    await mount('dsh-llm')
    await mount('dsh-deepseek-auth')
    await mount('dsh-llm-deepseek-account',{reasoningEffort:'off',maxTokens:48})
    if (!(await ctx.llm.listModels(provider)).some(x=>x.id===model))
      return {ok:false,error:'model_unavailable'}
    const latest=await call('km_status')
    if(!allowed() || !latest.ok || latest.paused || latest.version!==status.version)
      return {ok:false,error:'scope_changed'}
    return await paidProbe(ctx.llm,receipts,{
      operation,signal:AbortSignal.timeout(45000)
    })
  } finally { for(const f of mounted.reverse()) await f.dispose() }
}

const result=await run().catch(()=>({ok:false,error:'runtime'}))
console.log(JSON.stringify(result))
if(!result.ok) process.exitCode=1
