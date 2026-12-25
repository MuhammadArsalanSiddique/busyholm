//! Codex runs tool calls in parallel and its `PermissionRequest` hook has no `tool_use_id`
//! (codex-rs/hooks/src/schema.rs), so the end of one call must not close the alert of another.
//! A hook inside a subagent carries the parent's `session_id` and the subagent's own `agent_id`.
//! A real `CodexAdapter` feeds a real `Collector`. Synthetic ids only.
use std::sync::Arc;
use collector::{Adapter, AdapterContext, Collector, FakeClock, IdentityHasher};
use collector::contracts::{common::Tool, snapshot::AgentState};
use collector_codex::{CodexAdapter, RolloutStream};
use serde_json::{json, Value};

const NOW: u64 = 1_791_806_400_000;

struct Run { clock: Arc<FakeClock>, ctx: AdapterContext, core: Collector, adapter: CodexAdapter, stream: RolloutStream }

impl Run {
    fn new() -> Self {
        let clock = Arc::new(FakeClock::new(NOW));
        let ctx = AdapterContext { clock: clock.clone(), identities: IdentityHasher::new(collector::private_io::random().unwrap()) };
        let core = Collector::new(clock.clone(), 1);
        let mut run = Self { clock, ctx, core, adapter: CodexAdapter::new(), stream: RolloutStream::default() };
        run.log("session_meta", json!({"id": "main", "source": "cli"}));
        run.hook("UserPromptSubmit", json!({"turn_id": "turn-1"}));
        run.clock.advance(3_000); // a new session shows as starting for two seconds
        run
    }
    fn hook(&mut self, name: &str, mut body: Value) -> AgentState {
        body["hook_event_name"] = json!(name);
        body["session_id"] = json!("main");
        for event in self.adapter.map_hook(&serde_json::to_vec(&body).unwrap(), &self.ctx).unwrap() { self.core.ingest(event).unwrap(); }
        self.clock.advance(100);
        self.state("main")
    }
    fn log(&mut self, kind: &str, payload: Value) -> AgentState {
        let line = serde_json::to_vec(&json!({"timestamp": NOW, "type": kind, "payload": payload})).unwrap();
        for event in self.adapter.decode_record(&mut self.stream, &line, &self.ctx).unwrap() { self.core.ingest(event).unwrap(); }
        self.state("main")
    }
    fn tool(&mut self, name: &str, id: &str) -> AgentState { self.hook(name, json!({"tool_name": "Bash", "tool_use_id": id})) }
    fn asks(&mut self) -> AgentState { self.hook("PermissionRequest", json!({"tool_name": "Bash"})) }
    fn state(&self, thread: &str) -> AgentState {
        let id = self.ctx.instance(Tool::Codex, thread);
        self.core.snapshot().agents.iter().find(|a| a.id == id).expect("known thread").state
    }
}

#[test]
fn answering_one_of_two_permission_requests_keeps_the_agent_waiting() {
    let mut run = Run::new();
    run.tool("PreToolUse", "a");
    run.tool("PreToolUse", "b");
    run.asks();
    assert_eq!(run.asks(), AgentState::NeedsYou);
    run.clock.advance(20_000);
    assert_eq!(run.tool("PostToolUse", "a"), AgentState::NeedsYou, "the second command still waits");
    assert_eq!(run.tool("PostToolUse", "b"), AgentState::Working);
}

/// A refused or failed call has no PostToolUse hook (codex-rs/core/src/tools/registry.rs).
#[test]
fn a_refused_call_does_not_hold_the_alert() {
    let mut run = Run::new();
    run.tool("PreToolUse", "a");
    run.tool("PreToolUse", "b");
    run.asks();
    run.asks();
    run.clock.advance(6_000);
    let done = json!({"type": "item_completed", "item": {"type": "CommandExecution", "id": "a", "status": "declined"}});
    assert_eq!(run.log("event_msg", done), AgentState::NeedsYou, "the second command still waits");
    assert_eq!(run.tool("PostToolUse", "b"), AgentState::Working);
    // An older rollout does not tell about the refusal; the next call that ends does.
    run.tool("PreToolUse", "c");
    assert_eq!(run.asks(), AgentState::NeedsYou);
    run.clock.advance(5_000);
    run.tool("PreToolUse", "d");
    assert_eq!(run.tool("PostToolUse", "d"), AgentState::Working);
}

