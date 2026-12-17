use super::*;
mod inspector;
pub mod workspace;
use sha2::{Digest, Sha256};
use std::process::{Command, Stdio};
use std::time::Instant;

fn compare(a: &str, b: &str) -> Result<()> {
    let base: Value = serde_json::from_slice(&fs::read(a)?)?;
    let candidate: Value = serde_json::from_slice(&fs::read(b)?)?;
    for (metric, limit) in base["budgets"].as_object().context("missing budgets")? {
        if limit.is_null() {
            continue;
        }
        let value = candidate["metrics"][metric]
            .as_f64()
            .with_context(|| format!("missing metric {metric}"))?;
        ensure!(
            value <= limit.as_f64().context("invalid budget")?,
            "{metric} = {value} exceeds {limit}"
        );
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn usage(pid: u32) -> Result<(f64, u64)> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let fields: Vec<_> = stat
        .rsplit_once(')')
        .context("bad proc stat")?
        .1
        .split_whitespace()
        .collect();
    // sysconf reads a process-independent constant without pointer arguments.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    ensure!(ticks > 0 && page > 0, "invalid sysconf");
    Ok((
        (fields[11].parse::<f64>()? + fields[12].parse::<f64>()?) / ticks as f64,
        fields[21].parse::<u64>()? * page as u64,
    ))
}
#[cfg(not(target_os = "linux"))]
fn usage(pid: u32) -> Result<(f64, u64)> {
    let out = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "time=,rss="])
        .output()?;
    let s = String::from_utf8(out.stdout)?;
    let mut fields = s.split_whitespace();
    let mut seconds = 0.;
    for field in fields.next().context("missing cpu time")?.split(':') {
        seconds = seconds * 60. + field.parse::<f64>()?;
    }
    Ok((
        seconds,
        fields.next().context("missing RSS")?.parse::<u64>()? * 1024,
    ))
}

