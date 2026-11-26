//! Interactive loop: read a prompt, drive the agent, render events.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use ant_core::{
    Agent, AgentConfig, AgentError, AnthropicClient, ApiProvider, client_from_settings, CancellationToken, ContextLimits,
    CustomDefinitions, HookSettings, Hooks, McpManager, load_custom, McpServerConfig, PermissionMode, expand_mentions, MediaSettings, MediaSupport, SkillLibrary, SkillSet, WebSearch, load_settings_files, skill_prompt,
    PROJECT_FILE, PermissionDecision, PermissionHandler, PermissionRequest, Question, SessionStore,
    ToolContext, ToolRegistry, TurnOutcome, error_chain, load_context_files,
};
use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, BufReader, Lines, Stdin};
use tokio::sync::{mpsc, oneshot};

use crate::Args;
use crate::ui::{self, Renderer};

const DEFAULT_MODEL: &str = "claude-sonnet-5-5";

type StdinLines = Lines<BufReader<Stdin>>;

const HELP: &str = "\
/clear          start a new conversation (and a new session file)
/sessions       list saved sessions
/resume <id>    switch to a saved session
/context        show how full the context window is
/compact        summarize the older conversation to free context
/mode [name]    show or set the permission mode: default, accept-edits, plan, auto
/model [name]   show or switch the model (the conversation is kept)
/thinking [n]   show or set reasoning tokens per request (off to disable)
/cost           tokens used in this conversation, and the cost if pricing is set
@path           in a message, attaches that file (text, image or PDF)
/rewind [n]     list turns that can be undone, or undo turn n and later
/mcp            list MCP servers and their tools
/commands       list your custom commands and subagents
/skills         list installed skills (/skills reload re-reads them)
/<name> [text]  run a custom command or a skill
/exit           quit
Ctrl+C          stop the current turn";

