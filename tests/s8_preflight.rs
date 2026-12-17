mod common;
use common::send;
#[path = "common/upgrade.rs"]
mod upgrade;
use upgrade::*;

#[test]
fn isolated_failures_leave_owner_and_client_usable() {
    let h = Home::new();
    let pid = h.status();
    let mut client = h.client();
    submit_text(&h, "before");
    let before = h.wait("attempt_settled");
    failed(
        upgrade(&h, &h.0.join("missing")).output().unwrap(),
        "cannot open",
    );
    failed(upgrade(&h, &h.0).output().unwrap(), "executable");
    for (body, msg) in [
        ("exit 1", "self-test failed"),
        ("echo nope", "invalid self-test"),
        (
            r#"echo '{"schema":2,"version":"X","v":1}'"#,
            "incompatible schema",
        ),
    ] {
        failed(upgrade(&h, &script_file(&h, body)).output().unwrap(), msg);
        assert_eq!(send(&mut client, "hello", json!({}))["pid"], pid);
        assert_eq!(h.events(), before);
    }
    let log = journal(&h);
    assert_eq!(log.len(), 5);
    assert!(log.iter().all(|e| e["event"] == "upgrade_rejected"));
    assert_eq!(
        send(
            &mut client,
            "submit",
            json!({"text":"still here","provider":"sim","request_id":"next"})
        )["turn"],
        2
    );
    h.wait("attempt_settled");
    let path = script_file(
        &h,
        &format!(
            r#"if [ "$1" = --self-test ]; then
test -z "${{EXPLABS_API_KEY:-}}"
test "$SMIDDY_HOME" != '{}'
'{}' --self-test
test -s "$SMIDDY_HOME/.local/share/events.db"
echo "$SMIDDY_HOME" > '{}/isolated'
else exec '{}' "$@"; fi"#,
            h.0.display(),
            BIN,
            h.0.display(),
            BIN
        ),
    );
    let after = success(upgrade(&h, &path).output().unwrap());
    assert_ne!(after["pid"], pid);
    let probe = fs::read_to_string(h.0.join("isolated")).unwrap();
    assert!(!Path::new(probe.trim()).exists());
    assert_eq!(&h.events()[..before.len()], before);
}
