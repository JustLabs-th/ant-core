//! Commands left running in the background (dev servers, watchers), plus
//! the `shell_output` and `shell_kill` tools to watch and stop them.
//!
//! Every job is killed with its whole process tree when it is stopped or
//! when the [`Jobs`] table is dropped (the agent or app goes away), so
//! nothing outlives the session.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::process::ExitStatus;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt};

use super::KillTreeOnDrop;
use super::{Tool, ToolContext, parse_input, schema_for, str_field, truncate_output};
use crate::error::ToolError;
use crate::policy::Operation;

/// Running jobs at once; more is almost always a mistake (a loop).
const MAX_JOBS: usize = 8;
/// Keep recent results available without growing the session's job table forever.
const MAX_COMPLETED_JOBS: usize = 16;
/// Output kept per job; older output is dropped first.
const MAX_BUFFER: usize = 200_000;
/// Output returned by one `shell_output` call.
const MAX_READ_CHARS: usize = 20_000;

#[derive(Debug, Default)]
struct Buffer {
    text: String,
    /// Bytes dropped from the front because the buffer was full.
    dropped: usize,
    /// Position (in `dropped + text.len()` terms) already returned.
    read_to: usize,
    status: Option<Result<ExitStatus, String>>,
}

impl Buffer {
    fn push(&mut self, s: &str) {
        self.text.push_str(s);
        if self.text.len() > MAX_BUFFER {
            let mut cut = self.text.len() - MAX_BUFFER;
            while !self.text.is_char_boundary(cut) {
                cut += 1;
            }
            self.text.drain(..cut);
            self.dropped += cut;
        }
    }
}

struct Job {
    command: String,
    started: Instant,
    buffer: Arc<Mutex<Buffer>>,
    /// Kills the process tree if the job is dropped while it is still running.
    guard: KillTreeOnDrop,
}

/// The background jobs of one agent.
#[derive(Default)]
pub struct Jobs {
    inner: Mutex<JobTable>,
}

#[derive(Default)]
struct JobTable {
    next_id: u32,
    jobs: BTreeMap<String, Job>,
    completed: VecDeque<String>,
}

