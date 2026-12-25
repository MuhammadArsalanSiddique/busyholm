//! Several tools can wait or run at the same time (parallel tool calls). A `PermissionRequest` hook has no
//! `tool_use_id` (code.claude.com/docs/en/hooks), so the end of one tool must not close the alert of another.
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
        let scratch = Scratch::new("two-requests");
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
fn answering_one_of_two_permission_requests_keeps_the_agent_waiting() {
    let mut run = Run::new();
    run.tool("PreToolUse", "WebFetch", "tool-a");
    run.tool("PreToolUse", "WebFetch", "tool-b");
    run.asks("WebFetch");
    assert_eq!(run.asks("WebFetch"), AgentState::NeedsYou);
    run.registry(json!({"status":"waiting","waitingFor":"permission"}));
    run.clock.advance(20_000);
    assert_eq!(run.tool("PostToolUse", "WebFetch", "tool-a"), AgentState::NeedsYou, "tool-b still waits for its answer");
    assert_eq!(run.tool("PostToolUse", "WebFetch", "tool-b"), AgentState::Working);
    assert_eq!(run.moments.iter().filter(|m| *m == "answered").count(), 1);
}

#[test]
fn a_tool_that_needed_no_permission_does_not_answer_for_the_one_that_does() {
    for (event, tool) in [("PostToolUse", "Read"), ("PostToolUseFailure", "Read"), ("PermissionDenied", "Read"), ("PostToolUse", "Bash")] {
        let mut run = Run::new();
        run.tool("PreToolUse", tool, "tool-a");
        run.tool("PreToolUse", "Bash", "tool-b");
        assert_eq!(run.asks("Bash"), AgentState::NeedsYou);
        assert_eq!(run.tool(event, tool, "tool-a"), AgentState::NeedsYou, "{event} of {tool}");
        assert_eq!(run.tool("PostToolUse", "Bash", "tool-b"), AgentState::Working);
    }
}

#[test]
fn a_question_and_a_permission_request_both_have_to_be_answered() {
    let mut run = Run::new();
    run.tool("PreToolUse", "Bash", "tool-a");
    run.tool("PreToolUse", "AskUserQuestion", "tool-b");
    assert_eq!(run.asks("Bash"), AgentState::NeedsYou);
    assert_eq!(run.tool("PostToolUse", "Bash", "tool-a"), AgentState::NeedsYou, "the question is still open");
    assert_eq!(run.tool("PostToolUse", "AskUserQuestion", "tool-b"), AgentState::Working);
}

#[test]
fn a_question_answered_first_leaves_the_permission_request_open() {
    let mut run = Run::new();
    run.tool("PreToolUse", "Bash", "tool-a");
    run.asks("Bash");
    assert_eq!(run.tool("PreToolUse", "AskUserQuestion", "tool-b"), AgentState::NeedsYou);
    assert_eq!(run.tool("PostToolUse", "AskUserQuestion", "tool-b"), AgentState::NeedsYou, "the command still waits");
    assert_eq!(run.tool("PostToolUse", "Bash", "tool-a"), AgentState::Working);
}

#[test]
fn a_form_of_an_mcp_server_and_a_permission_request_both_have_to_be_answered() {
    let mut run = Run::new();
    run.tool("PreToolUse", "mcp__a__b", "tool-a");
    run.tool("PreToolUse", "Bash", "tool-b");
    run.asks("Bash");
    run.hook("Notification", json!({"notification_type":"elicitation_dialog"}));
    run.hook("Notification", json!({"notification_type":"permission_prompt"}));
    assert_eq!(run.hook("Notification", json!({"notification_type":"elicitation_response"})), AgentState::NeedsYou, "the command still waits");
    assert_eq!(run.hook("Notification", json!({"notification_type":"elicitation_complete"})), AgentState::NeedsYou);
    assert_eq!(run.tool("PostToolUse", "Bash", "tool-b"), AgentState::Working);
}

/// A refused call has no hook of its own; the transcript has its result. The late copies of a hook's news change nothing.
#[test]
fn the_transcript_tells_which_call_was_refused() {
    let mut run = Run::new();
    let transcript = run.scratch.join("projects/synthetic/synthetic-session.jsonl");
    let result = |id: &str| format!("{}\n", json!({"type":"user","sessionId":"synthetic-session","message":{"content":[{"type":"tool_result","tool_use_id":id,"is_error":true}]}}));
    std::fs::write(&transcript, "").unwrap();
    run.clock.advance(6_000);
    run.poll();
    run.tool("PreToolUse", "WebFetch", "tool-a");
    run.tool("PreToolUse", "WebFetch", "tool-b");
    run.asks("WebFetch");
    run.asks("WebFetch");
    run.tool("PostToolUse", "WebFetch", "tool-a");
    run.clock.advance(6_000);
    std::fs::write(&transcript, result("tool-a")).unwrap();
    assert_eq!(run.poll(), AgentState::NeedsYou, "the transcript's copy of the first result");
    std::fs::write(&transcript, result("tool-a") + &result("tool-b")).unwrap();
    assert_eq!(run.poll(), AgentState::Working);
}

