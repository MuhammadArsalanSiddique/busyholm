//! An alert that was open when the computer went down: no agent survives that, so it does not come back.
use std::{path::PathBuf,sync::Arc};
use collector::{Clock,EventBus,NormalizedMapper,ServiceConfig,SystemClock,contracts::pending_alerts::PendingAlerts};
use serde_json::json;

fn alerts_after_start(booted_at:Option<u64>)->usize {
    let data=PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("test-output").join(format!("{}-reboot",std::process::id()));
    let _=std::fs::remove_dir_all(&data);std::fs::create_dir_all(&data).unwrap();
    let clock:Arc<dyn Clock>=Arc::new(SystemClock);let now=clock.now_ms();
    let alert=json!({"agent":format!("{:032x}",5),"tool":"codex","host":"cli","root_id":format!("{:032x}",3),"account_id":null,"session_id":null,
        "request_id":null,"reason":"permission","since":now-60_000,"last_confirmed_at":now-60_000});
    std::fs::write(data.join("pending-alerts.json"),json!({"schema_version":1,"privacy":{"containsText":false},"saved_at":now-60_000,"alerts":[alert]}).to_string()).unwrap();
    let mut config=ServiceConfig::new(data.clone());config.booted_at=booted_at.map(|ago|now-ago);
    let bus=EventBus::bounded(8);bus.sender().shutdown().unwrap();
    collector::run_service(config,bus,clock.clone(),Arc::new(NormalizedMapper{clock}),|_|Ok(())).unwrap();
    let left:PendingAlerts=serde_json::from_slice(&std::fs::read(data.join("pending-alerts.json")).unwrap()).unwrap();
    assert!(!data.join("pending-alerts.json.corrupt").exists());
    let _=std::fs::remove_dir_all(data);left.alerts.len()
}

#[test]
fn an_alert_from_before_the_last_start_of_the_computer_is_dropped() {
    assert_eq!(alerts_after_start(Some(30_000)),0,"the computer started after the alert");
    assert_eq!(alerts_after_start(Some(90_000)),1);
    assert_eq!(alerts_after_start(None),1,"not known");
}

#[cfg(any(target_os="macos",target_os="linux"))]
#[test]
fn the_start_of_the_computer_is_known_and_lies_in_the_past() {
    let at=collector::booted_at().unwrap();
    assert!(at>1_577_836_800_000&&at<=SystemClock.now_ms(),"{at}");
}
