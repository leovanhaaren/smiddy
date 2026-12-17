mod common;
#[path = "common/upgrade.rs"]
mod upgrade;
use upgrade::*;

#[test]
fn recover_after_start_failure() {
    let h = Home::new();
    let a = h.0.join("A");
    fs::copy(BIN, &a).unwrap();
    let old = success(
        Command::new(&a)
            .env_clear()
            .env("HOME", &h.0)
            .env("SMIDDY_HOME", &h.0)
            .arg("status")
            .output()
            .unwrap(),
    );
    fs::remove_file(a).unwrap();
    submit_text(&h, "before");
    let events = h.wait("attempt_settled");
    let bad = script_file(
        &h,
        &format!(
            r#"if [ "$1" = --self-test ]; then exec '{}' --self-test; fi
exit 42"#,
            BIN
        ),
    );
    failed(upgrade(&h, &bad).output().unwrap(), "rollback");
    assert!(std::os::unix::net::UnixStream::connect(h.socket()).is_err());
    let restored = success(h.cmd().args(["daemon", "rollback"]).output().unwrap());
    assert_ne!(old["pid"], restored["pid"]);
    assert_eq!(old["version"], restored["version"]);
    assert_eq!(h.events(), events);
    submit_text(&h, "after");
    let more = h.wait("attempt_settled");
    assert_eq!(&more[..events.len()], events);
    assert_eq!(more.last().unwrap()["turn"], 2);
}

#[test]
fn hung_start_is_reaped_before_rollback() {
    let h = Home::new();
    h.status();
    let bad = script_file(
        &h,
        &format!(
            r#"if [ "$1" = --self-test ]; then exec '{}' --self-test; fi
echo $$ > '{}/hung'
exec /bin/sleep 60"#,
            BIN,
            h.0.display()
        ),
    );
    failed(upgrade(&h, &bad).output().unwrap(), "rollback");
    let pid = fs::read_to_string(h.0.join("hung"))
        .unwrap()
        .trim()
        .parse::<i32>()
        .unwrap();
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    success(h.cmd().args(["daemon", "rollback"]).output().unwrap());
    submit_text(&h, "after");
    h.wait("attempt_settled");
}