#[test]
fn a_request_inside_a_subagent_is_the_subagents() {
    let mut run = Run::new();
    for agent in ["child-1", "child-2"] { run.hook("SubagentStart", json!({"agent_id": agent})); }
    run.clock.advance(3_000);
    for agent in ["child-1", "child-2"] {
        run.hook("PreToolUse", json!({"agent_id": agent, "tool_name": "Bash", "tool_use_id": agent}));
        run.hook("PermissionRequest", json!({"agent_id": agent, "tool_name": "Bash"}));
    }
    assert_eq!(run.core.snapshot().attention.needs_you, 2);
    assert_ne!(run.state("main"), AgentState::NeedsYou);
    run.hook("PostToolUse", json!({"agent_id": "child-1", "tool_name": "Bash", "tool_use_id": "child-1"}));
    assert_eq!((run.state("child-1"), run.state("child-2")), (AgentState::Working, AgentState::NeedsYou));
    // One that is stopped while it waits takes its alert with it.
    run.hook("SubagentStop", json!({"agent_id": "child-2"}));
    assert_eq!(run.core.snapshot().attention.needs_you, 0);
}

/// A waiting subagent must not be lost when its main session is quiet: the silence deadline removed the main
/// session and `remove` took every child with it, also one in needs_you (review finding 1).
#[test]
fn a_waiting_subagent_survives_a_quiet_main_session() {
    let mut run = Run::new();
    run.hook("SubagentStart", json!({"agent_id": "child-1"}));
    run.hook("PermissionRequest", json!({"agent_id": "child-1", "tool_name": "Bash"}));
    assert_eq!(run.state("child-1"), AgentState::NeedsYou);
    // The main session sends nothing while it waits for its subagent.
    for _ in 0..40 { run.clock.advance(60_000); run.core.tick(); }
    let snapshot = run.core.snapshot();
    assert_eq!(snapshot.attention.needs_you, 1, "the subagent's alert survives 40 minutes of silence");
    assert_eq!(snapshot.agents.len(), 2, "neither the main session nor its subagent is dropped");
    assert_eq!(run.state("child-1"), AgentState::NeedsYou);
}

/// A hook of a subagent is also activity of its main session, which sends nothing while the child works
/// (review finding 2: the main session showed "unknown" from about minute 20).
#[test]
fn a_working_subagent_keeps_its_main_session_working() {
    let mut run = Run::new();
    run.hook("SubagentStart", json!({"agent_id": "child-1"}));
    // The subagent works for 45 minutes; the main session sends nothing of its own.
    for _ in 0..45 {
        run.clock.advance(60_000);
        run.hook("PreToolUse", json!({"agent_id": "child-1", "tool_name": "Bash", "tool_use_id": "call-1"}));
    }
    let id = run.ctx.instance(Tool::Codex, "main");
    let main = run.core.snapshot().agents.iter().find(|a| a.id == id).map(|a| a.state);
    assert_eq!(main, Some(AgentState::Working), "the child's hooks count as the main session's activity");
}

/// Another program's Stop hook blocked the stop, Codex went on and asked, and the person pressed Esc. The end has the
/// same turn id as the blocked stop and still counts.
#[test]
fn an_interrupt_after_a_blocked_stop_ends_the_alert() {
    let mut run = Run::new();
    run.hook("Stop", json!({"turn_id": "turn-1"}));
    run.hook("PreToolUse", json!({"turn_id": "turn-1", "tool_name": "Bash", "tool_use_id": "a"}));
    assert_eq!(run.hook("PermissionRequest", json!({"turn_id": "turn-1", "tool_name": "Bash"})), AgentState::NeedsYou);
    assert_eq!(run.hook("Interrupt", json!({"turn_id": "turn-1"})), AgentState::YourTurn);
}