#[test]
fn the_registry_stop_and_a_new_prompt_close_all_requests() {
    for how in ["busy", "Stop", "UserPromptSubmit"] {
        let mut run = Run::new();
        run.tool("PreToolUse", "WebFetch", "tool-a");
        run.tool("PreToolUse", "WebFetch", "tool-b");
        run.asks("WebFetch");
        run.asks("WebFetch");
        run.registry(json!({"status":"waiting","waitingFor":"permission"}));
        let state = match how {
            "busy" => run.registry(json!({"status":"busy"})),
            name => run.hook(name, json!({"prompt_id": if name == "Stop" { "turn-a" } else { "turn-b" }})),
        };
        assert_ne!(state, AgentState::NeedsYou, "{how}");
        // Nothing is left over: the next request opens and closes as usual.
        run.hook("UserPromptSubmit", json!({"prompt_id":"turn-c"}));
        run.tool("PreToolUse", "Bash", "tool-c");
        assert_eq!(run.asks("Bash"), AgentState::NeedsYou);
        assert_eq!(run.tool("PostToolUse", "Bash", "tool-c"), AgentState::Working);
    }
}

/// A sandboxed command that wants network access has no PermissionRequest hook, only the notification after 6 s.
#[test]
fn a_network_request_right_after_an_answered_one_is_seen() {
    let mut run = Run::new();
    run.tool("PreToolUse", "Bash", "tool-a");
    run.asks("Bash");
    run.registry(json!({"status":"waiting","waitingFor":"permission"}));
    assert_eq!(run.registry(json!({"status":"busy"})), AgentState::Working);
    run.clock.advance(6_500);
    assert_eq!(run.hook("Notification", json!({"notification_type":"permission_prompt"})), AgentState::NeedsYou);
    assert_eq!(run.tool("PostToolUse", "Bash", "tool-a"), AgentState::Working);
}

/// `claude --resume` can open one session in two terminals.
#[test]
fn closing_one_of_two_terminals_with_the_same_session_keeps_the_alert() {
    let mut run = Run::new();
    let other = run.scratch.path().join("sessions/41002.json");
    std::fs::write(&other, json!({"pid":41002,"sessionId":"synthetic-session","startedAt":NOW,"procStart":"b","kind":"interactive","entrypoint":"cli","status":"idle"}).to_string()).unwrap();
    let running = |run: &mut Run, pids: &[u32]| run.adapter.core_mut().set_processes(pids.iter().map(|p| collector_claude::process::ProcInfo { pid: *p, start: if *p == 41001 { "a" } else { "b" }.into(), exe: "/home/x/.local/share/claude/versions/2.1".into() }).collect());
    running(&mut run, &[41001, 41002]);
    run.poll();
    run.tool("PreToolUse", "Bash", "tool-a");
    run.asks("Bash");
    assert_eq!(run.hook("SessionEnd", json!({"reason":"prompt_input_exit"})), AgentState::NeedsYou, "the hook of the other terminal");
    std::fs::remove_file(&other).unwrap();
    running(&mut run, &[41001]);
    assert_eq!(run.poll(), AgentState::NeedsYou, "its registry entry");
    for _ in 0..90 { run.poll(); }
    assert_eq!(run.state(), AgentState::NeedsYou, "its process");
    // The last one ends the session.
    let body = json!({"hook_event_name":"SessionEnd","session_id":"synthetic-session"}).to_string();
    let events = run.adapter.map_hook(body.as_bytes(), &run.ctx).unwrap();
    run.take(events);
    assert!(run.collector.snapshot().agents.is_empty());
}

/// The same for an npm install, which runs under `node`, and for a Homebrew one: a program that can be a Claude counts.
#[test]
fn closing_one_of_two_terminals_keeps_the_alert_for_every_kind_of_install() {
    for exe in ["/opt/homebrew/bin/node", "/opt/homebrew/Caskroom/claude-code/2.1/claude", "C:\\Program Files\\nodejs\\node.exe"] {
        let mut run = Run::new();
        let other = run.scratch.path().join("sessions/41002.json");
        std::fs::write(&other, json!({"pid":41002,"sessionId":"synthetic-session","startedAt":NOW,"procStart":"b","kind":"interactive","entrypoint":"cli","status":"idle"}).to_string()).unwrap();
        run.adapter.core_mut().set_processes([41001, 41002].iter().map(|p| collector_claude::process::ProcInfo { pid: *p, start: if *p == 41001 { "a" } else { "b" }.into(), exe: exe.into() }).collect());
        run.poll();
        run.tool("PreToolUse", "Bash", "tool-a");
        run.asks("Bash");
        assert_eq!(run.hook("SessionEnd", json!({"reason":"prompt_input_exit"})), AgentState::NeedsYou, "{exe}");
    }
}

