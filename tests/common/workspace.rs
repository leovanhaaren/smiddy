#![allow(dead_code)]
use crate::common::Home;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdout, Stdio},
};
pub const ESC: &str = "\x1b";
pub const UP: &str = "\x1b[A";
pub const DOWN: &str = "\x1b[B";
pub const ENTER: &str = "";
pub struct Ui(Child, BufReader<ChildStdout>);
impl Ui {
    pub fn new(h: &Home) -> Self {
        Self::with_args(h, &["--provider", "sim"])
    }
    pub fn with_args(h: &Home, args: &[&str]) -> Self {
        let mut child = h
            .cmd()
            .current_dir(&h.0)
            .args(args)
            .env("SMIDDY_KEYS", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut ui = Self(child, out);
        assert!(ui.frame(false).contains("Assistant"));
        ui
    }
    pub fn pid(&self) -> u32 {
        self.0.id()
    }
    pub fn frame(&mut self, mut key: bool) -> String {
        let mut f = String::new();
        loop {
            let mut l = String::new();
            assert!(self.1.read_line(&mut l).unwrap() > 0, "EOF {f}");
            if l == "-- key --\n" {
                key = false;
            } else if l.starts_with("-- frame ") {
                if !key {
                    return f;
                }
                f.clear();
            } else {
                f += &l;
            }
        }
    }
    pub fn key(&mut self, k: &str) -> String {
        writeln!(self.0.stdin.as_mut().unwrap(), "{k}").unwrap();
        self.frame(true)
    }
    pub fn type_in(&mut self, s: &str) -> String {
        let mut frame = String::new();
        for c in s.chars() {
            frame = self.key(&c.to_string());
        }
        frame
    }
    pub fn expect(&mut self, k: &str, s: &str) -> String {
        let f = self.key(k);
        assert!(f.contains(s), "expected {s}: {f}");
        f
    }
}
impl Drop for Ui {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        self.0.wait().unwrap();
    }
}
pub fn response(h: &Home, text: &str, delay: u64) {
    let packets = json!([[{"choices":[{"delta":{"content":text}}]},{"at_ms":delay,"choices":[{"delta":{"content":"!"}}]}]]);
    std::fs::write(h.0.join(".config/sim.json"), packets.to_string()).unwrap();
}
pub fn state(h: &Home, s: i64) -> Value {
    h.rpc("attach", json!({"session":s}))
}
pub fn submit(h: &Home, s: i64, name: &str) {
    h.rpc(
        "submit",
        json!({"session":s,"text":name,"provider":"sim","request_id":name,"cwd":h.0}),
    );
}
