import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { spawnSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import { makeCandidate, makeReply } from '../ops/deepseek/maker.mjs'

const digest=s=>createHash('sha256').update(s).digest('hex')
const prompt='离线样本\r\n✏️', requestId='provider-private-id'
const packet={protocol:1,job:90,run:123,operation:'ab'.repeat(16),prompt,input_sha256:digest(prompt),
  model:'deepseek-v4-pro',until:1800000100,max_tokens:2048}
const delta={type:'text-delta',text:'候选'}
const usage={type:'usage',usage:{inputTokens:21,outputTokens:3}}
const finish={type:'finish',reason:{kind:'stop'},requestId}
const plugins=['credentials-local','authorization','deepseek-account','llm','deepseek-auth','llm-deepseek-account']
  .map(name=>'dsh-'+name)

// No installed SDK is imported. Observe the exact set of mounted plugins as well as the wire request.
function fake(events=[delta,usage,finish]) {
  const calls=[],models=[],loaded=[],mounted=[],disposed=[]
  const f={calls,models,loaded,mounted,disposed,now:1800000000000,status:'credential-stored',
    catalog:[{id:packet.model}]}
  class Context {
    deepseekAccount={getState:async()=>({status:f.status})}
    llm={
      listModels:async provider=>{
        models.push(provider)
        f.onList?.()
        return f.catalog
      },
      stream(options) {
        calls.push(options)
        return typeof events==='function'?events():events
      }
    }
    plugin(id,config) {
      mounted.push({id,config})
      return {dispose:async()=>{disposed.push(id)}}
    }
  }
  const load=async id=>{
    loaded.push(id)
    return id==='cordis'?{Context}:{default:id}
  }
  f.run=(p=packet)=>makeCandidate(p,load,()=>f.now)
  f.reply=(p=packet)=>makeReply(p,load,()=>f.now)
  return f
}

test('one account model call, text only, exact receipt, no request ID or run metadata forwarded',async()=>{
  const f=fake([{type:'block-start',blockType:'text'},delta,{...delta,text:'\n一'},
    {type:'block-end',block:{type:'text',text:'候选\n一'}},usage,finish])
  const result=await f.run()
  assert.deepEqual(result,{ok:true,operation:packet.operation,input_sha256:packet.input_sha256,
    text:'候选\n一',request_sha256:digest(requestId),input_tokens:21,output_tokens:3})
  assert.deepEqual(f.loaded,['cordis',...plugins])
  assert.deepEqual(f.mounted.map(m=>m.id),plugins)
  assert.deepEqual(f.mounted.at(-1).config,{maxTokens:2048,reasoningEffort:'off',retryPolicy:{mode:'normal',maxRetries:0}})
  assert.deepEqual(f.disposed,[...plugins].reverse())
  assert.deepEqual(f.models,['deepseek-account'])
  assert.equal(f.calls.length,1)
  const {signal,...wire}=f.calls[0]
  assert(signal instanceof AbortSignal && !signal.aborted)
  assert.deepEqual(wire,{model:packet.model,provider:'deepseek-account',maxTokens:2048,reasoningEffort:'off',
    messages:[{role:'user',content:[{type:'text',text:prompt}]}]})
})

test('malformed, extended, stale and changed packets are refused before any plugin loads',async()=>{
  const f=fake()
  const attempts=[{protocol:2},{job:0},{run:'123'},{run:2**53},{job:-1},{operation:'AB'.repeat(16)},
    {operation:'a'.repeat(31)},{operation:['a'.repeat(32)]},{model:'deepseek-v4-flash'},{max_tokens:2049},
    {input_sha256:packet.input_sha256.toUpperCase()},{prompt:prompt.trim()+'!'},
    {provider:'deepseek'},{url:'other'},{tools:[]},{until:1.5},{until:'1800000100'},
    {until:packet.until*1000},{until:f.now/1000+86401}]
  for(const prompt of ['','   ','a\0b','\udfff','界'.repeat(21846)]) attempts.push({prompt,input_sha256:digest(prompt)})
  for(const patch of attempts)
    assert.deepEqual(await f.run({...packet,...patch}),{ok:false,error:'invalid_request'})
  for(const key of Object.keys(packet)) {
    const altered={...packet}
    delete altered[key]
    assert.deepEqual(await f.run(altered),{ok:false,error:'invalid_request'})
  }
  f.now=packet.until*1000
  assert.deepEqual(await f.run(),{ok:false,error:'expired'})
  assert.deepEqual(f.loaded,[])
})

test('no fallback on missing account, model or expiry between discovery and stream',async()=>{
  for(const [settings,error] of [[{status:'unknown'},'sign_in_required'],
    [{catalog:[{id:'deepseek-v4-flash'}]},'model_unavailable'],
    [{onList(){this.now=packet.until*1000}},'expired']]) {
    const f=Object.assign(fake(),settings)
    assert.deepEqual(await f.run(),{ok:false,error})
    assert.equal(f.calls.length,0)
    assert.deepEqual(f.disposed,f.mounted.map(x=>x.id).reverse())
  }
})

test('no candidate accepted on truncated, excessive, malformed, tool, or ambiguous stream',async()=>{
  const bad=[
    [],[delta,usage],[delta,finish],[usage,finish],[{...delta,text:' '},usage,finish],
    [delta,usage,{...finish,requestId:undefined}],[delta,usage,{...finish,requestId:' '}],
    [delta,usage,usage,finish],[delta,usage,finish,finish],[delta,usage,finish,delta],
    [delta,usage,{...finish,reason:{kind:'max-tokens'}}],[delta,usage,delta,finish],
    [{...delta,text:'界'.repeat(20000)},{...delta,text:'界'.repeat(2000)},usage,finish],
    [{...delta,text:'a\0b'},usage,finish],[{...delta,text:42},usage,finish],
    [{type:'tool-call-delta'},delta,usage,finish],[{type:'reasoning-delta'},delta,usage,finish],
    [{type:'block-start',blockType:'tool-call'},delta,usage,finish],
    [delta,{type:'block-end',block:{type:'tool-call'}},usage,finish]
  ]
  for(const patch of [{inputTokens:-1},{inputTokens:'44'},{outputTokens:1.2},{outputTokens:0},{outputTokens:2049}])
    bad.push([delta,{type:'usage',usage:{...usage.usage,...patch}},finish])
  for(const events of bad) {
    const f=fake(events)
    assert.deepEqual(await f.run(),{ok:false,error:'unconfirmed'})
    assert.equal(f.calls.length,1)
    assert.deepEqual(f.disposed,[...plugins].reverse())
  }
})

test('provider exceptions, quota failures and late replies are redacted without retry',async()=>{
  const largeError=Object.assign(Error(requestId),{code:requestId})
  for(const [events,error] of [
    [()=>{throw largeError},'unconfirmed'],
    [async function*(){yield delta;throw largeError},'unconfirmed'],
    [async function*(){yield delta;yield usage;yield finish;throw largeError},'unconfirmed'],
    [()=>{throw Object.assign(Error(prompt),{status:403})},'unauthorized']
  ]) {
    const f=fake(events)
    assert.deepEqual(await f.run(),{ok:false,error})
    assert.equal(f.calls.length,1)
    assert.deepEqual(f.disposed,[...plugins].reverse())
  }
  const f=fake(async function*(){
    yield delta
    yield usage
    yield finish
    f.now=packet.until*1000
  })
  assert.deepEqual(await f.run(),{ok:false,error:'expired'})
  assert.equal(f.calls.length,1)
})

test('confirmed account exhaustion and temporary rate limiting have distinct redacted receipts',async()=>{
  for (const [failure,error] of [
    [{status:402},'account_exhausted'],
    [{code:'ACCOUNT_QUOTA_EXCEEDED',status:429},'account_exhausted'],
    [{code:'INSUFFICIENT_BALANCE'},'account_exhausted'],
    [{code:'QUOTA',response:{status:429}},'rate_limited'],
    [{status:429},'rate_limited'],
    [{code:'RATE_LIMIT'},'rate_limited'],
    [{code:'QUOTA'},'unconfirmed']
  ]) {
    const providerError={...failure,message:prompt}
    for (const response of [()=>{throw providerError},
      [delta,{type:'finish',reason:{kind:'error',failure:providerError}}]]) {
      const f=fake(response)
      assert.deepEqual(await f.run(),{ok:false,error})
      assert.equal(f.calls.length,1)
      assert.deepEqual(f.disposed,[...plugins].reverse())
    }
  }
})

test('permit deadline aborts a waiting stream even before a new chunk is received',async()=>{
  const f=fake(async function*(){
    yield delta
    await new Promise(resolve=>setTimeout(resolve,50))
    yield usage
    yield finish
  })
  f.now=packet.until*1000-15
  assert.deepEqual(await f.run(),{ok:false,error:'expired'})
  assert.equal(f.calls.length,1)
  assert(f.calls[0].signal.aborted)
  assert.deepEqual(f.disposed,[...plugins].reverse())
})

test('child protocol refuses args, multiple packets, malformed UTF-8 or an oversized body in one redacted line',()=>{
  const file=fileURLToPath(new URL('../ops/deepseek/maker.mjs',import.meta.url))
  const good=JSON.stringify(packet)
  for(const [args,input] of [[[requestId],good],[[],good+'\n'+good],[[],Buffer.from([255])],
      [[],good.replace('{','{"job":91,')],[[],JSON.stringify({...packet,extra:requestId})],
      [[],JSON.stringify({...packet,prompt:requestId})],[[],' '.repeat(401*1024)]]) {
    const result=spawnSync(process.execPath,[file,...args],{input,encoding:'utf8',timeout:5000})
    assert.equal(result.status,1)
    assert.equal(result.stdout,'{"ok":false,"error":"invalid_request"}\n')
    assert.equal(result.stderr,'')
  }
})

test('child decodes escaped prompt punctuation and rejects an expired packet before loading any SDK',()=>{
  const file=fileURLToPath(new URL('../ops/deepseek/maker.mjs',import.meta.url))
  const s=prompt+':"quoted"\\": text: \\\\'
  const input=JSON.stringify({...packet,prompt:s,input_sha256:digest(s),until:1},null,2)
  const result=spawnSync(process.execPath,[file],{input,encoding:'utf8',timeout:5000})
  assert.equal(result.status,1)
  assert.equal(result.stdout,JSON.stringify({ok:false,error:'expired',diagnostic:{
    stage:'preflight',reason:'expired',operation_sha256:digest(packet.operation),input_sha256:digest(s)}})+'\n')
  assert.equal(result.stderr,'')
})

test('only valid packets expiring at or before startup receive bound preflight evidence',async()=>{
  const f=fake(), until=f.now/1000
  for(const end of [until-1,until]) {
    assert.deepEqual(await f.reply({...packet,until:end}),{ok:false,error:'expired',diagnostic:{
      stage:'preflight',reason:'expired',operation_sha256:digest(packet.operation),input_sha256:digest(prompt)}})
  }
  for(const patch of [{until,input_sha256:'0'.repeat(64)},{until,operation:''},{until:until+86401}]) {
    assert.deepEqual(await f.reply({...packet,...patch}),{ok:false,error:'invalid_request'})
  }
  assert.deepEqual(f.loaded,[])
  assert.equal(f.calls.length,0)
})

test('diagnostics bind only digests and fixed preflight categories before generation',async()=>{
  for(const [settings,reason] of [[{status:'missing'},'sign_in_required'],[{catalog:[]},'model_unavailable'],
    [{onList(){this.now=packet.until*1000}},'expired'],
    [{onList(){throw Error(prompt)}},'sdk_error']]) {
    const f=Object.assign(fake(),settings)
    const result=await f.reply()
    assert.deepEqual(result,{ok:false,error:reason==='sdk_error'?'unconfirmed':reason,
      diagnostic:{stage:'preflight',reason,operation_sha256:digest(packet.operation),input_sha256:digest(prompt)}})
    assert.equal(f.calls.length,0)
    assert.deepEqual(f.disposed,f.mounted.map(m=>m.id).reverse())
  }
  assert.deepEqual(await fake().reply(),await fake().run())
})

test('a started stream cannot be reported as preflight, including on synchronous refusal',async()=>{
  const denied=()=>{throw Object.assign(Error(prompt),{status:'403',requestId})}
  const fail=(reason,failure)=>[delta,{...finish,reason:{kind:reason,failure}}]
  for(const [events,reason,error='unconfirmed'] of [
    [denied,'unauthorized','unauthorized'],
    [()=>{throw Error(requestId)},'sdk_error'],
    [async function*(){yield delta;throw Error(requestId)},'sdk_error'],
    [fail('error',{status:429,message:prompt}),'rate_limited','rate_limited'],
    [fail('error',{status:402,message:prompt}),'account_exhausted','account_exhausted'],
    [fail(requestId,{message:prompt}),'finish_rejected'],
    [fail('max-tokens'),'token_limit'],
    [[delta,usage],'truncated_stream'],
    [[delta,usage,finish,delta],'stream_order'],
    [[delta,finish],'missing_usage'],
    [[delta,{...usage,usage:{inputTokens:1,outputTokens:-1}}],'invalid_usage'],
    [[delta,{...usage,usage:{inputTokens:1,outputTokens:2049}}],'token_limit'],
    [[delta,usage,{...finish,requestId:null}],'missing_request_id'],
    [[{...delta,text:'x'.repeat(32001)}],'text_limit'],
    [[{...delta,text:requestId+'\0'+prompt},usage,finish],'invalid_text'],
    [[{type:requestId}],'unexpected_event']
  ]) {
    const f=fake(events)
    assert.deepEqual(await f.reply(),{ok:false,error,diagnostic:{
      stage:'stream',reason,operation_sha256:digest(packet.operation),input_sha256:digest(prompt)}})
    assert.equal(f.calls.length,1)
    assert.deepEqual(f.disposed,[...plugins].reverse())
  }
})

test('permit expiry after generation starts is distinguishable from expiry before it',async()=>{
  const f=fake(async function*(){
    yield delta
    f.now=packet.until*1000
    yield usage
    yield finish
  })
  const response=await f.reply()
  assert.equal(response.error,'expired')
  assert.equal(response.diagnostic.stage,'stream')
  assert.equal(f.calls.length,1)
})
