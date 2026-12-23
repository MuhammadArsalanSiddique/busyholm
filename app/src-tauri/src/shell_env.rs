//! Where the agents keep their files, when the user moved them with `CLAUDE_CONFIG_DIR` or `CODEX_HOME`.
//!
//! Those variables are normally exported in a shell start-up file such as `~/.zshrc`. An app opened from
//! Finder, the Dock or at login does not get them on macOS, so Busyholm would connect `~/.claude` while
//! Claude Code uses another folder. So the login shell is asked once for these two variables, and for
//! nothing else, when the app was not started from a terminal. The installer and the collector both ask
//! [`var`], so they always agree.
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, OnceLock};
use std::time::{Duration, Instant};

pub const NAMES: [&str; 2] = ["CLAUDE_CONFIG_DIR", "CODEX_HOME"];
/// A start-up file that takes longer than this is not waited for; the default folders are used.
const LIMIT: Duration = Duration::from_secs(5);
/// Start-up files print a greeting, not a megabyte: reading stops there.
const MAX_OUTPUT: usize = 1 << 20;
const MARK: &str = "__BUSYHOLM_ENV__";

type Found = Vec<(&'static str, String)>;
static FOUND: OnceLock<Found> = OnceLock::new();

/// Ask in the background, so the answer is usually there before anything needs it.
pub fn prepare() {
    let _ = std::thread::Builder::new().name("bh-shell-env".into()).spawn(found);
}

/// The variable from this process, else from the login shell. Waits for the shell the first time.
pub fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty()).or_else(|| {
        NAMES.contains(&name).then(|| found().iter().find(|(n, _)| *n == name).map(|(_, v)| v.clone())).flatten()
    })
}

fn found() -> &'static Found {
    FOUND.get_or_init(|| {
        if !must_ask(cfg!(target_os = "macos"), &|k| std::env::var_os(k)) {
            return Vec::new();
        }
        let shell = std::env::var_os("SHELL").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| "/bin/zsh".into());
        ask(&shell, LIMIT)
    })
}

/// Only an app started without a terminal can be missing them: a shell sets `TERM` for what it starts.
fn must_ask(macos: bool, get: &dyn Fn(&str) -> Option<OsString>) -> bool {
    macos && get("TERM").is_none() && NAMES.iter().any(|n| get(n).is_none())
}

/// Run `shell` as an interactive login shell and read the variables. Only absolute paths count; any
/// failure means none. What the start-up files print is cut away by the marks.
pub fn ask(shell: &Path, limit: Duration) -> Found {
    let script = format!("printf {MARK}; /usr/bin/printenv {}; printf {MARK}; /usr/bin/printenv {}; printf {MARK}", NAMES[0], NAMES[1]);
    let started = Instant::now();
    let child = Command::new(shell)
        .args(["-ilc", &script])
        // Two common start-up files that would otherwise ask a question or open tmux.
        .env("DISABLE_AUTO_UPDATE", "true")
        .env("ZSH_TMUX_AUTOSTART", "false")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return Vec::new() };
    let Some(mut out) = child.stdout.take() else { return Vec::new() };
    let (tx, rx) = mpsc::channel();
    // On its own thread: a program left running by a start-up file can keep the pipe open after the shell ends.
    std::thread::spawn(move || {
        let (mut all, mut buf) = (Vec::new(), [0u8; 4096]);
        while let Ok(n) = out.read(&mut buf) {
            all.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&all);
            if n == 0 || all.len() > MAX_OUTPUT || text.matches(MARK).count() >= NAMES.len() + 1 {
                let _ = tx.send(text.into_owned());
                return;
            }
        }
    });
    let text = rx.recv_timeout(limit).unwrap_or_default();
    // The answer is in (or late): the shell normally ends by itself now, and is ended if it does not.
    while started.elapsed() < limit && matches!(child.try_wait(), Ok(None)) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    let _ = child.wait();
    parse(&text)
}

fn parse(text: &str) -> Found {
    let parts: Vec<&str> = text.split(MARK).collect();
    if parts.len() < NAMES.len() + 2 {
        return Vec::new();
    }
    let value = |i: usize| parts[i + 1].trim_end_matches('\n').to_string();
    NAMES.iter().enumerate().map(|(i, n)| (*n, value(i))).filter(|(_, v)| Path::new(v).is_absolute()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_terminal_start_never_runs_the_shell() {
        let env = |set: &'static [&'static str]| move |k: &str| set.contains(&k).then(|| OsString::from("/x"));
        assert!(must_ask(true, &env(&[])));
        assert!(must_ask(true, &env(&["CODEX_HOME"])), "one of the two is still unknown");
        assert!(!must_ask(true, &env(&["TERM"])));
        assert!(!must_ask(true, &env(&["CLAUDE_CONFIG_DIR", "CODEX_HOME"])));
        assert!(!must_ask(false, &env(&[])));
    }

    #[test]
    fn only_absolute_paths_between_the_marks_count() {
        let m = MARK;
        assert_eq!(parse(&format!("Welcome!\n{m}/cfg/claude code\n{m}{m}")), vec![("CLAUDE_CONFIG_DIR", "/cfg/claude code".to_string())]);
        assert_eq!(parse(&format!("{m}relative\n{m}/cfg/codex\n{m}bye")), vec![("CODEX_HOME", "/cfg/codex".to_string())]);
        assert!(parse("").is_empty());
        assert!(parse(&format!("{m}/cut/of")).is_empty());
    }
}
