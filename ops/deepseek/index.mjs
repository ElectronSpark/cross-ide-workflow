import { actor, observe, productionPort } from './seat.mjs'
import { runOfflineCheck } from './delivery.mjs'

export const name = 'km-orchestrator'
export const inject = ['tools']
export const toolNames = Object.freeze(['km_capabilities','km_status','km_offline_check'])

function register(ctx, name, description, run) {
  ctx.tools.register({
    name, description,
    parameters:{type:'object',properties:{},additionalProperties:false},
    output:{schema:{type:'string'},render:(_,text)=>[{type:'text',text}]},
    async execute(args,exec) {
      if (!args || typeof args!=='object' || Array.isArray(args) || Reflect.ownKeys(args).length)
        return JSON.stringify({ok:false,error:'invalid_request'})
      if (exec.signal.aborted) return JSON.stringify({ok:false,error:'cancelled'})
      try { return JSON.stringify(await run(exec.signal)) }
      catch { return JSON.stringify({ok:false,error:'unavailable'}) }
    }
  })
}

// The private API runner supplies a capability, never a master key. No credentials in Cordis config.
export function bind(summary) {
  return {name,inject,apply(ctx) {
    register(ctx,'km_capabilities','List the local KMOrchestrator plugin capabilities.',()=>({
      ok:true,protocol:1,actor,tools:toolNames,access:'observe',dispatch:false
    }))
    register(ctx,'km_status','Read only the current revision, pause flag and pending inbox count.',summary)
    register(ctx,'km_offline_check','Run a synthetic, in-memory handoff. No external calls.',runOfflineCheck)
  }}
}

export function apply(ctx) {
  const seat=process.env.KM_DSH_SEAT
  bind(signal=>observe({seat,port:productionPort,signal})).apply(ctx)
}
