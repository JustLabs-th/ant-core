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
browser. The existing frontend command names and response shapes are preserved. The CLI signs in with
`ant --login` (or uses `ANT_GATEWAY_KEY` for scripts). Company permission settings are applied by the desktop
engine; other frontends must also apply them when constructing an agent.

The company settings (`ANT_COMPANY_*`) are compiled into the app and the CLI by
`ant_core::company_defaults!()`, with runtime environment overrides. Cargo tracks changes to them.

## Not yet

- Project hooks and project MCP servers are not loaded (the CLI asks before trusting them; the app
  has no prompt for that yet). User-level ones work.
- "Always allow" is not offered on approval cards; each call is approved once.
- The effort picker has no effect; the model comes from settings.
- No scheduled tasks (the original UI had them, tied to its old engine).

See [SHADCN-LICENSE.md](SHADCN-LICENSE.md) for the upstream component license.

## Releases and updates

ant-queen is the only model backend. The app is published as Ant Code Enterprise (that name and its
identifier stay, so installed copies keep updating). It reads
`latest-enterprise.json` from the public GitHub releases repository, which points at the signed
installer. The old Personal edition (your own API key) is gone; its installs read `latest.json`,
which is no longer published, so they stay on their last version.

Run `scripts/release.ps1 -NoPublish` to build and stage the installer, or omit `-NoPublish` to
publish it and its manifest in one release. The script requires the signing key and
`scripts/company.env` (or `-EnvFile`), and restores the caller's environment.
Continue using the same company gateway settings for releases intended for existing installations.

Existing versions that skip update checks need a one-time manual installation of
a build containing this updater change; subsequent releases can be installed from the app.
Public installers contain their compiled gateway/SSO configuration. User tokens
are obtained at sign-in and are not part of release artifacts.


## Codex engine

Ant Drones runs the bundled Codex with the desktop company sign-in by default.
Start it with `ANT_CODEX_COMPANY_SSO=0` to use the built-in Ant engine instead.
Use the usual SSO button. Ant Drones stores these
sessions in `codex-company` under its Ant home and obtains a fresh Queen access
token for requests without putting SSO credentials in Codex's environment.
The company's settings from Queen become Codex's sandbox and approval policy at
launch (`codex_policy.rs`): commands stay in the sandbox and ask nobody unless the
company lets them leave it, the most permissive mode it allows sets the approvals,
commands get no network, and its instructions come first. A setting Codex cannot
enforce (tool limits, deny rules, the AppContainer sandbox) refuses the session
with a message pointing to the Ant engine.

For a separately configured provider, start Ant Drones with `ANT_CODEX_HOME` set to an absolute, dedicated Codex directory
containing `config.toml`. The Windows installer bundles Codex 0.173.0 with its
runtime helpers and license notices. The desktop prefers that package and uses
`PATH` in development when the bundle is absent. Set `ANT_CODEX_BIN` to override
either choice. The desktop launches `codex app-server --stdio` and uses the sessions in
that directory. `ANT_CODEX_COMPANY_SSO=1` keeps the company sign-in even when
`ANT_CODEX_HOME` is set, and `ANT_CODEX_COMPANY_SSO=0` chooses the Ant engine.

Configure the Codex home with a Queen Responses provider and the model catalog.
For SRT-Think, the catalog entry needs `apply_patch_tool_type = "freeform"`;
Queen must support `additional_tools` when the entry uses Responses Lite. Supply
the provider credential through its configured `env_key` and exclude that variable
from the environment of shell tools. Codex uses the approval and sandbox policy
configured for that engine. The separate-provider mode uses only the credential configured in its Codex home.

The Changes panel summarizes native patch events in Codex sessions. Rewind and
Ant's chat permission modes are unavailable for those sessions.
