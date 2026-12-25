//! A subagent can have subagents. One that waits keeps everybody above it.
use collector::contracts::agent_event::EventSource;
use collector::contracts::snapshot::AgentState;
use collector::contracts::AgentEvent;
use collector::{Collector, FakeClock};
use serde_json::json;
use std::sync::Arc;

const NOW: u64 = 1_791_806_400_000;
fn hex(n: u32) -> String { format!("{n:032x}") }
fn event(kind: &str, id: u32, parent: Option<u32>) -> AgentEvent {
    serde_json::from_value(json!({"v":1,"agent":"claude","instance":hex(id),"parent":parent.map(hex),"root_id":hex(9),
        "account_id":null,"session_id":null,"turn_id":null,"request_id":null,"host":"cli","kind":kind,
        "source":"hook","confidence":"exact","t":NOW})).unwrap()
}

#[test]
fn a_waiting_grandchild_survives_a_quiet_main_session() {
    let clock = Arc::new(FakeClock::new(NOW));
    let mut collector = Collector::new(clock.clone(), 17);
    for e in [
        event("session_start", 1, None), event("turn_start", 1, None),
        event("session_start", 2, Some(1)), event("turn_start", 2, Some(1)),
        event("session_start", 3, Some(2)), event("needs_permission", 3, Some(2)),
    ] { collector.ingest(e).unwrap(); }
    for _ in 0..40 { clock.advance(60_000); collector.tick(); }
    let snapshot = collector.snapshot();
    assert_eq!(snapshot.attention.needs_you, 1);
    assert!(snapshot.agents.iter().any(|a| a.id == hex(3) && a.state == AgentState::NeedsYou));
    assert_eq!(snapshot.agents.len(), 3, "its parent and its main session stay with it");
}

/// Helpers run inside the process of their main session, so nobody can answer when that one is gone.
#[test]
fn a_waiting_child_ends_with_its_main_session() {
    let clock = Arc::new(FakeClock::new(NOW));
    let mut collector = Collector::new(clock.clone(), 17);
    for e in [
        event("session_start", 1, None), event("turn_start", 1, None),
        event("session_start", 2, Some(1)), event("turn_start", 2, Some(1)),
        event("needs_permission", 2, Some(1)),
        event("session_end", 1, None),
    ] { collector.ingest(e).unwrap(); }
    assert!(collector.snapshot().agents.is_empty());
}

#[test]
fn a_waiting_child_ends_with_the_process_of_its_main_session() {
    let clock = Arc::new(FakeClock::new(NOW));
    let mut collector = Collector::new(clock.clone(), 17);
    for e in [
        event("session_start", 1, None), event("turn_start", 1, None),
        event("session_start", 2, Some(1)), event("needs_permission", 2, Some(1)),
        event("process_down", 1, None),
    ] { collector.ingest(e).unwrap(); }
    clock.advance(100_000);
    collector.tick();
    assert!(collector.snapshot().agents.is_empty());
}

#[test]
fn a_waiting_grandchild_survives_a_finished_middle_helper() {
    let clock = Arc::new(FakeClock::new(NOW));
    let mut collector = Collector::new(clock.clone(), 17);
    for e in [
        event("session_start", 1, None), event("turn_start", 1, None),
        event("session_start", 2, Some(1)), event("turn_start", 2, Some(1)),
        event("session_start", 3, Some(2)), event("needs_permission", 3, Some(2)),
        event("session_end", 2, Some(1)),
    ] { collector.ingest(e).unwrap(); }
    let snapshot = collector.snapshot();
    assert_eq!(snapshot.attention.needs_you, 1);
    assert!(snapshot.agents.iter().any(|a| a.id == hex(3) && a.state == AgentState::NeedsYou));
    assert!(snapshot.agents.iter().any(|a| a.id == hex(1)), "the main session still stands above it");
    collector.ingest(event("session_end", 1, None)).unwrap();
    assert!(collector.snapshot().agents.is_empty(), "the end of the main session still reaches it");
}

