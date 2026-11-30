# ant-core

The engine of Ant Code: the agent loop, the tools it calls, and the client that talks to
[ant-queen](https://github.com/JustLabs-th/ant-queen). It knows nothing about any screen. The
desktop app and the `ant` command are two front-ends over it; yours can be a third.

ant-queen is the only model backend. It speaks the OpenAI chat-completions protocol, and every
request goes through it with a gateway key or a signed-in person's token. There is no direct
connection to OpenAI, Anthropic or a local model.

## The shape of it

A front-end builds an [`Agent`], gives it a prompt and draws what comes back:

```rust
let mut agent = Agent::new(client, ToolRegistry::with_defaults(), permissions, ToolContext::new(&cwd), AgentConfig::new(model, &cwd));
let (events, mut rx) = tokio::sync::mpsc::unbounded_channel();
agent.run_turn("fix the failing test", &events, &CancellationToken::new()).await?;
```

- **`ModelClient`**: sends one request and streams the answer. [`OpenAiClient`] is the real one
  (`OpenAiClient::new(key, "https://queen.example/v1")`); `llm::mock::ScriptedClient` replays
  recorded answers for tests.
- **`ToolRegistry`**: the tools the model may call. `with_defaults()` has `read_file`,
  `write_file`, `edit_file`, `multi_edit`, `glob`, `grep`, `shell` (with `shell_output` and
  `shell_kill`), `todo_write`, `web_fetch`, `notebook_edit` and, with the `office` feature,
  `xlsx_edit` and `docx_edit`. Others (`AskUser`, `Task`, skills, MCP tools) are added by the
  front-end when it wants them. Your own tool is a `Tool` impl: see `examples/custom_tool.rs`.
- **`PermissionHandler`**: asked before a call that is not already allowed by the rules. A front-end
  shows a prompt; a script refuses (`PermissionDecision::Unavailable`). `AllowAll` is for tests.
- **`AgentEvent`**: everything the agent does, as it happens (text, tool calls, usage, context
  pruning). The front-end renders these; the core never prints.

## Examples

```text
cargo run -p ant-core --example custom_tool      # offline: a tool of your own, a scripted model
cargo run -p ant-core --example headless -- "what does this crate do?"   # needs a gateway key
```

`headless` reads `ANT_GATEWAY_URL` (ant-queen, up to `/v1`), `ANT_GATEWAY_KEY` and `ANT_MODEL`.

## Signing in

For a person rather than a script, `company` runs the sign-in (a code shown in the terminal or app,
the browser does the rest) and gives a client that carries the person's token and refreshes it.

- Tell it where ant-queen is: `company::set_defaults(company_defaults!())` at start-up. The macro
  must be written in *your* crate, because it reads `ANT_COMPANY_GATEWAY` (and the optional
  `ANT_COMPANY_*` overrides) when your crate is built. The same variables win at run time.
- Tell it where the refresh token lives: `use_token_store(...)`. The app and the CLI use
  `OsTokenStore` (the system credential store, behind the `os-keychain` feature). Without a store
  the token is kept in memory for the life of the process.
- `company::start_sign_in()` then `company::finish_sign_in(home)`; afterwards
  `company::client(&config, home)` is a `ModelClient`.

The sign-in state is process-wide, so one process serves one signed-in person.

## Features

| feature | default | what it adds |
|---|---|---|
| `office` | on | `docx_edit`, `xlsx_edit`, and `read_file` turning Word, Excel and PowerPoint files into text (pulls in `zip`, `quick-xml`, `calamine`) |
| `os-keychain` | off | `OsTokenStore`, the refresh token in Windows Credential Manager, the macOS Keychain or the Secret Service (pulls in `keyring`) |

`cargo build -p ant-core --no-default-features` is the smallest engine: no Office tools, no OS
dependencies.

## Where it keeps things

Nothing is found by guessing a home folder: every module that stores something takes the folder as
an argument (`~/.ant` in the app and CLI). That is settings (`settings.json`), sessions, granted
permissions, lessons, skills and the signed-in person's profile. A project's own `.ant` folder
adds project settings, skills and lessons; it can only tighten permissions, never loosen them.

## Tests

`cargo test -p ant-core` runs offline. The `live*` tests call a real model through ant-queen, are
ignored by default, and need `ANT_GATEWAY_URL`, `ANT_GATEWAY_KEY` and `ANT_MODEL`.
