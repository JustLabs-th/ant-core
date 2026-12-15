# R6 — Performance benchmark

Report-only benchmarks run in CI; functional assertions fail on invalid results, but timing is not a fixed release threshold on shared runners. Artifacts are JSON only, with synthetic workload or measurement metadata and no user prompts, tokens or file paths.

| Report | Workload | Meaning |
|---|---|---|
| client-benchmark | 100, 1,000, 5,000 synthetic turns; 100 active-turn updates; warmup; uncached vs production ProjectionCache | Projection latency p50/p95/max and invocation counts. Not React render or FPS. |
| worker-benchmark | 10 warmup + 200 sequential model/list requests through actual Sessions and in-memory fake Codex | Worker protocol/RPC overhead; excludes WebSocket, Queen and WAN. |
| codex-benchmark | 3 real pinned Codex process starts + 150 model/list calls | Native process handshake and stdio RPC latency; no inference. |
| desktop-benchmark | Existing real desktop smoke, UI observed ready, explicit reconnect, 50 warm model/list calls via webview IPC | Development-mode observed startup (includes polling), local IPC + native RPC; app and direct Codex working-set and cumulative CPU snapshots, excluding WebView2 and other descendants. Not CPU utilization or peak RAM. |

Reproduce frontend: cd app && node tests/benchmark.mjs. Native: stage pinned executable and set ANT_CODEX_SMOKE_BIN, cargo test --locked -p ant-codex benchmark_real_codex_rpc -- --ignored --nocapture. Worker: cargo test --locked -p ant-worker benchmark_worker_protocol -- --ignored --nocapture. Desktop: run scripts/desktop-smoke.ps1 with ANT_DESKTOP_BENCHMARK_OUTPUT set to an absolute JSON destination outside its temporary directory. Compare same OS/CPU/runner, same Codex version and workload, multiple runs; do not subtract independent medians as a precise overhead measurement. Establish performance budgets only after baselining representative hardware.

Remaining: actual rendered large conversation/frames, real stream events per second, peak process-tree memory and CPU utilization, Queen network round-trip and LLM throughput/TTFT. The pinned harness remains Codex. No new telemetry in shipping app or inference calls. No Queen edits, version bump, merge or deploy.
