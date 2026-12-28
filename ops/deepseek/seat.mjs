// Protocol 1, observe only. No arbitrary URLs, redirects, proxy, request body or caller headers.
import { request } from 'node:http'

export const actor = 40089
export const productionPort = 17836
const body = JSON.stringify({area:'summary', body:{
  protocol:1, surface:'deepseek-harness.local', capability:'observe'
}})
const count = n => Number.isSafeInteger(n) && n >= 0
const fail = error => ({ok:false,error})

export function observe({seat,port,signal,timeout=6000}) {
  if (typeof seat !== 'string' || !/^[0-9a-f]{64}$/.test(seat) ||
      !Number.isInteger(port) || port<1024 || port>65535) return Promise.resolve(fail('unbound'))
  if (signal?.aborted) return Promise.resolve(fail('cancelled'))
  return new Promise(resolve => {
    const limit=AbortSignal.timeout(timeout)
    const req=request({
      host:'127.0.0.1',port,path:'/api/team',method:'POST',agent:false,
      signal:signal ? AbortSignal.any([signal,limit]) : limit,
      headers:{Origin:'http://127.0.0.1:'+port,'X-Workflow-Seat':seat,
        'Content-Type':'application/json','Content-Length':Buffer.byteLength(body)}
    },res=>{
      const status=res.statusCode
      if (status!==200) {
        res.destroy()
        resolve(fail(({403:'unauthorized',409:'denied',429:'quota'})[status] || 'unavailable'))
        return
      }
      let size=0, data=''
      res.on('error',()=>resolve(fail('unavailable')))
      res.on('data',buf=>{
        if ((size+=buf.length)>2048) {
          resolve(fail('protocol'))
          res.destroy()
        } else data+=buf.toString('utf8')
      })
      res.on('end',()=>{
        try {
          const packet=JSON.parse(data), v=packet.result
          if (packet.ok===true && v?.actor===actor && v.protocol===1 && count(v.version) &&
              typeof v.paused==='boolean' && count(v.pending) &&
              Object.keys(v).length===5 && Object.keys(packet).length===2) {
            resolve({ok:true,actor,protocol:1,version:v.version,paused:v.paused,pending:v.pending})
            return
          }
        } catch { /* Never forward raw body or parsing errors. */ }
        resolve(fail('protocol'))
      })
    })
    req.on('error',()=>resolve(fail(signal?.aborted?'cancelled':limit.aborted?'timeout':'unavailable')))
    req.end(body)
  })
}
