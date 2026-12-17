#[path = "common/claude.rs"]
mod claude;
mod common;
use claude::*;
#[test]
fn only_explicit_and_never_fallback() {
    for mode in ["success", "reject", "stderr-only"] {
        let rejected = mode != "success";
        let h = home();
        h.crash();
        std::fs::remove_file(h.0.join("hang")).unwrap();
        if rejected {
            h.marker(mode);
        }
        let before = h.file("calls");
        let id = before.split_whitespace().last().unwrap();
        let blocked = h.ui("/model claude-code\ntry again\n", false, false);
        assert!(blocked.contains("Use /resume"));
        assert_eq!(before, h.file("calls"));
        let out = h.ui("/resume inspect first\n", false, !rejected);
        assert!(out.contains(if rejected {
            "Esc then n starts a new session"
        } else {
            "Finished."
        }));
        assert!(!out.contains("private diagnostic"));
        if rejected {
            assert!(out.contains("session ID"));
        }
        let after = h.file("calls");
        assert_eq!(after.matches("--session-id").count(), 1);
        assert_eq!(after.matches("--resume").count(), 1);
        assert!(after.ends_with(&format!("--resume {id}\n")));
        let inputs = h.file("inputs");
        assert_eq!(inputs.lines().count(), 2);
        assert!(
            inputs
                .lines()
                .last()
                .unwrap()
                .contains("\"content\":\"inspect first\"")
        );
    }
}
