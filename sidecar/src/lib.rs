//! The live collector: the WP-03 service wired to the real adapters.
//!
//! `collector` (WP-03) cannot depend on the adapters (they depend on it), so this crate is where the
//! `AdapterRouter` is assembled: Claude Code (WP-04) and Codex (WP-05). The shim POSTs the allowlisted hook
//! body with `X-Busyholm-Agent`; the router sends it to that adapter's `map_hook`. The same router is
//! rebuilt from at start and polled by the service loop, so registry, transcript, rollout and process
//! signals flow into the same state machine as the hooks.
use collector::{adapter_context, Adapter, AdapterContext, AdapterError, AdapterRouter, Clock, CollectorOutput, EventBus, HookMapper, ServiceConfig};
use collector::contracts::{common::Tool, AgentEvent};
use collector_claude::adapter::{ClaudeAdapter, ClaudeConfig};
use collector_claude::fsx::Fsx;
use collector_codex::CodexAdapter;
use collector_wp06::{procscan::classify, ProcessSource};
use std::{io, path::{Path, PathBuf}, sync::Arc, time::SystemTime};

/// A process start time (ms since the epoch) the way `ps -o lstart` prints it in local time, which is what Claude
/// Code writes as `procStart` in its session registry.
pub fn lstart(start_ms: u64) -> String {
    let milliseconds = (start_ms).min(253_402_300_799_999) as i64;
    jiff::Timestamp::from_millisecond(milliseconds)
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime("%a %b %e %H:%M:%S %Y")
        .to_string()
}

/// How often a fresh snapshot is taken when nothing in the registry changed (SPEC 5.6).
const SCAN_MS: u64 = 5_000;
/// Registry files (`<pid>.json`) and their modification times; nothing inside them is read here.
type Listing = Vec<(String, Option<SystemTime>)>;
fn registry_listing(dir: &Path) -> Listing {
    let mut out: Listing = std::fs::read_dir(dir).map(|d| d.flatten().filter_map(|e| {
        let name = e.file_name().to_str()?.to_owned();
        let pid = name.strip_suffix(".json")?;
        (!pid.is_empty() && pid.len() <= 10 && pid.bytes().all(|b| b.is_ascii_digit())).then_some(())?;
        Some((name, e.metadata().ok().and_then(|m| m.modified().ok())))
    }).take(256).collect()).unwrap_or_default();
    out.sort();
    out
}

/// The Claude adapter plus the process scanner (review r1 H5): process snapshots give the adapter positive
/// evidence that a session's process is gone, so a killed agent's alert does not stay forever.
///
/// Once the adapter has a snapshot it treats every registry process missing from it as dead, so a snapshot older
/// than a registry entry would mark a session that just started as a crash leftover for good. The snapshot is
/// therefore refreshed every 5 s AND whenever the registry folder's listing changed (a file added, removed or
/// rewritten), always before the adapter reads the registry in the same poll. A failed snapshot is never evidence:
/// the previous one stays, and if the registry changed meanwhile the adapter's poll is skipped until a scan works.
pub struct ClaudeWithProcesses {
    inner: ClaudeAdapter,
    source: Option<Box<dyn ProcessSource>>,
    registry: PathBuf,
    scanned_at: Option<u64>,
    listing: Listing,
}

/// The Claude adapter for `cfg`, fed by `source` (`None`: no process evidence, every registry process counts as alive).
pub fn claude_adapter(cfg: ClaudeConfig, source: Option<Box<dyn ProcessSource>>) -> ClaudeWithProcesses {
    let registry = cfg.root.join("sessions");
    ClaudeWithProcesses { inner: ClaudeAdapter::new(cfg, Fsx::real()), source, registry, scanned_at: None, listing: Vec::new() }
}

