# Ant Code desktop app

The desktop UI for ant: React, TypeScript, Vite, Tailwind CSS and shadcn/ui (Base UI, Nova
style) in a Tauri window. The page started life as the Friday UI; its engine is now `ant-core`,
linked straight into the Tauri process (no separate engine binary).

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

The app uses the same configuration as the `ant` CLI: `~/.ant/settings.json` (API, model,
permissions, hooks, MCP servers), `~/.ant/sessions` (chats are ant sessions, so a chat started in
the CLI shows up here and the other way round), skills and custom subagents.

Checks:

```powershell
pnpm check
pnpm build
```

## How it fits together

- `src/lib/codex.ts` keeps the page's view of chats. It talks to the engine with a small JSON-RPC
  vocabulary (`thread/start`, `turn/start`, `item/agentMessage/delta`, ...) through the Tauri
  commands `codex_request`, `codex_respond` and friends. The names are kept from the original UI.
- `src-tauri/src/engine.rs` answers those requests with ant-core: one `Agent` per open chat,
  agent events turned into the page's notifications, and permission prompts shown as approval
  cards (Approve / Deny).
- `src-tauri/src/changes.rs` compares the project folder with how it looked when a chat started
  (the "Changes" box); `files.rs` opens documents the agent links to; `skills.rs` saves a chat as
  a skill in `.ant/skills` or `~/.ant/skills`.
- `src/components/` is grouped by role (`layout/`, `chat/`, `panels/`, `dialogs/`, `connectors/`);
  `gallery.tsx` shows every component at `/#gallery` in dev.

## Ant Queen integration

`ant_core::company` owns gateway discovery, device sign-in and cancellation, token storage and
refresh, model metadata, company configuration and the authenticated `ModelClient`. It has no
Tauri dependency and is available to both desktop and CLI frontends. Refresh tokens stay in the
system credential store and access tokens stay in memory.

`src-tauri/src/company.rs` only adapts the shared functions to Tauri commands and opens the
browser. The existing frontend command names and response shapes are preserved. The CLI does
not yet expose company sign-in commands. Company permission settings are applied by the desktop
engine; other frontends must also apply them when constructing an agent.

Enterprise build settings (`ANT_EDITION`, `ANT_COMPANY_*`) are compiled into `ant-core`, with
runtime environment overrides as before. Cargo tracks changes to these build settings.

## Not yet

- Project hooks and project MCP servers are not loaded (the CLI asks before trusting them; the app
  has no prompt for that yet). User-level ones work.
- "Always allow" is not offered on approval cards; each call is approved once.
- The effort picker has no effect; the model comes from settings.
- No scheduled tasks (the original UI had them, tied to its old engine).

See [SHADCN-LICENSE.md](SHADCN-LICENSE.md) for the upstream component license.

## Releases and updates

Personal and Enterprise check the same public GitHub releases repository. Personal reads
`latest.json`; Enterprise reads `latest-enterprise.json`. Each manifest points to that edition's
signed installer. Enterprise retains its separate application identity and compiled company
settings; it never installs the Personal artifact.

Run `scripts/release.ps1 -NoPublish` to build and stage both editions, or omit `-NoPublish` to
publish both installers and manifests in one release. The script requires the signing key and
`scripts/enterprise.env` (or `-EnterpriseEnvFile`). It builds Personal with company overrides
cleared, then Enterprise with its company settings, and restores the caller's environment.
Both manifests must be included in every latest release. Continue using the same company
gateway settings for Enterprise releases intended for those installations.

Existing Enterprise versions that skip update checks need a one-time manual installation of
a build containing this updater change; subsequent releases can be installed from the app.
Public Enterprise installers contain their compiled gateway/SSO configuration. User tokens
are obtained at sign-in and are not part of release artifacts.
