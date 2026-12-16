#![allow(dead_code)]
use crate::common::Home;
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, Stdio},
};

pub const OPEN: &str = "\x14";
pub const RIGHT: &str = "\x1b[C";
pub const LEFT: &str = "\x1b[D";
pub const DOWN: &str = "\x1b[B";
pub const UP: &str = "\x1b[A";
pub const ESC: &str = "\x1b";

pub fn export(h: &Home, id: i64) -> Vec<Value> {
    let out = h
        .cmd()
        .args(["log", "--session", &id.to_string(), "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
        .lines()
        .map(|l| serde_json::from_str(&l.unwrap()).unwrap())
        .collect()
}
pub fn replay(h: &Home, id: i64) -> i64 {
    let out = h
        .cmd()
        .args(["replay", "--session", &id.to_string(), "--provider", "sim"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice::<Value>(&out.stdout).unwrap()["session"]
        .as_i64()
        .unwrap()
}

pub struct Screen {
    child: Child,
    output: BufReader<std::process::ChildStdout>,
}
impl Screen {
    pub fn new(h: &Home) -> Self {
        let mut child = h
            .cmd()
            .args(["--provider", "sim"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Self { child, output }
    }
    pub fn through(&mut self, end: usize) -> Vec<String> {
        let mut frames = Vec::new();
        let mut frame = String::new();
        loop {
            let mut line = String::new();
            assert!(self.output.read_line(&mut line).unwrap() > 0);
            if line.starts_with("-- frame ") {
                frames.push(std::mem::take(&mut frame));
                if line == format!("-- frame {end} --\n") {
                    return frames;
                }
            } else {
                frame += &line
            }
        }
    }
    pub fn frame(&mut self) -> String {
        let mut frame = String::new();
        loop {
            let mut line = String::new();
            assert!(
                self.output.read_line(&mut line).unwrap() > 0,
                "EOF after {frame}"
            );
            if line.starts_with("-- frame ") {
                return frame;
            }
            frame += &line;
        }
    }
    pub fn key(&mut self, k: &str) -> String {
        writeln!(self.child.stdin.as_mut().unwrap(), "{k}").unwrap();
        self.frame()
    }
    pub fn select(&mut self, k: &str, label: &str) -> String {
        let frame = self.key(k);
        assert!(
            frame
                .lines()
                .any(|l| l.starts_with('>') && l.ends_with(label)),
            "expected {label}: {frame}"
        );
        frame
    }
    pub fn walk(&mut self, events: &[Value]) -> Vec<String> {
        let mut frames = vec![self.select(OPEN, "Turn 1"), self.select(RIGHT, "Step 1")];
        let mut attempt = 0;
        for e in events {
            let n = e["attempt"].as_i64().unwrap();
            let key = if n != attempt {
                frames.push(self.select(
                    if attempt == 0 { RIGHT } else { DOWN },
                    &format!(
                            "Attempt {n}  {}",
                            if events
                                .iter()
                                .any(|x| x["attempt"] == n && x["event"] == "attempt_interrupted")
                            {
                                "interrupted"
                            } else {
                                "settled"
                            }
                        ),
                ));
                attempt = n;
                RIGHT
            } else {
                DOWN
            };
            let label = format!("#{} {}", e["seq"], e["event"].as_str().unwrap());
            let frame = self.select(key, &label);
            if let Some(ds) = e["payload"]["deltas"].as_array() {
                for d in ds {
                    assert!(
                        frame.contains(&format!(
                            "+{} us  {}  {}",
                            d["us"],
                            d["kind"].as_str().unwrap(),
                            d["text"]
                        )),
                        "{frame}"
                    );
                }
            }
            frames.push(frame);
            let raw = self.select(RIGHT, &format!("Raw event #{}", e["seq"]));
            let compact = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
            assert!(compact(&raw).contains(&compact(&e.to_string())), "{raw}");
            frames.push(raw);
            self.select(LEFT, &label);
        }
        frames
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let status = self.child.wait().unwrap();
        if !std::thread::panicking() {
            assert!(status.success())
        }
    }
}
