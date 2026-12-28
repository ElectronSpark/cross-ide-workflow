// Fixed, operator-only connectivity probe. It is never registered as a model tool.
import { createHash,randomBytes } from 'node:crypto'
import { mkdirSync,readFileSync,readdirSync,writeFileSync,lstatSync } from 'node:fs'
import { join } from 'node:path'

export const provider='deepseek-account'
export const model='deepseek-v4-pro'
const digest=s=>createHash('sha256').update(s).digest('hex')
const options={flag:'wx',mode:0o600,flush:true}
const fail=error=>({ok:false,error})
const counter=n=>Number.isSafeInteger(n) && n>=0 ? n : null
const failure=code=>{
  if (/QUOTA|BALANCE|PAYMENT|RATE_LIMIT|^402$|^429$/i.test(code)) return 'quota'
  if (/CREDENTIAL|SIGN_IN|AUTH|^401$|^403$/i.test(code)) return 'unauthorized'
  return 'unconfirmed'
}

const valid=id=>typeof id==='string' && /^[a-f0-9]{32}$/.test(id)
const fingerprint=id=>typeof id==='string' && /^[a-f0-9]{64}$/.test(id)
function load(file) {
  const s=lstatSync(file)
  if(!s.isFile() || s.size>2048 || s.nlink!==1) throw Error()
  return readFileSync(file,'utf8')
}

export function readProbe(dir,operation) {
  if (!valid(operation)) return fail('operation')
  const folder=join(dir,operation)
  try {
    if(!lstatSync(folder).isDirectory()) return fail('unconfirmed')
    const reservation=JSON.parse(load(join(folder,'reserved.json')))
    const old=JSON.parse(load(join(folder,'receipt.json')))
    for(const row of [reservation,old]) {
      if(row.operation!==operation || row.provider!==provider || row.model!==model ||
         !fingerprint(row.inputSha256) || row.inputSha256!==reservation.inputSha256) return fail('unconfirmed')
    }
    if(old.ok!==true || !fingerprint(old.outputSha256)) return fail('unconfirmed')
    return {ok:true,operation,model,provider,replay:true,inputTokens:counter(old.inputTokens),
      outputTokens:counter(old.outputTokens),totalTokens:counter(old.totalTokens)}
  } catch { return fail('unconfirmed') }
}

// This installation has one probe allowance, including across operation IDs.
// An older receipt directory also consumes the allowance. Never retry a partial write.
export async function paidProbe(llm,dir,{operation,signal}) {
  if (!valid(operation)) return fail('operation')
  const folder=join(dir,operation)
  const receipt=join(folder,'receipt.json')
  try {
    const existing=readdirSync(dir)
    if (existing.length) {
      if (existing.includes(operation)) return readProbe(dir,operation)
      return fail('probe_reserved')
    }
    writeFileSync(join(dir,'probe.lock'),operation,options)
    mkdirSync(folder,{mode:0o700})
  } catch (e) {return fail(e.code==='EEXIST'?'probe_reserved':'storage')}
  const mark='DSH_'+randomBytes(6).toString('hex')
  const prompt='Return only this exact ASCII string, without punctuation or formatting: '+mark
  const meta={operation,provider,model,inputSha256:digest(prompt)}
  writeFileSync(join(folder,'reserved.json'),JSON.stringify(meta),options)
  let result,text='',usage,reason,finishCount=0,requestHash
  try {
    signal.throwIfAborted()
    for await(const event of llm.stream({
      provider,model,maxTokens:48,reasoningEffort:'off',signal,
      messages:[{role:'user',content:[{type:'text',text:prompt}]}]
    })) {
      if(event.type==='text-delta') text+=event.text
      if(event.type==='usage') usage=event.usage
      if(event.type==='finish') {
        finishCount++
        reason=event.reason
        if(typeof event.requestId==='string') requestHash=digest(event.requestId)
      }
    }
    if(finishCount===1 && reason?.kind==='stop' && text.trim()===mark && !signal.aborted) {
      result={ok:true,outputSha256:digest(mark),requestHash,
        inputTokens:counter(usage?.inputTokens),outputTokens:counter(usage?.outputTokens),
        totalTokens:counter(usage?.totalTokens)}
    } else result=fail(signal.aborted?'cancelled':reason?.kind==='stop'?'mismatch':
      failure(reason?.failure?.code??reason?.failure?.status))
  } catch (e) {result=fail(signal.aborted?'cancelled':failure(e.code))}
  const record={...meta,...result}
  writeFileSync(receipt,JSON.stringify(record),options)
  return record
}
