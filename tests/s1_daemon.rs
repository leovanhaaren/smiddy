mod common;
use common::Home;
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    thread,
};
#[test]
fn autostart_does_not_keep_callers_descriptors_alive() {
    use std::{
        io::Read,
        os::{
            fd::AsRawFd,
            unix::{net::UnixStream, process::CommandExt},
        },
    };
    let h = Home::new();
    let (mut reader, writer) = UnixStream::pair().unwrap();
    let fd = writer.as_raw_fd();
    let mut cmd = h.cmd();
    // Simulate an inherited descriptor. Only the child changes flags on the
    // owned socket; fcntl is async-signal-safe between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    assert!(cmd.arg("status").output().unwrap().status.success());
    reader
        .set_read_timeout(Some(std::time::Duration::from_secs(1)))
        .unwrap();
    drop(writer);
    assert_eq!(
        reader
            .read(&mut [0])
            .expect("descriptor leaked into daemon"),
        0
    );
}
#[test]
fn attached_client_obeys_restart_then_stop() {
    use std::{
        process::Stdio,
        time::{Duration, Instant},
    };
    let h = Home::new();
    let mut child = h
        .cmd()
        .args(["--provider", "sim"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut frames = BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(
        frames
            .by_ref()
            .any(|line| line.unwrap().starts_with("-- frame "))
    );
    let pid = h.status();
    let control = |action| {
        let start = Instant::now();
        let out = h.cmd().args(["daemon", action]).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(start.elapsed() < Duration::from_secs(2));
    };
    control("restart");
    assert_ne!(h.rpc("hello", serde_json::json!({}))["pid"], pid);
    writeln!(child.stdin.as_mut().unwrap(), "hello").unwrap();
    h.wait("chunk_batch");
    assert!(child.try_wait().unwrap().is_none());
    control("stop");
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(2) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("client ignored explicit stop");
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(std::os::unix::net::UnixStream::connect(h.socket()).is_err());
    let file = std::fs::File::open(h.socket().with_file_name("daemon.lock")).unwrap();
    file.try_lock().expect("daemon survived explicit stop");
}

#[test]
fn eight_clients_one_persistent_owner_and_stale_replacement() {
    let h = Home::new();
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
    assert_eq!(h.rpc("hello", serde_json::json!({}))["pid"], pid);
    assert!(h.cmd().args(["daemon", "stop"]).status().unwrap().success());
    drop(UnixListener::bind(h.socket()).unwrap());
    assert!(h.socket().exists());
    assert_ne!(h.status(), pid);
}
#[test]
fn incompatible_owner_preserved_until_explicit_restart() {
    let h = Home::new();
    h.status();
    assert!(h.cmd().args(["daemon", "stop"]).status().unwrap().success());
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
    // A restart is explicit consent to stop the other version.
    let mut restart = h.cmd().args(["daemon", "restart"]).spawn().unwrap();
    let (mut stop, _) = listener.accept().unwrap();
    line.clear();
    BufReader::new(&stop).read_line(&mut line).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap()["method"],
        "stop"
    );
    drop(listener);
    writeln!(stop, "{}", serde_json::json!({"id":1,"result":true})).unwrap();
    assert!(restart.wait().unwrap().success());
    let pid = h.rpc("hello", serde_json::json!({}))["pid"]
        .as_u64()
        .unwrap();
    assert_eq!(h.status() as u64, pid);
}
#[test]
fn current_owner_accepts_future_stop_but_not_future_submissions() {
    let h = Home::new();
    let pid = h.status();
    let mut c = h.client();
    for method in ["submit", "stop"] {
        writeln!(
            c.get_mut(),
            "{}",
            serde_json::json!({"v":2,"id":2,"method":method,"params":{}})
        )
        .unwrap();
        let mut line = String::new();
        c.read_line(&mut line).unwrap();
        let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
        if method == "submit" {
            assert!(
                reply["error"]
                    .as_str()
                    .unwrap()
                    .contains("protocol mismatch")
            )
        } else {
            assert_eq!(reply["result"], true)
        }
    }
    let file = std::fs::File::open(h.socket().with_file_name("daemon.lock")).unwrap();
    let start = std::time::Instant::now();
    while file.try_lock().is_err() {
        assert!(start.elapsed().as_secs() < 3, "owner did not stop");
        thread::sleep(std::time::Duration::from_millis(10))
    }
    drop(file);
    assert_ne!(h.status(), pid);
}
