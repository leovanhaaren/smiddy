use super::*;
use std::{
    collections::VecDeque,
    sync::{Condvar, mpsc},
    thread::JoinHandle,
};

struct Request {
    hook: Hook,
    params: Value,
    deadline: Instant,
    reply: mpsc::Sender<Value>,
}
pub struct Reply(mpsc::Receiver<Value>, Instant);
impl Reply {
    pub fn wait(self) -> Result<Value> {
        self.0
            .recv_timeout(self.1.saturating_duration_since(Instant::now()))
            .context("plugin unavailable")
    }
}
#[derive(Default)]
struct Queue {
    events: VecDeque<Arc<Value>>,
    requests: VecDeque<Request>,
    dropped: std::collections::BTreeMap<i64, u64>,
    stopped: bool,
    started: u64,
    acknowledged: u64,
}
pub struct Handle {
    pub name: String,
    pub info: Value,
    limits: Limits,
    queue: Mutex<Queue>,
    wake: Condvar,
    interrupt: Option<UnixStream>,
    worker: Mutex<Option<JoinHandle<()>>>,
}
fn validate_info(info: &Value) -> Result<()> {
    for (key, value) in info.as_object().context("invalid hello")? {
        match key.as_str() {
            "on_event" | "before_request" => ensure!(value.is_boolean(), "expected boolean"),
            "tools" => {
                for (name, desc) in value.as_object().context("invalid tools")? {
                    ensure!(
                        identifier(name)
                            && !tools::DEFINITIONS.iter().any(|d| d.0 == name)
                            && desc.as_str().is_some_and(|s| !s.is_empty()),
                        "invalid tool"
                    );
                }
            }
            "commands" => {
                let mut commands = BTreeSet::new();
                for name in value.as_array().context("invalid commands")? {
                    ensure!(commands.insert(name.as_str()), "duplicate command");
                    ensure!(name.as_str().is_some_and(identifier), "invalid command");
                }
            }
            _ => bail!("unknown hook"),
        }
    }
    Ok(())
}
pub fn start(entry: Entry, limits: Limits, dir: PathBuf) -> Result<(Arc<Handle>, Box<dyn Plugin>)> {
    let (mut plugin, interrupt): (Box<dyn Plugin>, _) = if entry.argv.is_empty() {
        let description = fs::read_to_string(dir.join("tools/audit_echo.md"))?;
        agent::check_secret(&json!(description))?;
        (
            Box::new(Audit {
                description,
                ..Audit::default()
            }),
            None,
        )
    } else {
        let external = external::External::spawn(&entry.argv, dir)?;
        let interrupt = external.interrupt()?;
        (Box::new(external), Some(interrupt))
    };
    // Leave time for the daemon startup and reload handshakes.
    let info = plugin.hello(Instant::now() + limits.timeout.min(Duration::from_secs(3)))?;
    validate_info(&info)?;
    Ok((
        Arc::new(Handle {
            name: entry.name,
            info,
            limits,
            queue: Mutex::default(),
            wake: Condvar::new(),
            interrupt,
            worker: Mutex::default(),
        }),
        plugin,
    ))
}
impl Handle {
    pub fn names(&self) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        if let Some(tools) = self.info["tools"].as_object() {
            names.extend(tools.keys().map(|name| format!("tool:{name}")));
        }
        if let Some(commands) = self.info["commands"].as_array() {
            names.extend(
                commands
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|name| format!("command:{name}")),
            );
        }
        names
    }
    pub fn samples(&self) -> Value {
        let q = self.queue.lock().unwrap();
        json!({"started":q.started,"acknowledged":q.acknowledged,"enabled":!q.stopped})
    }
    pub fn enabled(&self) -> bool {
        !self.queue.lock().unwrap().stopped
    }
    pub fn observes(&self) -> bool {
        self.info["on_event"] == true && self.enabled()
    }
    pub fn notify(&self, event: Arc<Value>) {
        let mut q = self.queue.lock().unwrap();
        if q.stopped {
            return;
        }
        if q.events.len() == self.limits.capacity
            && let Some(event) = q.events.pop_front()
        {
            *q.dropped
                .entry(event["session"].as_i64().unwrap_or(1))
                .or_default() += 1;
        }
        q.events.push_back(event);
        self.wake.notify_one();
    }
    pub fn request(&self, hook: Hook, params: Value) -> Result<Reply> {
        let mut q = self.queue.lock().unwrap();
        ensure!(!q.stopped, "plugin disabled");
        ensure!(q.requests.len() < self.limits.capacity, "plugin busy");
        let (reply, rx) = mpsc::channel();
        let deadline = Instant::now() + self.limits.timeout.min(Duration::from_secs(3));
        q.requests.push_back(Request {
            hook,
            params,
            deadline,
            reply,
        });
        self.wake.notify_one();
        Ok(Reply(rx, deadline))
    }
    pub fn stop(&self) {
        self.queue.lock().unwrap().stopped = true;
        self.wake.notify_one();
        if let Some(io) = &self.interrupt {
            let _ = io.shutdown(std::net::Shutdown::Both);
        }
        if let Some(handle) = self.worker.lock().unwrap().take() {
            let _ = handle.join();
        }
    }
    pub fn run(self: &Arc<Self>, mut plugin: Box<dyn Plugin>, db: Shared) -> Result<()> {
        let h = self.clone();
        *self.worker.lock().unwrap() = Some(thread::Builder::new().spawn(move || {
            let mut session = 1;
            let result = h.process(&db, &mut *plugin, &mut session);
            let report = {
                let mut q = h.queue.lock().unwrap();
                let running = !q.stopped;
                q.stopped = true;
                q.requests.clear();
                q.events.clear();
                running
            };
            drop(plugin);
            if report
                && let Err(e) = result
                && disabled(&db, session, &h.name, &e.to_string()).is_err()
            {
                eprintln!("could not record plugin failure")
            }
            if h.loss(&db).is_err() {
                eprintln!("could not record plugin loss")
            }
        })?);
        Ok(())
    }
    fn loss(&self, db: &Shared) -> Result<()> {
        let dropped = std::mem::take(&mut self.queue.lock().unwrap().dropped);
        for (session, dropped) in dropped {
            diagnostic(
                db,
                session,
                "plugin_dropped",
                json!({"plugin":self.name,"count":dropped,"capacity":self.limits.capacity}),
            )?;
        }
        Ok(())
    }
    fn process(&self, db: &Shared, plugin: &mut dyn Plugin, session: &mut i64) -> Result<()> {
        loop {
            self.loss(db)?;
            plugin.idle()?;
            let mut q = self.queue.lock().unwrap();
            if q.stopped {
                return Ok(());
            }
            if let Some(r) = q.requests.pop_front() {
                drop(q);
                *session = r.params["session"].as_i64().unwrap_or(1);
                // Don't start an exchange on the last scheduling tick: queue
                // delay alone is not evidence that the plugin is unresponsive.
                let reserve = (self.limits.timeout / 10).min(Duration::from_millis(5));
                if r.deadline.saturating_duration_since(Instant::now()) <= reserve {
                    continue;
                }
                let value = plugin.call(r.hook, &r.params, r.deadline)?;
                ensure!(value.is_string(), "expected text result");
                let _ = r.reply.send(value);
            } else if let Some(e) = q.events.pop_front() {
                q.started += 1;
                drop(q);
                *session = e["session"].as_i64().context("missing session")?;
                let record =
                    plugin.call(Hook::OnEvent, &e, Instant::now() + self.limits.timeout)?;
                self.queue.lock().unwrap().acknowledged += 1;
                if !record.is_null() {
                    ensure!(
                        record
                            .as_object()
                            .is_some_and(|o| o.values().all(|v| !v.is_object() && !v.is_array())),
                        "expected flat record or null"
                    );
                    diagnostic(
                        db,
                        *session,
                        "plugin_record",
                        json!({"plugin":self.name,"seq":e["seq"],"record":record}),
                    )?;
                }
            } else {
                let interval = self.limits.timeout.min(Duration::from_millis(100));
                drop(self.wake.wait_timeout(q, interval).unwrap());
            }
        }
    }
}
