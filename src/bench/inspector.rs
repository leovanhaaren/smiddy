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
    let log = log::Log::open(&paths.data)?;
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
    let wal_bytes = || match wal.metadata() {
        Ok(meta) => Ok(meta.len()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e),
    };
    let mut peak = wal_bytes()?;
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
        peak = peak.max(wal_bytes()?);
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
) -> Result<(f64, f64)> {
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
    let key = Instant::now();
    writeln!(input, "\x14")?;
    frame("> + Turn")?;
    let elapsed = start.elapsed().as_secs_f64() * 1000.;
    let redraw = key.elapsed().as_secs_f64() * 1000.;
    if hold {
        writeln!(input, "\x1b[C")?;
        frame(">   + Step")?;
        stream(home, metrics)?;
        writeln!(input, "\x1b[C")?;
        frame(">     + Attempt")?;
    }
    drop(input);
    ensure!(client.wait()?.success(), "history client failed");
    Ok((elapsed, redraw))
}

fn percentiles(metrics: &mut Value, key: &str, mut samples: Vec<f64>) -> f64 {
    samples.sort_by(f64::total_cmp);
    let p95 = samples[(samples.len() * 95).div_ceil(100) - 1];
    metrics[format!("{key}_p95")] = json!(p95);
    metrics[format!("{key}_p50")] = json!(samples[samples.len() / 2 - 1]);
    p95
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
            let mut opens = Vec::new();
            let mut keys = Vec::new();
            // Start a fresh client every time: attach, history sync and tree
            // construction all precede the first usable Inspector frame.
            for sample in 0..SAMPLES {
                let start = Instant::now();
                let mut client = command(home)?
                    .args(["--session", "2"])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()?;
                match measure(
                    home,
                    count,
                    &mut metrics,
                    i == 1 && sample + 1 == SAMPLES,
                    &mut client,
                    start,
                ) {
                    Ok((open, key)) => {
                        opens.push(open);
                        keys.push(key);
                    }
                    Err(e) => {
                        let _ = client.kill();
                        let _ = client.wait();
                        return Err(e);
                    }
                }
            }
            times[i] = percentiles(&mut metrics, &format!("open_{count}_ms"), opens);
            percentiles(&mut metrics, &format!("ctrl_t_{count}_ms"), keys);
            Ok(())
        })?;
    }
    metrics["open_p95_ratio"] = json!(times[1] / times[0]);
    let mut budgets = json!({"wal_peak_bytes":null});
    let mut passes = json!({"wal_peak_bytes":null});
    for (count, time) in sizes.into_iter().zip(times) {
        if count == 10000 {
            budgets["open_10000_ms_p95"] = json!(100.);
            passes["open_10000_ms_p95"] = json!(time < 100.);
        }
    }
    if sizes == [10000, 100000] {
        budgets["open_p95_ratio"] = json!(2.);
        passes["open_p95_ratio"] = json!(times[1] <= 2. * times[0]);
    }
    let build = format!("{:x}", Sha256::digest(fs::read(env::current_exe()?)?));
    println!(
        "{}",
        json!({"build_id":build,"machine":machine(),"samples":SAMPLES,"events":sizes,"metrics":metrics,"budgets":budgets,"provisional_pass":passes,"timing":"new client through selected Inspector turn, including attach and tree build"})
    );
    Ok(())
}
