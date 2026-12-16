mod common;
#[test]
fn partial_then_settlement_and_relaunch() {
    let h = common::Home::new();
    let fixture = h.fixture();
    let frames = h.prompt("explabs");
    fixture.join().unwrap();
    let partial = frames.find("smiddy: Hi, …").unwrap();
    assert!(
        partial < frames.find("smiddy: Hi, 世界!").unwrap(),
        "{frames}"
    );
    assert_eq!(h.events().last().unwrap()["payload"]["text"], "Hi, 世界!");
    let restart = h.cmd().output().unwrap();
    assert!(restart.status.success());
    assert!(
        String::from_utf8(restart.stdout)
            .unwrap()
            .contains("smiddy: Hi, 世界!")
    );
}
