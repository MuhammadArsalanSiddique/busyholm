//! The agent's folder changed after an install (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`), and what the record says when an
//! install fails. Temp folders only.
mod common;
use busyholm_contracts::install_manifest::InstallTarget;
use busyholm_installer::Component;
use common::*;
use std::path::{Path, PathBuf};

const OLD: &[u8] = b"{\n  \"model\": \"stand-in\",\n  \"statusLine\": { \"type\": \"command\", \"command\": \"echo mine\", \"padding\": 1 }\n}\n";
const NEW: &[u8] = b"{\n    \"theme\": \"dark\",\n    \"hooks\": { \"Stop\": [] }\n}\n";
const BOTH: [Component; 2] = [Component::ClaudeHooks, Component::ClaudeStatusline];

/// `parts` are installed, then the agents use other folders. Returns the old Claude settings file.
fn installed_then_moved(sb: &mut Sandbox, parts: &[Component]) -> PathBuf {
    sb.write_settings(OLD);
    sb.install(parts);
    let old = sb.settings();
    for (dir, name) in [(&mut sb.layout.claude_dir, "claude 2"), (&mut sb.layout.codex_dir, "codex 2"), (&mut sb.layout.opencode_dir, "opencode 2")] {
        *dir = sb.tmp.path().join(name);
        std::fs::create_dir_all(dir).unwrap();
    }
    sb.write_settings(NEW);
    old
}

fn refusal(sb: &Sandbox, parts: &[Component]) -> String {
    let before = (sb.manifest(), sb.read_settings());
    let err = sb.installer().plan_install(parts, &sb.sources).expect_err("this must be refused").to_string();
    assert_eq!((sb.manifest(), sb.read_settings()), before);
    err
}

/// Where each part is recorded.
fn recorded(sb: &Sandbox) -> Vec<(InstallTarget, PathBuf)> {
    let m = sb.manifest();
    m.entries.iter().filter(|e| e.target != InstallTarget::ShimBinary).map(|e| (e.target, PathBuf::from(&e.path))).collect()
}

#[test]
fn a_part_in_another_folder_has_to_be_disconnected_first() {
    for part in [Component::ClaudeHooks, Component::ClaudeStatusline, Component::CodexHooks, Component::OpencodePlugin] {
        let mut sb = sandbox();
        let old = installed_then_moved(&mut sb, &[part]);
        let connected = std::fs::read(&old).unwrap();
        let old_file = recorded(&sb)[0].1.clone();
        let err = refusal(&sb, &[part]);
        assert!(err.contains(&format!("still connected in {}", old_file.display())) && err.contains("disconnect"), "{err}");
        assert_eq!(std::fs::read(&old).unwrap(), connected);

        sb.disconnect(&[part]);
        assert_eq!(std::fs::read(&old).unwrap(), OLD, "the old file is as the user had it");
        assert!(old_file == old || !old_file.exists());
        sb.install(&[part]);
        assert_ne!(recorded(&sb)[0].1, old_file);
        sb.disconnect(&[]);
        assert_eq!(sb.read_settings(), NEW);
    }
}

#[test]
fn a_part_that_is_not_connected_anywhere_can_still_be_connected() {
    let mut sb = sandbox();
    let old = installed_then_moved(&mut sb, &[Component::ClaudeHooks]);
    sb.install(&[Component::ClaudeStatusline, Component::CodexHooks]);
    assert_eq!(recorded(&sb).iter().map(|r| r.1.clone()).collect::<Vec<_>>(), [old.clone(), sb.settings(), sb.layout.codex_hooks()]);
    sb.disconnect(&[]);
    assert_eq!((std::fs::read(&old).unwrap(), sb.read_settings()), (OLD.to_vec(), NEW.to_vec()));
}

#[test]
fn a_folder_that_is_away_can_be_disconnected_and_the_note_says_what_stays_there() {
    let mut sb = sandbox();
    let old = installed_then_moved(&mut sb, &BOTH);
    let (dir, away) = (old.parent().unwrap(), sb.tmp.path().join("away"));
    let connected = std::fs::read(&old).unwrap();
    std::fs::rename(dir, &away).unwrap();
    refusal(&sb, &BOTH);

    let plan = sb.disconnect(&[]);
    assert!(plan.notes.iter().any(|n| n.contains(old.to_str().unwrap()) && n.contains("still in it")), "{:?}", plan.notes);
    assert_eq!(recorded(&sb), []);
    sb.install(&BOTH);
    sb.disconnect(&[]);
    std::fs::rename(&away, dir).unwrap();
    assert_eq!((std::fs::read(&old).unwrap(), sb.read_settings()), (connected, NEW.to_vec()));
}