/// A crashed terminal's leftover registry file whose pid now runs another program is not a terminal: it must
/// not keep the session listed after the live terminal ends (review finding 6).
#[test]
fn a_leftover_file_whose_pid_was_reused_does_not_keep_the_session() {
    let mut run = Run::new();
    let claude = |pid: u32, start: &str| collector_claude::process::ProcInfo { pid, start: start.into(), exe: "/home/x/.local/share/claude/versions/2.1".into() };
    // A second terminal had the same session open; it crashed, its file is left and its pid now runs another program.
    let other = run.scratch.path().join("sessions/41002.json");
    std::fs::write(&other, json!({"pid":41002,"sessionId":"synthetic-session","startedAt":NOW,"procStart":"b","kind":"interactive","entrypoint":"cli","status":"idle"}).to_string()).unwrap();
    run.adapter.core_mut().set_processes(vec![claude(41001, "a"), collector_claude::process::ProcInfo { pid: 41002, start: "b".into(), exe: "/usr/bin/zsh".into() }]);
    run.poll();
    run.tool("PreToolUse", "Bash", "tool-a");
    run.asks("Bash");
    assert_eq!(run.state(), AgentState::NeedsYou);
    // The live terminal ends: its SessionEnd hook, then its file and its process go away.
    let body = json!({"hook_event_name":"SessionEnd","session_id":"synthetic-session","reason":"prompt_input_exit"}).to_string();
    let events = run.adapter.map_hook(body.as_bytes(), &run.ctx).unwrap();
    run.take(events);
    assert!(run.collector.snapshot().agents.is_empty(), "no real terminal holds the session any more");
    std::fs::remove_file(run.scratch.path().join("sessions/41001.json")).unwrap();
    run.adapter.core_mut().set_processes(vec![collector_claude::process::ProcInfo { pid: 41002, start: "b".into(), exe: "/usr/bin/zsh".into() }]);
    for _ in 0..90 {
        let events = run.adapter.poll(&run.ctx).unwrap();
        run.take(events);
        run.collector.tick();
        run.clock.advance(1_000);
    }
    assert!(run.collector.snapshot().agents.is_empty(), "the leftover file does not bring the session back");
}

/// The only terminal crashed and its pid runs a shell now. Homebrew and npm installs too: nothing else ends them.
#[test]
fn a_reused_pid_ends_the_alert_of_a_crashed_claude() {
    let running = |exe: &str| vec![collector_claude::process::ProcInfo { pid: 41001, start: "a".into(), exe: exe.into() }];
    for exe in ["/opt/homebrew/Caskroom/claude-code/2.1/claude", "/usr/bin/nodejs"] {
        let mut run = Run::new();
        run.adapter.core_mut().set_processes(running(exe));
        run.poll();
        run.tool("PreToolUse", "Bash", "tool-a");
        assert_eq!(run.asks("Bash"), AgentState::NeedsYou, "{exe}");
        for _ in 0..90 { run.poll(); }
        assert_eq!(run.state(), AgentState::NeedsYou, "{exe} still runs");
        run.adapter.core_mut().set_processes(running("/usr/bin/zsh"));
        for _ in 0..10 {
            let events = run.adapter.poll(&run.ctx).unwrap();
            run.take(events);
            run.collector.tick();
            run.clock.advance(1_000);
        }
        assert!(run.collector.snapshot().agents.is_empty(), "{exe} is gone");
    }
}

/// A crashed npm install can leave its registry file behind. If its pid now runs an unrelated node program,
/// the new start time shows it is not the Claude that asked.
#[test]
fn a_reused_node_pid_does_not_keep_the_alert() {
    let process = |start: &str, exe: &str| collector_claude::process::ProcInfo { pid: 41001, start: start.into(), exe: exe.into() };
    let mut run = Run::new();
    run.adapter.core_mut().set_processes(vec![process("a", "/opt/homebrew/Caskroom/claude-code/2.1/claude")]);
    run.poll();
    run.tool("PreToolUse", "Bash", "tool-a");
    assert_eq!(run.asks("Bash"), AgentState::NeedsYou);
    run.adapter.core_mut().set_processes(vec![process("b", "/usr/bin/node")]);
    for _ in 0..10 {
        let events = run.adapter.poll(&run.ctx).unwrap();
        run.take(events);
        run.collector.tick();
        run.clock.advance(1_000);
    }
    assert!(run.collector.snapshot().agents.is_empty(), "the pid was reused");
}
