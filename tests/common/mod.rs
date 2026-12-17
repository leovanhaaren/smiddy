#![allow(dead_code)]
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    os::unix::net::UnixStream,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub const KEY: &str = "test-bearer-672839";
pub struct Home(pub PathBuf);
impl Home {
    pub fn new() -> Self {
        use std::os::unix::fs::DirBuilderExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = PathBuf::from(format!(
            "/tmp/sm-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
    pub fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_smiddy"));
        c.env_clear()
            .env("SMIDDY_HOME", &self.0)
            .env("HOME", &self.0)
            .env("EXPLABS_API_KEY", KEY)
            .stdin(Stdio::null());
        c
    }
    pub fn status(&self) -> u32 {
        let out = self.cmd().arg("status").output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["pid"]
            .as_u64()
            .unwrap() as u32
    }
    pub fn socket(&self) -> PathBuf {
        self.0.join(".local/state/sock")
    }
    pub fn db(&self) -> PathBuf {
        self.0.join(".local/share/events.db")
    }
    pub fn client(&self) -> BufReader<UnixStream> {
        let s = UnixStream::connect(self.socket()).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        BufReader::new(s)
    }
    pub fn rpc(&self, method: &str, p: Value) -> Value {
        send(&mut self.client(), method, p)
    }
    pub fn events(&self) -> Vec<Value> {
        let mut events = vec![];
        let mut c = self.client();
        loop {
            let e = send(&mut c, "events", json!({"after_seq":events.len()}));
            if e.is_null() {
                return events;
            }
            assert_eq!(e["seq"], events.len() + 1);
            events.push(e)
        }
    }
    pub fn wait(&self, kind: &str) -> Vec<Value> {
        let start = Instant::now();
        loop {
            let e = self.events();
            if e.last().is_some_and(|v| v["event"] == kind) {
                return e;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "{e:?}");
            thread::sleep(Duration::from_millis(10))
        }
    }
    pub fn prompt(&self, provider: &str) -> String {
        let mut c = self
            .cmd()
            .args(["--provider", provider])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(c.stdin.take().unwrap(), "hello").unwrap();
        let out = c.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    }
    pub fn fixture(&self) -> thread::JoinHandle<TcpListener> {
        self.http_response(false)
    }
    pub fn http_response(&self, unauthorized: bool) -> thread::JoinHandle<TcpListener> {
        self.capture_http(unauthorized, |_| {})
    }
    pub fn capture_http(
        &self,
        unauthorized: bool,
        capture: impl FnOnce(Value) + Send + 'static,
    ) -> thread::JoinHandle<TcpListener> {
        use std::io::Read;
        self.status();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        fs::write(
            self.0.join(".config/providers.toml"),
            format!(
                "[explabs]\nmodel='test'\nbase_url='http://{}/v1'\nauth_env='EXPLABS_API_KEY'",
                listener.local_addr().unwrap()
            ),
        )
        .unwrap();
        thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&socket);
            let mut req = String::new();
            while !req.ends_with("\r\n\r\n") {
                assert!(reader.read_line(&mut req).unwrap() > 0)
            }
            assert!(req.starts_with("POST /v1/chat/completions "));
            assert!(
                req.to_lowercase()
                    .contains(&format!("authorization: bearer {KEY}"))
            );
            let len = req
                .to_lowercase()
                .lines()
                .find_map(|s| {
                    s.strip_prefix("content-length: ")
                        .map(|s| s.parse::<usize>().unwrap())
                })
                .unwrap();
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["stream"], true);
            assert_eq!(body["messages"][1]["content"], "hello");
            capture(body);
            if unauthorized {
                write!(
                    socket,
                    "HTTP/1.1 401 Unauthorized\r\nConnection: close\r\n\r\n{KEY}"
                )
                .unwrap();
                return listener;
            }
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            for text in ["Hi, ", "世界!"] {
                let packet = json!({"choices":[{"delta":{"content":text}}]});
                write!(socket, "data: {packet}\r\n\r\n").unwrap();
                if text == "Hi, " {
                    thread::sleep(Duration::from_millis(350))
                }
            }
            write!(socket, "data: [DONE]\n\n").unwrap();
            listener.set_nonblocking(true).unwrap();
            assert!(listener.accept().is_err(), "duplicate provider call");
            listener
        })
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = self.cmd().args(["daemon", "stop"]).output();
        if let Err(e) = fs::remove_dir_all(&self.0)
            && !thread::panicking()
        {
            panic!("cleanup: {e}")
        }
    }
}
pub fn send(c: &mut BufReader<UnixStream>, method: &str, p: Value) -> Value {
    writeln!(
        c.get_mut(),
        "{}",
        json!({"v":1,"id":42,"method":method,"params":p})
    )
    .unwrap();
    let mut line = String::new();
    c.read_line(&mut line).unwrap();
    let v: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(v["id"], 42);
    assert!(v.get("error").is_none(), "{v}");
    v["result"].clone()
}
