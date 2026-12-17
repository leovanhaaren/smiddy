mod common;
#[path = "common/upgrade.rs"]
mod upgrade;
#[path = "common/workspace.rs"]
mod workspace;
use std::time::{Duration, Instant};
use upgrade::*;
use workspace::*;

const RELOAD: &str = "\x12";
const NOTICE: &str = "smiddy upgraded to B; press Ctrl+R to reload this window";

#[test]
fn reloads_selected_build_with_scroll_and_multiple_drafts() {
    let h = Home::new();
    let mut ui = Ui::new(&h);
    ui.type_in("first draft");
    ui.key(ESC);
    ui.expect("n", "Session 2");
    let lines = (0..60).map(|i| format!("row {i}\n")).collect::<String>();
    response(&h, &lines, 0);
    submit(&h, 2, "many lines");
    let start = Instant::now();
    while state(&h, 2)["kind"] != "attempt_settled" {
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(10));
    }
    ui.type_in("draft λ");
    let before = ui.key("\x1b[5~");
    assert!(
        before.contains("row 32") && !before.contains("row 59"),
        "{before}"
    );
    assert_eq!(before, ui.key(RELOAD));
    let candidate = script_file(
        &h,
        &format!(
            r#"
if [ "$1" = "--reload" ]; then echo "$$" > "$SMIDDY_HOME/reloaded"; fi
export SMIDDY_TEST_BUILD_ID=B
exec '{BIN}' "$@""#
        ),
    );
    let start = Instant::now();
    success(upgrade(&h, &candidate).output().unwrap());
    fs::remove_file(candidate).unwrap();
    let notice = ui.frame(false);
    assert!(notice.contains(NOTICE), "{notice}");
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(ui.type_in("rR").contains(NOTICE));
    let after = ui.key(RELOAD);
    assert_eq!(
        fs::read_to_string(h.0.join("reloaded")).unwrap().trim(),
        ui.pid().to_string()
    );
    assert_eq!(after, before.replace("draft λ", "draft λrR"));
    ui.expect("!", "draft λrR!▏");
    ui.key(ESC);
    ui.key(UP);
    ui.expect(ENTER, "> first draft▏");
}

#[test]
fn no_notice_on_restart_or_same_build() {
    let h = Home::new();
    let mut ui = Ui::new(&h);
    let before = ui.type_in("rR");
    assert!(
        h.cmd()
            .args(["daemon", "restart"])
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(ui.frame(false), before);
    success(upgrade(&h, Path::new(BIN)).output().unwrap());
    assert_eq!(ui.frame(false), before);
    assert_eq!(ui.key(RELOAD), before);
}

#[test]
fn failed_exec_keeps_the_window_and_allows_retry() {
    let h = Home::new();
    let mut ui = Ui::new(&h);
    ui.type_in("keep");
    success(upgrade(&h, &b(&h)).output().unwrap());
    assert!(ui.frame(false).contains(NOTICE));
    let data = h.0.join(".local/share");
    let slots: [u8; 2] =
        serde_json::from_slice(&fs::read(data.join("daemon.slots")).unwrap()).unwrap();
    let selected = data.join(format!("smiddy-{}", slots[0]));
    let backup = data.join("backup");
    fs::rename(&selected, &backup).unwrap();
    assert!(ui.expect(RELOAD, "Reload failed:").contains("> keep▏"));
    ui.expect("!", "> keep!▏");
    fs::rename(backup, selected).unwrap();
    assert!(!ui.expect(RELOAD, "> keep!▏").contains(NOTICE));
}
