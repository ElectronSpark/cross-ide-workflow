export function summarizeUsage(rows) {
  if (!Array.isArray(rows)) {
    throw new TypeError();
  }
  const seen = new Map();
  let inputTokens = 0;
  let outputTokens = 0;
  let calls = 0;
  for (const row of rows) {
    if (row === null || typeof row !== 'object') {
      throw new TypeError();
    }
    const sha = row.request_sha256;
    const input = row.input_tokens;
    const output = row.output_tokens;
    if (
      typeof sha !== 'string' ||
      !/^[0-9a-f]{64}$/.test(sha) ||
      !Number.isSafeInteger(input) ||
      !Number.isSafeInteger(output) ||
      input < 0 ||
      output < 0
    ) {
      throw new TypeError();
    }
    if (seen.has(sha)) {
      const previous = seen.get(sha);
      if (previous.input !== input || previous.output !== output) {
        throw new TypeError();
      }
      continue;
    }
    seen.set(sha, { input, output });
    const nextInput = inputTokens + input;
    const nextOutput = outputTokens + output;
    if (!Number.isSafeInteger(nextInput) || !Number.isSafeInteger(nextOutput)) {
      throw new TypeError();
    }
    inputTokens = nextInput;
    outputTokens = nextOutput;
    calls += 1;
  }
  const totalTokens = inputTokens + outputTokens;
  if (!Number.isSafeInteger(totalTokens)) {
    throw new TypeError();
  }
  return {
    calls,
    inputTokens,
    outputTokens,
    totalTokens,
  };
}

const workEvents = new Set(['reserved', 'launched', 'receipt', 'uncertain', 'cost_pending']);
const coordinates = ['job', 'group', 'attempt', 'permit'];
const binding = ['epoch', 'fence', 'input_sha256'];
const record = (value) => value !== null && typeof value === 'object' && !Array.isArray(value);
const count = (value) => Number.isSafeInteger(value) && value >= 0;
const id = (value) => count(value) && value > 0;
const digest = (value) => typeof value === 'string' && /^[0-9a-f]{64}$/.test(value);
const same = (fields, first, second) => fields.every((field) => first[field] === second[field]);
const harness = (row) => row.facts?.executor === 'deepseek-harness';

// The caller supplies audit operations and displayed totals for the same window.
// A difference is an aggregate observation. It proves nothing about the status
// or usage of an unresolved operation and grants no authority to retry or settle it.
export function reconcileUsage(operations, totals) {
  if (!Array.isArray(operations) || !record(totals) || !count(totals.calls) || !count(totals.totalTokens)) {
    throw new TypeError('Expected audit operations and nonnegative integer display totals');
  }

  const byRun = new Map();
  for (const row of operations) {
    if (!record(row)) {
      throw new TypeError('Expected an audit operation');
    }
    if (row.phase !== 'work' || !workEvents.has(row.event)) {
      continue;
    }
    if (!id(row.run)) {
      throw new TypeError('Invalid audit run');
    }
    if (!byRun.has(row.run)) {
      byRun.set(row.run, []);
    }
    byRun.get(row.run).push(row);
  }

  const providerRows = [];
  const unresolved = [];
  for (const [run, events] of byRun) {
    const reservations = events.filter((row) => row.event === 'reserved');
    const original = reservations.find(harness);
    if (!original) {
      continue;
    }
    const { facts, job, group, attempt } = original;
    if (
      !id(job) || !id(group) || !id(attempt) ||
      reservations.some((row) => !harness(row) || !same(coordinates, original, row) ||
        !same(binding, facts, row.facts) || row.facts.selection?.model !== facts.selection?.model ||
        (row.facts.selection?.executor !== undefined && row.facts.selection.executor !== 'deepseek-harness'))
    ) {
      throw new TypeError('Conflicting audit reservation');
    }

    const matching = events.filter((row) => same(coordinates, original, row));
    const launches = matching.filter((row) => row.event === 'launched' && row.facts?.wrapper === true);
    const starts = new Set(launches.map((row) => row.facts.started_sha256).filter(digest));
    if (starts.size > 1) {
      throw new TypeError('Conflicting audit launch');
    }

    const bound = typeof facts.epoch === 'string' && facts.epoch !== '' && id(facts.fence) && digest(facts.input_sha256);
    const receipts = matching.filter((row) => row.event === 'receipt' && record(row.facts) && bound &&
      same(binding, facts, row.facts) && starts.has(row.facts.started_sha256) && digest(row.facts.result_sha256));
    const usage = receipts.filter(({ facts: receipt }) => {
      const provider = receipt.provider;
      return receipt.transport_ok === true && provider?.provider === 'deepseek-account' &&
        provider.account_exhaustion === undefined &&
        (facts.selection?.model === undefined || facts.selection.model === provider.model);
    }).map((row) => row.facts.provider);

    const holds = matching.filter((row) => row.event === 'cost_pending');
    if (holds.length > 0) {
      const hold = holds[0].facts;
      if (!bound || receipts.length || holds.length !== 1 || hold?.process_exited !== true ||
          hold.provider?.charge !== 'pending' || !same(binding, facts, hold) ||
          !starts.has(hold.started_sha256) ||
          !matching.some((row) => row.event === 'uncertain' && row.facts?.present === false &&
            same(binding, facts, row.facts) && row.facts.started_sha256 === hold.started_sha256)) {
        throw new TypeError('Conflicting pending charge');
      }
      unresolved.push({ run, job, attempt, stage: 'cost_pending' });
      continue;
    }
    const [proof] = usage;
    if (proof) {
      if (usage.some((row) => !same(['request_sha256', 'input_tokens', 'output_tokens'], row, proof))) {
        throw new TypeError('Conflicting usage receipts for one run');
      }
      providerRows.push(proof);
      continue;
    }

    // A receipt without a verified usage record still leaves accounting open,
    // including a recorded provider exhaustion or another terminal fault.
    let stage = launches.length > 0 ? 'launched' : 'reserved';
    if (receipts.length > 0) {
      stage = 'receipt-without-usage';
    } else if (matching.some((row) => row.event === 'uncertain')) {
      stage = 'uncertain';
    }
    unresolved.push({ run, job, attempt, stage });
  }

  const confirmed = summarizeUsage(providerRows);
  return {
    confirmed,
    unresolved: unresolved.sort((first, second) => first.run - second.run),
    difference: { calls: totals.calls - confirmed.calls, totalTokens: totals.totalTokens - confirmed.totalTokens },
  };
}
