mod agent;
mod batch;
mod bench;
mod context;
mod daemon;
mod inspector;
mod log;
mod plugins;
mod provider;
mod replay;
mod tools;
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

#[derive(Clone)]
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
struct Wire {
    reader: BufReader<UnixStream>,
    hello: Value,
}
impl Wire {
    fn new(stream: UnixStream) -> Result<Self> {
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        Ok(Self {
            reader: BufReader::new(stream),
            hello: Value::Null,
        })
    }
    fn read(&mut self) -> Result<Value> {
        let mut line = String::new();
        (&mut self.reader).take(MAX).read_line(&mut line)?;
        ensure!(line.ends_with('\n'), "socket closed or frame too large");
        Ok(serde_json::from_str(&line)?)
    }
    fn send(&mut self, value: Value) -> Result<()> {
        let frame = format!("{value}\n");
        ensure!(frame.len() as u64 <= MAX, "frame too large");
        self.reader.get_mut().write_all(frame.as_bytes())?;
        Ok(())
    }
    fn expand(&mut self, e: &mut Value) -> Result<()> {
        if let Some(id) = e["payload"]["blob_id"].as_str() {
            let mut raw = String::new();
            let mut offset = 0;
            loop {
                let r = self.call("blob", json!({"id":id,"offset":offset}))?;
                let part = r["part"].as_str().context("missing blob")?;
                raw.push_str(part);
                offset += part.chars().count();
                if r["total"] == offset {
                    break;
                }
                ensure!(!part.is_empty(), "truncated blob");
            }
            e["payload"] = serde_json::from_str(&raw)?;
        }

        Ok(())
    }
    fn page(&mut self, session: i64, after: i64, end: i64) -> Result<Vec<Value>> {
        let Value::Array(events) = self.call(
            "page",
            json!({"session":session,"after_seq":after,"end":end}),
        )?
        else {
            bail!("missing page")
        };
        Ok(events)
    }
    fn export(&mut self, session: i64) -> Result<()> {
        let end = self
            .call("cursor", json!({"session":session}))?
            .as_i64()
            .context("missing cursor")?;
        let mut after = 0;
        let mut out = std::io::stdout().lock();
        while after < end {
            let events = self.page(session, after, end)?;
            ensure!(!events.is_empty(), "missing events");
            for event in events {
                after += 1;
                ensure!(event["seq"] == after, "event gap");
                if let Err(e) = writeln!(out, "{event}") {
                    if e.kind() == std::io::ErrorKind::BrokenPipe {
                        return Ok(());
                    }
                    return Err(e.into());
                }
            }
        }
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
    if args == ["claude-worker"] {
        return agent::claude::worker();
    }
    let paths = Paths::new()?;
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["--self-test"] => daemon::upgrade::self_test(&paths),
        ["daemon", "upgrade", candidate] => daemon::upgrade::command(&paths, Some(candidate)),
        ["daemon", "rollback"] => daemon::upgrade::command(&paths, None),
        ["daemon-activate", id] => daemon::upgrade::activate(&paths, id),
        ["daemon"] => daemon::serve(paths),
        ["daemon", "stop"] => daemon::stop(&paths, false),
        ["daemon", "restart"] => daemon::stop(&paths, true),
        ["plugins", "reload"] => {
            println!(
                "{}",
                daemon::attach(&paths)?.call("plugins_reload", json!({}))?
            );
            Ok(())
        }
        ["plugins", "run", name, input] => {
            println!(
                "{}",
                daemon::attach(&paths)?.call("plugins_run", json!({"name":name,"input":input}))?
            );
            Ok(())
        }
        ["status"] => {
            println!("{}", daemon::attach(&paths)?.call("hello", json!({}))?);
            Ok(())
        }
        ["log", "--session", id, "--json"] => daemon::attach(&paths)?.export(id.parse()?),
        ["replay", "--session", id, "--provider", "sim"] => {
            let id = id.parse::<i64>()?;
            let mut wire = daemon::attach(&paths)?;
            // A replay commits atomically and can take longer than an idle RPC.
            // Wait for its actual outcome rather than encouraging duplicate retries.
            wire.reader.get_mut().set_read_timeout(None)?;
            println!("{}", wire.call("replay", json!({"session":id}))?);
            Ok(())
        }
        ["--reload", nonce] => tui::reload(paths, nonce.parse()?),
        ["--session", id] => tui::run(paths, None, id.parse()?),
        [] => tui::run(paths, None, 1),
        ["--provider", name] => tui::run(paths, Some(name), 1),
        _ => bail!(
            "usage: smiddy [--provider NAME[:MODEL]] | --session ID | log --session ID --json (JSON Lines) | replay --session ID --provider sim | plugins reload | plugins run NAME INPUT | status | daemon [stop|restart|upgrade PATH|rollback] | bench ..."
        ),
    }
}
