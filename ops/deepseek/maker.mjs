// Single-use child of the host. Rust owns the permit, durable start marker and receipt.
import { createHash } from 'node:crypto'
import { readFileSync,readdirSync } from 'node:fs'
import { createRequire } from 'node:module'
import { homedir } from 'node:os'
import { basename,dirname,join,relative,sep } from 'node:path'
import { pathToFileURL } from 'node:url'

const provider='deepseek-account', model='deepseek-v4-pro', maxTokens=2048
const maxBytes=64*1024, maxOutputBytes=32000, maxPacket=400*1024, timeout=120000
const fields=['protocol','job','run','operation','prompt','input_sha256','model','until','max_tokens']
const digest=s=>createHash('sha256').update(s,'utf8').digest('hex')
const positive=n=>Number.isSafeInteger(n) && n>0
const content=s=>typeof s==='string' && s.trim() && s.isWellFormed() &&
  !s.includes('\0') && Buffer.byteLength(s)<=maxBytes
const fail=error=>({ok:false,error})

function valid(p) {
  return p && typeof p==='object' && Object.keys(p).length===fields.length &&
    fields.every(k=>Object.hasOwn(p,k)) && p.protocol===1 && positive(p.job) && positive(p.run) &&
    typeof p.operation==='string' && /^[a-f0-9]{32}$/.test(p.operation) &&
    p.model===model && p.max_tokens===maxTokens && positive(p.until) && positive(p.until*1000) &&
    content(p.prompt) && digest(p.prompt)===p.input_sha256
}

function failure(e) {
  const codes=[e?.code,e?.status,e?.statusCode,e?.response?.status]
  const has=(...known)=>known.some(code=>codes.includes(code))
  if (has(402,'402','ACCOUNT_QUOTA_EXCEEDED','INSUFFICIENT_BALANCE')) return fail('account_exhausted')
  if (has(429,'429','RATE_LIMIT')) return fail('rate_limited')
  if (has(401,403,'401','403','ACCOUNT_SIGN_IN_REQUIRED','ACCOUNT_TOKEN_INVALID','INVALID_CREDENTIAL'))
    return fail('unauthorized')
  return fail('unconfirmed')
}

async function generate(llm,p,signal,expired,trace) {
  let bytes=0,text='',usage,request
  const reject=reason=>{
    trace.reason=reason
    return fail('unconfirmed')
  }
  if (expired()) return fail('expired')
  // Even a synchronous exception from stream() cannot prove non-delivery.
  trace.stage='stream'
  for await (const e of llm.stream({
    provider,model,maxTokens,reasoningEffort:'off',signal,
    messages:[{role:'user',content:[{type:'text',text:p.prompt}]}]
  })) {
    if (request || (usage && e.type!=='finish')) return reject('stream_order')
    if (e.type==='finish' && e.reason?.kind!=='stop') {
      const fault=failure(e.reason?.failure)
      if (fault.error==='unconfirmed') {
        trace.reason=['max-tokens','max_tokens','length'].includes(e.reason?.kind)?
          'token_limit':'finish_rejected'
      }
      return expired() && fault.error!=='account_exhausted'?fail('expired'):fault
    }
    if (expired()) return fail('expired')
    switch (e.type) {
      case 'block-start':
        if (e.blockType!=='text') return reject('unexpected_event')
        break
      case 'block-end':
        if (e.block?.type!=='text') return reject('unexpected_event')
        break
      case 'text-delta':
        if (typeof e.text!=='string') return reject('invalid_text')
        if ((bytes+=Buffer.byteLength(e.text))>maxOutputBytes) return reject('text_limit')
        text+=e.text
        break
      case 'usage':
        if (!Number.isSafeInteger(e.usage?.inputTokens) || e.usage.inputTokens<0 ||
            !positive(e.usage.outputTokens)) return reject('invalid_usage')
        if (e.usage.outputTokens>maxTokens) return reject('token_limit')
        usage={inputTokens:e.usage.inputTokens,outputTokens:e.usage.outputTokens}
        break
      case 'finish':
        if (!usage) return reject('missing_usage')
        if (!content(e.requestId)) return reject('missing_request_id')
        request=digest(e.requestId)
        break
      default: return reject('unexpected_event')
    }
  }
  if (expired()) return fail('expired')
  if (!request) return reject('truncated_stream')
  if (!content(text)) return reject('invalid_text')
  return {ok:true,operation:p.operation,input_sha256:p.input_sha256,text,request_sha256:request,
    input_tokens:usage.inputTokens,output_tokens:usage.outputTokens}
}

