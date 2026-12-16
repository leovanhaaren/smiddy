mod batch;
mod bench;
mod daemon;
mod log;
mod provider;
mod tui;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{fs::DirBuilderExt, net::UnixStream},
    path::PathBuf,
    time::Duration,
};

struct Paths {
    runtime: PathBuf,
    data: PathBuf,
    config: PathBuf,
}
impl Paths {
    fn new() -> Result<Self> {
        let dir = |name: &str, fallback: &str| -> Result<PathBuf> {
            if let Some(home) = env::var_os("SMIDDY_HOME") {
                return Ok(PathBuf::from(home).join(fallback));
            }
            Ok(env::var_os(name)
                .map(PathBuf::from)
                .unwrap_or(
                    PathBuf::from(env::var_os("HOME").context("missing HOME")?).join(fallback),
                )
                .join("smiddy"))
        };
        let paths = Self {
            runtime: dir("XDG_RUNTIME_DIR", ".local/state")?,
            data: dir("XDG_DATA_HOME", ".local/share")?,
            config: dir("XDG_CONFIG_HOME", ".config")?,
        };
        for path in [&paths.runtime, &paths.data, &paths.config] {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(path)?;
            ensure!(
                fs::symlink_metadata(path)?.is_dir()
                    && std::os::unix::fs::PermissionsExt::mode(&path.metadata()?.permissions())
                        & 0o077
                        == 0,
                "expected private directory: {}",
                path.display()
            );
        }
        Ok(paths)
    }
    fn socket(&self) -> PathBuf {
        self.runtime.join("sock")
    }
}

const MAX: u64 = 1 << 20;
struct Wire(BufReader<UnixStream>);
impl Wire {
    fn new(stream: UnixStream) -> Result<Self> {
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        Ok(Self(BufReader::new(stream)))
    }
    fn read(&mut self) -> Result<Value> {
        let mut line = String::new();
        (&mut self.0).take(MAX).read_line(&mut line)?;
        ensure!(line.ends_with('\n'), "socket closed or frame too large");
        Ok(serde_json::from_str(&line)?)
    }
    fn send(&mut self, value: Value) -> Result<()> {
        let frame = format!("{value}\n");
        ensure!(frame.len() as u64 <= MAX, "frame too large");
        self.0.get_mut().write_all(frame.as_bytes())?;
        Ok(())
    }
    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.send(json!({"v":1,"id":1,"method":method,"params":params}))?;
        let mut reply = self.read()?;
        if method == "hello" && reply["result"]["v"] != 1 {
            bail!("protocol mismatch; run smiddy daemon restart")
        }
        if let Some(err) = reply["error"].as_str() {
            bail!("{err}")
        }
        ensure!(
            reply["id"] == 1 && reply.get("result").is_some(),
            "invalid reply"
        );
        Ok(reply["result"].take())
    }
}
fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    if args.first().is_some_and(|x| x == "bench") {
        return bench::run(&args[1..]);
    }
    let paths = Paths::new()?;
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["daemon"] => daemon::serve(paths),
        ["daemon", "stop"] => daemon::stop(&paths),
        ["daemon", "restart"] => {
            daemon::stop(&paths)?;
            daemon::attach(&paths)?;
            Ok(())
        }
        ["status"] => {
            println!("{}", daemon::attach(&paths)?.call("hello", json!({}))?);
            Ok(())
        }
        [] => tui::run(paths, None),
        ["--provider", name @ ("sim" | "explabs")] => tui::run(paths, Some(name)),
        _ => bail!(
            "usage: smiddy [--provider sim|explabs] | status | daemon [stop|restart] | bench ..."
        ),
    }
}
