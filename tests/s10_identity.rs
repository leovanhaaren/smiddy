mod common;
#[path = "common/native.rs"]
mod native;
#[path = "common/upgrade.rs"]
mod upgrade;
use upgrade::*;

#[path = "../build.rs"]
#[allow(dead_code)]
mod build;

#[test]
fn build_identity() {
    use build::identity;
    let version = env!("CARGO_PKG_VERSION");
    let clean = || Some(("a123456".to_owned(), false));
    assert_eq!(identity(None, clean), format!("{version}+a123456"));
    assert_eq!(
        identity(None, || Some(("a123456".into(), true))),
        format!("{version}+a123456.dirty")
    );
    assert_eq!(identity(None, || None), version);
    assert_eq!(identity(Some("custom".into()), clean), "custom");
}

#[test]
fn upgrade_reports_the_running_pair() {
    let h = Home::new();
    let status = || success(h.cmd().arg("status").output().unwrap());
    let old = status();
    let output = upgrade(&h, &b(&h)).output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        format!("Daemon upgrade: {} -> \"B\"", old["version"])
    );
    let new = success(output);
    assert_eq!(new["version"], "B");
    assert_eq!(status()["version"], "B");
}

#[test]
fn scheduled_restart_records_both_ids() {
    let h = Home::new();
    let cmd = format!("'{}' daemon upgrade '{}'", BIN, b(&h).display());
    native::script(&h, native::calls(&[("bash", json!({"command":cmd}))]));
    let old = success(h.cmd().arg("status").output().unwrap());
    h.prompt("sim");
    let marker = &journal(&h)[0];
    assert_eq!(marker["event"], "daemon_restart");
    assert_eq!(marker["payload"]["version"], old["version"]);
    assert_eq!(marker["payload"]["next_version"], "B");
    assert_eq!(h.rpc("hello", json!({}))["version"], "B");
}
