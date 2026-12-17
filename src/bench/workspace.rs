use super::*;
use std::{
    process::Child,
    sync::{Mutex, OnceLock},
    thread,
};

// Enabled only in the isolated benchmark daemon. Time includes waiting for
// the shared writer, not the provider or the client's round trip.
static COMMITS: OnceLock<Mutex<Vec<f64>>> = OnceLock::new();
pub fn instrument() {
    COMMITS.get_or_init(Default::default);
}
pub fn committed(start: Instant) {
    if let Some(samples) = COMMITS.get() {
        let elapsed = start.elapsed().as_secs_f64() * 1000.;
        let mut samples = samples.lock().unwrap();
        if samples.len() < 10000 {
            samples.push(elapsed);
        }
    }
}
pub fn samples() -> Result<Value> {
    let mut samples = COMMITS
        .get()
        .context("instrumentation disabled")?
        .lock()
        .unwrap();
    Ok(json!(std::mem::take(&mut *samples)))
}
const COUNT: usize = 100;
fn percentile(data: &mut [f64], p: usize) -> f64 {
    data.sort_by(f64::total_cmp);
    data[(data.len() * p).div_ceil(100) - 1]
}
fn commits(w: &mut Wire) -> Result<Value> {
    let mut samples: Vec<f64> = serde_json::from_value(w.call("commit_samples", json!({}))?)?;
    ensure!(!samples.is_empty(), "no writer samples");
    let p95 = percentile(&mut samples, 95);
    Ok(json!({"samples":samples.len(),"ms_p95":p95,"ms_max":samples.last()}))
}
fn socket(home: &std::path::Path) -> Result<Wire> {
    Wire::new(UnixStream::connect(home.join(".local/state/sock"))?)
}

