use super::*;
use serde::{Deserialize, Serialize};
use std::{
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    process::Command,
};

// Only client state crosses exec. Rebuild the projections from the event log.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Bookmark {
    session: i64,
    read_only: bool,
    anchor: Option<usize>,
    top: Option<usize>,
    expanded: bool,
    input: String,
    model: Option<String>,
}
impl Bookmark {
    fn save(v: &View) -> Self {
        Self {
            session: v.session,
            read_only: v.read_only,
            anchor: v.anchor,
            top: v.top,
            expanded: v.expanded,
            input: v.input.clone(),
            model: v.model.clone(),
        }
    }
    fn restore(self) -> View {
        View {
            session: self.session,
            read_only: self.read_only,
            anchor: self.anchor,
            top: self.top,
            expanded: self.expanded,
            input: self.input,
            model: self.model,
            ..Default::default()
        }
    }
}
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Window {
    format: u32,
    provider: Option<String>,
    view: Bookmark,
    cached: Vec<Bookmark>,
    inspector: inspector::Position,
    picker: Option<Picker>,
    workspace: bool,
    filtering: bool,
    filter: String,
}
impl Window {
    pub(super) fn restore(self, client: &mut Client) -> Result<()> {
        ensure!(
            self.format == daemon::upgrade::RELOAD_FORMAT,
            "unsupported reload format"
        );
        ensure!(
            self.picker.as_ref().is_none_or(|p| p.at < p.entries.len()),
            "invalid picker position"
        );
        ensure!(self.view.session > 0, "missing reload session");
        client.view = self.view.restore();
        client.view.sync(&mut client.wire)?;
        client.view.inspector.restore(self.inspector);
        for v in self.cached {
            client.cached.insert(v.session, v.restore());
        }
        client.picker = self.picker;
        client.workspace = self.workspace;
        client.filtering = self.filtering;
        client.filter = self.filter;
        Ok(())
    }
}

// exec keeps the PID. Don't put private or arbitrarily long drafts in argv or env.
fn handoff(nonce: u128) -> String {
    format!("reload-{}-{nonce}.json", std::process::id())
}
pub(super) const REMOVE: &str = "Remove private draft file: ";
pub(super) const RECOVER: &str = "Reload failed; recover drafts in runtime/";

pub fn reload(paths: Paths, nonce: u128) -> Result<()> {
    let name = handoff(nonce);
    let path = paths.runtime.join(&name);
    let saved = fs::File::open(&path)
        .map(BufReader::new)
        .context("open reload file")
        .and_then(|f| serde_json::from_reader::<_, Window>(f).context("invalid reload file"));
    let provider = saved.as_ref().ok().and_then(|s| s.provider.clone());
    let restored = saved.and_then(|window| {
        let wire = daemon::attach(&paths)?;
        Client::attach(
            paths.clone(),
            wire,
            provider.as_deref(),
            window.view.session,
            Some(window),
        )
    });
    let mut client = match restored {
        Ok(mut client) => {
            if fs::remove_file(&path).is_err() {
                client.notice = format!("{REMOVE}{name}");
            }
            client
        }
        Err(error) => {
            // Keep the private file even if the daemon is still unavailable.
            let fallback =
                || Client::attach(paths.clone(), daemon::attach(&paths)?, Some("sim"), 1, None);
            let mut client = fallback().with_context(|| {
                format!(
                    "Reload failed: {error}; recover drafts from {}",
                    path.display()
                )
            })?;
            client.notice = format!("{RECOVER}{name}");
            client
        }
    };
    client.run(true)
}

pub(super) fn available(hello: &Value) -> Result<Option<String>> {
    let version = hello["version"]
        .as_str()
        .context("missing daemon version; run smiddy daemon restart")?;
    Ok(
        (hello["reload"] == daemon::upgrade::RELOAD_FORMAT
            && version != daemon::upgrade::version())
        .then(|| version.to_owned()),
    )
}

impl Client<'_> {
    pub(super) fn reconnect(&mut self) -> Result<()> {
        let wire = daemon::reconnect(&self.paths)?;
        self.upgrade = available(&wire.hello)?;
        self.reload_error = None;
        self.wire = wire;
        Ok(())
    }
    pub(super) fn reload_key(&self, k: event::KeyEvent) -> bool {
        self.upgrade.is_some()
            && k.code == KeyCode::Char('r')
            && k.modifiers == KeyModifiers::CONTROL
    }
    pub(super) fn exec_reload(&mut self) {
        if let Err(e) = self.replace() {
            self.reload_error = Some(format!("Reload failed: {e}"));
        }
    }
    fn replace(&mut self) -> Result<()> {
        let window = Window {
            format: daemon::upgrade::RELOAD_FORMAT,
            provider: self.provider.map(str::to_owned),
            view: Bookmark::save(&self.view),
            cached: self.cached.values().map(Bookmark::save).collect(),
            inspector: self.view.inspector.position(),
            picker: self.picker.clone(),
            workspace: self.workspace,
            filtering: self.filtering,
            filter: self.filter.clone(),
        };
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let path = self.paths.runtime.join(handoff(nonce));
        let mut file = fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let result = (|| {
            file.write_all(&serde_json::to_vec(&window)?)?;
            let (_guard, program) = daemon::upgrade::selected_slot(&self.paths)?;
            // A rollback may have completed since the notice was drawn.
            ensure!(
                available(&self.wire.call("hello", json!({}))?)? == self.upgrade,
                "daemon changed; retry Ctrl+R"
            );
            let error = Command::new(&program)
                .arg("--reload")
                .arg(nonce.to_string())
                .env_remove("SMIDDY_TEST_BUILD_ID")
                .exec();
            let slot = program.file_name().unwrap_or_default().to_string_lossy();
            bail!("check data/{slot} exists and is executable; Ctrl+R to retry ({error})")
        })();
        fs::remove_file(path)?;
        result
    }
}
