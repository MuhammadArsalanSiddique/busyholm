//! Claude Code sends nothing during a long command or a long thought. The collector calls such a turn over after
//! 90 s, but the agent goes on, and its next request must be seen.
mod common;
use common::*;

use std::sync::Arc;

use busyholm_contracts::snapshot::AgentState;
use collector::{Adapter, AdapterContext, Clock, Collector, CollectorOutput, FakeClock, IdentityHasher};
use collector_claude::{ClaudeAdapter, ClaudeConfig};
use collector_claude::fsx::Fsx;
use serde_json::{json, Value};

struct Run {
    scratch: Scratch,
    clock: Arc<FakeClock>,
    ctx: AdapterContext,
    adapter: ClaudeAdapter,
    collector: Collector,
    moments: Vec<String>,
}

impl Run {
    fn new() -> Run {
        let scratch = Scratch::new("after-silence");
        std::fs::create_dir_all(scratch.path().join("sessions")).unwrap();
        let clock = Arc::new(FakeClock::new(NOW));
        let ctx = AdapterContext { clock: clock.clone(), identities: IdentityHasher::new(collector::private_io::random().unwrap()) };
        let adapter = ClaudeAdapter::new(ClaudeConfig { root: scratch.path().into() }, Fsx::real());
        let collector = Collector::new(clock.clone(), 17);
        let mut run = Run { scratch, clock, ctx, adapter, collector, moments: Vec::new() };
        run.registry(json!({"status":"busy"}));
        run.hook("UserPromptSubmit", json!({"prompt_id":"turn-a"}));
        run.clock.advance(3_000); // a new session shows as starting for two seconds
        run
    }
    fn take(&mut self, events: Vec<busyholm_contracts::AgentEvent>) {
        for event in events {
            for out in self.collector.ingest(event).unwrap() {
                if let CollectorOutput::Moment(m) = out {
                    self.moments.push(serde_json::to_value(&m).unwrap()["kind"].as_str().unwrap().to_string());
                }
            }
        }
    }
    fn hook(&mut self, name: &str, mut body: Value) -> AgentState {
        body["hook_event_name"] = name.into();
        body["session_id"] = "synthetic-session".into();
        let events = self.adapter.map_hook(body.to_string().as_bytes(), &self.ctx).unwrap();
        self.take(events);
        self.clock.advance(100);
        self.state()
    }
    fn tool(&mut self, name: &str, tool: &str, id: &str) -> AgentState {
        self.hook(name, json!({"tool_name":tool,"tool_use_id":id}))
    }
    fn asks(&mut self, tool: &str) -> AgentState {
        self.hook("PermissionRequest", json!({"tool_name":tool}))
    }
    fn registry(&mut self, status: Value) -> AgentState {
        let mut entry = json!({"pid":41001,"sessionId":"synthetic-session","startedAt":NOW,"procStart":"a","kind":"interactive","entrypoint":"cli","statusUpdatedAt":self.clock.now_ms()});
        entry.as_object_mut().unwrap().extend(status.as_object().unwrap().clone());
        std::fs::write(self.scratch.path().join("sessions/41001.json"), entry.to_string()).unwrap();
        self.poll()
    }
    fn poll(&mut self) -> AgentState {
        let events = self.adapter.poll(&self.ctx).unwrap();
        self.take(events);
        self.collector.tick();
        self.clock.advance(1_000);
        self.state()
    }
    fn state(&self) -> AgentState {
        self.collector.snapshot().agents[0].state
    }
}

#[test]
fn a_request_after_a_long_command_is_seen() {
    let mut run = Run::new();
    // The next prompt is sent at once (it was queued), so the registry never shows the pause between the turns.
    run.poll();
    run.hook("Stop", json!({"prompt_id":"turn-a"}));
    run.hook("UserPromptSubmit", json!({"prompt_id":"turn-b"}));
    run.tool("PreToolUse", "Bash", "tool-a");
    for _ in 0..120 { run.poll(); }
    assert_eq!(run.state(), AgentState::YourTurn);
    assert_eq!(run.tool("PostToolUse", "Bash", "tool-a"), AgentState::Working);
    run.tool("PreToolUse", "Bash", "tool-b");
    assert_eq!(run.asks("Bash"), AgentState::NeedsYou);
    run.tool("PostToolUse", "Bash", "tool-b");
    assert_eq!(run.hook("Stop", json!({"prompt_id":"turn-b"})), AgentState::YourTurn);
    assert_eq!(run.moments, ["turn_end", "needs_you", "answered", "turn_end"]);
}

#[test]
fn a_subagent_that_asks_after_a_long_command_is_seen() {
    let mut run = Run::new();
    let child = |body: Value| { let mut body = body; body["agent_id"] = json!("child"); body };
    run.hook("SubagentStart", child(json!({})));
    run.hook("PreToolUse", child(json!({"tool_name":"Bash","tool_use_id":"tool-a"})));
    for _ in 0..100 { run.poll(); }
    run.hook("PreToolUse", child(json!({"tool_name":"Bash","tool_use_id":"tool-b"})));
    run.hook("PermissionRequest", child(json!({"tool_name":"Bash"})));
    let waiting: Vec<bool> = run.collector.snapshot().agents.iter().filter(|a| a.state == AgentState::NeedsYou).map(|a| a.parent.is_some()).collect();
    assert_eq!(waiting, [true]);
}

