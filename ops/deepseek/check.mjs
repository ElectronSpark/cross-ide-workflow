// Standalone probe for a disposable pilot only.
import { observe, productionPort } from './seat.mjs'
const port=/^[1-9]\d{3,4}$/.test(process.env.KM_DSH_PORT) ? Number(process.env.KM_DSH_PORT) : 0
const result=port===productionPort ? {ok:false,error:'denied'} :
  await observe({seat:process.env.KM_DSH_SEAT,port})
console.log(JSON.stringify(result))
if (!result.ok) process.exitCode=1
