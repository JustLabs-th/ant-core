# V0.4 release consolidation — initial source review

Baseline main: 0183076ed3dfb4af031f682580892f50abd8612f. Stacked UX candidate includes milestones 0.4.1–0.4.12; Queen contract reference c827f5d990a0f87053be9ebb13106cff8217ade1. No production release/version bump.

## System map and verification boundaries

- UI / client: app.tsx, chat-view, prompt-input, codex.ts, model choice, workspace, jobs/schedules, connectors and approval state. Reviewed source and existing milestone tests; all milestones through 0.4.11 had successful frontend CI. 0.4.12 originally failed TypeScript parsing after message-row extraction; fixed misplaced JSX.
- Native: Tauri command registration and capabilities, local Codex startup and policy checks, company SSO/catalog/localhost bridge, worker commands and control frames, scheduler. Reviewed representative implementation and boundaries; Windows native tests/build previously blocked by private npm registry.
- Engine/link/worker: shared policy and requests, worker sessions and sequenced frames; prior Linux Rust checks passed on cross-repo CI branch, not proof for this candidate.
- Queen: read architecture-facing contracts and existing worker integration fixture; no changes in Queen. Actual cross-repository execution remains blocked without QUEEN_READ_TOKEN. No claim of full code audit or native/production validation.

## Consolidation changes

1. Correct V0.4.12 JSX; preserve streaming projection cache and complete approval queue.
2. Expire pending cards on explicit restart/disconnect and invalidate cached projections. Ignore late response completions from an old connection generation; do not report an engine resolution or user decision for expired cards.
3. Independent Native checks (Rust engine/link/worker on Linux, Windows development build and tests) reuse reviewed PR #13 steps with public npm registry override in CI only. Manual Queen integration reuses the existing pinned real-worker fixture; missing read credential is an explicit failure when manually dispatched, not a required PR failure.
4. Add architecture entry point and release notes. Keep package/installer version 0.3.43 until release approval. No deployment or main merge.

## Release gates and outstanding work

- Frontend check/test/build and native checks must pass on the final candidate.
- Native desktop smoke: sign-in/sign-out, policy changes, chat streaming, reconnect, approval queue and pending expiration, large history, project switching, local schedules, skills and MCP.
- Real worker against disposable Queen fixture; then live desktop-to-Queen with test identity/model accounts. No production credentials.
- Check run response acknowledgement semantics: transport success is not proof the requested command executed. Verify session replay and account switch isolation. Review every remaining change before merge.
- Live Git diff, persistent audit, remote filesystem, job cancellation and full virtualization are deliberately not added. No native performance benchmark.
- Signed installer and actual runtime smoke are separate release gates; no artifact produced by native development CI should be distributed.