#[test]
fn a_waiting_child_with_a_dead_process_ends_its_alert() {
    let clock = Arc::new(FakeClock::new(NOW));
    let mut collector = Collector::new(clock.clone(), 17);
    for e in [
        event("session_start", 1, None), event("turn_start", 1, None),
        event("session_start", 2, Some(1)), event("needs_permission", 2, Some(1)),
        event("process_down", 2, Some(1)),
    ] { collector.ingest(e).unwrap(); }
    clock.advance(100_000);
    collector.tick();
    let snapshot = collector.snapshot();
    assert_eq!(snapshot.attention.needs_you, 0);
    assert!(!snapshot.agents.iter().any(|a| a.id == hex(2)), "nobody can answer a question whose process is gone");
}

/// Silence is no proof of an end: when a helper goes on after a long command, its main session is listed again.
#[test]
fn a_helper_that_works_after_a_long_silence_has_its_main_session() {
    let clock = Arc::new(FakeClock::new(NOW));
    let mut collector = Collector::new(clock.clone(), 17);
    for e in [
        event("session_start", 1, None), event("turn_start", 1, None),
        event("session_start", 2, Some(1)), event("heartbeat", 2, Some(1)),
    ] { collector.ingest(e).unwrap(); }
    for _ in 0..35 { clock.advance(60_000); collector.tick(); }
    assert!(collector.snapshot().agents.is_empty(), "removed after 30 minutes of silence");
    collector.ingest(event("heartbeat", 2, Some(1))).unwrap();
    let snapshot = collector.snapshot();
    assert!(snapshot.agents.iter().any(|a| a.id == hex(1)), "the main session is listed again");
    assert!(snapshot.agents.iter().any(|a| a.id == hex(2) && a.state == AgentState::Working));
}

/// The registry ends a killed session, then the process list says that its process is gone.
#[test]
fn a_process_that_goes_after_its_session_ended_does_not_bring_it_back() {
    let clock = Arc::new(FakeClock::new(NOW));
    let mut collector = Collector::new(clock.clone(), 17);
    collector.ingest(event("session_start", 1, None)).unwrap();
    for (kind, source) in [("session_end", EventSource::Registry), ("process_down", EventSource::Process)] {
        let mut e = event(kind, 1, None);
        e.source = source;
        collector.ingest(e).unwrap();
    }
    assert!(collector.snapshot().agents.is_empty());
}

/// The entry of the main session is only there to show where a helper belongs. It must not take the last place.
#[test]
fn a_waiting_helper_gets_the_last_place_before_its_main_session() {
    let mut collector = Collector::new(Arc::new(FakeClock::new(NOW)), 17);
    for n in 100..163 { collector.ingest(event("session_start", n, None)).unwrap(); }
    collector.ingest(event("needs_permission", 2, Some(1))).unwrap();
    let snapshot = collector.snapshot();
    assert_eq!(snapshot.agents.len(), 64);
    assert!(snapshot.agents.iter().any(|a| a.id == hex(2) && a.state == AgentState::NeedsYou));
    let mut end = event("session_end", 1, None);
    end.source = EventSource::Registry;
    collector.ingest(end).unwrap();
    assert_eq!(collector.snapshot().attention.needs_you, 0, "the end of its main session still reaches it");
}

#[test]
fn a_rebuild_does_not_bring_back_a_main_session_that_ended() {
    let mut collector = Collector::new(Arc::new(FakeClock::new(NOW)), 17);
    for e in [
        event("session_start", 1, None), event("session_start", 2, Some(1)), event("needs_permission", 2, Some(1)),
        event("session_end", 1, None),
    ] { collector.ingest(e).unwrap(); }
    collector.rebuild(vec![event("heartbeat", 2, Some(1))]).unwrap();
    assert!(!collector.snapshot().agents.iter().any(|a| a.id == hex(1)));
}

/// The hook of the prompt was missing, another program's Stop hook blocked the stop, and the agent went on and asked.
#[test]
fn the_real_stop_counts_when_the_prompt_was_never_seen() {
    let mut collector = Collector::new(Arc::new(FakeClock::new(NOW)), 17);
    collector.ingest(event("session_start", 1, None)).unwrap();
    for (kind, waiting) in [("turn_end", 0), ("needs_permission", 1), ("turn_end", 0)] {
        let mut e = event(kind, 1, None);
        e.turn_id = Some(hex(7));
        collector.ingest(e).unwrap();
        assert_eq!(collector.snapshot().attention.needs_you, waiting, "{kind}");
    }
}