pub async fn run(args: Args, log_dir: Option<&Path>) -> Result<()> {
    let cwd = match &args.cwd {
        Some(p) => std::path::absolute(p)
            .with_context(|| format!("invalid --cwd path {}", p.display()))?,
        None => std::env::current_dir().context("could not read the current directory")?,
    };
    if !cwd.is_dir() {
        bail!("working directory {} does not exist or is not a folder", cwd.display());
    }
    let home = crate::paths::ant_home()?;
    let store = SessionStore::new(home.join("sessions"));
    // Undo data of sessions untouched for a month is not worth keeping.
    let pruned = ant_core::prune_checkpoint_dirs(&checkpoints_root(&store), std::time::Duration::from_secs(30 * 86_400));
    if pruned > 0 {
        tracing::info!(pruned, "removed old checkpoint folders");
    }

    // Settings first: they hold deny rules and may hold the API key.
    let json = match args.output.as_str() {
        "text" => false,
        "json" => true,
        other => bail!("unknown --output `{other}`; use text or json"),
    };
    let settings = load_settings_files(
        Some(&home.join("settings.json")),
        &[&cwd.join(".ant").join("settings.json"), &cwd.join(".ant").join("settings.local.json")],
    )
    .context("fix or remove the settings file; it may contain deny rules, so it is not skipped")?;
    for ignored in &settings.ignored_project_settings {
        eprintln!("note: ignoring a project setting that would loosen permissions (put it in your own settings.json if you want it): {ignored}");
    }
    // Registered providers (set up in the app) win over the `api` section.
    let mut provider_model = None;
    let (client, creds) = if settings.active_provider().is_some() {
        let chosen = ant_core::default_client(&settings)?;
        provider_model = chosen.model;
        (chosen.client, chosen.credentials)
    } else if settings.prompt_cache == Some(false) && settings.api.provider == ApiProvider::Anthropic {
        let (c, creds) = AnthropicClient::from_settings(&settings.api)?;
        (Arc::new(c.with_prompt_cache(false)) as Arc<dyn ant_core::ModelClient>, creds)
    } else {
        client_from_settings(&settings.api)?
    };
    tracing::info!(source = ?creds.source, base_url = creds.base_url.as_deref(), "API credentials resolved");
    if creds.ignored_env_base_url {
        eprintln!(
            "note: ignoring ANTHROPIC_BASE_URL from your shell; the API key comes from settings.json, \
             so its `api.base_url` (or the default) is used"
        );
    }
    let model = args
        .model
        .clone()
        .or(provider_model)
        .or_else(|| settings.model.clone())
        .unwrap_or_else(|| DEFAULT_MODEL.to_owned());
    let context_window = args
        .context_window
        .or(settings.context_window)
        .unwrap_or(ContextLimits::default().window);

    // Permission prompts travel to this task, which owns stdin. Even with
    // --yes some calls (secrets, destructive commands) still ask.
    let (prompt_tx, mut prompt_rx) = mpsc::channel::<PermissionPrompt>(1);
    let permissions: Arc<dyn PermissionHandler> = Arc::new(CliPermissions { tx: prompt_tx, headless: json });

    let (images, pdf) = settings.media.map_or((true, true), MediaSettings::flags);
    let media = MediaSupport { images, pdf };
    let remember_approvals = settings.remembers_approvals();
    let rules = settings.permissions;
    let rule_counts = (rules.allow.len(), rules.deny.len());

    let context_files = load_context_files(&cwd, Some(&home.join(PROJECT_FILE)));
    let skills = Arc::new(SkillLibrary::load(
        Some(home.join("skills")),
        Some(cwd.join(".ant").join("skills")),
    ));
    for problem in &skills.snapshot().problems {
        eprintln!("warning: {problem}");
    }
    let custom = load_custom(Some(&home), Some(&cwd.join(".ant")));
    for problem in &custom.problems {
        eprintln!("warning: {problem}");
    }
    let mut config = AgentConfig::new(model.clone(), &cwd).with_project_context(&context_files);
    config.max_steps = match args.max_steps.or(settings.max_steps) {
        Some(0) => usize::MAX,
        Some(n) => n,
        None => ant_core::agent::DEFAULT_MAX_STEPS,
    };
    if let Some(tokens) = args.max_tokens.or(settings.max_tokens) {
        config.max_tokens = tokens;
    }
    config.thinking_budget = args.thinking.or(settings.thinking_budget);
    let mode = match &args.mode {
        Some(name) => PermissionMode::parse(name)
            .with_context(|| format!("unknown --mode `{name}`; use default, accept-edits, plan or auto"))?,
        None => settings.mode.unwrap_or_default(),
    };
    let pricing = settings.pricing;
    config.context = ContextLimits {
        window: context_window,
        ..ContextLimits::default()
    };
    tracing::info!(
        model = %config.model,
        cwd = %cwd.display(),
        auto_approve = args.yes,
        instruction_files = context_files.len(),
        "session started"
    );

    let mut agent = Agent::new(
        client,
        ToolRegistry::with_defaults(),
        permissions,
        ToolContext::new(&cwd).with_media(media),
        config,
    );
    let mut stdin = BufReader::new(tokio::io::stdin()).lines();
    let mut hook_settings = settings.hooks.clone();
    if !settings.project_hooks.is_empty()
        && approve_project_hooks(&home, &cwd, &settings.project_hooks, &mut stdin, !json).await
    {
        hook_settings.extend(settings.project_hooks.clone());
    }
    let hook_count = hook_settings.pre_tool.len() + hook_settings.post_tool.len();

    let mut mcp_configs = settings.mcp_servers.clone();
    if !settings.project_mcp_servers.is_empty()
        && approve_project_mcp(&home, &cwd, &settings.project_mcp_servers, &mut stdin, !json).await
    {
        // A project server replaces a user server with the same name.
        mcp_configs.extend(settings.project_mcp_servers.clone());
    }
    let mcp = if mcp_configs.is_empty() {
        McpManager::default()
    } else {
        McpManager::connect(&mcp_configs, &cwd).await
    };
    for (name, reason) in &mcp.failures {
        eprintln!("warning: MCP server `{name}` is not available: {reason}");
    }
    for tool in mcp.tools() {
        agent.register_tool(tool);
    }

    agent.set_permission_rules(rules);
    agent.set_auto_approve(args.yes);
    agent.set_mode(mode);
    if remember_approvals {
        agent.set_grant_store(Some(ant_core::GrantStore::in_home(&home)));
    }
    agent.set_hooks(Hooks::new(&hook_settings));
    agent.set_skills(skills.clone());
    agent.set_lessons(ant_core::lessons::Lessons::new(Some(&home), Some(&cwd)));
    agent.set_scratch_root(home.join("scratch"));
    ant_core::scratch::clean_old(&home.join("scratch"));
    agent.set_agent_definitions(custom.agents.clone());
    // After rules, --yes and hooks: subagents copy them.
    agent.enable_subagents();
    match &settings.web_search {
        Some(ws) if ws.provider == "brave" => agent.register_tool(WebSearch::brave(&ws.api_key)),
        Some(ws) => eprintln!(
            "warning: web_search provider `{}` is not supported (only `brave`); web search is off",
            ws.provider
        ),
        None => {}
    }

    let resume_id = match (&args.resume, args.continue_last) {
        (Some(id), _) => Some(id.clone()),
        (None, true) => match store.latest_for(&cwd)? {
            Some(s) => Some(s.id),
            None => {
                println!("no earlier session in this folder; starting a new one");
                None
            }
        },
        (None, false) => None,
    };
    match resume_id {
        Some(id) => resume(&mut agent, &store, &id)?,
        None => start_session(&mut agent, &store, &cwd, &model),
    }

    if let Some(prompt) = &args.prompt {
        let prompt = match expand_slash(&skills.snapshot(), &custom, prompt.trim()) {
            Some(expanded) => expanded?,
            None => prompt.clone(),
        };
        if json {
            return crate::headless::run(&mut agent, &prompt, pricing.as_ref()).await;
        }
        if let Some(outcome) = drive_turn(&mut agent, &prompt, &mut prompt_rx, &mut stdin).await? {
            ui::print_outcome(&outcome, pricing.as_ref());
        }
        return Ok(());
    }

    println!("Ant Code · {model} · {}", cwd.display());
    for f in &context_files {
        let source = if f.from_user { "" } else { " (from the project: given to the model as untrusted notes)" };
        println!("instructions: {}{source}", f.path.display());
    }
    if let Some(id) = agent.session_id() {
        println!("session: {id}");
    }
    println!("skills: {} (see /skills)", skills.snapshot().skills.len());
    if !custom.commands.is_empty() || !custom.agents.is_empty() {
        println!(
            "custom: {} command{}, {} subagent{} (see /commands)",
            custom.commands.len(),
            if custom.commands.len() == 1 { "" } else { "s" },
            custom.agents.len(),
            if custom.agents.len() == 1 { "" } else { "s" }
        );
    }
    if agent.mode() != PermissionMode::Default {
        println!("mode: {}", agent.mode().as_str());
    }
    for server in &mcp.servers {
        println!("mcp: {} ({} tools)", server.name, server.tools.len());
    }
    if hook_count > 0 {
        println!("hooks: {hook_count}");
    }
    if rule_counts != (0, 0) {
        println!("permission rules: {} allow, {} deny", rule_counts.0, rule_counts.1);
    }
    if args.yes {
        println!(
            "warning: --yes is on; most tool calls run without asking (secrets, outside writes and destructive commands still ask)"
        );
    }
    println!("Type /help for commands, /exit to quit.\n");

    loop {
        match agent.mode() {
            PermissionMode::Default => print!("> "),
            other => print!("[{}] > ", other.as_str()),
        }
        std::io::stdout().flush().context("could not write to the terminal")?;
        let Some(line) = stdin.next_line().await.context("could not read from stdin")? else {
            break; // EOF (Ctrl+D / Ctrl+Z)
        };
        // Piped input from PowerShell can start with a UTF-8 BOM.
        let input = line.trim_start_matches('\u{feff}').trim();
        let (command, arg) = input.split_once(' ').map_or((input, ""), |(c, a)| (c, a.trim()));
        match command {
            "" => continue,
            "/exit" | "/quit" => break,
            "/help" => println!("{HELP}"),
            "/clear" => {
                agent.clear();
                start_session(&mut agent, &store, &cwd, &model);
                println!("conversation cleared");
            }
            "/context" => ui::print_context(agent.context_usage()),
            "/mode" if arg.is_empty() => println!(
                "mode: {} (choices: default, accept-edits, plan, auto)",
                agent.mode().as_str()
            ),
            "/mode" => match PermissionMode::parse(arg) {
                Some(m) => {
                    agent.set_mode(m);
                    println!("{}", match m {
                        PermissionMode::Default => "mode: default — asks before changing files or running commands",
                        PermissionMode::AcceptEdits => "mode: accept-edits — file edits in the workspace don't ask; commands still do",
                        PermissionMode::Plan => "mode: plan — read-only; the agent investigates and proposes a plan. /mode default to let it start",
                        PermissionMode::Auto => "mode: auto — edits and commands go ahead; secrets, outside writes, destructive commands and new web hosts still ask",
                    });
                }
                None => println!("unknown mode `{arg}`; use default, accept-edits, plan or auto"),
            },
            "/model" if arg.is_empty() => println!("model: {}", agent.model()),
            "/model" => {
                agent.set_model(arg);
                println!("model: {} (from the next message on)", agent.model());
            }
            "/thinking" if arg.is_empty() => match agent.thinking_budget() {
                Some(n) => println!("thinking: up to {n} tokens per request"),
                None => println!("thinking: provider default (set with /thinking <tokens>)"),
            },
            "/thinking" => match arg {
                "off" | "none" | "0" => {
                    agent.set_thinking_budget(None);
                    println!("thinking: provider default");
                }
                n => match n.parse::<u32>() {
                    Ok(n) if n >= 1024 => {
                        agent.set_thinking_budget(Some(n));
                        println!("thinking: up to {n} tokens per request");
                    }
                    _ => println!("usage: /thinking <tokens, at least 1024>  or  /thinking off"),
                },
            },
            "/cost" => ui::print_cost(&agent.total_usage(), pricing.as_ref()),
            "/compact" => {
                let (tx, _rx) = mpsc::unbounded_channel();
                println!("summarizing the conversation…");
                match agent.compact(&tx).await {
                    Ok(Some(c)) => println!(
                        "compacted {} messages: ~{} → ~{} tokens",
                        c.messages, c.tokens_before, c.tokens_after
                    ),
                    Ok(None) => println!("nothing to compact yet"),
                    Err(err) => ui::print_error(&err.into(), log_dir),
                }
            }
            "/rewind" if arg.is_empty() => ui::print_checkpoints(&agent.list_checkpoints()),
            "/rewind" => match arg.parse::<usize>() {
                Ok(n) => {
                    let (tx, _rx) = mpsc::unbounded_channel();
                    match agent.rewind(n, &tx) {
                        Some(report) => ui::print_rewind(&report),
                        None => println!("no turn {n}; /rewind lists the turns that can be undone"),
                    }
                }
                Err(_) => println!("usage: /rewind <number>  (/rewind alone lists the turns)"),
            },
            "/sessions" => match store.list() {
                Ok(list) => ui::print_sessions(&list, agent.session_id()),
                Err(err) => ui::print_error(&err.into(), log_dir),
            },
            "/resume" if arg.is_empty() => println!("usage: /resume <id>  (ids are listed by /sessions)"),
            "/resume" => {
                if let Err(err) = resume(&mut agent, &store, arg) {
                    ui::print_error(&err, log_dir);
                }
            }
            "/skills" if arg == "reload" => {
                let set = skills.reload();
                println!("reloaded: {} skill(s)", set.skills.len());
                ui::print_skills(&set);
            }
            "/skills" => ui::print_skills(&skills.snapshot()),
            "/mcp" => ui::print_mcp(&mcp),
            "/commands" => ui::print_custom(&custom),
            c if c.starts_with('/') && expand_slash(&skills.snapshot(), &custom, input).is_none() => {
                println!("unknown command {c}; type /help or /skills");
            }
            _ => {
                let text = match expand_slash(&skills.snapshot(), &custom, input) {
                    Some(Ok(expanded)) => expanded,
                    Some(Err(err)) => {
                        ui::print_error(&err, log_dir);
                        continue;
                    }
                    None => input.to_owned(),
                };
                match drive_turn(&mut agent, &text, &mut prompt_rx, &mut stdin).await {
                    Ok(Some(outcome)) => ui::print_outcome(&outcome, pricing.as_ref()),
                    Ok(None) => println!("(interrupted; the unfinished step was discarded)"),
                    Err(err) => {
                        tracing::error!(error = %error_chain(&err), "turn failed");
                        ui::print_error(&err.into(), log_dir);
                    }
                }
                println!();
            }
        }
    }
    Ok(())
}

