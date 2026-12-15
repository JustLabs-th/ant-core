# Ant Core

Ant Code Enterprise desktop and remote execution runtime. Codex is the engine; Ant Queen is the company control plane.

| Layer | Source | Responsibility |
|---|---|---|
| UI | app/src | Chat, workspaces, reviews, approvals, model selection, skills, jobs and schedules |
| Native desktop | app/src-tauri | Local engine lifecycle, policy, SSO, localhost gateway, files, jobs, worker control |
| Shared engine | crates/ant-codex | App-server JSON-RPC, catalog, provider, policy and human requests |
| Link | crates/ant-link | Worker/controller frame format and sequence tracking |
| Worker | crates/ant-worker | Enrollment, credential storage, session-scoped Codex execution |
| Control plane | JustLabs-th/ant-queen | Authentication, policy, model/MCP gateway, jobs and worker relay |

See [desktop development](app/README.md), [release review](docs/release-v0.4-review.md), and [integration testing](docs/integration-testing.md). The UX milestones are documented individually in docs/ux-v0.4.*.md.

CI: frontend check/test/build; native Linux engine/worker and Windows desktop development build; manual cross-repository integration with a disposable database and a read-only credential. No workflow publishes or deploys a release.
