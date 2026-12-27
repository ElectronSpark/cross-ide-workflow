'use strict';
// Used only by the isolated s79_browser driver. Never enables a channel.
const assert = require('node:assert/strict');

module.exports = async ({ui, submit, page}) => {
  await ui('#resourceTab').click();
  await ui('#resourceQuery').fill('#1');
  const card=ui('[data-rank-job="1"]');
  await card.getByText(/计划建议 未核实 · 基准 P2 → 有效 P2/).waitFor();
  assert.match(await card.innerText(), /P0 标题/);
  const open=()=>ui('#resourceJob').getByRole('button',{name:'优先级',exact:true}).click();
  await open();
  const until=ui('#team-until');
  assert(await until.isHidden());
  await ui('#team-priority').selectOption('0');
  assert(await until.isVisible());
  assert.equal(await ui('#team-urgent').inputValue(),'false');
  await until.fill(await page.evaluate(()=>{
    const d=new Date(Date.now()+600000);
    return new Date(d.getTime()-d.getTimezoneOffset()*60000).toISOString().slice(0,16);
  }));
  await ui('#team-reason').fill('紧急批准试验');
  await ui('#teamSubmit').click();
  await ui('#teamError').filter({hasText:/请明确批准/}).waitFor();
  await ui('#team-urgent').selectOption('true');
  await submit('resource_center','rank');
  await card.getByText(/基准 P0 → 有效 P0/).waitFor();
  assert.match(await card.innerText(), /P2 → P0 · 主控逐单核定 · 紧急批准至/);
  await open();
  assert.equal(await ui('#team-priority').inputValue(),'0');
  await ui('#team-priority').selectOption('1');
  assert(await until.isHidden());
  await ui('#team-reason').fill('恢复常规调级');
  await submit('resource_center','rank');
  await card.getByText(/基准 P1 → 有效 P1/).waitFor();
  assert.match(await ui('#resourceEvents').innerText(),/P0 → P1 · 主控逐单核定/);
  assert(!/Pnull|Pundefined/.test(await ui('#resources').innerText()));
  assert(await card.evaluate(el=>el.scrollWidth<=el.clientWidth+1));
};