/// Asks a yes/no question. No answer (EOF) means no.
async fn confirm(question: &str, stdin: &mut StdinLines) -> bool {
    loop {
        print!("{question} [y]es / [n]o: ");
        let _ = std::io::stdout().flush();
        let answer = match stdin.next_line().await {
            Ok(Some(line)) => line.trim_start_matches('\u{feff}').trim().to_ascii_lowercase(),
            Ok(None) | Err(_) => {
                println!("\nno answer; taken as no");
                return false;
            }
        };
        match answer.as_str() {
            "y" | "yes" => return true,
            "n" | "no" => return false,
            _ => println!("please answer y or n"),
        }
    }
}

/// Shows a project's hooks and asks whether to run them. The answer is
/// remembered until the hooks change.
async fn approve_project_hooks(
    home: &Path,
    cwd: &Path,
    hooks: &HookSettings,
    stdin: &mut StdinLines,
    interactive: bool,
) -> bool {
    use ant_core::trust::Kind;
    if ant_core::trust::is_trusted(home, Kind::Hooks, cwd, hooks) {
        return true;
    }
    if !interactive {
        eprintln!("note: this project's hooks are off: they were never approved (run ant once interactively to approve them)");
        return false;
    }
    println!("This project's .ant/settings.json defines hooks: commands that run on your computer");
    println!("before or after the agent's tool calls. Only allow them if you trust this project.");
    for (label, list) in [("before", &hooks.pre_tool), ("after", &hooks.post_tool)] {
        for h in list {
            println!("  {label} {}: {}", h.matcher.as_deref().unwrap_or("every tool"), h.command);
        }
    }
    if !confirm("run these hooks?", stdin).await {
        println!("project hooks are off for this run");
        return false;
    }
    if let Err(err) = ant_core::trust::remember(home, Kind::Hooks, cwd, hooks) {
        eprintln!("warning: could not remember this choice: {err}");
    }
    true
}

