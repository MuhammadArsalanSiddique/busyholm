//! What each agent waits for when several tool calls run at the same time.
//!
//! A `PermissionRequest` hook of Claude Code or Codex names the tool but not the call, so the collector cannot tell
//! whose request a tool result answers. An adapter passes its events through `Waits::observe`: a result that leaves
//! another request open goes on as activity (`heartbeat`), and the one that closes the last of several requests as
//! an `answered` without an id. With a single request a call that never gets a result (refused, or blocked before
//! it ran) still holds the alert: its later tool results go on as activity until the transcript, the registry or
//! the end of the turn says the call is over (see DECISIONS.md, "Several requests at once").
//!
//! Only salted ids and hashes of tool names are kept, and only until the turn is over.
use std::{collections::{HashMap,hash_map::DefaultHasher},hash::{Hash,Hasher}};
use busyholm_contracts::{AgentEvent,agent_event::{EventKind as E,EventSource},common::Confidence};

const MAX_TOOLS:usize=64;
const MAX_INSTANCES:usize=256;

/// The tool call a hook is about.
pub struct Call<'a> {pub name:Option<&'a str>,pub id:Option<String>}
struct Tool {id:String,name:Option<u64>,started:u64,ended:bool}
struct Ask {kind:E,id:Option<String>,name:Option<u64>,at:u64}
#[derive(Default)]
struct Agent {tools:Vec<Tool>,asks:Vec<Ask>,several:bool}
#[derive(Default)]
pub struct Waits {
    agents:HashMap<String,Agent>,
    /// The agent sends nothing when a call was refused. A call that starts this long after a request and then ends
    /// shows that the agent went on.
    went_on_ms:Option<u64>,
}
fn hash(name:Option<&str>)->Option<u64> {name.map(|n|{let mut h=DefaultHasher::new();n.hash(&mut h);h.finish()})}
impl Agent {
    fn start(&mut self,id:String,name:Option<u64>,mono:u64) {
        if self.tools.iter().any(|t|t.id==id) {return;}
        if self.tools.len()>=MAX_TOOLS {let old=self.tools.iter().position(|t|t.ended).unwrap_or(0);self.tools.remove(old);}
        self.tools.push(Tool{id,name,started:mono,ended:false});
    }
    fn ask(&mut self,ask:Ask) {
        if self.asks.len()>=MAX_TOOLS||ask.id.is_some()&&self.asks.iter().any(|a|a.id==ask.id) {return;}
        self.asks.push(ask);self.several|=self.asks.len()>1;
    }
    /// One call ended (or was refused): drops the requests that can no longer be open.
    fn end(&mut self,id:Option<&String>,went_on_ms:Option<u64>) {
        if let Some(tool)=id.and_then(|id|self.tools.iter_mut().find(|t|&t.id==id)) {
            tool.ended=true;
            if went_on_ms.is_some_and(|ms|self.asks.iter().all(|a|tool.started>=a.at.saturating_add(ms))) {self.asks.clear();}
        }
        // A request is open only while a call it can belong to is. One whose call was never seen ends with any call.
        let mut open:Vec<_>=self.tools.iter().filter(|t|!t.ended).collect();
        self.asks.retain(|a|{
            let call=open.iter().position(|t|match &a.id {Some(id)=>*id==t.id,None=>a.name.is_none()||a.name==t.name});
            call.map(|i|open.remove(i)).is_some()
        });
    }
}
impl Waits {
    pub fn new(went_on_ms:Option<u64>)->Self {Self{agents:HashMap::new(),went_on_ms}}
    /// Sees every event an adapter is about to send, in order, and corrects the ones that end a tool call.
    /// `call` is the tool call of a hook, `mono` the monotonic clock.
    pub fn observe(&mut self,e:&mut AgentEvent,call:Option<Call>,mono:u64) {
        let hook=e.source==EventSource::Hook;
        let (name,id)=call.map_or((None,None),|c|(hash(c.name),c.id));
        match e.kind {
            E::TurnStart if !hook=>{},
            E::TurnStart|E::TurnEnd|E::TurnInterrupted|E::Error|E::LimitHit|E::SessionEnd=>{self.agents.remove(&e.instance);},
            E::Answered if e.source==EventSource::Registry=>{self.agents.remove(&e.instance);},
            E::Heartbeat if hook=>if let Some(id)=id {self.agent(&e.instance).start(id,name,mono);},
            E::NeedsPermission|E::NeedsAnswer if hook&&e.confidence==Confidence::Exact=>{
                let agent=self.agent(&e.instance);
                if let Some(id)=&e.request_id {agent.start(id.clone(),name,mono);}
                // A notification names no tool. It only repeats an open request of its kind.
                if name.is_some()||agent.asks.iter().all(|a|a.kind!=e.kind) {agent.ask(Ask{kind:e.kind,id:e.request_id.clone(),name,at:mono});}
            },
            E::ToolEnd|E::Answered=>{
                let Some(agent)=self.agents.get_mut(&e.instance) else {return};
                if e.kind==E::Answered&&e.request_id.is_none()&&name.is_none() {
                    // The answer to a dialog that only a notification told about (an MCP server's form).
                    agent.asks.retain(|a|a.kind!=E::NeedsAnswer||a.id.is_some()||a.name.is_some());
                } else {agent.end(e.request_id.as_ref(),self.went_on_ms);}
                if !agent.asks.is_empty() {
                    e.kind=E::Heartbeat;e.request_id=None;
                } else if agent.several {
                    // The collector may still refuse a log's copy (a hook spoke moments before), so only a hook ends this.
                    agent.several=!hook;
                    e.kind=E::Answered;e.request_id=None;e.detail=None;
                }
            },
            _=>{},
        }
    }
    /// The agents with an open request.
    pub fn waiting(&self)->impl Iterator<Item=&String> {self.agents.iter().filter(|(_,a)|!a.asks.is_empty()).map(|(id,_)|id)}
    fn agent(&mut self,instance:&str)->&mut Agent {
        if self.agents.len()>=MAX_INSTANCES&&!self.agents.contains_key(instance) {self.agents.clear();}
        self.agents.entry(instance.to_owned()).or_default()
    }
}
