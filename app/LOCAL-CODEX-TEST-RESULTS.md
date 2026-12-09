# Drones Local integration test results

Environment: Windows, Drones 0.3.40, Codex CLI 0.175.0 from PATH. Goal and plugin tests talked to the real App Server over stdio with an isolated Codex home and a local Git workspace. The plugin contained only a manifest.

| Test | Result | Evidence |
| --- | --- | --- |
| Goal lifecycle | PASS | Empty on new thread, set, read, edit, read, clear, read empty |
| Plugin catalog | PASS | `plugin/list` found the local fixture as uninstalled |
| Plugin installation and removal | PASS | App Server installed and uninstalled the fixture. Re-listing confirmed both changes |
| MCP server status | PASS for empty configuration | `mcpServerStatus/list` returned zero servers |
| Memories status | PASS for status API | `memory/status` returned ready with zero consolidated threads |
| Multi-agent v2, Memories, Code Mode flags | PASS for flag parsing | Codex reported each flag enabled when supplied on the CLI |
| Model-driven subagents, memory persistence, and Code Mode execution | Untested | No authenticated model turn was run |
| Tauri interactions and tool visibility per session | Untested | The checks above exercised App Server directly. Plugin install and uninstall controls are not implemented in the current UI |

The RPC assertions passed. Windows held a file handle during temporary directory cleanup, so cleanup did not finish.

## Tauri desktop follow-up

PASS: launched Ant Code in Local mode, expanded Plugins in the Session panel via Windows UI Automation, and verified that the rendered panel included a Refresh button and marketplace plugin rows with installation status. Goals and plugin install/remove were not exercised through desktop controls in this follow-up.

## Connectors and Settings follow-up

PASS (Tauri Local): opened Connectors, expanded Plugins, and found the Refresh control. Opened Settings  Skills and verified the Search skills field and Add skill button. TypeScript check and all five existing tests passed.

Plugin controls now support local marketplace installs with ON_USE authentication and no required installation interstitial, plus uninstall of installed plugins. The previous fixture verified the App Server lifecycle. This follow-up did not confirm an install, uninstall, or Goal mutation through the desktop UI.

## Subagent Work Log regression

PASS: seven Node tests, including activity ordering, model display, stopped status, and live collaboration text. The new tests feed protocol-shaped events into the production Work Log mapper. A real model-driven Multi-agent v2 turn in Tauri has not been exercised.

## Ant Feature switches

PASS (Codex 0.175.0 App Server): wrote both Multi-agent v2 and Memories to true, then false, in a temporary Codex home. The feature list reported both requested values after each write. TypeScript check and seven Node tests passed. Tauri switch interactions and model-driven behavior remain untested. Windows held a temporary directory handle during cleanup.

## Ant Feature switches in Tauri

PASS: opened Settings  Ant Feature in a real Local Tauri window with an isolated Codex home. Windows UI Automation toggled Multi-agent v2 and Memories on and then off. Verified each of the four writes in the isolated config.toml. Code Mode appeared as under development and disabled. No authenticated model turn was run.

## Queen model smoke test in Tauri

PASS: opened a fresh chat in Drones with SRT-Think selected through Queen. The assistant returned ANT_QUEEN_SMOKE_OK, then used the previous turn to return ANT_QUEEN_SMOKE_OK_FOLLOWUP. Both answers were verified in the Tauri UI. Prompts did not ask for tools or file changes. Tool execution and parity with a different model were not measured.

## Queen read, review, and fix workflow in Tauri

PASS: used SRT-Think in a fresh Drones project rooted at the separate queen-workflow-smoke fixture. In the first turn Codex reported reading README.md, order.py, and test_order.py, ran the supplied check, and identified order.py:2 as ignoring quantity (165 actual versus 370 expected). Independently verified that the review turn produced no tracked-file diff. In the second turn Codex changed only order.py to multiply quantity by unit price and reported both tests passing. Independently verified the one-line diff against the staged fixture baseline and ran python -B -m unittest -v: 2 passed.

## Queen policy fail-closed

- PASS (Rust): 53 tests. Covered incomplete or malformed Queen responses, accepted plan and shell-prefix policies, and refusal of deny-all tools, unsupported allowlists, connector denies, step limits, unsupported sandbox profiles, and outside-sandbox network restrictions. Managed sessions refuse local feature and config writes and still accept the MCP reload request.
- PASS (live Queen, Tauri): the patched binary loaded the current company policy and surfaced “Codex cannot enforce your company's policy: custom sandbox profile. Ask your Queen administrator to review these settings.” Codex startup was refused at policy validation. The live Queen configuration was left in place.
- Pending (live Queen): start and run a workflow on the patched binary under a supported policy using a separate test role or Queen instance.

### Effective policy after thread creation

PASS: 55 Rust tests with --include-ignored. The opt-in integration test used Drones' AppServer launcher, real Codex from PATH, and isolated directories. A fixture policy requesting workspace-write and on-request opened a thread and returned matching effective settings. An earlier run requesting plan/never returned readOnly/on-request. Drones now checks effective sandbox and approval values on start, resume, and fork, and stops the App Server on a mismatch. Regression tests cover matching, mismatched, and missing responses. The supported-policy integration test did not use live Queen credentials or run a model turn.
PASS: the Queen HTTP fixture returned models and a complete supported policy after sign-in. Drones fetched both and prepared a workspace-write / on-request thread. The real Codex startup test also passed in the same suite as a separate test. Live Queen allowed-role model workflow remains pending.
