//! Deferred tools: MCP tool definitions are large (a company's Coolify and Gitea servers alone are
//! about 24k tokens) and are sent with every model request. When they would take a real share of the
//! context window, only their names go in the system prompt and the model loads the ones it needs with
//! `tool_search`; a loaded tool's definition is sent from the next request on.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::{Tool, ToolContext, parse_input, schema_for};
use crate::context::estimate_text;
use crate::error::ToolError;
use crate::policy::Operation;
use crate::types::ToolSpec;

pub const TOOL_SEARCH_NAME: &str = "tool_search";

/// Tools whose definitions may be held back: every MCP tool.
pub fn is_deferrable(name: &str) -> bool {
    name.starts_with("mcp__")
}

/// MCP definitions are held back once they would take more than this share of the context window.
const DEFER_ABOVE_WINDOW_SHARE: u64 = 10;
const DEFAULT_RESULTS: usize = 5;
const MAX_RESULTS: usize = 20;

#[derive(Default)]
struct State {
    /// The held-back tools, as of the last request. Empty when nothing is held back.
    catalog: Vec<ToolSpec>,
    /// Loaded tools in the order they were loaded, so each new one is added at the end of the
    /// tool list and the part before it stays the same for the server's prompt cache.
    loaded: Vec<String>,
}

/// Shared between the agent, which decides what each request carries, and the `tool_search` tool.
#[derive(Default)]
pub struct Deferred {
    state: Mutex<State>,
}

#[derive(Default)]
struct SearchResult {
    tools: Vec<(String, String, bool)>,
    ambiguous: Vec<(String, Vec<String>)>,
    truncated: bool,
}

impl Deferred {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The tool definitions for the next request, out of every registered tool. Holds the MCP tools back
    /// when they are larger than a tenth of `window`; `tool_search` is sent only while something is held back.
    pub fn request_specs(&self, all: Vec<ToolSpec>, window: u64) -> Vec<ToolSpec> {
        let (deferrable, mut out): (Vec<_>, Vec<_>) = all.into_iter().partition(|s| is_deferrable(&s.name));
        let size: u64 = deferrable.iter().map(spec_tokens).sum();
        let mut state = self.state();
        if deferrable.is_empty() || size.saturating_mul(100 / DEFER_ABOVE_WINDOW_SHARE) <= window {
            state.catalog.clear();
            out.retain(|s| s.name != TOOL_SEARCH_NAME);
            out.extend(deferrable);
            return out;
        }
        let state = &mut *state;
        state.catalog = deferrable;
        for name in &state.loaded {
            if let Some(spec) = state.catalog.iter().find(|s| &s.name == name) {
                out.push(spec.clone());
            }
        }
        out
    }

    /// Marks a held-back tool as loaded, e.g. one the model called by name without searching first.
    /// Returns whether it was newly loaded.
    pub fn load(&self, name: &str) -> bool {
        let mut state = self.state();
        if !state.catalog.iter().any(|s| s.name == name) || state.loaded.iter().any(|n| n == name) {
            return false;
        }
        state.loaded.push(name.to_owned());
        true
    }

    /// Forgets loaded tools (a new conversation).
    pub fn reset(&self) {
        self.state().loaded.clear();
    }

    /// The system prompt section naming the held-back tools; empty when nothing is held back.
    pub fn render(&self) -> String {
        let state = self.state();
        if state.catalog.is_empty() {
            return String::new();
        }
        let mut s = String::from(
            "\n\n# Tools you must load before use\n\
             These tools exist but their definitions are not loaded, to save context. To use one, \
             first call tool_search with `select:<name>` (several names separated by commas) or with \
             keywords; it becomes callable from your next step. Do not load tools you do not need.\n",
        );
        for spec in &state.catalog {
            s.push_str("- ");
            s.push_str(&spec.name);
            s.push('\n');
        }
        s
    }

