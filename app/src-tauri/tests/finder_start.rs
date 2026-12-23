//! Started from Finder the app does not get what `~/.zshrc` exports. Connect must still edit the settings
//! file Claude Code really uses, and the collector must watch the same folder.
//! Everything lives in a temp home; the real home and its start-up files are never read.
#![cfg(target_os = "macos")]

use busyholm_app::{connect, hooks_link::HooksLink, shell_env};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("bh-finder-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

fn script(dir: &Path, body: &str) -> PathBuf {
    let p = dir.join("shell");
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

#[test]
fn connect_and_collector_use_the_folders_from_the_shell_start_up_file() {
    let home = temp("home");
    let (claude, codex) = (home.join("cfg/claude"), home.join("cfg/codex"));
    std::fs::create_dir_all(&claude).unwrap();
    std::fs::create_dir_all(&codex).unwrap();
    std::fs::write(
        home.join(".zshrc"),
        format!("echo 'Good morning'\nexport CLAUDE_CONFIG_DIR='{}'\nexport CODEX_HOME='{}'\nNOT_EXPORTED=1\n", claude.display(), codex.display()),
    )
    .unwrap();
    // The environment launchd gives an app: a home and a shell, no terminal.
    for k in ["CLAUDE_CONFIG_DIR", "CODEX_HOME", "TERM"] {
        std::env::remove_var(k);
    }
    std::env::set_var("HOME", &home);
    std::env::set_var("ZDOTDIR", &home);
    std::env::set_var("SHELL", "/bin/zsh");

    shell_env::prepare();
    let status = connect::from_env(home.join("data"), HooksLink::new()).status().unwrap();
    let path = |i: usize| status.parts[i].path.as_str();
    assert_eq!(path(0), "~/cfg/claude/settings.json");
    assert_eq!(path(2), "~/cfg/codex/hooks.json");
    assert!(status.parts[0].available);

    #[cfg(feature = "collector")]
    {
        let roots = busyholm_app::collector_link::roots();
        assert_eq!(roots.claude.as_deref(), Some(claude.as_path()));
        assert_eq!(roots.codex_sessions, Some(codex.join("sessions")));
    }
    std::fs::remove_dir_all(&home).unwrap();
}

#[test]
fn a_shell_that_hangs_or_fails_gives_no_answer_in_time() {
    let dir = temp("hang");
    let limit = Duration::from_millis(500);
    let start = Instant::now();
    assert!(shell_env::ask(&script(&dir, "exec sleep 20"), limit).is_empty());
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    assert!(shell_env::ask(&script(&dir, "exit 1"), limit).is_empty());
    assert!(shell_env::ask(&dir.join("no-such-shell"), limit).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn endless_output_is_not_collected_for_ever() {
    let dir = temp("noise");
    let start = Instant::now();
    assert!(shell_env::ask(&script(&dir, "exec yes"), Duration::from_secs(60)).is_empty());
    assert!(start.elapsed() < Duration::from_secs(30), "{:?}", start.elapsed());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_program_left_running_by_a_start_up_file_does_not_hold_the_answer_back() {
    let dir = temp("left");
    let start = Instant::now();
    let sh = script(&dir, "sleep 20 &\nunset CODEX_HOME\nCLAUDE_CONFIG_DIR=/cfg/claude; export CLAUDE_CONFIG_DIR\neval \"$2\"");
    assert_eq!(shell_env::ask(&sh, Duration::from_secs(10)), vec![("CLAUDE_CONFIG_DIR", "/cfg/claude".to_string())]);
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    std::fs::remove_dir_all(&dir).unwrap();
}