impl ClaudeWithProcesses {
    /// Hands the adapter a fresh snapshot when one is due. False when the adapter must not read the registry now.
    fn refresh(&mut self, ctx: &AdapterContext, force: bool) -> bool {
        let Some(source) = self.source.as_mut() else { return true };
        let listing = registry_listing(&self.registry);
        let now = ctx.clock.monotonic_ms();
        let changed = listing != self.listing;
        if !force && !changed && self.scanned_at.is_some_and(|at| now.saturating_sub(at) < SCAN_MS) { return true; }
        // No registered session: the filtered snapshot would be empty anyway, so skip the process scan (it is most of
        // the idle CPU cost).
        if listing.is_empty() {
            self.inner.core_mut().set_processes(Vec::new());
            self.scanned_at = Some(now);
            self.listing = listing;
            return true;
        }
        match source.snapshot() {
            Ok(procs) => {
                // Only processes this root's registry names: they are what the evidence is about, and a Claude
                // process of another config folder (or one not registered yet) must not become a resident here.
                let pids: Vec<&str> = listing.iter().filter_map(|(name, _)| name.strip_suffix(".json")).collect();
                let procs = procs.into_iter().filter(|p| pids.contains(&p.pid.to_string().as_str())).map(|p| collector_claude::process::ProcInfo { pid: p.pid, start: lstart(p.start_ms), exe: p.path.unwrap_or_default() }).collect();
                self.inner.core_mut().set_processes(procs);
                self.scanned_at = Some(now);
                self.listing = listing;
                true
            }
            // No snapshot yet: the adapter still assumes alive, which is safe. With an old one, a changed registry
            // must wait for a scan that works.
            Err(_) => self.scanned_at.is_none() || !changed,
        }
    }
}

impl Adapter for ClaudeWithProcesses {
    fn tool(&self) -> Tool { Tool::Claude }
    fn map_hook(&mut self, body: &[u8], ctx: &AdapterContext) -> Result<Vec<AgentEvent>, AdapterError> { self.inner.map_hook(body, ctx) }
    fn rebuild(&mut self, ctx: &AdapterContext) -> Result<Vec<AgentEvent>, AdapterError> {
        self.refresh(ctx, true);
        self.inner.rebuild(ctx)
    }
    fn poll(&mut self, ctx: &AdapterContext) -> Result<Vec<AgentEvent>, AdapterError> {
        if !self.refresh(ctx, false) { return Ok(Vec::new()); }
        self.inner.poll(ctx)
    }
}

/// The Codex adapter plus the process scanner. Codex has no registry of its sessions, so the only evidence is that no
/// Codex process runs any more: a killed Codex sends no hook, and its alert would stay for ever. Scans only while an
/// alert is open, and only believes an absence after a Codex process was seen (it may run under another name).
pub struct CodexWithProcesses {
    inner: CodexAdapter,
    source: Option<Box<dyn ProcessSource>>,
    scanned_at: Option<u64>,
    seen: bool,
    missing: u8,
}

pub fn codex_adapter(inner: CodexAdapter, source: Option<Box<dyn ProcessSource>>) -> CodexWithProcesses {
    CodexWithProcesses { inner, source, scanned_at: None, seen: false, missing: 0 }
}

impl CodexWithProcesses {
    /// True when the Codex that waits for an answer is gone: two scans in a row without any Codex process.
    fn gone(&mut self, ctx: &AdapterContext) -> bool {
        let Some(source) = self.source.as_mut() else { return false };
        if !self.inner.waiting() {
            // Nothing waits: a Codex seen earlier says nothing about a later one, which may run under a name the
            // scanner does not know (review: an alert was ended 15 s after a `codex` seen hours before).
            self.seen = false;
            self.missing = 0;
            return false;
        }
        let now = ctx.clock.monotonic_ms();
        if self.scanned_at.is_some_and(|at| now.saturating_sub(at) < SCAN_MS) { return false; }
        self.scanned_at = Some(now);
        let Ok(procs) = source.snapshot() else { return false };
        if procs.iter().any(|p| classify(p).is_some_and(|m| m.tool == Tool::Codex)) {
            self.seen = true;
            self.missing = 0;
        } else if self.seen {
            self.missing += 1;
        }
        self.missing >= 2
    }
}