// The injected module loader is for offline tests. The process protocol never selects one.
export async function makeCandidate(p,load,now=Date.now,trace={}) {
  if (!valid(p)) return fail('invalid_request')
  p={...p}
  const remaining=p.until*1000-now()
  // Host permits last at most one day. A millisecond timestamp here would fail open.
  if (remaining>86400000) return fail('invalid_request')
  trace.stage='preflight'
  if (remaining<=0) return fail('expired')
  const signal=AbortSignal.timeout(Math.min(remaining,timeout))
  const expired=()=>signal.aborted || p.until*1000<=now()
  const mounted=[]
  try {
    const {Context}=await load('cordis')
    const ctx=new Context()
    async function mount(id,config) {
      const mod=await load('dsh-'+id)
      const fiber=ctx.plugin(mod.default??mod,config)
      mounted.push(fiber)
      await fiber
    }
    await mount('credentials-local',{path:join(homedir(),'.dsh','.credentials.yaml')})
    await mount('authorization')
    await mount('deepseek-account',{desktopPlatform:'win32'})
    if ((await ctx.deepseekAccount.getState()).status!=='credential-stored') return fail('sign_in_required')
    await mount('llm')
    await mount('deepseek-auth')
    await mount('llm-deepseek-account',{reasoningEffort:'off',maxTokens,retryPolicy:{mode:'normal',maxRetries:0}})
    if (expired()) return fail('expired')
    if (!(await ctx.llm.listModels(provider)).some(x=>x.id===model)) return fail('model_unavailable')
    return await generate(ctx.llm,p,signal,expired,trace)
  } catch (e) {
    const fault=failure(e)
    return expired() && fault.error!=='account_exhausted'?fail('expired'):fault
  } finally {
    for (const f of mounted.reverse()) {
      try { await f.dispose() } catch { /* The child exits after the one receipt. */ }
    }
  }
}

// The host can correlate a failure without receiving SDK errors, IDs or partial text.
// A process-level timeout or crash has no stage attestation.
export async function makeReply(p,load,now=Date.now) {
  const trace={}
  const result=await makeCandidate(p,load,now,trace)
  if (result.ok || !trace.stage) return result
  const reason=result.error==='unconfirmed' ? trace.reason??'sdk_error' : result.error
  return {...result,diagnostic:{stage:trace.stage,reason,
    operation_sha256:digest(p.operation),input_sha256:p.input_sha256}}
}

function installed() {
  if (process.platform!=='win32' || process.env.ELECTRON_RUN_AS_NODE!=='1' ||
      basename(process.execPath)!=='DeepSeek Harness.exe' || process.execArgv.length!==1 ||
      process.execArgv[0]!=='--expose-internals' || readdirSync(process.cwd()).length) throw Error()
  process.env.DSH_TELEMETRY_MODE='DISABLED'
  const root=join(dirname(process.execPath),'resources','app.asar','dsh')
  const manifest=join(root,'package.json')
  if (JSON.parse(readFileSync(manifest,'utf8')).version!=='0.4.0-rc.1') throw Error()
  const sdk=createRequire(manifest)
  return id=>{
    const entry=sdk.resolve('@deepseek-ai/'+id)
    if (!relative(root,entry).startsWith(['node_modules','@deepseek-ai',id,''].join(sep))) throw Error()
    return import(pathToFileURL(entry).href)
  }
}

async function main() {
  if (process.argv.length!==2) return fail('invalid_request')
  let size=0,p
  const chunks=[]
  try {
    for await (const chunk of process.stdin) {
      if ((size+=chunk.length)>maxPacket) return fail('invalid_request')
      chunks.push(chunk)
    }
    const raw=new TextDecoder('utf-8',{fatal:true}).decode(Buffer.concat(chunks))
    p=JSON.parse(raw)
    // A flat packet has one colon outside JSON strings per field. Reject repeated keys.
    if (raw.replace(/"(?:[^"\\]|\\.)*"/g,'').split(':').length!==fields.length+1)
      return fail('invalid_request')
  } catch { return fail('invalid_request') }
  let load
  return makeReply(p,id=>(load??=installed())(id))
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href===import.meta.url) {
  // Suppress SDK diagnostics even during import/disposal. Flush the sole reply before exit.
  const write=process.stdout.write.bind(process.stdout)
  process.stdout.write=process.stderr.write=()=>true
  let done=false
  function finish(result) {
    if (done) return
    done=true
    write(JSON.stringify(result)+'\n',()=>process.exit(result.ok?0:1))
  }
  const failed=()=>finish(fail('runtime'))
  process.stdout.on('error',()=>process.exit(1))
  process.on('uncaughtException',failed)
  process.on('unhandledRejection',failed)
  setTimeout(()=>finish(fail('timeout')),timeout)
  main().then(finish,failed)
}