impl std::fmt::Debug for Jobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let n = self.inner.lock().map_or(0, |t| t.jobs.len());
        f.debug_struct("Jobs").field("count", &n).finish()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Jobs {
    fn running_count(table: &JobTable) -> usize {
        table.jobs.values().filter(|j| lock(&j.buffer).status.is_none()).count()
    }

    /// Check capacity and spawn under the same lock so a rejected command never runs.
    pub(crate) fn spawn(
        self: &Arc<Self>,
        command: &str,
        spawn_child: impl FnOnce() -> Result<tokio::process::Child, ToolError>,
    ) -> Result<String, ToolError> {
        let mut table = lock(&self.inner);
        if Self::running_count(&table) >= MAX_JOBS {
            return Err(ToolError::Failed(format!(
                "{MAX_JOBS} background commands are already running; stop one with shell_kill first"
            )));
        }
        let mut child = spawn_child()?;
        table.next_id += 1;
        let id = format!("bg{}", table.next_id);
        let guard = KillTreeOnDrop::new(child.id());
        let buffer = Arc::new(Mutex::new(Buffer::default()));
        let (out, err) = (child.stdout.take(), child.stderr.take());
        let b = buffer.clone();
        let jobs = Arc::downgrade(self);
        let completed_id = id.clone();
        tokio::spawn(async move {
            tokio::join!(pump(out, &b), pump(err, &b));
            let status = child.wait().await.map_err(|e| e.to_string());
            if let Some(jobs) = jobs.upgrade() {
                jobs.finish(completed_id, status);
            }
        });
        table.jobs.insert(
            id.clone(),
            Job { command: command.to_owned(), started: Instant::now(), buffer, guard },
        );
        Ok(id)
    }

    fn finish(&self, id: String, status: Result<ExitStatus, String>) {
        let mut table = lock(&self.inner);
        let Some(job) = table.jobs.get_mut(&id) else { return };
        if status.is_ok() {
            job.guard.disarm(); // The child was reaped. Its PID can now be reused.
        }
        lock(&job.buffer).status = Some(status);
        table.completed.push_back(id);
        let evicted = if table.completed.len() > MAX_COMPLETED_JOBS {
            table.completed.pop_front().and_then(|old| table.jobs.remove(&old))
        } else {
            None
        };
        drop(table);
        drop(evicted);
    }

    /// Check the wait condition and consume output under the same lock.
    fn read_if_ready(
        &self,
        id: &str,
        until: Option<&str>,
        wait: Duration,
        deadline: Instant,
    ) -> Result<Option<String>, ToolError> {
        let table = lock(&self.inner);
        let job = table.jobs.get(id).ok_or_else(|| unknown(id, &table))?;
        let mut buf = lock(&job.buffer);
        let start = buf.read_to.saturating_sub(buf.dropped);
        let skipped = buf.dropped.saturating_sub(buf.read_to);
        let new = &buf.text[start.min(buf.text.len())..];
        let matched = until.is_some_and(|text| new.contains(text));
        let ready = until.map_or_else(|| !new.trim().is_empty(), |_| matched);
        if !ready && buf.status.is_none() && Instant::now() < deadline {
            return Ok(None);
        }
        let new = new.to_owned();
        buf.read_to = buf.dropped + buf.text.len();

        let mut out = format!(
            "{} · {} · running {}s\n",
            id,
            status_text(buf.status.as_ref()),
            job.started.elapsed().as_secs()
        );
        if skipped > 0 {
            let _ = writeln!(out, "({skipped} bytes of older output were dropped)");
        }
        if new.trim().is_empty() {
            out.push_str("(no new output)\n");
        } else {
            out.push_str(&truncate_output(new.trim_end(), MAX_READ_CHARS));
            out.push('\n');
        }
        if let Some(text) = until.filter(|_| !wait.is_zero()) {
            if matched {
                let _ = writeln!(out, "(matched `{text}` in command output)");
            } else if buf.status.is_some() {
                let _ = writeln!(out, "(command ended without matching `{text}`)");
            } else {
                let _ = writeln!(out, "(`{text}` did not appear within {}s)", wait.as_secs());
            }
        }
        Ok(Some(out))
    }

    /// Reads when output is ready, the job ends, or the wait expires.
    async fn read_waiting(&self, id: &str, wait: Duration, until: Option<&str>) -> Result<String, ToolError> {
        let deadline = Instant::now() + wait;
        loop {
            if let Some(out) = self.read_if_ready(id, until, wait, deadline)? {
                return Ok(out);
            }
            tokio::time::sleep_until(deadline.min(Instant::now() + Duration::from_millis(250)).into()).await;
        }
    }

    fn kill(&self, id: &str) -> Result<String, ToolError> {
        let mut table = lock(&self.inner);
        let job = table.jobs.remove(id).ok_or_else(|| unknown(id, &table))?;
        table.completed.retain(|completed_id| completed_id != id);
        drop(table);
        let was = status_text(lock(&job.buffer).status.as_ref());
        drop(job); // kills the tree
        Ok(format!("{id} stopped (it was {was})"))
    }

    /// One line per job, for error messages and front-ends.
    pub fn list(&self) -> Vec<String> {
        let table = lock(&self.inner);
        table
            .jobs
            .iter()
            .map(|(id, j)| format!("{id}: {} ({})", j.command, status_text(lock(&j.buffer).status.as_ref())))
            .collect()
    }
}

fn status_text(status: Option<&Result<ExitStatus, String>>) -> String {
    match status {
        None => "running".to_owned(),
        Some(Ok(s)) => match s.code() {
            Some(code) => format!("exited with code {code}"),
            None => "terminated by a signal".to_owned(),
        },
        Some(Err(e)) => format!("could not be waited on: {e}"),
    }
}

