# Ant Core

Enterprise desktop and edge execution for Ant Queen, using Codex app-server as the agent engine.

- [Desktop app, development and releases](app/README.md)
- [Cross-repository CI and integration testing](docs/integration-testing.md)
- [ant-codex](crates/ant-codex): shared engine, provider and policy.
- [ant-link](crates/ant-link): shared worker wire protocol.
- [ant-worker](crates/ant-worker): remote execution process.
- [ant-queen](https://github.com/JustLabs-th/ant-queen): control plane.

The root Cargo workspace contains all four packages (including the desktop app).
