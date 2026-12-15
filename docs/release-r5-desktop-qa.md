# R5 — Native desktop QA

R4 real binary smoke caught a genuine native lifecycle assumption: Codex 0.175.0 does not persist a rollout for an empty thread before a turn. The contract accepts only that exact empty-thread error (or a successful resume verified against policy); other errors remain failures. Client start already marks new threads loaded. This is not a persisted history resume test.

Windows desktop CI stages the existing checksum-pinned Codex and MinGit packages instead of a placeholder. The development build is launched with an isolated temporary Ant home, Codex home, workspace and WebView2 profile, no company gateway connection, no prompts/model calls. Node's built-in WebSocket connects to the test process's loopback-only WebView2 debugger. It verifies the actual React root, existing Tauri IPC, native Codex version, model catalog, pending requests, empty thread creation, disconnect, distinct reconnection, stale approval rejection, and process cleanup after graceful window close. The debugger is set only in the test process environment; no shipping capability or security change. Package layout and resource mappings are checked, not an installer installation.

## Outstanding manual/integration gates

| Area | Required QA |
|---|---|
| Company SSO | Device flow, cancel, expiry, token rotation, sign out, switch accounts with disposable IdP |
| Managed engine | Real policy, authorized catalog, reasoning effort and actual sandbox execution |
| Chat | Model turn, streaming, attachments, tool/approval decisions, persisted thread resume |
| Workspace | Native folder picker, path matching, local skills, Git diffs, remote selection |
| Remote | Actual Queen/worker connection, approvals, interruption/reconnect/revocation |
| Installer | NSIS install/upgrade/uninstall and certificate trust on clean Windows VM; no production signing keys |
| UI | Keyboard navigation, DPI scaling, resize, scroll, accessibility and actual visual review |

Managed desktop model/list currently synthesizes Queen aliases with no advertised reasoning levels. Do not invent provider support: resolve capability metadata from the native catalog and Queen's model contract in a subsequent review. The smoke uses local development mode and does not verify this managed catalog.

No new harness, no Queen edits, no release/version bump, no merge, no deployment. Do not mark tests passed until corresponding CI reports success.
