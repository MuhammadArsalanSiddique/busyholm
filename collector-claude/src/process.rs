//! Claude process matcher and up/down tracker (executable paths only, never arguments).

use std::collections::{HashMap, HashSet};

use busyholm_contracts::agent_event::{EventKind, EventSource};
use busyholm_contracts::common::{Confidence, Host, InstanceId};

use crate::pending::Draft;
use crate::{Env, PendingEvent};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcInfo {
    pub pid: u32,
    /// Process start as `ps -o lstart` prints it; equals the registry `procStart`.
    pub start: String,
    /// Executable path (never the argument list).
    pub exe: String,
}

/// Is this executable a Claude Code session process? `Some(host)` if so.
///
/// Measured on macOS (research 4): the terminal binary lives under
/// `~/.local/share/claude/versions/`, the Desktop-hosted one under
/// `.../Application Support/Claude/claude-code/<version>/<hash>/claude.app/Contents/MacOS/claude`.
/// The `.exe` and Linux/Windows path shapes are derived, not measured.
pub fn match_claude_process(exe: &str) -> Option<Host> {
    let norm = exe.replace('\\', "/");
    let comps: Vec<&str> = norm.split('/').filter(|c| !c.is_empty()).collect();
    let name = *comps.last()?;
    let is_claude_name = name == "claude" || name.eq_ignore_ascii_case("claude.exe");

    if is_claude_name
        && comps.windows(2).any(|w| w[0].eq_ignore_ascii_case("claude") && w[1] == "claude-code")
    {
        return Some(Host::Desktop);
    }
    let n = comps.len();
    if n >= 4 && comps[n - 2] == "versions" && comps[n - 3] == "claude" && comps[n - 4] == "share" {
        return Some(Host::Cli);
    }
    if is_claude_name && n >= 3 && comps[n - 2] == "bin" && comps[n - 3] == ".local" {
        return Some(Host::Cli);
    }
    None
}


/// Whether two `lstart` strings can be the same process start. A time-zone change moves the printed
/// civil time by a zone offset (today always a quarter-hour step); a reused pid almost always has a
/// different minute or second. In another language only the time of day can be read, so only that is compared.
/// Anything without a time of day is simply different.
pub fn same_process_start(recorded: &str, seen: &str) -> bool {
    if recorded == seen {
        return true;
    }
    let (Some(a), Some(b)) = (lstart_ms(recorded), lstart_ms(seen)) else {
        let (Some(a), Some(b)) = (time_of_day(recorded), time_of_day(seen)) else { return false };
        return a.abs_diff(b) % (15 * 60) == 0;
    };
    let diff = a.abs_diff(b);
    diff <= 26 * 3_600_000 && diff % (15 * 60_000) == 0
}

/// Seconds since midnight, from the first `HH:MM:SS`.
fn time_of_day(s: &str) -> Option<u32> {
    s.split_whitespace().find_map(|part| {
        let t: Vec<u8> = part.split(':').map(|n| n.parse().ok()).collect::<Option<_>>()?;
        (t.len() == 3).then(|| (u32::from(t[0]) * 60 + u32::from(t[1])) * 60 + u32::from(t[2]))
    })
}

fn lstart_ms(s: &str) -> Option<u64> {
    let parts: Vec<_> = s.split_whitespace().collect();
    if parts.len() != 5 {
        return None;
    }
    let month = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
        .iter().position(|m| *m == parts[1])? as i64 + 1;
    let day: i64 = parts[2].parse().ok()?;
    let year: i64 = parts[4].parse().ok()?;
    let time: Vec<_> = parts[3].split(':').collect();
    if time.len() != 3 {
        return None;
    }
    let hour: i64 = time[0].parse().ok()?;
    let minute: i64 = time[1].parse().ok()?;
    let second: i64 = time[2].parse().ok()?;
    if !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    // Days from the civil date, after Howard Hinnant's algorithm; the time zone is unknown by design.
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let ms = (((days * 24 + hour) * 60 + minute) * 60 + second) * 1_000;
    u64::try_from(ms).ok()
}

/// Could this program be a Claude? Wider than `match_claude_process`: an npm install runs under `node`, and Homebrew
/// puts the binary in a folder of its own. Used where taking a Claude for another program would lose an alert.
pub fn may_be_claude(exe: &str) -> bool {
    let norm = exe.replace('\\', "/");
    let name = norm.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    match_claude_process(exe).is_some() || name.is_empty() || name.starts_with("claude") || matches!(name, "node" | "nodejs" | "bun" | "deno")
}

#[derive(Debug, Default)]
pub struct ProcessTracker {
    known: HashMap<(u32, String), InstanceId>,
}

impl ProcessTracker {
    pub fn new() -> ProcessTracker {
        ProcessTracker::default()
    }

    /// Diff a process snapshot. `resolve(pid, start)` returns the session instance when the
    /// registry knows that process; otherwise the event uses a process-only instance, which
    /// is retired (process_down) as soon as the registry claims the process.
    pub fn observe(
        &mut self,
        procs: &[ProcInfo],
        resolve: &dyn Fn(u32, &str) -> Option<InstanceId>,
        env: &Env,
    ) -> Vec<PendingEvent> {
        let mut events = Vec::new();
        let mut seen: HashSet<(u32, String)> = HashSet::new();
        let ev = |kind: EventKind, conf: Confidence, inst: &InstanceId, host: Host| {
            Draft::new(env, kind, EventSource::Process, conf, inst.clone(), host).done()
        };

        for p in procs {
            let Some(host) = match_claude_process(&p.exe) else { continue };
            let key = (p.pid, p.start.clone());
            seen.insert(key.clone());
            let resolved = resolve(p.pid, &p.start);
            match self.known.get(&key).cloned() {
                None => {
                    let inst = resolved.unwrap_or_else(|| env.scoped("proc", &format!("{}:{}", p.pid, p.start)));
                    events.push(ev(EventKind::ProcessUp, Confidence::Exact, &inst, host));
                    self.known.insert(key, inst);
                }
                Some(cur) => {
                    if let Some(r) = resolved {
                        if r != cur {
                            events.push(ev(EventKind::ProcessDown, Confidence::Inferred, &cur, host));
                            events.push(ev(EventKind::ProcessUp, Confidence::Exact, &r, host));
                            self.known.insert(key, r);
                        }
                    }
                }
            }
        }

        let mut vanished: Vec<(u32, String)> = self.known.keys().filter(|k| !seen.contains(*k)).cloned().collect();
        vanished.sort();
        for key in vanished {
            let Some(inst) = self.known.remove(&key) else { continue };
            // The session may still be open in another terminal.
            if !self.known.values().any(|other| *other == inst) {
                events.push(ev(EventKind::ProcessDown, Confidence::Exact, &inst, Host::Other));
            }
        }
        events
    }
}
