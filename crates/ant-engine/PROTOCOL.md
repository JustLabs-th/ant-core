# The ant-engine protocol

What ant-drones (the GUI) and ant-worker (the engine on an edge machine) say to each other, as the
engine implements it today. It is a small JSON-RPC style vocabulary: the host sends **requests** and
gets one answer each, the engine sends **notifications** as things happen, and sometimes asks a
**question** that the person has to answer. The vocabulary comes from the page the app was first built
around (hence the names `thread`, `turn`, `item`); it is not Codex's protocol and not a standard.

The engine knows nothing about how these travel. In the app they are Tauri commands and window events;
in ant-worker they will be messages on a connection to ant-queen. A host gives the engine a `home`
folder, a [`Backend`](src/backend.rs) (who it works for) and, per connection, an
[`EventSink`](src/lib.rs) (where notifications go). `src/protocol_tests.rs` exercises everything below.

- Names are `noun/verb` or `noun/noun/verb`. Parameters and results are JSON objects in camelCase,
  except where a row says otherwise. Unknown parameters are ignored.
- Times are Unix seconds (floating point for `startedAt`, `completedAt`, `updatedAt`).
- There is no version number in the protocol yet, and no capability negotiation. See "Not settled".

## Lifecycle

```
connect(sink)  ─►  requests ◄─► notifications  ─►  disconnect()
```

- `Engine::connect(sink)` opens the one connection an engine has and returns
  `{connectionId, binary, cwd, server: {userAgent}}`. Connecting again returns the same connection.
- `Engine::disconnect()` cancels running turns and counts every open question as "no".
- A turn's work happens after `turn/start` has answered: its output arrives only as notifications.

## Requests

`Engine::request(method, params)` returns the result, or an error string meant for a person.

### Needing a connection

| Method | Parameters | Result |
|---|---|---|
| `account/read` | none | `{account: {type}}` |
| `model/list` | none | `{data: [{id, model, displayName, provider, isDefault, defaultReasoningEffort, supportedReasoningEfforts}], nextCursor}` |
| `thread/list` | `cwd?` | `{data: [{id, name, preview, cwd, updatedAt}], nextCursor}`; chats with no messages, and archived ones, are left out |
| `thread/start` | `cwd`, `developerInstructions?` | `{thread}` |
| `thread/resume` | `threadId` | `{thread}` with its history as `turns` |
| `thread/read` | `threadId` | Same request handling and response as `thread/resume` |
| `thread/changes` | `threadId` | `{added, removed, files, names, created}`: what the chat changed in its folder since its first request |
| `thread/compact/start` | `threadId` | `{}`; progress as notifications |
| `thread/rewind` | `threadId`, `turnsBack` | `{thread, restored, deleted, failed: [{path, reason}], conversationRestored}` |
| `thread/name/set` | `threadId`, `name` | `{}` |
| `thread/archive` | `threadId` | `{}`; the chat is closed and no longer listed |
| `turn/start` | `threadId`, `input`, `model?`, `mode?` | `{turn: {id, status, items}}`; the turn itself runs on |
| `turn/interrupt` | `threadId` | `{}`; the turn ends as `interrupted` |
| `command/list` | `cwd` | `{data: [{name, description, kind}]}` where `kind` is `command` or `skill` |
| `project/trust/read` | `cwd` | `{hooks, hooksTrusted, mcp, mcpTrusted}` |
| `project/trust/set` | `cwd`, `hooks?`, `mcp?` | the same as `project/trust/read`, after approving what is asked |
| `mcpServerStatus/list` | none | `{data: [{name, runtimeStatus, authStatus, tools, toolsError?}], nextCursor}` |
| `config/mcpServer/reload` | none | `{}`; the MCP servers connect again |
| `schedule/runNow` | `id` | the task list; the task is handed over as `schedule/fired` |
| `app/list` | none | `{data: [], nextCursor}` (kept for the page) |