/// Shows a project's MCP servers and asks whether to start them. The
/// answer is remembered until the list changes.
async fn approve_project_mcp(
    home: &Path,
    cwd: &Path,
    servers: &BTreeMap<String, McpServerConfig>,
    stdin: &mut StdinLines,
    interactive: bool,
) -> bool {
    use ant_core::trust::Kind;
    if ant_core::trust::is_trusted(home, Kind::McpServers, cwd, servers) {
        return true;
    }
    if !interactive {
        eprintln!("note: this project's MCP servers are off: they were never approved (run ant once interactively to approve them)");
        return false;
    }
    println!("This project's .ant/settings.json defines MCP servers: programs or services that give");
    println!("the agent extra tools. Only allow them if you trust this project.");
    for (name, config) in servers {
        println!("  {name}: {}", config.describe());
    }
    if !confirm("use these MCP servers?", stdin).await {
        println!("project MCP servers are off for this run");
        return false;
    }
    if let Err(err) = ant_core::trust::remember(home, Kind::McpServers, cwd, servers) {
        eprintln!("warning: could not remember this choice: {err}");
    }
    true
}

/// `/name args` for a custom command or an installed skill becomes the
/// prompt to send. A custom command wins over a skill of the same name.
/// `None` when the input is neither.
fn expand_slash(skills: &SkillSet, custom: &CustomDefinitions, input: &str) -> Option<Result<String>> {
    let rest = input.strip_prefix('/')?;
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    if let Some(command) = custom.command(name) {
        return Some(Ok(command.prompt(args)));
    }
    let skill = skills.get(name)?;
    Some(
        skill
            .read_body()
            .with_context(|| format!("could not read skill `{name}` from {}", skill.file().display()))
            .map(|body| skill_prompt(skill, &body, args)),
    )
}