fn unknown(id: &str, table: &JobTable) -> ToolError {
    let known: Vec<_> = table.jobs.keys().map(String::as_str).collect();
    ToolError::InvalidInput {
        tool: "shell_output",
        message: if known.is_empty() {
            format!(
                "no background command `{id}`; none are running. Background commands do not carry over \
                 between sessions or app restarts, so a dev server started earlier is gone: start it \
                 again with shell run_in_background instead of checking for it"
            )
        } else {
            format!("no background command `{id}`; known: {}", known.join(", "))
        },
    }
}

async fn pump<R: AsyncRead + Unpin>(pipe: Option<R>, buffer: &Mutex<Buffer>) {
    let Some(mut pipe) = pipe else { return };
    let mut chunk = vec![0u8; 8192];
    let mut pending = Vec::new(); // a UTF-8 character split across reads
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                pending.extend_from_slice(&chunk[..n]);
                let valid = match std::str::from_utf8(&pending) {
                    Ok(_) => pending.len(),
                    Err(e) if e.error_len().is_none() => e.valid_up_to(),
                    Err(_) => pending.len(), // truly invalid: decode lossily
                };
                let text = String::from_utf8_lossy(&pending[..valid]).into_owned();
                pending.drain(..valid);
                lock(buffer).push(&text);
            }
        }
    }
    if !pending.is_empty() {
        lock(buffer).push(&String::from_utf8_lossy(&pending));
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
struct IdInput {
    /// The id `shell` returned, e.g. `bg1`.
    id: String,
}

/// Longest a single `shell_output` call waits.
const MAX_WAIT_SECS: u64 = 120;

#[derive(Debug, Deserialize, JsonSchema)]
struct OutputInput {
    /// The id `shell` returned, e.g. `bg1`.
    id: String,
    /// Wait up to this many seconds (max 120) for new output before returning, instead of
    /// calling again and again. Returns as soon as there is new output, or `until` appears,
    /// or the command ends.
    #[serde(default)]
    wait_seconds: Option<u64>,
    /// With wait_seconds: wait for this exact, case-sensitive substring in the output.
    /// Use a literal such as "Ready" or "Route (app)"; regex and alternation are not supported.
    #[serde(default)]
    until: Option<String>,
}

/// Returns new output from a background command.
#[derive(Debug, Clone)]
pub struct ShellOutput {
    jobs: Arc<Jobs>,
}

impl ShellOutput {
    pub fn new(jobs: Arc<Jobs>) -> Self {
        Self { jobs }
    }
}

#[async_trait]
impl Tool for ShellOutput {
    fn name(&self) -> &'static str {
        "shell_output"
    }
    fn description(&self) -> &'static str {
        "Get output a background command (started with shell run_in_background) printed since \
         the last call, and whether it is still running. To wait for a dev server or a build, \
         pass wait_seconds (and until, e.g. \"Ready\") in one call rather than calling repeatedly. \
         Background commands end with the session: one from an earlier session is not running."
    }
    fn input_schema(&self) -> Value {
        schema_for::<OutputInput>()
    }
    fn operations(&self, _input: &Value, _ctx: &ToolContext) -> Vec<Operation> {
        Vec::new() // reads output of a command that was already approved
    }
    fn summarize(&self, input: &Value) -> String {
        str_field(input, "id").to_owned()
    }
    async fn call(&self, input: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let input: OutputInput = parse_input(self.name(), input)?;
        let wait = Duration::from_secs(input.wait_seconds.unwrap_or(0).min(MAX_WAIT_SECS));
        let until = input.until.as_deref().map(str::trim).filter(|t| !t.is_empty());
        self.jobs.read_waiting(input.id.trim(), wait, until).await
    }
}

/// Stops a background command and everything it started.
#[derive(Debug, Clone)]
pub struct ShellKill {
    jobs: Arc<Jobs>,
}

impl ShellKill {
    pub fn new(jobs: Arc<Jobs>) -> Self {
        Self { jobs }
    }
}

