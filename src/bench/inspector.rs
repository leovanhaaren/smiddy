use super::*;
use std::process::Child;

const SAMPLES: usize = 24;

// Seed a separate history before starting the daemon. A full turn contains
// 97 batches; the last turn absorbs any remainder.
fn seed(home: &std::path::Path, count: usize) -> Result<()> {
    let paths = Paths {
        runtime: home.join(".local/state"),
        data: home.join(".local/share"),
        config: home.join(".config"),
    };
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&paths.data)?;
    let log = log::Log::open(&paths)?;
    let tx = log.0.unchecked_transaction()?;
    tx.execute("INSERT INTO sessions VALUES(2)", [])?;
    let config = log.blob(&json!({"name":"sim"}).to_string())?;
    let system = log.blob("")?;
    let mut context = vec![];
    let mut next = 1;
    let mut turn = 1;
    while next <= count {
        let record = |kind, p| log.record(2, (turn, 1, 1), None, kind, p);
        let len = match count - next + 1 {
            n if n < 104 => n,
            _ => 100,
        };
        context.push(next);
        record(
            "user",
            json!({"text":"hello","request_id":format!("history-{turn}")}),
        )?;
        record(
            "attempt_started",
            json!({"context":context,"system":system,"config":config}),
        )?;
        for i in 0..len - 3 {
            record(
                "chunk_batch",
                json!({"deltas":[{"kind":"text","text":"x","us":i*100000}]}),
            )?;
        }
        record("attempt_settled", json!({"text":"x".repeat(len-3)}))?;
        next += len;
        context.push(next - 1);
        turn += 1;
    }
    tx.commit()?;
    ensure!(log.cursor(2)? == count as i64, "seed length mismatch");
    Ok(())
}

fn stream(home: &std::path::Path, metrics: &mut Value) -> Result<()> {
    let mut w = Wire::new(UnixStream::connect(home.join(".local/state/sock"))?)?;
    let wal = home.join(".local/share/events.db-wal");
    let mut peak = wal.metadata()?.len();
    let mut settled = 0;
    let mut active = false;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(60) {
        if !active {
            w.call(
                "submit",
                json!({"provider":"sim","text":"hello","request_id":format!("sim-{settled}")}),
            )?;
            active = true;
        }
        std::thread::sleep(Duration::from_millis(25));
        let state = w.call("attach", json!({}))?;
        ensure!(state["kind"] != "attempt_failed", "sim failed");
        if state["kind"] == "attempt_settled" {
            settled += 1;
            active = false;
        }
        peak = peak.max(wal.metadata()?.len());
    }
    ensure!(settled > 0, "no sim turns completed");
    metrics["stream_duration_s"] = json!(start.elapsed().as_secs_f64());
    metrics["stream_turns"] = json!(settled);
    metrics["wal_peak_bytes"] = json!(peak);
    Ok(())
}

fn measure(
    home: &std::path::Path,
    count: usize,
    metrics: &mut Value,
    hold: bool,
    client: &mut Child,
    start: Instant,
) -> Result<f64> {
    let mut input = client.stdin.take().context("missing client input")?;
    let mut lines = BufReader::new(client.stdout.take().context("missing client output")?).lines();
    let mut frame = |expected: &str| -> Result<()> {
        let mut found = false;
        for line in lines.by_ref() {
            let line = line?;
            found |= line.contains(expected);
            if line == format!("-- frame {count} --") {
                ensure!(found, "missing {expected}");
                return Ok(());
            }
        }
        bail!("missing frame")
    };
    frame("Ctrl+T Inspector")?;
    metrics[format!("attach_{count}_ms")] = json!(start.elapsed().as_secs_f64() * 1000.);
    let mut samples = Vec::new();
    for i in 0..SAMPLES {
        let t = Instant::now();
        writeln!(input, "\x14")?;
        frame("> + Turn")?;
        samples.push(t.elapsed().as_secs_f64() * 1000.);
        if i + 1 < SAMPLES {
            writeln!(input, "\x1b")?;
            frame("Ctrl+T Inspector")?;
        }
    }
    if hold {
        writeln!(input, "\x1b[C")?;
        frame(">   + Step")?;
        stream(home, metrics)?;
        writeln!(input, "\x1b[C")?;
        frame(">     + Attempt")?;
    }
    drop(input);
    ensure!(client.wait()?.success(), "history client failed");
    samples.sort_by(f64::total_cmp);
    let p95 = samples[(SAMPLES * 95).div_ceil(100) - 1];
    metrics[format!("open_{count}_ms_p95")] = json!(p95);
    metrics[format!("open_{count}_ms_p50")] = json!(samples[SAMPLES / 2 - 1]);
    Ok(p95)
}

pub fn run(counts: &str) -> Result<()> {
    let (a, b) = counts
        .split_once(',')
        .context("expected two event counts")?;
    let sizes = [a.parse::<usize>()?, b.parse::<usize>()?];
    ensure!(
        sizes[0] >= 4 && sizes[0] < sizes[1] && sizes[1] <= 100000,
        "expected increasing counts between 4 and 100000"
    );
    let mut metrics = json!({});
    let mut times = [0.; 2];
    for (i, count) in sizes.into_iter().enumerate() {
        isolated(i, |home| {
            seed(home, count)?;
            let start = Instant::now();
            let mut client = command(home)?
                .args(["--session", "2"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?;
            match measure(home, count, &mut metrics, i == 1, &mut client, start) {
                Ok(p95) => times[i] = p95,
                Err(e) => {
                    let _ = client.kill();
                    let _ = client.wait();
                    return Err(e);
                }
            }
            Ok(())
        })?;
    }
    metrics["open_p95_ratio"] = json!(times[1] / times[0]);
    let build = format!("{:x}", Sha256::digest(fs::read(env::current_exe()?)?));
    println!(
        "{}",
        json!({"build_id":build,"machine":machine(),"samples":SAMPLES,"events":sizes,"metrics":metrics,"budgets":{}})
    );
    Ok(())
}