/// Starts saving to a new session file. Failure is reported but not fatal.
/// Checkpoints go next to the session files, one folder per session.
fn checkpoints_root(store: &SessionStore) -> std::path::PathBuf {
    store.dir().with_file_name("checkpoints")
}

/// Saves this session's checkpoints on disk (loading earlier ones when
/// resuming). On failure rewind still works, until the program exits.
fn use_checkpoint_dir(agent: &mut Agent, store: &SessionStore, id: &str) {
    if let Err(err) = agent.set_checkpoint_dir(checkpoints_root(store).join(id)) {
        tracing::warn!(error = %err, "checkpoints stay in memory");
        eprintln!("warning: undo history won't survive a restart: {err}");
    }
}

fn start_session(agent: &mut Agent, store: &SessionStore, cwd: &Path, model: &str) {
    match store.create(cwd, model) {
        Ok(writer) => {
            let id = writer.id().to_owned();
            agent.attach_session(writer);
            use_checkpoint_dir(agent, store, &id);
        }
        Err(err) => {
            tracing::warn!(error = %error_chain(&err), "could not create a session file");
            eprintln!("warning: this conversation will not be saved: {}", error_chain(&err));
        }
    }
}

fn resume(agent: &mut Agent, store: &SessionStore, id: &str) -> Result<()> {
    let loaded = store
        .load(id)
        .with_context(|| format!("could not resume session {id}"))?;
    let writer = store
        .append_to(id)
        .with_context(|| format!("could not open session {id} for writing"))?;
    let count = loaded.messages.len();
    agent.set_history(loaded.messages);
    agent.attach_session(writer);
    use_checkpoint_dir(agent, store, id);
    tracing::info!(id, messages = count, skipped = loaded.skipped_lines, "session resumed");
    println!("resumed session {id} ({count} messages)");
    if loaded.skipped_lines > 0 {
        println!(
            "warning: {} damaged line(s) in the session file were skipped",
            loaded.skipped_lines
        );
    }
    if loaded.meta.cwd != agent_cwd(agent) {
        println!(
            "note: this session was started in {}, tools now run in {}",
            loaded.meta.cwd.display(),
            agent_cwd(agent).display()
        );
    }
    Ok(())
}

