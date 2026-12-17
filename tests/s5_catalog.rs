mod common;
#[path = "common/http.rs"]
mod http;
use common::Home;
use http::*;
use serde_json::json;
use std::fs;
#[test]
fn shipped_routes_session_and_restart() {
    let h = Home::new();
    let socket = setup(&h);
    let listener = serve(
        socket.try_clone().unwrap(),
        vec![
            completion(false),
            completion(false),
            messages(false),
            completion(false),
            messages(false),
        ],
    );
    for provider in [
        "explabs",
        "openrouter",
        "opencode-go",
        "opencode-go:kimi-k3.1-pro",
    ] {
        ok(run(&h, provider, "hello"));
    }
    let second = h.rpc("create", json!({}))["session"].as_i64().unwrap();
    h.rpc(
        "submit",
        json!({"session":second,"request_id":"other","provider":"opencode-go","text":"hello"}),
    );
    let calls = listener.join().unwrap();
    for (req, model) in calls.iter().zip([
        "claude-opus-5.5",
        "openai/gpt-4o-mini",
        "claude-haiku-5-5",
        "kimi-k3.1-pro",
        "claude-haiku-5-5",
    ]) {
        assert_eq!(req["model"], model)
    }
    assert_eq!(calls[2]["session"], calls[3]["session"]);
    assert_ne!(calls[2]["session"], calls[4]["session"]);
    assert_eq!(calls[2]["path"], "/inference/go/anthropic/v1/messages");
    assert_eq!(calls[0]["path"], "/v1/chat/completions");
    assert_eq!(calls[1]["path"], "/api/v1/chat/completions");
    let path = h.0.join(".config/providers.toml");
    let more = format!(
        "\n[extra]\nbase_url='http://{}/extra'\nmodel='new'\nauth_env='EXPLABS_API_KEY'\nmodels.new='chat'\n",
        socket.local_addr().unwrap()
    );
    fs::write(&path, fs::read_to_string(&path).unwrap() + &more).unwrap();
    assert!(
        h.cmd()
            .args(["daemon", "restart"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let server = serve(socket, vec![completion(false), messages(false)]);
    ok(run(&h, "extra", "next"));
    assert!(
        h.cmd()
            .env("OPENCODE_API_KEY", "go-test-value")
            .args(["daemon", "restart"])
            .output()
            .unwrap()
            .status
            .success()
    );
    ok(run(&h, "opencode-go", "same session"));
    let restarted = server.join().unwrap();
    assert_eq!(restarted[0]["path"], "/extra/chat/completions");
    assert_eq!(restarted[1]["session"], calls[2]["session"]);
    let connection = rusqlite::Connection::open(h.db()).unwrap();
    let mut db = fs::read(h.db()).unwrap();
    db.extend(fs::read(h.db().with_extension("db-wal")).unwrap());
    for bytes in connection
        .prepare("SELECT bytes FROM blobs")
        .unwrap()
        .query_map([], |row| row.get::<_, Vec<u8>>(0))
        .unwrap()
    {
        db.extend(bytes.unwrap());
    }
    for value in [common::KEY, "router-test-value", "go-test-value"] {
        assert!(!db.windows(value.len()).any(|w| w == value.as_bytes()));
        assert!(!serde_json::to_string(&h.events()).unwrap().contains(value));
    }
}
#[test]
fn actionable_errors_do_not_start_turns() {
    let h = Home::new();
    let _socket = setup(&h);
    let path = h.0.join(".config/providers.toml");
    let good = fs::read_to_string(&path).unwrap();
    for (bad, needle) in [
        (good.replace("\"chat\"", "\"bogus\""), "models"),
        (good.replace("OPENROUTER_API_KEY", "other"), "auth_env"),
        (good.replace("127.0.0.1", "example.com"), "HTTPS"),
        (good.replace("openrouter]", "missing]"), "unknown provider"),
    ] {
        fs::write(&path, bad).unwrap();
        let out = run(&h, "openrouter", "test");
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains(needle));
    }
    assert!(h.events().is_empty());
}
