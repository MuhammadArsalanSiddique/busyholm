//! A write that fails (a full disk, say) must not stop the collector: an agent that waits is still announced, and
//! the state is saved as soon as writing works again.
use std::{path::{Path,PathBuf},sync::{Arc,mpsc},time::{Duration,Instant}};
use collector::{Clock,CollectorOutput,EventBus,NormalizedMapper,ServiceConfig,SystemClock,contracts::AgentEvent};
use serde_json::{json,Value};

fn scratch(name:&str)->PathBuf {
    let p=PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("test-output").join(format!("{}-disk-{name}",std::process::id()));
    let _=std::fs::remove_dir_all(&p);std::fs::create_dir_all(&p).unwrap();p
}
fn event(kind:&str,id:u8)->AgentEvent {
    serde_json::from_value(json!({"v":1,"agent":"claude","instance":format!("{id:032x}"),"parent":null,"root_id":format!("{:032x}",3),
        "account_id":null,"session_id":null,"turn_id":null,"request_id":null,"host":"cli","kind":kind,
        "source":"hook","confidence":"exact","t":1791806400000_u64})).unwrap()
}
/// A folder in the place of a file makes every write of that file fail.
fn block(path:&Path) {let _=std::fs::remove_file(path);std::fs::create_dir(path).unwrap();}
fn wait_for(outputs:&mpsc::Receiver<Value>,what:impl Fn(&Value)->bool)->bool {
    let end=Instant::now()+Duration::from_secs(4);
    while let Ok(v)=outputs.recv_timeout(end.saturating_duration_since(Instant::now())) {if what(&v) {return true;}}
    false
}

#[test]
fn an_alert_is_announced_and_saved_later_when_the_disk_is_full() {
    let data=scratch("alert");let clock:Arc<dyn Clock>=Arc::new(SystemClock);
    let bus=EventBus::bounded(64);let sender=bus.sender();
    let (tx,outputs)=mpsc::channel();let (done_tx,done)=mpsc::channel();
    let (config,mapper)=(ServiceConfig::new(data.clone()),Arc::new(NormalizedMapper{clock:clock.clone()}));
    std::thread::spawn(move||{let r=collector::run_service(config,bus,clock,mapper,move|o:CollectorOutput|{let _=tx.send(serde_json::to_value(&o).unwrap());Ok(())});let _=done_tx.send(r);});
    assert!(wait_for(&outputs,|v|v["type"]=="ledger"),"the service is up");
    let files=["pending-alerts.json","ledger.json","coverage.json"].map(|f|data.join(f));
    for f in &files {block(f);}
    for kind in ["session_start","turn_start","needs_permission"] {sender.send(event(kind,1)).unwrap();}
    assert!(wait_for(&outputs,|v|v["type"]=="moment"&&v["data"]["kind"]=="needs_you"),"the agent that waits is announced");
    assert!(done.try_recv().is_err(),"the service goes on");
    for f in &files {std::fs::remove_dir(f).unwrap();}
    sender.send(event("heartbeat",2)).unwrap();
    let end=Instant::now()+Duration::from_secs(4);
    while Instant::now()<end&&!files.iter().all(|f|f.is_file()) {std::thread::sleep(Duration::from_millis(20));}
    let saved:Value=serde_json::from_slice(&std::fs::read(&files[0]).expect("saved once writing works")).unwrap();
    assert_eq!(saved["alerts"].as_array().unwrap().len(),1);
    assert!(files.iter().all(|f|f.is_file()));
    sender.shutdown().unwrap();
    done.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    let _=std::fs::remove_dir_all(data);
}
