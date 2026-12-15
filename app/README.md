# Ant Code desktop app

The desktop UI for Ant Code: React, TypeScript, Vite, Tailwind CSS and shadcn/ui (Base UI, Nova
style) in a Tauri window. The engine is Codex: the app starts the bundled `codex app-server --stdio`
and drives it over JSON-RPC (`crates/ant-codex`).

## Run

Needs Node with pnpm, Rust, and the Visual Studio C++ build tools. From `app/`:

```powershell
pnpm install --ignore-workspace
pnpm dev
```

Then, in a second terminal, build and start the window (it loads the page from the dev server):

```powershell
cmd /c '"C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat" && cd /d E:\Projects\ant && cargo run -p ant-app'
```

In development the app uses `codex` from the `PATH` when the bundled one is absent; set `ANT_CODEX_BIN` to
choose another.

Checks:

```powershell
pnpm check
pnpm test
pnpm build
```

## How it fits together

- `src/lib/codex.ts` keeps the page's view of chats and speaks Codex's app-server protocol (`thread/start`,
  `turn/start`, `item/agentMessage/delta`, ...) through the Tauri commands `codex_request`, `codex_respond`
  and friends.
- `src-tauri/src/codex.rs` starts Codex and passes requests on. Codex's requests that wait on the person
  (commands, patches, questions, more access) become approval cards (`ant_codex::requests`).
- `codex_gateway.rs` is a local bridge on 127.0.0.1 that forwards Codex's model and MCP calls to ant-queen with
  a fresh access token, so the person's sign-in never enters Codex's environment.
- The person's Drones policy comes from queen (`/v1/client-config`, `codex`) and is applied by `ant_codex::policy`,
  shared with ant-worker: config overrides and command rules at launch, the machine's requirements checked, and
  every thread told the sandbox and approvals and checked. Without a policy the app does not open Codex.
- `src/lib/model-choice.ts` validates the live engine catalog and thinking effort; `company/catalog.rs` and `ant-codex` handle company model configuration.
- `company/` is the sign-in to ant-queen: discovery, device sign-in, the refresh token in the system credential
  store, access tokens in memory, models and the company's settings, connectors.
- `schedule.rs` runs scheduled prompts; `skills.rs` keeps skills in `.agents/skills`; `lessons.rs` keeps lessons
  under `## Lessons` in `AGENTS.md`; `changes.rs` and `codex_changes.rs` fill the Changes box.
- `src/components/` is grouped by role (`layout/`, `chat/`, `panels/`, `dialogs/`, `connectors/`);
  `gallery.tsx` shows every component at `/#gallery` in dev.

## Codex home

With the company sign-in (the usual case) Codex keeps its sessions and `AGENTS.md` in `codex-company` under the
Ant home (`~/.ant`, or `ANT_HOME`). To use a separately configured provider instead, start the app with
`ANT_CODEX_HOME` set to an absolute Codex directory containing its own `config.toml`; the company's settings are
then not applied.

The company settings (`ANT_COMPANY_*`) are compiled into the app (`company::Defaults::from_build`), with runtime
environment overrides. Cargo tracks changes to them.

See [SHADCN-LICENSE.md](SHADCN-LICENSE.md) for the upstream component license.

## Releases and updates

ant-queen is the only model backend. The app is published as Ant Code Enterprise (that name and its
identifier stay, so installed copies keep updating). It reads `latest-enterprise.json` from the public GitHub
releases repository, which points at the signed installer.

Run `scripts/release.ps1 -NoPublish` to build and stage the installer, or omit `-NoPublish` to
publish it and its manifest in one release. The script requires the signing key and
`scripts/company.env` (or `-EnvFile`), and restores the caller's environment.
Public installers contain their compiled gateway/SSO configuration. User tokens
are obtained at sign-in and are not part of release artifacts.
