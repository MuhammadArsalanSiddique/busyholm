//! The installer ignores a relative `CLAUDE_CONFIG_DIR` or `CODEX_HOME` and edits the default folder. The collector
//! must watch that same folder, not one next to wherever Busyholm was started.
use sidecar::Roots;

#[test]
fn a_relative_folder_gives_the_default_and_an_absolute_one_is_kept_as_written() {
    let default = Roots::from_env_with(&|_| None);
    let relative = Roots::from_env_with(&|_| Some("relative/dir".into()));
    assert!(default.claude.is_some(), "this test needs a home folder");
    assert_eq!(relative.claude, default.claude);
    assert_eq!(relative.codex_sessions, default.codex_sessions);

    let base = std::env::temp_dir().join("agent home ");
    let absolute = Roots::from_env_with(&|_| Some(base.to_str().unwrap().into()));
    assert_eq!(absolute.claude, Some(base.clone()));
    assert_eq!(absolute.codex_sessions, Some(base.join("sessions")));
}