fn agent_cwd(agent: &Agent) -> &Path {
    // The system prompt was built for this directory; keep one source of truth.
    agent.tool_context().cwd.as_path()
}

/// Runs one turn while rendering events and answering permission prompts.
/// Returns `Ok(None)` if the user pressed Ctrl+C.
async fn drive_turn(
    agent: &mut Agent,
    input: &str,
    prompts: &mut mpsc::Receiver<PermissionPrompt>,
    stdin: &mut StdinLines,
) -> Result<Option<TurnOutcome>, AgentError> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut renderer = Renderer::default();
    let cancel = CancellationToken::new();
    // `@file` mentions become attachments. Skill prompts are sent as they are.
    let content = if input.starts_with("The user invoked the `") {
        vec![ant_core::ContentBlock::Text { text: input.to_owned() }]
    } else {
        let ctx = agent.tool_context();
        let expanded = expand_mentions(input, &ctx.cwd, ctx.media);
        for path in &expanded.attached {
            println!("  attached {}", path.display());
        }
        for note in &expanded.notes {
            println!("  note: {note}");
        }
        expanded.content
    };
    let turn = agent.run_turn_with(content, &tx, &cancel);
    tokio::pin!(turn);

    // Ctrl+C cancels through the token, then the turn is awaited so it can
    // stop cleanly (running commands are killed).
    let result = loop {
        tokio::select! {
            // Render queued events before showing a prompt or finishing.
            biased;
            Some(event) = rx.recv() => renderer.render(event),
            Some(prompt) = prompts.recv() => {
                while let Ok(event) = rx.try_recv() {
                    renderer.render(event);
                }
                renderer.finish();
                match prompt {
                    PermissionPrompt::Permission { request, reply } => {
                        let _ = reply.send(ask_permission(&request, stdin).await);
                    }
                    PermissionPrompt::Question { question, reply } => {
                        let _ = reply.send(ask_question(&question, stdin).await);
                    }
                }
            }
            result = &mut turn => break result,
            _ = tokio::signal::ctrl_c(), if !cancel.is_cancelled() => {
                tracing::info!("turn interrupted by user");
                cancel.cancel();
            }
        }
    };

    while let Ok(event) = rx.try_recv() {
        renderer.render(event);
    }
    renderer.finish();
    match result {
        Ok(outcome) => Ok(Some(outcome)),
        Err(AgentError::Cancelled) => Ok(None),
        Err(e) => Err(e),
    }
}

