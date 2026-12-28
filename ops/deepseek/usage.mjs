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
