// Sample replies used to review how Markdown, code, tables and charts render.
// They did not come from ant.
const fence = '`'.repeat(3);

export const sampleReply = `This is a sample reply for checking how answers look. It does not come from ant.

## Comparison

Results for all three **harnesses** (made-up numbers), \`p50\` and \`p95\`:

| Harness | p50 (ms) | p95 (ms) | Status |
| :-- | --: | --: | :-: |
| Alpha | 12 | 30 | ✅ |
| Beta | 18 | 44 | ✅ |
| Gamma | 25 | 90 | ⚠️ |

${fence}chart
{"type": "bar", "title": "Latency (ms)", "x": "harness", "series": ["p50", "p95"], "data": [
  {"harness": "Alpha", "p50": 12, "p95": 30},
  {"harness": "Beta", "p50": 18, "p95": 44},
  {"harness": "Gamma", "p50": 25, "p95": 90}
]}
${fence}

### Next steps

1. Run the benchmark 3 more times
2. Save the results to \`bench/results.csv\`
3. Compare with [the Tauri docs](https://tauri.app/start/)

Checklist:

- [x] Set up the harness
- [ ] Write the report

> Note: all numbers are sample data

${fence}ts
export async function runBenchmark(name: string): Promise<number> {
  const start = performance.now();
  await harness[name].run(); // the same workload for each
  return performance.now() - start;
}
${fence}
`;

export const sampleCharts = `${fence}chart
{"type": "line", "title": "Throughput over time", "x": "minute", "series": ["Alpha", "Beta"], "data": [
  {"minute": "0", "Alpha": 40, "Beta": 32},
  {"minute": "1", "Alpha": 55, "Beta": 41},
  {"minute": "2", "Alpha": 61, "Beta": 58},
  {"minute": "3", "Alpha": 58, "Beta": 66}
]}
${fence}

${fence}chart
{"type": "area", "title": "Memory (MB)", "x": "minute", "series": ["Alpha"], "data": [
  {"minute": "0", "Alpha": 120}, {"minute": "1", "Alpha": 180}, {"minute": "2", "Alpha": 150}, {"minute": "3", "Alpha": 210}
]}
${fence}

${fence}chart
{"type": "pie", "title": "Share of runs", "nameKey": "harness", "valueKey": "runs", "data": [
  {"harness": "Alpha", "runs": 50}, {"harness": "Beta", "runs": 30}, {"harness": "Gamma", "runs": 20}
]}
${fence}
`;
