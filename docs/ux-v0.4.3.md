# UX v0.4.3 — Agent activity

Stacked on v0.4.2. The existing ordered Codex segments remain the source of truth. Active and problematic work groups open automatically until explicitly toggled; each step has a state label, and reported subagent activities retain their order and model details. Copy controls expose existing command output, not new data. Live status displays elapsed time and reported token usage; reasoning is labeled as the engine's reported summary. Final turn outcomes remain visible even if timing or token metadata is absent.

Terminal filters and background task summaries distinguish running, completed, execution errors and stopped tasks. As in the previous release, a command that returned a nonzero exit code is a completed execution with its exit code in the output; this does not mean its tests passed. No new Codex protocol, policy, transport or execution logic is added.

Manual QA: stream a long command, nonzero exit code, failed launch, interrupted turn, subagent start/stop/complete, terminal filtering and copy, completed/failed turns without token metadata. Check dark and light themes and keyboard navigation. Unit tests cover status/count/filter logic; live native Tauri and Queen integration remain unverified.
