//! Interactive loop: read a prompt, drive the agent, render events.

use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use ant_core::{
    Agent, AgentConfig, AgentError, AnthropicClient, CancellationToken, ContextLimits,
    MediaSettings, MediaSupport, SkillLibrary, SkillSet, WebSearch, load_settings, skill_prompt,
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
/skills         list installed skills (/skills reload re-reads them)
/<skill> [text] run a skill directly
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

    // Settings first: they hold deny rules and may hold the API key.
    let settings = load_settings(
        Some(&home.join("settings.json")),
        Some(&cwd.join(".ant").join("settings.json")),
    )
    .context("fix or remove the settings file; it may contain deny rules, so it is not skipped")?;
    let (mut client, creds) = AnthropicClient::from_settings(&settings.api)?;
    if settings.prompt_cache == Some(false) {
        client = client.with_prompt_cache(false);
    }
    tracing::info!(source = ?creds.source, base_url = creds.base_url.as_deref(), "API credentials resolved");
    if creds.ignored_env_base_url {
        println!(
            "note: ignoring ANTHROPIC_BASE_URL from your shell; the API key comes from settings.json, \
             so its `api.base_url` (or the default) is used"
        );
    }
    let model = args
        .model
        .clone()
        .or_else(|| settings.model.clone())
        .unwrap_or_else(|| DEFAULT_MODEL.to_owned());
    let context_window = args
        .context_window
        .or(settings.context_window)
        .unwrap_or(ContextLimits::default().window);

    // Permission prompts travel to this task, which owns stdin. Even with
    // --yes some calls (secrets, destructive commands) still ask.
    let (prompt_tx, mut prompt_rx) = mpsc::channel::<PermissionPrompt>(1);
    let permissions: Arc<dyn PermissionHandler> = Arc::new(CliPermissions { tx: prompt_tx });

    let (images, pdf) = settings.media.map_or((true, true), MediaSettings::flags);
    let media = MediaSupport { images, pdf };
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
    let mut config = AgentConfig::new(model.clone(), &cwd).with_project_context(&context_files);
    config.max_steps = args.max_steps;
    config.max_tokens = args.max_tokens;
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
        Arc::new(client),
        ToolRegistry::with_defaults(),
        permissions,
        ToolContext::new(&cwd).with_media(media),
        config,
    );
    agent.set_permission_rules(rules);
    agent.set_skills(skills.clone());
    agent.enable_subagents();
    match &settings.web_search {
        Some(ws) if ws.provider == "brave" => agent.register_tool(WebSearch::brave(&ws.api_key)),
        Some(ws) => eprintln!(
            "warning: web_search provider `{}` is not supported (only `brave`); web search is off",
            ws.provider
        ),
        None => {}
    }
    agent.set_auto_approve(args.yes);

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

    let mut stdin = BufReader::new(tokio::io::stdin()).lines();

    if let Some(prompt) = &args.prompt {
        let prompt = match expand_skill(&skills.snapshot(), prompt.trim()) {
            Some(expanded) => expanded?,
            None => prompt.clone(),
        };
        if let Some(outcome) = drive_turn(&mut agent, &prompt, &mut prompt_rx, &mut stdin).await? {
            ui::print_outcome(&outcome);
        }
        return Ok(());
    }

    println!("Ant Code · {model} · {}", cwd.display());
    for f in &context_files {
        println!("instructions: {}", f.path.display());
    }
    if let Some(id) = agent.session_id() {
        println!("session: {id}");
    }
    println!("skills: {} (see /skills)", skills.snapshot().skills.len());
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
        print!("> ");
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
            c if c.starts_with('/') && expand_skill(&skills.snapshot(), input).is_none() => {
                println!("unknown command {c}; type /help or /skills");
            }
            _ => {
                let text = match expand_skill(&skills.snapshot(), input) {
                    Some(Ok(expanded)) => expanded,
                    Some(Err(err)) => {
                        ui::print_error(&err, log_dir);
                        continue;
                    }
                    None => input.to_owned(),
                };
                match drive_turn(&mut agent, &text, &mut prompt_rx, &mut stdin).await {
                    Ok(Some(outcome)) => ui::print_outcome(&outcome),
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

/// `/name args` for an installed skill becomes a prompt carrying the
/// skill's instructions. `None` when the input is not a skill command.
fn expand_skill(skills: &SkillSet, input: &str) -> Option<Result<String>> {
    let rest = input.strip_prefix('/')?;
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let skill = skills.get(name)?;
    Some(
        skill
            .read_body()
            .with_context(|| format!("could not read skill `{name}` from {}", skill.file().display()))
            .map(|body| skill_prompt(skill, &body, args)),
    )
}

/// Starts saving to a new session file. Failure is reported but not fatal.
fn start_session(agent: &mut Agent, store: &SessionStore, cwd: &Path, model: &str) {
    match store.create(cwd, model) {
        Ok(writer) => agent.attach_session(writer),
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
    let turn = agent.run_turn(input, &tx, &cancel);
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
}

#[async_trait]
impl PermissionHandler for CliPermissions {
    async fn decide(&self, request: &PermissionRequest) -> PermissionDecision {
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
        true
    }

    async fn ask(&self, question: &Question) -> Option<String> {
        let (reply, answer) = oneshot::channel();
        let prompt = PermissionPrompt::Question { question: question.clone(), reply };
        self.tx.send(prompt).await.ok()?;
        answer.await.ok().flatten()
    }
}