    fn search(&self, query: &str, max: usize) -> SearchResult {
        let mut state = self.state();
        let mut result = SearchResult::default();
        let picked: Vec<ToolSpec> = match query.trim().strip_prefix("select:") {
            Some(list) => {
                let mut aliases = BTreeSet::new();
                list.split(',').map(str::trim).filter(|n| !n.is_empty() && aliases.insert(*n))
                    .filter_map(|name| {
                        if let Some(spec) = state.catalog.iter().find(|s| s.name == name) {
                            return Some(spec.clone());
                        }

                        let suffix = format!("__{name}");
                        let mut matches = state.catalog.iter().filter(|s| s.name.ends_with(&suffix));
                        let first = matches.next()?;
                        if let Some(second) = matches.next() {
                            let names = std::iter::once(first).chain(std::iter::once(second)).chain(matches)
                                .map(|spec| spec.name.clone()).collect();
                            result.ambiguous.push((name.to_owned(), names));
                            return None;
                        }
                        Some(first.clone())
                    })
                    .collect()
            }
            None => {
                let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
                let mut scored: Vec<(usize, &ToolSpec)> = state
                    .catalog
                    .iter()
                    .map(|s| {
                        let name = s.name.to_lowercase();
                        let desc = s.description.to_lowercase();
                        let score = words
                            .iter()
                            .map(|w| if name.contains(w.as_str()) { 3 } else { usize::from(desc.contains(w.as_str())) })
                            .sum();
                        (score, s)
                    })
                    .filter(|(score, _)| *score > 0)
                    .collect();
                // Highest score first; the catalog's name order breaks ties.
                scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
                scored.into_iter().map(|(_, s)| s.clone()).collect()
            }
        };
        let mut seen = BTreeSet::new();
        for spec in picked {
            if !seen.insert(spec.name.clone()) {
                continue;
            }
            if result.tools.len() == max {
                result.truncated = true;
                break;
            }
            let fresh = !state.loaded.contains(&spec.name);
            if fresh {
                state.loaded.push(spec.name.clone());
            }
            result.tools.push((spec.name, first_line(&spec.description), fresh));
        }
        result
    }
}

fn spec_tokens(s: &ToolSpec) -> u64 {
    estimate_text(&s.name) + estimate_text(&s.description) + estimate_text(&s.input_schema.to_string())
}

