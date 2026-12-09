//! What the company's tool set (`tools`) and deny rules (`deny_rules`) become in Codex. Codex has two ways to hold a
//! command back: its features `shell_tool` and `unified_exec` take running commands away altogether, and its
//! execpolicy rules (`.rules` files in its home) refuse a command by the words it starts with, whatever the
//! sandbox or an approval says. The tool set was written for the earlier engine; what Codex has no counterpart for
//! is listed as not applied, so it can be reported rather than silently dropped. Connector rules (`mcp(...)`) are
//! enforced by ant-queen itself on `/v1/mcp`. This reads values only.

use crate::company::ClientTools;

/// The tool set as Codex can hold it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CompanyTools {
    /// Whether the person has a tool set at all; without one (`*` denied) the agent may only read and talk.
    pub any: bool,
    /// Whether commands may run.
    pub shell: bool,
    /// Commands Codex refuses, as the words they start with.
    pub forbidden: Vec<Vec<String>>,
    /// What Codex cannot express, to tell the person or the administrator.
    pub unapplied: Vec<String>,
}

pub fn company_tools(tools: &ClientTools, deny_rules: &[String]) -> CompanyTools {
    let mut out = CompanyTools { any: true, shell: true, ..CompanyTools::default() };
    for entry in tools.deny.iter().chain(deny_rules).map(|e| e.trim()).filter(|e| !e.is_empty()) {
        match entry {
            "*" => {
                out.any = false;
                out.unapplied.push("deny all tools".into());
            }
            "shell" => out.shell = false,
            _ => match shell_pattern(entry).map(command_prefix) {
                Some(Some(words)) if !out.forbidden.contains(&words) => out.forbidden.push(words),
                Some(Some(_)) => {}
                _ => out.unapplied.push(format!("deny {entry}")),
            },
        }
    }
    let allow = &tools.allow;
    if !allow.is_empty() && !allow.iter().any(|a| a == "*") {
        // A list of what is allowed: Codex cannot limit itself to it. It can still keep commands from someone
        // whose list names none.
        if !allow.iter().any(|a| a == "shell" || shell_pattern(a).is_some()) {
            out.shell = false;
        }
        out.unapplied.push(format!("allow only {}", allow.join(", ")));
    }
    out
}

/// The command pattern of a `shell(...)` rule.
fn shell_pattern(rule: &str) -> Option<&str> {
    rule.strip_prefix("shell(")?.strip_suffix(')')
}

/// The words a command pattern starts with, when Codex can hold it: a plain command (`git push`), or one ending in a
/// whole-word wildcard (`git push:*`, `git push *`). A refusal by prefix also covers the command with more words
/// after it, which for a denial is the safe side. A wildcard inside a word (`cargo test*`) or elsewhere cannot be
/// expressed.
fn command_prefix(pattern: &str) -> Option<Vec<String>> {
    let p = pattern.trim();
    let p = p.strip_suffix(":*").or_else(|| p.strip_suffix(" *")).unwrap_or(p).trim_end();
    if p.is_empty() || p.contains(['*', '?', '[']) {
        return None;
    }
    Some(p.split_whitespace().map(str::to_owned).collect())
}

/// Codex's rules file for the forbidden commands: one `prefix_rule` each.
pub fn rules_file(forbidden: &[Vec<String>]) -> String {
    let mut out = String::from("# Written by ant-drones from the company's settings in ant-queen; replaced at every start.\n");
    for words in forbidden {
        // JSON string and list syntax is also valid Starlark, which Codex's rules are written in.
        let pattern = serde_json::to_string(words).unwrap_or_default();
        let why = serde_json::to_string(&format!("The company does not allow `{}`.", words.join(" "))).unwrap_or_default();
        out.push_str(&format!("prefix_rule(pattern = {pattern}, decision = \"forbidden\", justification = {why})\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools(allow: &[&str], deny: &[&str]) -> ClientTools {
        ClientTools { allow: allow.iter().map(|s| s.to_string()).collect(), deny: deny.iter().map(|s| s.to_string()).collect() }
    }
    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn denied_commands_become_codex_prefixes() {
        let t = company_tools(&tools(&[], &["shell(git push:*)", "shell(npm publish)"]), &["shell(rm -rf *)".into(), "shell(git push:*)".into()]);
        assert_eq!(t.forbidden, vec![words("git push"), words("npm publish"), words("rm -rf")], "deduplicated, in order");
        assert!(t.any && t.shell && t.unapplied.is_empty());
    }

    #[test]
    fn a_wildcard_inside_a_word_is_reported_not_guessed() {
        let t = company_tools(&tools(&[], &["shell(cargo test*)", "shell(*)", "write(**/.env)", "fetch(example.com)"]), &[]);
        assert!(t.forbidden.is_empty());
        assert_eq!(t.unapplied, ["deny shell(cargo test*)", "deny shell(*)", "deny write(**/.env)", "deny fetch(example.com)"]);
    }

    #[test]
    fn no_shell_and_no_tool_set() {
        assert!(!company_tools(&tools(&[], &["shell"]), &[]).shell);
        let none = company_tools(&tools(&[], &["*"]), &[]);
        assert!(!none.any);
        // Connector rules are ant-queen's to enforce; they are neither applied here nor reported.
        let mcp = company_tools(&tools(&[], &["mcp(gitea)", "mcp__ant-queen__x"]), &["mcp(rag)".into()]);
        assert_eq!(mcp.unapplied, ["deny mcp(gitea)", "deny mcp__ant-queen__x", "deny mcp(rag)"]);
    }

    #[test]
    fn an_allow_list_without_commands_keeps_commands_away() {
        let reading = company_tools(&tools(&["read_file", "grep"], &[]), &[]);
        assert!(!reading.shell);
        assert_eq!(reading.unapplied, ["allow only read_file, grep"]);
        let with_shell = company_tools(&tools(&["read_file", "shell(cargo test:*)"], &[]), &[]);
        assert!(with_shell.shell, "commands stay; Codex cannot limit them to the list, which is reported");
        assert_eq!(with_shell.unapplied.len(), 1);
        assert_eq!(company_tools(&tools(&["*"], &[]), &[]), company_tools(&tools(&[], &[]), &[]));
    }

    #[test]
    fn the_rules_file_forbids_each_prefix() {
        let file = rules_file(&[words("git push"), vec!["say".into(), "\"hi\"".into()]]);
        assert!(file.contains(r#"prefix_rule(pattern = ["git","push"], decision = "forbidden", justification = "The company does not allow `git push`.")"#), "{file}");
        assert!(file.contains(r#"pattern = ["say","\"hi\""]"#), "quotes are escaped: {file}");
        assert_eq!(rules_file(&[]).lines().count(), 1, "only the header");
    }
}
