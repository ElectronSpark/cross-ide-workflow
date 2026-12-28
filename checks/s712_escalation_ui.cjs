'use strict';

const assert=require('node:assert/strict');
const vm=require('node:vm');
// Exercise the existing office script with synthetic data. No browser or host.
const fs=require('node:fs');
const path=require('node:path');
const source=fs.readFileSync(path.resolve(__dirname,'../crates/workflow-host/src/office.html'),'utf8');
const block=source.slice(source.indexOf('const escalationStates ='),source.indexOf('\nfunction renderTeam()'));
assert.ok(block.startsWith('const escalationStates =') && block.includes('function renderEscalations'));
assert.doesNotMatch(source,/data-page="escalations"/);
assert.doesNotMatch(block,/\b(?:fetch|teamForm|localStorage|sessionStorage)\b/);

class Element {
 constructor(tag,value){this.tag=tag; this.textContent=value??''; this.children=[]; this.dataset={}; this.hidden=true;}
 append(...values){this.children.push(...values);}
 replaceChildren(...values){this.children=values;}
 get childElementCount(){return this.children.length;}
 all(){return [this,...this.children.flatMap(child=>child.all())];}
 querySelectorAll(query){assert.equal(query,'details[open]');return this.all().filter(node=>node.tag==='details'&&node.open);}
 querySelector(query){const id=query.match(/^\[data-escalation-case="(\d+)"\] summary$/)?.[1];return this.all().find(node=>node.dataset.escalationCase===id)?.children.at(0);}
 focus(){this.focused=true;}
 scrollIntoView(){}
 text(){return this.all().map(el=>el.textContent).join(' ');}
}
const cases=[
 {id:1,job:42,state:'open',level:1,run:12,attempt:2,phase:'work',deadline:400,report:{kind:'scope',severity:0,complexity:'complex',modules:['writer'],evidence:'scope <mark>'},suggested_priority:0,history:[{event:'report',time:121}]},
 {id:2,job:53,state:'planned',level:2,report:{kind:'blocked',evidence:'Bearer fixture'},history:[
   {kind:'replan',jobs:[54],replaced_designer:52,reason:'Previously signed design conflicts'},
   {event:'impact',affected:[55],retained:[54],reason:'Cross-module change'},
   {event:'check_parts',checks:[{job:54}]}],plan:{designer:54,children:[55],design:{design:'Stable contract'}}},
 {id:3,job:56,state:'closed',level:3,history:[{kind:'decision',decision:'resume',reason:'Verified'}]}
];
const ids=new Map();
const $=id=>{if(!ids.has(id)) ids.set(id,new Element(id));return ids.get(id);};
const state={items:[42,52,53,54,55,56].map(id=>({id,group:id})),team:{escalations:{version:3,cases},resource_center:{queue:[{job:53,reason:'\u5BB9\u91CF\u4E0D\u8DB3'}]},gateway:{codex:{enabled:true,groups:[53]}},sprint:{mapping:[{job:53,line:'member',sprint:8}]}}};
let navigated, orderId;
const context=vm.createContext({state,$,statusOf:()=>['queued'],priorityOf:id=>id===53?{base:'P3',effective:'P2',suggested:'P4'}:{},sprintLines:{member:'期内工单'},resourceJobLink:job=>Object.assign(new Element('button','Resource #'+job.id),{onclick:()=>{orderId=job.id;}}),el:(tag,val)=>new Element(tag,val),
 show:(id,value)=>{$(id).hidden=!value;},text:(id,val)=>{$(id).textContent=val;},
 format:value=>String(value??''),fieldList:(...pairs)=>new Element('dl',pairs.flat().filter(x=>x!=null).join(' ')),
 group:(cls,...children)=>{const e=new Element('div');e.append(...children);return e;},
 viewButton:(label,onclick)=>Object.assign(new Element('button',label),{onclick}),
 navigate:(section,setup)=>{navigated=section;setup();},jumpToOrder:job=>{orderId=job.id;}});
const script=new vm.Script(block);
script.runInContext(context);
const run=stmt=>vm.runInContext(stmt,context);
const unchanged=JSON.stringify(state);
run('renderEscalations(state.team.escalations)');
assert.equal($('escalationPanel').hidden,true);
assert.equal($('jumpEscalations').hidden,false);
run('openEscalations(2)');
assert.equal(navigated,'commandCenter');
assert.equal($('escalationPanel').hidden,false);
const list=$('escalationList');
assert.equal(list.querySelector('[data-escalation-case="2"] summary').focused,true);
assert.match(list.text(),/P0/);
assert.match(list.text(),/scope <mark>/);
assert.match(list.text(),/Cross-module change/);
assert.match(list.text(),/Previously signed design conflicts/);
assert.match(list.text(),/\u539F\u7B7E\u6536\u8BBE\u8BA1 #52/);
assert.match(list.text(),/\u5F53\u524D\u5DF2\u542F\u7528\u672C\u76EE\u6807\u8303\u56F4/);
assert.match(list.text(),/Stable contract/);
assert.match(list.text(),/Resource #53/);
assert.match(list.text(),/\u8D44\u6E90\u53D7\u963B \u5BB9\u91CF\u4E0D\u8DB3/);
assert.match(list.text(),/\u671F\u5185\u5DE5\u5355.*8/);
assert.match(list.text(),/P4 .*P3 .*P2/);
assert.doesNotMatch(list.text(),/Bearer fixture/);
assert.equal(run('relatedEscalations(55)[0].id'),2);
list.all().find(el=>el.tag==='button'&&el.textContent==='#55').onclick();
assert.equal(orderId,55);
$('closeEscalations').onclick();
assert.equal($('escalationPanel').hidden,true);
assert.equal($('jumpEscalations').focused,true);
run('renderEscalations(undefined)');
assert.equal($('escalationPanel').hidden,true);
assert.equal($('escalationList').childElementCount,0);
assert.equal(JSON.stringify(state),unchanged);
console.log('Office escalation read-only branches, grouping inputs, original/child navigation, controller-data removal and text-only display verified.');