/// Another program's Stop hook can block the stop. Claude Code then goes on without a new prompt.
#[test]
fn a_request_after_a_blocked_stop_is_seen() {
    let mut run = Run::new();
    assert_eq!(run.hook("Stop", json!({"prompt_id":"turn-a"})), AgentState::YourTurn);
    run.tool("PreToolUse", "Bash", "tool-a");
    assert_eq!(run.asks("Bash"), AgentState::NeedsYou);
    assert_eq!(run.tool("PostToolUse", "Bash", "tool-a"), AgentState::Working);

    let mut run = Run::new();
    run.hook("Stop", json!({"prompt_id":"turn-a"}));
    assert_eq!(run.hook("Notification", json!({"notification_type":"permission_prompt"})), AgentState::YourTurn, "a late copy");
}

/// A request for network access has no hook of its own, only the notification. After a blocked stop a tool that
/// started shows that the agent went on, so the notification is no late copy.
#[test]
fn a_network_request_after_a_blocked_stop_is_seen() {
    let mut run = Run::new();
    run.hook("Stop", json!({"prompt_id":"turn-a"}));
    assert_eq!(run.tool("PreToolUse", "Bash", "tool-a"), AgentState::YourTurn);
    run.clock.advance(6_500);
    assert_eq!(run.hook("Notification", json!({"notification_type":"permission_prompt"})), AgentState::NeedsYou);
}

/// Any other notification must not reopen a turn that 90 s of silence ended (review finding 7: an
/// `auth_success` notification turned a silent turn back to working; main stays at your turn).
#[test]
fn a_notification_does_not_reopen_a_silent_turn() {
    let mut run = Run::new();
    run.poll();
    run.hook("Stop", json!({"prompt_id":"turn-a"}));
    run.hook("UserPromptSubmit", json!({"prompt_id":"turn-b"}));
    run.tool("PreToolUse", "Bash", "tool-a");
    for _ in 0..120 { run.poll(); }
    assert_eq!(run.state(), AgentState::YourTurn, "90 s without a hook ends the turn");
    assert_eq!(run.hook("Notification", json!({"notification_type":"auth_success"})), AgentState::YourTurn, "a notification is not activity");
    assert_eq!(run.tool("PreToolUse", "Bash", "tool-b"), AgentState::Working, "a tool hook still reopens the turn");
}

/// A network request can have no hook of its own. After a blocked stop its notification is the alert even
/// when the tool-start hook is missing.
#[test]
fn a_network_request_after_a_blocked_stop_is_seen_without_a_tool_start() {
    let mut run = Run::new();
    assert_eq!(run.hook("Stop", json!({"prompt_id":"turn-a"})), AgentState::YourTurn);
    run.clock.advance(6_500);
    assert_eq!(run.hook("Notification", json!({"notification_type":"permission_prompt"})), AgentState::NeedsYou);
}

/// The same when the tool-start hook arrives after the notification.
#[test]
fn a_network_request_is_seen_when_the_tool_start_is_late() {
    let mut run = Run::new();
    assert_eq!(run.hook("Stop", json!({"prompt_id":"turn-a"})), AgentState::YourTurn);
    run.clock.advance(6_500);
    assert_eq!(run.hook("Notification", json!({"notification_type":"permission_prompt"})), AgentState::NeedsYou);
    assert_eq!(run.tool("PreToolUse", "Bash", "tool-a"), AgentState::NeedsYou, "the tool start must not answer it");
}

/// A Stop that was blocked, a request, a refusal, and then the real Stop of the same turn. Without a registry file
/// only that Stop says that nobody waits any more.
#[test]
fn the_real_stop_after_a_blocked_one_ends_the_alert_without_a_registry() {
    let mut run = Run::new();
    std::fs::remove_file(run.scratch.path().join("sessions/41001.json")).unwrap();
    run.hook("Stop", json!({"prompt_id":"turn-a"}));
    run.tool("PreToolUse", "Bash", "tool-a");
    assert_eq!(run.asks("Bash"), AgentState::NeedsYou);
    assert_eq!(run.hook("Stop", json!({"prompt_id":"turn-a"})), AgentState::YourTurn);
}

/// The notification about the request of a helper can come without its `agent_id`. The main agent is done and does
/// not wait itself.
#[test]
fn the_notification_of_a_waiting_helper_is_no_alert_of_a_finished_main_agent() {
    let mut run = Run::new();
    run.hook("SubagentStart", json!({"agent_id":"child"}));
    run.hook("Stop", json!({"prompt_id":"turn-a"}));
    run.hook("PreToolUse", json!({"agent_id":"child","tool_name":"Bash","tool_use_id":"tool-a"}));
    run.hook("PermissionRequest", json!({"agent_id":"child","tool_name":"Bash"}));
    run.clock.advance(6_000);
    run.hook("Notification", json!({"notification_type":"permission_prompt"}));
    assert_eq!(run.collector.snapshot().attention.needs_you, 1, "only the helper waits");
    run.hook("PostToolUse", json!({"agent_id":"child","tool_name":"Bash","tool_use_id":"tool-a"}));
    assert_eq!(run.collector.snapshot().attention.needs_you, 0);
}
