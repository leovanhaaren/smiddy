#[path = "common/claude.rs"]
mod claude;
mod common;
use claude::*;
#[test]
fn unique_id_flags_credentials_and_prompt() {
    let run = || {
        let h = home();
        h.ui("/model claude-code\nhello\n", false, true);
        let calls = h.file("calls");
        let id=calls.strip_prefix("auth status\n-p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --session-id ").unwrap().trim();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        let input: serde_json::Value = serde_json::from_str(&h.file("inputs")).unwrap();
        assert_eq!(input["session_id"], id);
        assert_eq!(input["message"]["content"], "hello");
        id.to_owned()
    };
    assert_ne!(run(), run());
}
#[test]
fn unsafe_auth_override_cannot_launch() {
    let h = home();
    assert!(
        h.isolated()
            .env("ANTHROPIC_AUTH_TOKEN", "fake-override")
            .arg("status")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        h.ui("/model claude-code\nhello\n", false, false)
            .contains("Remove Claude auth")
    );
    assert!(!h.0.join("calls").exists());
}
#[test]
fn broken_launcher_is_not_a_login_failure() {
    let h = home();
    h.marker("broken-launcher");
    assert!(
        h.ui("/model claude-code\nhello\n", false, false)
            .contains("Cannot start claude")
    );
    assert_eq!(h.file("calls"), "auth status\n");
}
#[test]
fn missing_cli_is_not_a_login_failure() {
    let h = home();
    std::fs::remove_file(h.0.join("claude")).unwrap();
    let out = h.ui("/model claude-code\nhello\n", false, false);
    assert!(out.contains("Cannot start claude") && !out.contains("claude auth login"));
}
#[test]
fn login_first() {
    let h = home();
    h.marker("logged-out");
    assert!(
        h.ui("/model claude-code\nhi\n", false, false)
            .contains("claude auth login")
    );
    assert_eq!(h.file("calls"), "auth status\n");
}
#[test]
fn overage_is_opt_in() {
    for allowed in [false, true] {
        let h = home();
        h.marker("overage");
        h.start();
        if allowed {
            std::fs::write(
                h.0.join(".config/config.toml"),
                "claude_allow_overage = true",
            )
            .unwrap();
        }
        let out = h.ui("/model claude-code\nhi\n", false, allowed);
        assert!(out.contains(if allowed {
            "Finished."
        } else {
            "claude_allow_overage"
        }));
        assert_eq!(h.file("calls").lines().count(), 2);
        if !allowed {
            assert!(!h.events().iter().any(|e| e["event"] == "claude_tool"));
        }
    }
}