`input` is a list of `{type: "text", text}` and `{type: "image", url}` (a `data:<media>;base64,…`
URL; nothing else is accepted). `mode` is `default`, `accept-edits`, `plan` or `auto`, and the backend
may lower it to the most it allows. A `thread` is `{id, name, preview, cwd, updatedAt, turns, mode}`.

### Needing only the home folder

These work without a connection, so Settings can repair a settings file that stops one from opening.

| Method | Parameters | Result |
|---|---|---|
| `skill/save` | `scope` (`project`/`global`), `projectPath?`, `name`, `content`, `overwrite?` | `{name, dir, path}` |
| `skill/read` | `project`, `name` | `{name, path, content, editable}` |
| `skill/write` | `project`, `name`, `content` | `{}` |
| `skill/suggestions` | `project` | the skills worth making from repeated work in the project's sessions |
| `lessons/list` | `project?` | `{machine: {path, items}, project: {path, items} or null}` |
| `lessons/remove` | `path`, `lesson` | `{}` |
| `lessons/update` | `path`, `old`, `new` | `{}` |
| `settings/read` | none | `{defaultModel, contextWindow, mediaImages, mediaPdf, thinkingBudget, maxSteps, maxTokens, path}` |
| `settings/write` | the same fields without `path` | `{}` |
| `rules/read` | none | `{allow, deny, mode, rememberApprovals, preTool, postTool}` |
| `rules/write` | the same | `{}`; refused, with the reason, if ant could not load the result |
| `grants/list` | none | `[{workspace, grants: [{grant, label}]}]` |
| `grants/revoke` | `workspace`, `grant` | `{}` |
| `grants/clear` | none | `{}` |
| `schedule/list` | none | `[task]` |
| `schedule/save` | `task` | `[task]`, all of them |
| `schedule/remove` | `id` | `[task]`, what is left |

A `task` is `{id, title, description, prompt, cwd, cron?, fireAt?, mode, enabled, lastRun, nextRun,
skillPath}`; an empty `id` adds a new one. `cron` is five fields in local time; `fireAt` is one
RFC 3339 moment; with neither the task runs by hand only.

### Errors

Errors are plain sentences for a person. A few are part of the contract because hosts act on them:

| Text | Meaning |
|---|---|
| `ant is not connected` | A request that needs a connection came without one |
| `ant does not support `<method>` yet` | Unknown method |
| `open the chat first` | The thread is not open in this connection (resume it) |
| `this chat is already working` | `turn/start` while a turn runs |
| `Unknown chat folder` | `thread/changes` for a thread that is not open |
| `This request has expired` | An answer to a question that is already answered or closed |

Whatever the backend refuses with (not signed in, no model on offer) reaches the person unchanged.

## Notifications

`EventSink::event(connection, method, params)`. Chat notifications carry `threadId` and, inside a turn,
`turnId`.

| Method | Parameters | When |
|---|---|---|
| `turn/started` | `{threadId, turn: {id, status: "inProgress", items, startedAt}}` | A turn (or a compaction) begins |
| `item/started` | `{threadId, turnId, item}` | An item begins: the user's message, a tool call, a compaction |
| `item/agentMessage/delta` | `{threadId, turnId, itemId, delta}` | A piece of the answer |
| `item/reasoning/summaryTextDelta` | `{threadId, turnId, itemId, summaryIndex, delta}` | A piece of the model's reasoning |
| `item/commandExecution/outputDelta` | `{threadId, turnId, itemId, delta}` | Output of a running command |
| `item/completed` | `{threadId, turnId, item}` | An item ends, with its final `status` |
| `turn/plan/updated` | `{threadId, turnId, plan: [{step, status}]}` | The todo list changed |
| `thread/tokenUsage/updated` | `{threadId, turnId, tokenUsage: {total, last, modelContextWindow}}` | After each model request |
| `turn/completed` | `{threadId, turn: {id, status, items, error, startedAt, completedAt, durationMs}}` | The turn ended |
| `serverRequest/resolved` | `{threadId, turnId, requestId}` | A question was answered |
| `schedule/fired` | `{id, name, cwd, prompt, mode}` | A scheduled task is due; start a session with this prompt |

