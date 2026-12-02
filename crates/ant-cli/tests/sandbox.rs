//! The sandbox against the real operating system: what a command run through `ant --ant-sandbox` can and cannot
//! do. It changes permissions on temporary folders and makes the AppContainer identity, nothing else.
#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use ant_core::sandbox::{LAUNCHER_FLAG, SandboxConfig, SandboxMode, prepare};

/// Runs `script` in PowerShell through the launcher, in `mode` with `cwd` as the working directory.
fn run(mode: &str, cwd: &Path, script: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ant"))
        .args([LAUNCHER_FLAG, mode, "--cwd"])
        .arg(cwd)
        .args(["--", "powershell.exe", "-NoProfile", "-NonInteractive", "-Command", script])
        .stdin(Stdio::null())
        .output()
        .expect("the launcher starts")
}

fn text(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

/// A workspace prepared for `mode`, and a folder beside it that is not, holding a file with a secret in it.
struct Lab {
    _home: tempfile::TempDir,
    workspace: tempfile::TempDir,
    outside: tempfile::TempDir,
}

fn lab(mode: SandboxMode) -> Lab {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), "TOPSECRET").unwrap();
    std::fs::write(workspace.path().join("existing.txt"), "old").unwrap();
    let config = SandboxConfig { mode, writable: vec![workspace.path().to_path_buf()], ..SandboxConfig::default() };
    prepare(&config, home.path()).expect("the workspace can be prepared");
    Lab { _home: home, workspace, outside }
}

#[test]
fn a_command_keeps_its_output_and_its_exit_code() {
    let lab = lab(SandboxMode::Low);
    let out = run("low", lab.workspace.path(), "Write-Output 'say \"hi\"'; [Console]::Error.WriteLine('to stderr'); exit 7");
    let all = text(&out);
    assert_eq!(out.status.code(), Some(7), "{all}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("say \"hi\""), "{all}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("to stderr"), "{all}");
}

#[test]
fn low_integrity_writes_in_the_workspace_but_not_outside_and_still_reads_and_connects() {
    let lab = lab(SandboxMode::Low);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let outside = lab.outside.path().display();
    let script = format!(
        "Set-Content new.txt x; Add-Content existing.txt more; \
         try {{ Set-Content '{outside}/o.txt' x -ErrorAction Stop; Write-Output 'OUTSIDE-WRITE' }} catch {{ Write-Output 'outside-blocked' }}; \
         Write-Output ('read:' + (Get-Content '{outside}/secret.txt')); \
         try {{ $c = New-Object Net.Sockets.TcpClient; $c.Connect('127.0.0.1', {port}); Write-Output 'connected' }} catch {{ Write-Output 'net-blocked' }}"
    );
    let all = text(&run("low", lab.workspace.path(), &script));
    assert!(lab.workspace.path().join("new.txt").exists(), "a new file in the workspace: {all}");
    assert_eq!(std::fs::read_to_string(lab.workspace.path().join("existing.txt")).unwrap().trim(), "oldmore", "an existing file in the workspace: {all}");
    assert!(all.contains("outside-blocked") && !lab.outside.path().join("o.txt").exists(), "{all}");
    // What Low integrity does not do, stated so nobody expects it to: it neither hides files nor cuts the network.
    assert!(all.contains("read:TOPSECRET"), "{all}");
    assert!(all.contains("connected"), "{all}");
}

#[test]
fn an_appcontainer_reaches_only_what_it_was_given() {
    let lab = lab(SandboxMode::AppContainer);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let outside = lab.outside.path().display();
    let ws = lab.workspace.path().display();
    // Absolute paths: PowerShell cannot make the workspace its location inside an AppContainer (see the crate
    // docs), so a relative path would be taken from the drive root. Programs that use the process's own
    // directory (git, cargo) do not have this problem.
    let script = format!(
        "Set-Content '{ws}/new.txt' x; Add-Content '{ws}/existing.txt' more; \
         try {{ Set-Content '{outside}/o.txt' x -ErrorAction Stop; Write-Output 'OUTSIDE-WRITE' }} catch {{ Write-Output 'outside-blocked' }}; \
         try {{ Write-Output ('read:' + (Get-Content '{outside}/secret.txt' -ErrorAction Stop)) }} catch {{ Write-Output 'read-blocked' }}; \
         try {{ $c = New-Object Net.Sockets.TcpClient; $c.Connect('127.0.0.1', {port}); Write-Output 'connected' }} catch {{ Write-Output 'net-blocked' }}"
    );
    let all = text(&run("appcontainer", lab.workspace.path(), &script));
    let acl = String::from_utf8_lossy(&Command::new("icacls").arg(lab.workspace.path()).output().unwrap().stdout).into_owned();
    assert!(lab.workspace.path().join("new.txt").exists(), "a new file in the workspace: {all}\nACL: {acl}");
    assert_eq!(std::fs::read_to_string(lab.workspace.path().join("existing.txt")).unwrap().trim(), "oldmore", "an existing file in the workspace: {all}");
    assert!(all.contains("outside-blocked") && !lab.outside.path().join("o.txt").exists(), "{all}");
    assert!(all.contains("read-blocked") && !all.contains("TOPSECRET"), "{all}");
    assert!(all.contains("net-blocked"), "{all}");
}

#[test]
fn the_launcher_refuses_what_it_does_not_understand() {
    let out = Command::new(env!("CARGO_BIN_EXE_ant")).args([LAUNCHER_FLAG, "strict", "--cwd", "C:\\", "--", "cmd"]).output().unwrap();
    assert_eq!(out.status.code(), Some(125), "{}", text(&out));
    let out = Command::new(env!("CARGO_BIN_EXE_ant")).args([LAUNCHER_FLAG, "low"]).output().unwrap();
    assert_eq!(out.status.code(), Some(125), "{}", text(&out));
}

#[test]
fn ending_the_launcher_ends_what_it_started() {
    let lab = lab(SandboxMode::Low);
    let marker = lab.workspace.path().join("marker.txt");
    let mut launcher = Command::new(env!("CARGO_BIN_EXE_ant"))
        .args([LAUNCHER_FLAG, "low", "--cwd"])
        .arg(lab.workspace.path())
        .args(["--", "powershell.exe", "-NoProfile", "-NonInteractive", "-Command", "Start-Sleep 4; Set-Content marker.txt done"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    launcher.kill().unwrap();
    let _ = launcher.wait();
    std::thread::sleep(Duration::from_secs(5));
    assert!(!marker.exists(), "the command went on after the launcher was killed");
}
