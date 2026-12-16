mod common;
use common::Home;
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    thread,
};
#[test]
fn eight_clients_one_persistent_owner_and_stale_replacement() {
    let h = Home::new();
    let listener = || UnixListener::bind(h.socket());
    let barrier = std::sync::Barrier::new(8);
    let pids = thread::scope(|s| {
        (0..8)
            .map(|_| {
                s.spawn(|| {
                    barrier.wait();
                    h.status()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect::<Vec<_>>()
    });
    let pid = h.status();
    assert_eq!(pids, vec![pid; 8]);
    assert!(listener().is_err());
    assert_eq!(h.rpc("hello", serde_json::json!({}))["pid"], pid);
    assert!(h.cmd().args(["daemon", "stop"]).status().unwrap().success());
    assert!(h.socket().exists());
    assert_ne!(h.status(), pid);
}
#[test]
fn incompatible_owner_preserved() {
    let h = Home::new();
    h.status();
    assert!(h.cmd().args(["daemon", "stop"]).status().unwrap().success());
    std::fs::remove_file(h.socket()).unwrap();
    let listener = UnixListener::bind(h.socket()).unwrap();
    let child = h
        .cmd()
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let (mut client, _) = listener.accept().unwrap();
    let mut line = String::new();
    BufReader::new(&client).read_line(&mut line).unwrap();
    writeln!(client, "{}", serde_json::json!({"id":1,"result":{"v":2}})).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("smiddy daemon restart")
    );
    let _peer = h.client();
    listener.set_nonblocking(true).unwrap();
    listener.accept().unwrap();
}