fn first_line(s: &str) -> String {
    let line = s.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    match line.char_indices().nth(160) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line.to_owned(),
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
struct Input {
    /// `select:<name>` or `select:<a>,<b>` for exact tool names, or keywords to search names and descriptions.
    query: String,
    /// Maximum number of distinct tools to return (default 5, at most 20).
    max_results: Option<usize>,
}

/// Loads held-back tool definitions (see [`Deferred`]).
pub struct ToolSearch(pub Arc<Deferred>);

#[async_trait]
impl Tool for ToolSearch {
    fn name(&self) -> &'static str {
        TOOL_SEARCH_NAME
    }

    fn description(&self) -> &'static str {
        "Load tools listed under \"Tools you must load before use\" in the system prompt. Pass \
         `select:<name>` (or several names separated by commas) when you know the name, or keywords to \
         search names and descriptions. Loaded tools can be called from your next step."
    }

    fn input_schema(&self) -> Value {
        schema_for::<Input>()
    }

    fn operations(&self, _input: &Value, _ctx: &ToolContext) -> Vec<Operation> {
        Vec::new() // only changes which definitions the next request carries
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn summarize(&self, input: &Value) -> String {
        super::str_field(input, "query").to_owned()
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let input: Input = parse_input(self.name(), input)?;
        let max = input.max_results.unwrap_or(DEFAULT_RESULTS).clamp(1, MAX_RESULTS);
        let found = self.0.search(&input.query, max);
        if found.tools.is_empty() && found.ambiguous.is_empty() {
            return Ok(format!(
                "No tool matched `{}`. Use a name from \"Tools you must load before use\" with `select:`, \
                 or other keywords.",
                input.query
            ));
        }
        let mut out = String::new();
        if !found.tools.is_empty() {
            out.push_str("These tools can be called from your next step:\n");
            for (name, description, fresh) in found.tools {
                let note = if fresh { "" } else { " (already loaded)" };
                out.push_str(&format!("- {name}{note}: {description}\n"));
            }
        }
        for (name, candidates) in found.ambiguous {
            out.push_str(&format!(
                "Short name {name:?} matches multiple tools. Use select: with a full name: {}.\n",
                candidates.join(", ")
            ));
        }
        if found.truncated {
            out.push_str(&format!(
                "Showing at most {max} distinct tools. Narrow the query or select the remaining names separately.\n"
            ));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec(name: &str, description: &str, size: usize) -> ToolSpec {
        ToolSpec { name: name.into(), description: description.into(), input_schema: json!({"pad": "x".repeat(size)}) }
    }

    fn tools() -> Vec<ToolSpec> {
        vec![
            spec("read_file", "Read a file", 10),
            spec("tool_search", "Load tools", 10),
            spec("mcp__q__coolify__list_servers", "List the servers in Coolify", 4000),
            spec("mcp__q__email__send", "Send an e-mail", 4000),
            spec("mcp__q__gitea__list_repos", "List repositories", 4000),
        ]
    }

    fn names(specs: &[ToolSpec]) -> Vec<&str> {
        specs.iter().map(|s| s.name.as_str()).collect()
    }

    #[test]
    fn small_mcp_tools_are_sent_in_full_without_tool_search() {
        let d = Deferred::default();
        let out = d.request_specs(tools(), 1_000_000);
        assert_eq!(names(&out), ["read_file", "mcp__q__coolify__list_servers", "mcp__q__email__send", "mcp__q__gitea__list_repos"]);
        assert_eq!(d.render(), "");
    }

    #[test]
    fn large_mcp_tools_are_held_back_and_named_in_the_prompt() {
        let d = Deferred::default();
        let out = d.request_specs(tools(), 20_000);
        assert_eq!(names(&out), ["read_file", "tool_search"]);
        let prompt = d.render();
        assert!(prompt.contains("- mcp__q__email__send\n") && prompt.contains("tool_search"));
    }

    #[tokio::test]
    async fn loaded_tools_are_added_at_the_end_in_load_order() {
        let d = Arc::new(Deferred::default());
        d.request_specs(tools(), 20_000);
        let search = ToolSearch(d.clone());
        let ctx = ToolContext::new(".");
        let out = search.call(json!({"query": "select:mcp__q__gitea__list_repos, email__send"}), &ctx).await.unwrap();
        assert!(out.contains("- mcp__q__gitea__list_repos: List repositories"), "{out}");
        assert!(out.contains("- mcp__q__email__send: Send an e-mail"), "a short name matches too: {out}");
        let next = d.request_specs(tools(), 20_000);
        assert_eq!(names(&next), ["read_file", "tool_search", "mcp__q__gitea__list_repos", "mcp__q__email__send"]);

        let again = search.call(json!({"query": "select:mcp__q__email__send"}), &ctx).await.unwrap();
        assert!(again.contains("(already loaded)"));
        d.reset();
        assert_eq!(names(&d.request_specs(tools(), 20_000)), ["read_file", "tool_search"]);
    }

    #[tokio::test]
    async fn keywords_rank_name_matches_first() {
        let d = Arc::new(Deferred::default());
        d.request_specs(tools(), 20_000);
        let out = ToolSearch(d.clone()).call(json!({"query": "coolify servers", "max_results": 1}), &ToolContext::new(".")).await.unwrap();
        assert!(out.contains("mcp__q__coolify__list_servers") && !out.contains("email"), "{out}");
        let none = ToolSearch(d).call(json!({"query": "kubernetes"}), &ToolContext::new(".")).await.unwrap();
        assert!(none.starts_with("No tool matched"));
    }

    #[tokio::test]
    async fn ambiguous_short_names_do_not_load_a_tool() {
        let deferred = Arc::new(Deferred::default());
        let specs = vec![spec("mcp__one__search", "one", 1000), spec("mcp__two__search", "two", 1000)];
        deferred.request_specs(specs.clone(), 1000);
        let tool = ToolSearch(deferred.clone());
        let ctx = ToolContext::new(".");
        let out = tool.call(serde_json::json!({"query": "select:search"}), &ctx).await.unwrap();
        assert!(out.contains("matches multiple tools"));
        assert!(out.contains("mcp__one__search") && out.contains("mcp__two__search"));
        assert!(deferred.request_specs(specs.clone(), 1000).is_empty());

        tool.call(serde_json::json!({"query": "select:mcp__two__search"}), &ctx).await.unwrap();
        assert_eq!(names(&deferred.request_specs(specs, 1000)), ["mcp__two__search"]);
    }

    #[tokio::test]
    async fn explicit_selection_applies_the_cap_after_deduplication() {
        let deferred = Arc::new(Deferred::default());
        let specs: Vec<_> = (0..22).map(|n| spec(&format!("mcp__srv__tool{n:02}"), "test", 1000)).collect();
        let mut selected = vec!["tool00".to_owned(), "mcp__srv__tool00".to_owned()];
        selected.extend(specs.iter().skip(1).map(|spec| spec.name.clone()));
        deferred.request_specs(specs.clone(), 1000);
        let out = ToolSearch(deferred.clone()).call(
            serde_json::json!({"query": format!("select:{}", selected.join(",")), "max_results": 100}),
            &ToolContext::new("."),
        ).await.unwrap();
        assert!(out.contains("at most 20 distinct tools"));
        let loaded = deferred.request_specs(specs, 1000);
        assert_eq!(loaded.len(), 20);
        assert_eq!(loaded[19].name, "mcp__srv__tool19");
    }

    #[test]
    fn calling_a_held_back_tool_directly_loads_it() {
        let d = Deferred::default();
        d.request_specs(tools(), 20_000);
        assert!(d.load("mcp__q__email__send"));
        assert!(!d.load("mcp__q__email__send"), "already loaded");
        assert!(!d.load("read_file"), "not held back");
        assert_eq!(names(&d.request_specs(tools(), 20_000)), ["read_file", "tool_search", "mcp__q__email__send"]);
    }
}