fn command(home: &PathBuf) -> Result<Command> {
    let mut cmd = Command::new(env::current_exe()?);
    cmd.env_remove("EXPLABS_API_KEY").env("SMIDDY_HOME", home);
    Ok(cmd)
}
fn bytes(home: &std::path::Path) -> Result<u64> {
    let db = home.join(".local/share/events.db");
    Ok(db.metadata()?.len() + db.with_extension("db-wal").metadata()?.len())
}
fn sample(home: &PathBuf, metrics: &mut Value) -> Result<()> {
    let mut cmd = command(home)?;
    cmd.args(["--provider", "sim"])
        .env("SMIDDY_BENCH_READY", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let start = Instant::now();
    let mut client = cmd.spawn()?;
    let result = measure(home, metrics, &mut client, start);
    if result.is_err() {
        let _ = client.kill();
        let _ = client.wait();
    }
    result
}
fn measure(
    home: &PathBuf,
    metrics: &mut Value,
    client: &mut std::process::Child,
    start: Instant,
) -> Result<()> {
    let mut lines = BufReader::new(client.stdout.take().unwrap()).lines();
    let ready = lines.next().context("no daemon")??;
    let ready_ms = start.elapsed().as_secs_f64() * 1000.;
    let pid = ready
        .strip_prefix("ready ")
        .context("no handshake")?
        .parse()?;
    let mut frame = |reply: bool| -> Result<()> {
        let mut settled = false;
        for line in lines.by_ref() {
            let line = line?;
            settled |= line == "smiddy: Hello, world!";
            if line.starts_with("-- frame ") && (!reply || settled) {
                return Ok(());
            }
        }
        bail!("missing frame")
    };
    frame(false)?;
    let cold = start.elapsed().as_secs_f64() * 1000.;
    let client_id = client.id();
    let cpu = || -> Result<f64> { Ok(usage(client_id)?.0 + usage(pid)?.0) };
    let t = Instant::now();
    let initial = cpu()?;
    std::thread::sleep(Duration::from_millis(250));
    let idle = (cpu()? - initial) * 100. / t.elapsed().as_secs_f64();
    let before = bytes(home)?;
    let initial = cpu()?;
    let t = Instant::now();
    writeln!(client.stdin.as_mut().unwrap(), "hello")?;
    frame(true)?;
    let active = (cpu()? - initial) * 100. / t.elapsed().as_secs_f64();
    for (name, value) in [
        ("cold_editable_ms", cold),
        ("daemon_ready_ms", ready_ms),
        ("idle_cpu_pct", idle),
        ("active_cpu_pct", active),
        ("client_rss_bytes", usage(client.id())?.1 as f64),
        ("daemon_rss_bytes", usage(pid)?.1 as f64),
        (
            "db_wal_bytes_per_turn",
            bytes(home)?.saturating_sub(before) as f64,
        ),
    ] {
        metrics[name].as_array_mut().unwrap().push(json!(value))
    }
    ensure!(client.wait()?.success(), "client failed");
    let mut warm = command(home)?;
    warm.stdin(Stdio::null()).stdout(Stdio::null());
    let t = Instant::now();
    ensure!(warm.status()?.success(), "warm attach failed");
    metrics["warm_attach_ms"]
        .as_array_mut()
        .unwrap()
        .push(json!(t.elapsed().as_secs_f64() * 1000.));
    Ok(())
}

fn machine() -> Value {
    #[cfg(target_os = "linux")]
    let cpu = fs::read_to_string("/proc/cpuinfo").ok().and_then(|info| {
        info.lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(k, _)| matches!(k.trim(), "model name" | "Hardware" | "CPU part"))
            .map(|(_, v)| v.trim().to_owned())
    });
    #[cfg(not(target_os = "linux"))]
    let cpu = Command::new("sysctl")
        .args(["-n", "machdep.cpu.brand_string"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned());
    json!({"os":env::consts::OS,"arch":env::consts::ARCH,"cpu":cpu,"available_cores":std::thread::available_parallelism().ok()})
}
fn isolated(i: usize, run: impl FnOnce(&PathBuf) -> Result<()>) -> Result<()> {
    let home = PathBuf::from(format!("/tmp/smiddy-{}-{i}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&home)?;
    let result = run(&home);
    let stop = command(&home)?.args(["daemon", "stop"]).status();
    if !matches!(&stop,Ok(status) if status.success()) {
        // Do not unlink a running writer's database and lock.
        let lock = fs::File::open(home.join(".local/state/daemon.lock"))?;
        lock.try_lock().with_context(|| {
            format!(
                "stop failed; live daemon home retained at {}",
                home.display()
            )
        })?;
        fs::remove_dir_all(&home)?;
        bail!("stop failed: {stop:?}");
    }
    fs::remove_dir_all(home)?;

    result
}
fn startup() -> Result<()> {
    let mut samples = json!({
        "cold_editable_ms":[],"daemon_ready_ms":[],"warm_attach_ms":[],
        "idle_cpu_pct":[],"active_cpu_pct":[],
        "client_rss_bytes":[],"daemon_rss_bytes":[],"db_wal_bytes_per_turn":[]
    });
    const COUNT: usize = 12;
    for i in 0..COUNT {
        isolated(i, |home| sample(home, &mut samples))?;
    }
    let mut metrics = json!({});
    for (name, values) in samples.as_object_mut().unwrap() {
        let values = values.as_array_mut().unwrap();
        values.sort_by(|a, b| a.as_f64().unwrap().total_cmp(&b.as_f64().unwrap()));
        for p in [50, 95, 99] {
            metrics[format!("{name}_p{p}")] = values[(COUNT * p).div_ceil(100) - 1].clone();
        }
    }
    let build = format!("{:x}", Sha256::digest(fs::read(env::current_exe()?)?));
    println!(
        "{}",
        json!({"build_id":build,"machine":machine(),"samples":COUNT,"metrics":metrics,"budgets":{}})
    );
    Ok(())
}
pub fn run(args: &[String]) -> Result<()> {
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["startup", "--provider", "sim", "--json"] => startup(),
        ["inspector", "--events", counts, "--json"] => inspector::run(counts),
        ["workspace", "--streams", streams, "--idle", idle, "--json"] => {
            workspace::run(streams, idle.parse()?)
        }
        ["plugins"] | ["plugins", "--json"] => workspace::plugins(),
        ["observer", mode @ ("healthy" | "stalled")] => workspace::observer(mode),
        ["compare", a, b] => compare(a, b),
        _ => {
            bail!(
                "usage: smiddy bench startup --provider sim --json | bench inspector --events 10000,100000 --json | bench workspace --streams 1,2,4,8,16,32 --idle 200 --json | bench plugins | bench compare a.json b.json"
            )
        }
    }
}
