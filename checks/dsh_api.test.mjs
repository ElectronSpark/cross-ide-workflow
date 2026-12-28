import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createServer } from 'node:http'
import { randomBytes } from 'node:crypto'
import { mkdtempSync,readdirSync,readFileSync,rmSync } from 'node:fs'
import { join } from 'node:path'
import { tmpdir } from 'node:os'
import { once } from 'node:events'
import { observe,actor } from '../ops/deepseek/seat.mjs'
import { paidProbe,readProbe } from '../ops/deepseek/probe.mjs'

const seat=randomBytes(32).toString('hex')
const good={protocol:1,actor,version:125,paused:false,pending:1}

test('host is fixed, one summary call, no inherited operator headers or redirected seat',async t=>{
  let hits=0,status=200,data=good
  const server=createServer(async(req,res)=>{
    hits++
    assert.equal(req.method,'POST')
    assert.equal(req.url,'/api/team')
    assert.equal(req.headers.origin,'http://'+req.headers.host)
    assert.equal(req.headers['x-workflow-seat'],seat)
    assert(!req.headers['x-workflow-access'] && !req.headers['x-workflow-token'])
    let body=''
    for await(const chunk of req) body+=chunk
    assert.equal(+req.headers['content-length'],body.length)
    assert.deepEqual(JSON.parse(body),{area:'summary',body:{
      protocol:1,surface:'deepseek-harness.local',capability:'observe'
    }})
    if(status===0) return
    res.writeHead(status,{Location:'/private'})
    res.end(JSON.stringify(status===200?{ok:true,result:data}:{token:seat}))
  })
  server.listen(0,'127.0.0.1')
  await once(server,'listening')
  t.after(()=>server.close())
  const port=server.address().port
  const call=extra=>observe({seat,port,...extra})
  assert.deepEqual(await call(),{...good,ok:true})
  for(const patch of [{actor:1},{version:-1},{protocol:2},{pending:'1'},{paused:0},{material:seat}]){
    data={...good,...patch}
    assert.deepEqual(await call(),{ok:false,error:'protocol'})
  }
  for(const [code,error] of [[302,'unavailable'],[403,'unauthorized'],[409,'denied'],[429,'quota'],[500,'unavailable']]){
    status=code
    assert.deepEqual(await call(),{ok:false,error})
  }
  assert.equal(hits,12)
  assert.equal((await call({signal:AbortSignal.abort()})).error,'cancelled')
  assert.equal((await call({seat:''})).error,'unbound')
  assert.equal(hits,12)
  status=0
  assert.equal((await call({timeout:120})).error,'timeout')
})

function trial(t) {
  const dir=mkdtempSync(join(tmpdir(),'dsh-probe-'))
  t.after(()=>rmSync(dir,{recursive:true,force:true}))
  const operation=randomBytes(16).toString('hex')
  const run=(stream,signal=new AbortController().signal)=>paidProbe({stream},dir,{operation,signal})
  return {run,dir,operation,files:()=>readdirSync(join(dir,operation)).map(n=>readFileSync(join(dir,operation,n),'utf8')).join('')}
}

test('paid path reserves once before transport, never forwards the seat, tools or project data',async t=>{
  const {run,files,dir,operation}=trial(t)
  let sent=0,mark
  async function* stream(req){
    sent++
    assert.equal(req.provider,'deepseek-account')
    assert.equal(req.model,'deepseek-v4-pro')
    assert.equal(req.maxTokens,48)
    assert.equal(req.reasoningEffort,'off')
    assert(!req.system && !req.tools)
    assert.equal(req.messages.length,1)
    const text=req.messages[0].content[0].text
    assert.match(text,/^Return only this exact ASCII string, without punctuation or formatting: DSH_[a-f0-9]{12}$/)
    mark=text.split(' ').at(-1)
    assert.match(files(),/inputSha256/)
    yield {type:'text-delta',text:mark}
    yield {type:'usage',usage:{inputTokens:28,outputTokens:10,totalTokens:38}}
    yield {type:'finish',reason:{kind:'stop'},requestId:seat}
  }
  const [result,race]=await Promise.all([run(stream),run(stream)])
  assert(result.ok && result.totalTokens===38 && !race.ok)
  assert((await run(stream)).replay)
  assert.equal(readProbe(dir,operation).totalTokens,38)
  const other=await paidProbe({stream},dir,{operation:randomBytes(16).toString('hex'),signal:new AbortController().signal})
  assert.equal(other.error,'probe_reserved')
  assert.equal(sent,1)
  assert(!files().includes(seat) && !files().includes(mark))
})

for(const [mode,error] of [['quota','quota'],['error','unconfirmed'],['cancel','cancelled'],['wrong','mismatch']]){
  test('untrusted result '+mode+' is redacted and replay does not spend again',async t=>{
    const {run,files}=trial(t)
    let count=0
    async function* stream(){
      count++
      if(mode==='error') throw Error(seat)
      yield {type:'text-delta',text:seat}
      yield {type:'finish',reason:mode==='quota'?{kind:'error',failure:{code:'ACCOUNT_QUOTA_EXCEEDED',message:seat}}:{kind:'stop'}}
    }
    const result=await run(stream,mode==='cancel'?AbortSignal.abort():undefined)
    assert.equal(result.error,error)
    assert.equal((await run(stream)).ok,false)
    assert.equal(count,mode==='cancel'?0:1)
    assert(!files().includes(seat))
  })
}