fn seed(home: &std::path::Path, n: usize, idle: usize) -> Result<()> {
    let data = home.join(".local/share");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&data)?;
    let log = log::Log::open(&data)?;
    for _ in 1..n + idle {
        log.create()?;
    }
    // Give the non-reader a backlog larger than a Unix socket send buffer.
    let id = (n + idle) as i64;
    let write = |kind, p| log.record(id, (1, 1, 1), None, kind, p);
    write("user", json!({"text":"history"}))?;
    write(
        "attempt_started",
        json!({"context":[1],"system":log.blob("")?,"config":log.blob(r#"{"name":"sim"}"#)?}),
    )?;
    for i in 0..64 {
        write(
            "chunk_batch",
            json!({"deltas":[{"kind":"reasoning","text":"x".repeat(32768),"us":i*100000}]}),
        )?;
    }
    write(
        "chunk_batch",
        json!({"deltas":[{"kind":"text","text":"ready","us":6400000}]}),
    )?;
    write("attempt_settled", json!({"text":"ready"}))?;
    Ok(())
}
fn measure(
    home: &std::path::Path,
    n: usize,
    idle: usize,
    client: &mut Child,
    mode: Option<&str>,
) -> Result<Value> {
    let mut input = client.stdin.take().context("missing stdin")?;
    let mut lines = BufReader::new(client.stdout.take().context("missing stdout")?).lines();
    let mut frame = |key: Option<&str>, expected: &str| -> Result<f64> {
        let start = Instant::now();
        if let Some(k) = key {
            writeln!(input, "{k}")?;
        }
        let mut ack = key.is_none();
        let mut seen = false;
        for l in lines.by_ref() {
            let l = l?;
            seen |= l.contains(expected);
            ack |= l == "-- key --";
            if l.starts_with("-- frame ") {
                if ack {
                    ensure!(seen, "missing {expected}");
                    return Ok(start.elapsed().as_secs_f64() * 1000.);
                }
                seen = false;
            }
        }
        bail!("missing frame")
    };
    frame(None, "Assistant")?;
    let mut wire = socket(home)?;
    let daemon = wire.call("hello", json!({}))?["pid"]
        .as_u64()
        .context("missing pid")? as u32;
    let script: Vec<_> = (0..1200)
        .map(|i| json!({"at_ms":i*50,"choices":[{"delta":{"content":"word "}}]}))
        .collect();
    fs::write(home.join(".config/sim.json"), json!([script]).to_string())?;
    for id in 1..=n {
        wire.call("submit",json!({"session":id,"provider":"sim","text":format!("stream {id}"),"request_id":format!("s{id}")}))?;
    }
    thread::sleep(Duration::from_millis(250));
    let check = |w: &mut Wire| -> Result<()> {
        for id in 1..=n {
            ensure!(
                w.call("attach", json!({"session":id}))?["kind"] == "chunk_batch",
                "stream {id} not active"
            );
        }
        Ok(())
    };
    check(&mut wire)?;
    let before = check_plugin(&mut wire, mode)?;
    wire.call("commit_samples", json!({}))?;
    let start = Instant::now();
    let (a, b) = (usage(client.id())?.0, usage(daemon)?.0);
    let mut typing = Vec::new();
    let mut switching = Vec::new();
    let mut session = 1;
    let mut down = true;
    let mut drafts = vec![0; n.max(2)];
    let mut slow = None;
    let mut baseline = Value::Null;
    let mut blocked = Value::Null;
    let mut since = start;
    for i in 0..COUNT {
        if i == 30 {
            baseline = commits(&mut wire)?;
            since = Instant::now();
            let mut reader = socket(home)?;
            reader.send(json!({"v":1,"id":1,"method":"subscribe","params":{"session":n+idle,"after_seq":0}}))?;
            slow = Some(reader);
        }
        if i >= 30 && blocked.is_null() && since.elapsed() >= Duration::from_millis(850) {
            blocked = commits(&mut wire)?;
        }
        if i % 20 == 0 {
            wire.call("hello", json!({}))?;
        }
        drafts[session - 1] += 1;
        typing.push(frame(
            Some("a"),
            &format!("> {}▏", "a".repeat(drafts[session - 1])),
        )?);
        frame(Some("\x1b"), "Workspace")?;
        if session == n.max(2) {
            down = false;
        } else if session == 1 {
            down = true;
        }
        session = if down { session + 1 } else { session - 1 };
        switching.push(frame(
            Some(if down { "j" } else { "k" }),
            &format!("Session {session}  ·"),
        )?);
        frame(Some(""), &format!("Session {session}  ·"))?;
        thread::sleep(Duration::from_millis(35));
    }
    let (ca, cr) = usage(client.id())?;
    let (da, dr) = usage(daemon)?;
    let secs = start.elapsed().as_secs_f64();
    check(&mut wire)?;
    let after = check_plugin(&mut wire, mode)?;
    if mode == Some("healthy") {
        ensure!(
            after[0]["acknowledged"].as_u64() > before[0]["acknowledged"].as_u64(),
            "observer not progressing"
        );
    }
    ensure!(!blocked.is_null(), "no blocked writer samples");
    // Do not drain even the handshake. A peer close must make a write fail.
    let err = slow
        .context("missing non-reader")?
        .reader
        .get_mut()
        .write_all(b"\n")
        .err()
        .context("non-reader still connected")?;
    ensure!(
        matches!(
            err.kind(),
            std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
        ),
        "non-reader: {err}"
    );
    // Closing both pipes at once races a live redraw. Signal EOF first and
    // drain the final frames until the client has closed its end.
    drop(input);
    for line in lines {
        line?;
    }
    Ok(
        json!({"streams":n,"seconds":secs,"typing_ms_p50":percentile(&mut typing,50),"typing_ms_p95":percentile(&mut typing,95),"typing_ms_p99":percentile(&mut typing,99),"switch_ms_p95":percentile(&mut switching,95),
        "client_cpu_pct":(ca-a)*100./secs,"daemon_cpu_pct":(da-b)*100./secs,"client_rss_bytes":cr,"daemon_rss_bytes":dr,
        "commit_baseline":baseline,"commit_nonreader":blocked,"disconnected":true}),
    )
}
fn check_plugin(w: &mut Wire, mode: Option<&str>) -> Result<Value> {
    let Some(mode) = mode else {
        return Ok(Value::Null);
    };
    let samples = w.call("plugin_samples", json!({}))?;
    let s = &samples[0];
    ensure!(
        match mode {
            "none" => samples == json!([]),
            "healthy" => s["enabled"] == true && s["acknowledged"].as_u64().unwrap_or_default() > 0,
            _ => s["enabled"] == true && s["started"] == 1 && s["acknowledged"] == 0,
        },
        "invalid {mode} observer state: {samples}"
    );
    Ok(samples)
}
pub fn observer(mode: &str) -> Result<()> {
    for line in std::io::stdin().lock().lines() {
        let r: Value = serde_json::from_str(&line?)?;
        let result = if r["method"] == "hello" {
            json!({"on_event":true})
        } else {
            if mode == "stalled" {
                thread::sleep(Duration::from_secs(60));
            }
            Value::Null
        };
        println!("{}", json!({"v":1,"id":r["id"],"result":result}));
        std::io::stdout().flush()?;
    }
    Ok(())
}
pub fn plugins() -> Result<()> {
    let mut levels = json!({});
    let mut metrics = json!({});
    let mut baseline = 0.;
    for (i, mode) in ["none", "healthy", "stalled"].into_iter().enumerate() {
        isolated(i, |home| {
            seed(home, 4, 200)?;
            let dir = home.join(".config");
            fs::DirBuilder::new().mode(0o700).create(&dir)?;
            if mode != "none" {
                let command = json!([env::current_exe()?, "bench", "observer", mode]);
                fs::write(
                    dir.join("plugins.toml"),
                    format!("timeout_ms=30000\n[[plugin]]\nname='observer'\ncommand={command}\n"),
                )?;
            }
            let mut client = command(home)?
                .args(["--provider", "sim"])
                .env("SMIDDY_KEYS", "1")
                .env("SMIDDY_BENCH_COMMITS", "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?;
            let result = measure(home, 4, 200, &mut client, Some(mode));
            if result.is_err() {
                let _ = client.kill();
            }
            let status = client.wait()?;
            let mut level = result?;
            ensure!(status.success(), "client failed");
            let p95 = level["typing_ms_p95"]
                .as_f64()
                .context("missing typing p95")?;
            if mode == "none" {
                baseline = p95;
            }
            metrics[format!("{mode}_typing_ms_p95")] = json!(p95);
            level["change_pct"] = json!(100. * (p95 / baseline - 1.));
            level["within_provisional_10pct"] = json!(p95 <= baseline * 1.10);
            levels[mode] = level;
            Ok(())
        })?;
    }
    println!(
        "{}",
        json!({"build_id":format!("{:x}",Sha256::digest(fs::read(env::current_exe()?)?)),"machine":machine(),"idle":200,"samples_per_level":COUNT,"timeout_ms":30000,"levels":levels,"metrics":metrics,"budgets":{"s4_typing_ms_p95":null},"evaluation":"TBD: pass on complete report; compare within run"})
    );
    Ok(())
}
pub fn run(streams: &str, idle: usize) -> Result<()> {
    ensure!((2..=1000).contains(&idle), "expected 2..1000 idle sessions");
    let mut levels = Vec::new();
    let mut metrics = json!({});
    let mut budgets = json!({});
    let mut largest = None;
    let mut pass_at_4 = None;
    let mut failed = false;
    for part in streams.split(',') {
        let n = part.parse::<usize>()?;
        ensure!((1..=32).contains(&n), "expected 1..32 streams");
        let mut measured = None;
        let result = isolated(n, |home| {
            seed(home, n, idle)?;
            let mut client = command(home)?
                .args(["--provider", "sim"])
                .env("SMIDDY_KEYS", "1")
                .env("SMIDDY_BENCH_COMMITS", "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?;
            let result = measure(home, n, idle, &mut client, None);
            if result.is_err() {
                let _ = client.kill();
            }
            let status = client.wait()?;
            let level = result?;
            ensure!(status.success(), "client failed");
            measured = Some(level);
            Ok(())
        });
        // TBD limits pass on production of a complete measurement, not on
        // a guessed numeric threshold. Failed levels keep their own error.
        for k in ["typing_ms_p95", "switch_ms_p95", "commit_ms_p95"] {
            budgets[format!("n{n}_{k}")] = Value::Null;
        }
        if n == 4 {
            pass_at_4 = Some(result.is_ok());
        }
        match result {
            Ok(()) => {
                let mut level = measured.context("missing measurement")?;
                level["pass"] = json!(true);
                for k in ["typing_ms_p95", "switch_ms_p95"] {
                    metrics[format!("n{n}_{k}")] = level[k].clone();
                }
                metrics[format!("n{n}_commit_ms_p95")] =
                    level["commit_nonreader"]["ms_p95"].clone();
                largest = Some(n.max(largest.unwrap_or_default()));
                levels.push(level);
            }
            Err(error) => {
                failed = true;
                levels.push(json!({"streams":n,"pass":false,"error":error.to_string()}));
            }
        }
    }
    let largest = if !failed && largest == Some(32) {
        json!("≥32")
    } else {
        json!(largest)
    };
    let build = format!("{:x}", Sha256::digest(fs::read(env::current_exe()?)?));
    println!(
        "{}",
        json!({"build_id":build,"machine":machine(),"idle":idle,"samples_per_level":COUNT,"levels":levels,"metrics":metrics,"budgets":budgets,"evaluation":"TBD: pass on complete report","pass_at_4":pass_at_4,"largest_passing":largest,"timing":"pipe key to ratatui frame; switch between adjacent rows (N=1 alternates with idle); budgets unset"})
    );
    ensure!(!failed, "one or more workspace levels failed; see JSON");
    Ok(())
}