#[async_trait]
impl Tool for ShellKill {
    fn name(&self) -> &'static str {
        "shell_kill"
    }
    fn description(&self) -> &'static str {
        "Stop a background command (and every process it started) by its id. Stop dev servers \
         and watchers when you no longer need them."
    }
    fn input_schema(&self) -> Value {
        schema_for::<IdInput>()
    }
    fn operations(&self, _input: &Value, _ctx: &ToolContext) -> Vec<Operation> {
        Vec::new() // only stops commands this agent started
    }
    fn summarize(&self, input: &Value) -> String {
        str_field(input, "id").to_owned()
    }
    async fn call(&self, input: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let input: IdInput = parse_input(self.name(), input)?;
        self.jobs.kill(input.id.trim())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_rejects_before_starting_and_spawn_errors_leave_capacity() {
        let jobs = Arc::new(Jobs::default());
        let fail = || Err(ToolError::Failed("spawn failed".into()));
        for _ in 0..MAX_JOBS {
            assert!(jobs.spawn("failure", fail).unwrap_err().to_string().contains("spawn failed"));
        }
        let mut table = lock(&jobs.inner);
        for n in 1..=MAX_JOBS {
            insert_job(&mut table, &format!("bg{n}"));
        }
        drop(table);
        let error = jobs.spawn("rejected", || panic!("rejected command was started")).unwrap_err();
        assert!(error.to_string().contains("already running"));
    }

    #[test]
    fn completed_job_retention_evicts_the_oldest_completion() {
        let jobs = Jobs::default();
        insert_job(&mut lock(&jobs.inner), "running");
        for n in (1..=MAX_COMPLETED_JOBS + 1).rev() {
            let id = format!("bg{n}");
            insert_job(&mut lock(&jobs.inner), &id);
            jobs.finish(id, Err("test exit".into()));
        }
        let table = lock(&jobs.inner);
        assert_eq!(table.completed.len(), MAX_COMPLETED_JOBS);
        assert!(!table.jobs.contains_key(&format!("bg{}", MAX_COMPLETED_JOBS + 1)));
        assert!(table.jobs.contains_key("bg1"));
        assert!(table.jobs.contains_key("running"));
    }

    fn insert_job(table: &mut JobTable, id: &str) {
        table.jobs.insert(id.to_owned(), Job {
            command: String::new(),
            started: Instant::now(),
            buffer: Arc::default(),
            guard: KillTreeOnDrop::new(None),
        });
    }

    #[tokio::test]
    async fn wait_reports_a_match_even_if_the_matching_output_is_truncated() {
        let jobs = Jobs::default();
        let id = "bg1";
        let wait = Duration::from_secs(1);
        {
            let mut table = lock(&jobs.inner);
            insert_job(&mut table, id);
            let mut buffer = lock(&table.jobs[id].buffer);
            buffer.push(&format!("{}Ready{}", "a".repeat(MAX_READ_CHARS), "z".repeat(MAX_READ_CHARS)));
        }
        let out = jobs.read_waiting(id, wait, Some("Ready")).await.unwrap();
        assert!(out.contains("matched `Ready` in command output"), "{out}");
        assert!(!out.contains("did not appear"), "{out}");
        assert!(jobs.read_waiting(id, Duration::ZERO, None).await.unwrap().contains("no new output"));
    }

    #[tokio::test]
    async fn wait_does_not_match_the_job_header_and_is_ordered_by_the_agent() {
        let jobs = Arc::new(Jobs::default());
        insert_job(&mut lock(&jobs.inner), "bg1");
        jobs.finish("bg1".into(), Err("ended".into()));
        let shell_output = ShellOutput::new(jobs.clone());
        assert!(!shell_output.is_read_only());
        let out = jobs.read_waiting("bg1", Duration::from_secs(1), Some("bg1")).await.unwrap();
        assert!(out.contains("command ended without matching `bg1`"), "{out}");
    }

    #[test]
    fn buffer_keeps_the_tail() {
        let mut b = Buffer::default();
        b.push(&"a".repeat(MAX_BUFFER));
        b.push("ก"); // multi-byte at the boundary
        assert!(b.text.len() <= MAX_BUFFER + 3);
        assert!(b.text.ends_with('ก'));
        assert!(b.dropped > 0);
    }
}