**Ordering.** `turn/started` comes first and `turn/completed` last, and everything for a turn falls
between them. The user's own message is shown back as an `item/started` and `item/completed` of type
`userMessage`.

**The answer is only deltas.** There is no completed `agentMessage` item while a turn runs: join the
deltas that share an `itemId`. A new item id starts after each tool call. (History read back with
`thread/resume` does contain complete `agentMessage` items.)

**Turn status** is `completed`, `interrupted` or `failed` (with `error: {message}`).

**Items** have an `id`, a `type` and a `status` (`inProgress`, `completed`, `failed`, `declined`,
`interrupted`):

| `type` | Fields |
|---|---|
| `userMessage` | `content`: the input as sent |
| `agentMessage` | `text` (in history only) |
| `reasoning` | `summary` (in history only) |
| `commandExecution` | `command`, `aggregatedOutput`, `exitCode` |
| `fileChange` | `changes: [{path, diff}]` |
| `mcpToolCall` | `server`, `tool` |
| `webSearch` | `action: {type: "openPage", url}` or `{type: "search", query}` |
| `dynamicToolCall` | `tool`: a label such as `read_file src/main.rs` |
| `contextCompaction` | none |

A failed or declined item also has `error: {message}`.

## Questions

`EventSink::approval(connection, message)` carries a JSON-RPC request that waits for a person:
`{id, method, params}`. The host shows it and answers with `Engine::respond(id, decision, answer?)`.
`Engine::pending()` lists the ones still open, for a window that reloaded.

| Method | Parameters | Meaning |
|---|---|---|
| `item/commandExecution/requestApproval` | `{threadId, turnId, itemId, command, reason, remember}` | May this command, fetch or tool call run? |
| `item/fileChange/requestApproval` | the same | May this file be written? |
| `item/tool/requestUserInput` | `{threadId, turnId, question, options, multiSelect}` | The agent asks the person something |

`decision` is `accept`, `acceptForSession` ("always allow"; `remember` says what that would cover, and is
absent when the call has to be asked every time) or `decline`. For a question, `answer` is the text, and
`decline` skips it. A question that is still open when the connection closes counts as "no".
Afterwards `serverRequest/resolved` is sent.

## The Rust surface

```rust
let engine = Engine::new(home, backend);          // backend: Arc<dyn Backend>
let info   = engine.connect(sink).await?;         // sink: Arc<dyn EventSink>
let out    = engine.request("thread/start", json!({"cwd": cwd})).await?;
engine.respond(id, "accept", None).await?;
engine.disconnect().await;
```

[`Backend`](src/backend.rs) is what the engine needs from whoever it works for: `assignment(home)`
(the client, model, the company's rules and a line about the person, or a sentence for why not),
`models()`, `allowed_mode()`, `account()`, and the connectors it can add.

## Not settled

- **No protocol version.** A worker and a drones of different builds cannot tell. A version in `connect`'s
  answer, and a minimum the other side accepts, will be needed before they ship separately.
- **One connection per engine.** A worker driven from two windows has to pick between one controller, or a
  controller and watchers.
- **`connectionId` is local.** It means nothing across ant-queen; a relay will have to add its own session id.
- **Delta-only answers** make a reconnecting window miss text. Resuming a thread returns the complete
  history, but not the half-written turn in flight.
- **`provider` in `model/list`** is always `ant-queen` and `defaultReasoningEffort` is a fixed `medium`.
  They are there for the page, not because the engine uses them.
- **Permissions of the person** (what a worker role allows) are not in the protocol yet; see
  ant-queen's `docs/worker-roles.md`.