impl Adapter for CodexWithProcesses {
    fn tool(&self) -> Tool { Tool::Codex }
    fn set_waker(&mut self, waker: collector::Waker) { self.inner.set_waker(waker); }
    fn map_hook(&mut self, body: &[u8], ctx: &AdapterContext) -> Result<Vec<AgentEvent>, AdapterError> { self.inner.map_hook(body, ctx) }
    fn rebuild(&mut self, ctx: &AdapterContext) -> Result<Vec<AgentEvent>, AdapterError> { self.inner.rebuild(ctx) }
    fn poll(&mut self, ctx: &AdapterContext) -> Result<Vec<AgentEvent>, AdapterError> {
        let mut events = self.inner.poll(ctx)?;
        if self.gone(ctx) {
            self.missing = 0;
            events.extend(self.inner.all_gone(ctx));
        }
        Ok(events)
    }
}

/// The OS process list, where Claude Code's registry `procStart` format is verified to match ours: macOS
/// (`ps -o lstart`, checked by `h5_lstart_matches_ps_for_this_process`). Elsewhere the format is unverified and a
/// mismatch would end every live session, so no snapshot is supplied and processes count as alive (as before).
pub fn system_process_source() -> Option<Box<dyn ProcessSource>> {
    if cfg!(target_os = "macos") { Some(collector_wp06::procscan::system_source()) } else { None }
}

/// Where the agents keep their data. `None` skips that adapter (its hooks are then rejected with 400).
#[derive(Clone, Debug, Default)]
pub struct Roots {
    pub claude: Option<PathBuf>,
    /// The Codex SESSIONS folder (`<CODEX_HOME or ~/.codex>/sessions`), not the Codex home itself.
    pub codex_sessions: Option<PathBuf>,
}

impl Roots {
    /// `CLAUDE_CONFIG_DIR` else `~/.claude`; `CODEX_HOME` else `~/.codex`, plus `sessions`. A relative or empty
    /// value is ignored, as the installer does.
    pub fn from_environment() -> Roots {
        Roots::from_env_with(&|k| std::env::var(k).ok())
    }
    /// The same, with the two variables looked up by the caller.
    pub fn from_env_with(get: &dyn Fn(&str) -> Option<String>) -> Roots {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
        let claude = home.as_deref().map(|h| ClaudeConfig::resolve(h, get("CLAUDE_CONFIG_DIR").as_deref()).root);
        let codex_home = get("CODEX_HOME").map(PathBuf::from).filter(|p| p.is_absolute())
            .or_else(|| home.map(|h| h.join(".codex")));
        Roots { claude, codex_sessions: codex_home.map(|h| h.join("sessions")) }
    }
}

/// Registers the adapters whose roots exist. A root that cannot be watched leaves that adapter out; it never
/// stops the others. Claude hooks only need the data root to exist; Codex watches the sessions folder when it
/// exists, and otherwise maps hooks and starts watching once the folder is created.
pub fn build_router(ctx: collector::AdapterContext, roots: &Roots) -> AdapterRouter {
    let mut router = AdapterRouter::new(ctx);
    if let Some(root) = &roots.claude {
        let _ = router.register(Box::new(claude_adapter(ClaudeConfig { root: root.clone() }, system_process_source())));
    }
    if let Some(root) = &roots.codex_sessions {
        // A missing sessions folder still gets a provisional connector that maps hooks and attaches the rollout
        // watch when the folder appears, with the same root_id (review r1 M4).
        if let Ok(adapter) = CodexAdapter::watch_or_wait(root) {
            let _ = router.register(Box::new(codex_adapter(adapter, system_process_source())));
        }
    }
    router
}

/// Runs the service until `bus` receives a shutdown. Blocks. The receiver and the service loop share one router.
pub fn run(
    data_dir: PathBuf, seed: u32, roots: &Roots, clock: Arc<dyn Clock>, bus: EventBus,
    output: impl FnMut(CollectorOutput) -> io::Result<()>,
) -> io::Result<()> {
    let ctx = adapter_context(&data_dir, clock.clone())?;
    let router = Arc::new(build_router(ctx, roots));
    let mapper: Arc<dyn HookMapper> = router.clone();
    let mut config = ServiceConfig::new(data_dir);
    config.seed = seed;
    config.router = Some(router);
    config.booted_at = collector::booted_at();
    collector::run_service(config, bus, clock, mapper, output)
}