/// The old folder was copied, so the new file runs our helper around the user's own command. After the disconnect
/// nothing knows that command any more, and connecting would lose it at the next disconnect.
#[test]
fn a_copied_status_line_is_not_taken_for_ours() {
    let mut sb = sandbox();
    let old = installed_then_moved(&mut sb, &[Component::ClaudeHooks, Component::ClaudeStatusline, Component::CodexHooks]);
    std::fs::copy(&old, sb.settings()).unwrap();
    sb.disconnect(&BOTH);
    assert_eq!(std::fs::read(&old).unwrap(), OLD);
    let err = refusal(&sb, &[Component::ClaudeStatusline]);
    assert!(err.contains(sb.settings().to_str().unwrap()) && err.contains("your own"), "{err}");
}

#[cfg(unix)]
fn failed_install(sb: &Sandbox, locked: &Path, parts: &[Component]) {
    use std::os::unix::fs::PermissionsExt;
    let lock = |mode: u32| std::fs::set_permissions(locked, std::fs::Permissions::from_mode(mode)).unwrap();
    let plan = sb.installer().plan_install(parts, &sb.sources).unwrap();
    lock(0o500);
    let failed = sb.installer().apply(&plan);
    lock(0o700);
    assert!(failed.is_err());
}

#[cfg(unix)]
#[test]
fn a_file_that_could_not_be_written_is_not_recorded() {
    let sb = sandbox();
    sb.write_settings(OLD);
    failed_install(&sb, &sb.layout.claude_dir, &BOTH);
    assert_eq!((recorded(&sb), sb.read_settings()), (vec![], OLD.to_vec()));

    // What was connected before stays recorded.
    sb.install(&[Component::ClaudeHooks]);
    failed_install(&sb, &sb.layout.claude_dir, &[Component::ClaudeStatusline]);
    assert_eq!(recorded(&sb), [(InstallTarget::ClaudeHooks, sb.settings())]);
    sb.disconnect(&[]);
    assert_eq!(sb.read_settings(), OLD);
}

#[cfg(unix)]
#[test]
fn a_file_whose_folder_could_not_be_made_is_not_recorded() {
    let sb = sandbox();
    failed_install(&sb, &sb.layout.opencode_dir, &[Component::OpencodePlugin]);
    assert_eq!(recorded(&sb), []);
}

/// The same folder under another name is not another folder.
#[cfg(unix)]
#[test]
fn a_link_to_the_same_folder_changes_nothing() {
    let mut sb = sandbox();
    let link = sb.tmp.path().join("link");
    std::os::unix::fs::symlink(&sb.layout.claude_dir, &link).unwrap();
    sb.write_settings(OLD);
    sb.install(&[Component::ClaudeHooks]);
    let old = sb.settings();
    sb.layout.claude_dir = link;
    assert!(sb.installer().plan_install(&[Component::ClaudeHooks], &sb.sources).unwrap().is_noop());
    // A second part joins the first one, so both come out of the file together.
    sb.install(&[Component::ClaudeStatusline]);
    assert!(recorded(&sb).iter().all(|r| r.1 == old), "{:?}", recorded(&sb));
    sb.disconnect(&[]);
    assert_eq!(std::fs::read(&old).unwrap(), OLD);
}

/// The OpenCode plugin has a folder of its own, which can be missing while the agent's folder is there.
#[cfg(unix)]
#[test]
fn a_link_to_the_same_folder_counts_without_the_plugins_folder() {
    let mut sb = sandbox();
    let link = sb.tmp.path().join("link");
    std::os::unix::fs::symlink(&sb.layout.opencode_dir, &link).unwrap();
    sb.install(&[Component::OpencodePlugin]);
    std::fs::remove_dir_all(sb.layout.opencode_dir.join("plugins")).unwrap();
    sb.layout.opencode_dir = link;
    sb.install(&[Component::OpencodePlugin]);
    assert!(sb.layout.opencode_plugin().is_file());
}
