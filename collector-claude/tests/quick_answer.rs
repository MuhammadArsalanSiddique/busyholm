//! An alert closes when the user answers it or stops the turn within moments, while the hook that raised it
//! still outranks the session registry. No hook tells about either: a hook comes only when the allowed command
//! has ended, and none after Escape.
mod common;
use common::*;

use std::sync::Arc;

use busyholm_contracts::snapshot::AgentState;
use collector::{Adapter, AdapterContext, Clock, Collector, FakeClock, IdentityHasher};
use collector_claude::{ClaudeAdapter, ClaudeConfig};
use collector_claude::fsx::Fsx;
use serde_json::json;

/// A permission request, then `status` in the registry `after_ms` later: the state a minute after that.
fn a_minute_after(status: &str, after_ms: u64) -> AgentState {
    let scratch = Scratch::new("quick-answer");
    std::fs::create_dir_all(scratch.path().join("sessions")).unwrap();
    let clock = Arc::new(FakeClock::new(NOW));
    let ctx = AdapterContext { clock: clock.clone(), identities: IdentityHasher::new(collector::private_io::random().unwrap()) };
    let mut adapter = ClaudeAdapter::new(ClaudeConfig { root: scratch.path().into() }, Fsx::real());
    let mut collector = Collector::new(clock.clone(), 17);
    let registry = |status: serde_json::Value| {
        let mut entry = json!({"pid":41001,"sessionId":"synthetic-session","startedAt":NOW,"procStart":"a","kind":"interactive","entrypoint":"cli","statusUpdatedAt":clock.now_ms()});
        entry.as_object_mut().unwrap().extend(status.as_object().unwrap().clone());
        std::fs::write(scratch.path().join("sessions/41001.json"), entry.to_string()).unwrap();
    };
    let hook = |adapter: &mut ClaudeAdapter, collector: &mut Collector, body: serde_json::Value| {
        for event in adapter.map_hook(body.to_string().as_bytes(), &ctx).unwrap() { collector.ingest(event).unwrap(); }
    };
    let poll = |adapter: &mut ClaudeAdapter, collector: &mut Collector| {
        for event in adapter.poll(&ctx).unwrap() { collector.ingest(event).unwrap(); }
        collector.tick();
    };
    registry(json!({"status":"busy"}));
    poll(&mut adapter, &mut collector);
    hook(&mut adapter, &mut collector, json!({"hook_event_name":"UserPromptSubmit","session_id":"synthetic-session","prompt_id":"turn-a"}));
    clock.advance(6_000);
    hook(&mut adapter, &mut collector, json!({"hook_event_name":"PreToolUse","session_id":"synthetic-session","tool_name":"Bash","tool_use_id":"tool-a"}));
    hook(&mut adapter, &mut collector, json!({"hook_event_name":"PermissionRequest","session_id":"synthetic-session","tool_name":"Bash"}));
    clock.advance(500);
    registry(json!({"status":"waiting","waitingFor":"permission"}));
    poll(&mut adapter, &mut collector);
    assert_eq!(collector.snapshot().agents[0].state, AgentState::NeedsYou);
    clock.advance(after_ms);
    registry(json!({"status":status}));
    for _ in 0..60 {
        poll(&mut adapter, &mut collector);
        clock.advance(1_000);
    }
    collector.snapshot().agents[0].state
}

#[test]
fn a_permission_given_closes_the_alert_before_the_command_ends() {
    assert_eq!(a_minute_after("busy", 7_000), AgentState::Working);
    assert_eq!(a_minute_after("busy", 2_000), AgentState::Working, "answered within the hook's five seconds");
}

#[test]
fn escape_at_a_permission_request_closes_the_alert() {
    assert_eq!(a_minute_after("idle", 7_000), AgentState::YourTurn);
    assert_eq!(a_minute_after("idle", 1_000), AgentState::YourTurn, "stopped within the hook's five seconds");
}
