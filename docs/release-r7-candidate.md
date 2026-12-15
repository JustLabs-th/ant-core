# R7 — release candidate preparation (not released)

Proposed release: 0.4.0, subject to approval. The workspace, frontend, Tauri and lockfile remain 0.3.43; no version/tag/signing/publishing operation is performed. The final candidate is the stacked R7 branch, not main. Static version/resource/checksum-pin checks run in UI CI. Existing signed release process is unchanged.

## Findings from R6

Frontend, shared Rust/worker and real Codex contract jobs passed. Windows native tests passed 55 (one ignored), but actual desktop IPC smoke failed because no expected CDP page was found. The R7 desktop gate builds a debug application via Tauri with the bundled frontend and no installer instead of assuming a direct cargo binary uses Vite. The smoke accepts only local Tauri application origins, not arbitrary web pages, and prints bounded startup diagnostics on disposable CI if it cannot locate the target. This is a corrective hypothesis, not a verified fix; failure remains a release blocker.

Queen main contract inspected at c827f5d990a0f87053be9ebb13106cff8217ade1 (internal/responses/request.go): reasoning is accepted and ignored in Responses translation. Managed desktop model/list now forwards the native catalog page and filters to Queen's current authorized aliases, preserving pagination, rather than manufacturing model metadata. Managed worker response also suppresses inherited reasoning-effort choices; external Codex is unchanged. Actual thinking remains provider-controlled. A newly authorized alias not in the running native catalog requires reconnect. Full adjustable effort must be implemented and verified in Queen/provider later; no unsupported values are claimed and no backend changes in Queen are made.

## Gates before release approval

- All required CI on final SHA: UI, Rust/worker, pinned Codex contract, Windows bundled desktop smoke. Do not mark a missing/failed job as pass.
- Static preflight, reviewed dependency changes and pinned source checks. No new runtime dependencies in R7. Not a comprehensive vulnerability audit.
- Execute the manual private Queen integration against disposable PostgreSQL with read-only QUEEN_READ_TOKEN. Test actual company SSO, provider model turns, streaming, persisted resume, account switching, worker authorization/revocation. No production credentials.
- Review native app visually on Windows, test NSIS install/upgrade/uninstall and certificate trust on clean test VM.
- Capture desktop performance report; R6 projection and native/fixture RPC reports are baselines, not real LLM throughput.
- Review stacked PRs against main. Only after explicit merge approval, consolidate changes and rerun all gates on the merged candidate.
- Only after explicit release approval, bump aligned versions, regenerate lockfile version entries, rerun checks, stage a signed installer with NoPublish and verify its signature and resource layout. Publishing is a separate authorized operation.

Codex 0.175.0 remains the sole harness. No new agent loop, no Queen edits, no main merge, no tag, no deployment.
