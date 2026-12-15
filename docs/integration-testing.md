# Core / Queen integration testing

## Scope

The Native checks workflow and separate manual Queen integration workflow provide: Rust engine/worker tests and lint/build on Linux, frontend checks and desktop Rust tests/build on Windows, and a real ant-worker binary against Queen's integration fixture on Linux.

Queen already has `tests/integration/worker_binary_test.go` with `TestTheRealWorkerEnrollsConnectsAndAnswers`. Reuse it rather than maintain a second simulator. It starts an actual worker executable, a Queen link handler backed by disposable PostgreSQL, and a fake Codex app-server. It exercises enrollment, connection, session opening, policy application (read-only for an unassigned worker), model catalog authorization, thread/turn requests, streamed completion and termination of the subprocess when the session closes. Redis and upstream services are test doubles provided by Queen. No real model credentials or production services are used.

This is not a full desktop-to-LLM or live SSO end-to-end test. It does not yet prove reconnect/replay recovery with a real worker or real desktop approval interactions. The Windows job checks a development build, not a signed installer.

## Private repository access

In ant-core repository Settings > Secrets and variables > Actions, configure `QUEEN_READ_TOKEN` with read-only Contents access to JustLabs-th/ant-queen (for example a fine-grained PAT restricted to that repository). Prefer an expiring credential; rotate as needed. Never commit it, use a production credential or grant write access. The default Actions token is scoped to ant-core, so it cannot read the private Queen repository. The manual integration workflow fails explicitly if the secret is absent. Ordinary push/PR checks do not need it. Dispatch only on reviewed trusted branches. Review changes to the workflow before allowing trusted branches to use the credential.

The manual integration workflow pins Queen at `c827f5d990a0f87053be9ebb13106cff8217ade1`, the inspected main revision. To test a newer Queen candidate, change QUEEN_REF to the reviewed commit SHA in a Core branch. CI records both source revisions, uses locked Rust dependencies, and checks the named test actually passed, not just that Go exited successfully (a skipped test is not a pass).

## Local reproduction (Linux)

Use sibling checkouts of both repositories, Go as specified in Queen's go.mod, stable Rust, and disposable PostgreSQL 17. Set TEST_DATABASE_URL to the test database only. Do not point this at a shared or production database.

```sh
cd ant-core
cargo test --locked -p ant-codex -p ant-link -p ant-worker
cargo build --locked -p ant-worker
export ANT_WORKER_BIN="$PWD/target/debug/ant-worker"
cd ../ant-queen
git checkout c827f5d990a0f87053be9ebb13106cff8217ade1
# Export TEST_DATABASE_URL for your disposable database before running:
test -n "$TEST_DATABASE_URL" && test -x "$ANT_WORKER_BIN"
go test -race -count=1 -v ./tests/integration -run '^TestTheRealWorkerEnrollsConnectsAndAnswers$'
```

Verify the output contains PASS for the named test (not SKIP). The workflow also enforces this from Go's JSON events.

## Next coverage

Extend the existing Queen fixtures and Core tests for real worker reconnect/replay, approval round trips, policy revocation, version mismatch, and desktop-to-Queen authentication with a disposable identity provider. Keep changes in feature branches and require passing checks before merge. No pipeline step publishes installers or deploys services.

## R4 native contract gate

The Windows Codex contract job stages the same checksum-pinned package as the installer via scripts/fetch-codex.ps1. It explicitly runs the formerly ignored policy smoke test against that binary with disposable Codex home and workspace. The test performs initialize, machine requirements, managed thread open/resume, model catalog shape and shutdown; it does not start a model turn or contact a production Queen. This is distinct from the deterministic protocol tests with fake app-server and fake Queen, and the manual real-worker/Queen fixture. A failed or missing binary is a failure, not a skipped pass.

## R5 desktop smoke gate

After the normal Windows native test/build, the same job stages checksum-verified Codex and MinGit resources and runs scripts/desktop-smoke.ps1. It starts the development app with the actual Vite frontend, isolated local Codex home, workspace and WebView2 profile. A loopback-only debugger connection (only for that process) checks the rendered root and invokes existing native IPC commands through the real webview. It checks local engine mode, version, model list, pending list, empty thread start, disconnect/reconnect, stale approval ID rejection and graceful process shutdown. No new IPC methods or test mode in the shipping application. Run only on a disposable CI runner or isolated developer session; requires Windows, WebView2, Node 24, port 5173 free, installed dependencies and the built debug binary. It does not exercise a signed installer, actual sign-in UI, model execution, persisted history resume or live Queen.
