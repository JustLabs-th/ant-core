//! Auto mode inside the company's sandbox: nobody is asked anything. Each question the policy would have put to
//! the person is settled on the spot, by what the sandbox already contains.
//!
//! | Would have asked about | Settled as | Because |
//! |---|---|---|
//! | Reading outside the workspace | allowed | the person wants the agent to read where it needs to |
//! | Reading a file that may hold secrets | refused | nobody approved showing it to the model |
//! | Writing a file outside the workspace, `.git`, a lesson, a secret | refused | file tools run inside the app, not the sandbox, so the policy is their only boundary |
//! | A shell command (destructive, chained, naming an outside path) | allowed | the sandbox stops it writing outside the workspace; inside it, git and rewind recover |
//! | A shell command reading ant's credentials or a process's secrets | refused | the sandbox lets commands read, so it does not protect these |
//! | Leaving the sandbox | refused | that is exactly what needs a person |
//! | A web host | allowed only when the company lists hosts | web requests do not run in the sandbox and can carry data out |

use super::{Operation, Policy, Verdict, ant_home, command_reads_process_secrets, command_touches_ant_credentials, normalize_command};
use crate::workspace::is_secret_path;

/// What `verdict`, the policy's ordinary answer for `op`, becomes when nobody can be asked.
pub(super) fn settle(policy: &Policy, op: &Operation, verdict: Verdict) -> Verdict {
    let Verdict::Ask(ask) = verdict else { return verdict };
    let allowed = match op {
        Operation::Read(path) => !is_secret_path(&policy.resolve(path).real),
        Operation::Execute(cmd) => !reads_secrets(&normalize_command(cmd)),
        Operation::Fetch(_) => !policy.fetch_hosts.is_empty(),
        Operation::Write(_) | Operation::OutsideSandbox(_) | Operation::Mcp(_) => false,
    };
    if allowed {
        return Verdict::Allow;
    }
    Verdict::Deny(format!(
        "{}. Auto mode in the sandbox asks nobody, so this is refused instead. Do it inside the workspace another \
         way, or tell the user what you need and why",
        ask.reason
    ))
}

fn reads_secrets(cmd: &str) -> bool {
    ant_home().is_some_and(|home| command_touches_ant_credentials(cmd, &home)) || command_reads_process_secrets(cmd)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::PolicyConfig;
    use super::*;
    use crate::PermissionMode;
    use crate::workspace::Workspace;

    fn sandboxed_auto(hosts: &[&str]) -> (tempfile::TempDir, PathBuf, Policy) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        let mut policy = Policy::new(Workspace::new(&root));
        policy.apply(PolicyConfig {
            sandboxed: true,
            fetch_hosts: hosts.iter().map(|h| (*h).to_owned()).collect(),
            ..PolicyConfig::default()
        });
        policy.set_mode(PermissionMode::Auto);
        (dir, root, policy)
    }

    fn refused(v: &Verdict) -> bool {
        matches!(v, Verdict::Deny(reason) if reason.contains("asks nobody"))
    }

    #[test]
    fn nothing_is_asked_in_auto_mode_inside_the_sandbox() {
        let (dir, root, policy) = sandboxed_auto(&[]);
        let ops = [
            Operation::Read(dir.path().join("elsewhere.txt")),
            Operation::Read(root.join(".env")),
            Operation::Write(dir.path().join("escape.txt")),
            Operation::Write(root.join(".git/config")),
            Operation::Execute("rm -rf build".to_owned()),
            Operation::Execute("cargo build && cargo test > out.txt".to_owned()),
            Operation::OutsideSandbox("winget install node".to_owned()),
            Operation::Fetch("example.com".to_owned()),
        ];
        for op in &ops {
            assert!(!matches!(policy.check(op), Verdict::Ask(_)), "{op:?} still asks");
        }
    }

    #[test]
    fn it_reads_outside_but_not_secrets() {
        let (dir, root, policy) = sandboxed_auto(&[]);
        assert_eq!(policy.check(&Operation::Read(dir.path().join("elsewhere.txt"))), Verdict::Allow);
        assert!(refused(&policy.check(&Operation::Read(root.join(".env")))));
    }

    #[test]
    fn file_tools_cannot_write_where_the_sandbox_would_not_let_a_command() {
        let (dir, root, policy) = sandboxed_auto(&[]);
        assert_eq!(policy.check(&Operation::Write(root.join("src/a.rs"))), Verdict::Allow);
        assert!(refused(&policy.check(&Operation::Write(dir.path().join("escape.txt")))));
        assert!(refused(&policy.check(&Operation::Write(root.join(".git/config")))));
    }

    #[test]
    fn commands_run_because_the_sandbox_holds_them_but_never_leave_it() {
        let (_dir, _root, policy) = sandboxed_auto(&[]);
        assert_eq!(policy.check(&Operation::Execute("rm -rf build".to_owned())), Verdict::Allow);
        assert_eq!(policy.check(&Operation::Execute(r"type C:\Windows\win.ini".to_owned())), Verdict::Allow);
        assert!(refused(&policy.check(&Operation::Execute("cat /proc/1/environ".to_owned()))));
        assert!(matches!(policy.check(&Operation::OutsideSandbox("winget install node".to_owned())), Verdict::Deny(_)));
    }

    #[test]
    fn the_web_is_reached_only_through_the_companys_list() {
        let (_dir, _root, open) = sandboxed_auto(&[]);
        assert!(refused(&open.check(&Operation::Fetch("example.com".to_owned()))));
        let (_dir, _root, listed) = sandboxed_auto(&["docs.example.com"]);
        assert_eq!(listed.check(&Operation::Fetch("docs.example.com".to_owned())), Verdict::Allow);
        assert!(matches!(listed.check(&Operation::Fetch("evil.example".to_owned())), Verdict::Deny(_)));
    }

    #[test]
    fn without_a_sandbox_auto_mode_still_asks() {
        let dir = tempfile::tempdir().unwrap();
        let mut policy = Policy::new(Workspace::new(dir.path()));
        policy.set_mode(PermissionMode::Auto);
        assert!(matches!(policy.check(&Operation::Execute("rm -rf build".to_owned())), Verdict::Ask(_)));
    }
}
