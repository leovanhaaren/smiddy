use super::*;
use serde::{Deserialize, Serialize};
use std::{
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    process::Command,
};

// Only client state crosses exec. Rebuild the projections from the event log.
#[derive(Serialize, Deserialize)]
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
#[derive(Serialize, Deserialize)]
pub(super) struct Window {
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
fn handoff(paths: &Paths) -> PathBuf {
    paths.runtime.join(format!("reload-{}", std::process::id()))
}
pub fn reload(paths: Paths) -> Result<()> {
    let path = handoff(&paths);
    let file = fs::File::open(&path)?;
    fs::remove_file(path)?;
    let mut window: Window = serde_json::from_reader(BufReader::new(file))?;
    let provider = window.provider.take();
    start(
        paths,
        provider.as_deref(),
        window.view.session,
        Some(window),
    )
}

impl Client<'_> {
    pub(super) fn reconnect(&mut self) -> Result<()> {
        let mut wire = daemon::reconnect(&self.paths)?;
        let hello = wire.call("hello", json!({}))?;
        let version = hello["version"]
            .as_str()
            .context("missing daemon version")?;
        if version != self.daemon_version {
            self.upgrade = (version != daemon::upgrade::version()).then(|| version.to_owned());
            version.clone_into(&mut self.daemon_version);
            self.reload_error = None;
        }
        self.wire = wire;
        Ok(())
    }
    pub(super) fn reload_key(&mut self, k: event::KeyEvent) -> bool {
        self.reload_error = None;
        self.upgrade.is_some()
            && k.code == KeyCode::Char('r')
            && k.modifiers == KeyModifiers::CONTROL
    }
    pub(super) fn exec_reload(&mut self) {
        if let Err(e) = self.replace() {
            self.reload_error = Some(format!("Reload failed: {e}; Ctrl+R to retry"));
        }
    }
    fn replace(&self) -> Result<()> {
        let (_guard, program) = daemon::upgrade::installed(&self.paths)?;
        let window = Window {
            provider: self.provider.map(str::to_owned),
            view: Bookmark::save(&self.view),
            cached: self.cached.values().map(Bookmark::save).collect(),
            inspector: self.view.inspector.position(),
            picker: self.picker.clone(),
            workspace: self.workspace,
            filtering: self.filtering,
            filter: self.filter.clone(),
        };
        let path = handoff(&self.paths);
        let mut file = fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let result = (|| {
            file.write_all(&serde_json::to_vec(&window)?)?;
            Err(Command::new(program)
                .arg("--reload")
                .env_remove("SMIDDY_TEST_BUILD_ID")
                .exec()
                .into())
        })();
        fs::remove_file(path)?;
        result
    }
}