async fn ask_permission(request: &PermissionRequest, stdin: &mut StdinLines) -> PermissionDecision {
    println!("  {} `{}`: {}", request.tool, request.summary, request.reason);
    if let Some(scope) = &request.remember {
        println!("  [a]lways would allow {scope} for this session");
    }
    let choices = if request.remember.is_some() { "[y]es / [n]o / [a]lways" } else { "[y]es / [n]o" };
    loop {
        print!("  allow? {choices}: ");
        let _ = std::io::stdout().flush();
        let answer = match stdin.next_line().await {
            Ok(Some(line)) => line.trim_start_matches('\u{feff}').trim().to_ascii_lowercase(),
            Ok(None) | Err(_) => return PermissionDecision::Deny,
        };
        match answer.as_str() {
            "y" | "yes" => return PermissionDecision::Allow,
            "n" | "no" => return PermissionDecision::Deny,
            "a" | "always" if request.remember.is_some() => return PermissionDecision::AllowAlways,
            "a" | "always" => println!("  this call must be confirmed each time; answer y or n"),
            _ => println!("  please answer {choices}"),
        }
    }
}

/// Shows a question; the answer is option labels (by number) or free text.
/// An empty line skips it.
async fn ask_question(q: &Question, stdin: &mut StdinLines) -> Option<String> {
    println!("? {}", q.question);
    for (i, o) in q.options.iter().enumerate() {
        if o.description.is_empty() {
            println!("  {}. {}", i + 1, o.label);
        } else {
            println!("  {}. {} — {}", i + 1, o.label, o.description);
        }
    }
    let how = match (q.options.is_empty(), q.multi_select) {
        (true, _) => "type your answer",
        (false, false) => "pick a number or type your own answer",
        (false, true) => "pick numbers (e.g. 1,3) or type your own answer",
    };
    print!("  {how} (empty to skip): ");
    let _ = std::io::stdout().flush();
    let line = stdin.next_line().await.ok().flatten()?;
    let line = line.trim_start_matches('\u{feff}').trim();
    if line.is_empty() {
        return None;
    }
    let picks: Option<Vec<&str>> = line
        .split(',')
        .map(|p| {
            p.trim()
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|i| q.options.get(i))
                .map(|o| o.label.as_str())
        })
        .collect();
    match picks {
        Some(labels) if !labels.is_empty() && (q.multi_select || labels.len() == 1) => Some(labels.join(", ")),
        _ => Some(line.to_owned()),
    }
}

enum PermissionPrompt {
    Permission {
        request: PermissionRequest,
        reply: oneshot::Sender<PermissionDecision>,
    },
    Question {
        question: Question,
        reply: oneshot::Sender<Option<String>>,
    },
}

/// Forwards permission requests to the REPL task, which owns the terminal.
struct CliPermissions {
    tx: mpsc::Sender<PermissionPrompt>,
    /// Nobody to ask (`--output json`): refuse what would ask.
    headless: bool,
}

#[async_trait]
impl PermissionHandler for CliPermissions {
    async fn decide(&self, request: &PermissionRequest) -> PermissionDecision {
        if self.headless {
            tracing::info!(tool = %request.tool, reason = %request.reason, "refused: nobody to ask in json mode");
            return PermissionDecision::Unavailable;
        }
        let (reply, answer) = oneshot::channel();
        let prompt = PermissionPrompt::Permission {
            request: request.clone(),
            reply,
        };
        if self.tx.send(prompt).await.is_err() {
            return PermissionDecision::Deny;
        }
        answer.await.unwrap_or(PermissionDecision::Deny)
    }

    fn can_ask(&self) -> bool {
        !self.headless
    }

    async fn ask(&self, question: &Question) -> Option<String> {
        let (reply, answer) = oneshot::channel();
        let prompt = PermissionPrompt::Question { question: question.clone(), reply };
        self.tx.send(prompt).await.ok()?;
        answer.await.ok().flatten()
    }
}
