use super::*;
use std::sync::mpsc::SyncSender;
use std::time::Instant;

pub fn defaults(paths: &Paths) -> Result<()> {
    fs::create_dir_all(paths.config.join("prompts"))?;
    fs::create_dir_all(paths.config.join("tools"))?;
    let create = |path: PathBuf, data: &str| -> Result<()> {
        match fs::File::create_new(path) {
            Ok(mut file) => file.write_all(data.as_bytes())?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
        Ok(())
    };
    for (name, data, _) in tools::DEFINITIONS {
        create(paths.config.join(format!("tools/{name}.md")), data)?;
    }
    for (name, data) in [
        (
            "config.toml",
            "provider = \"explabs\"\nretry_cap = 2\nmax_steps = 50\nsim_speed = 1\n",
        ),
        (
            "providers.toml",
            "[explabs]\nbase_url = \"https://api.experientiallabs.ai/v1\"\nmodel = \"claude-opus-5.5\"\nauth_env = \"EXPLABS_API_KEY\"\n",
        ),
        ("prompts/system.md", "You are a helpful coding assistant.\n"),
    ] {
        create(paths.config.join(name), data)?;
    }
    Ok(())
}

pub fn settings(paths: &Paths, override_name: Option<&str>) -> Result<(Value, String)> {
    let read = |name: &str| fs::read_to_string(paths.config.join(name));
    let cfg: toml::Table = toml::from_str(&read("config.toml")?)
        .map_err(|_| anyhow::anyhow!("invalid config.toml"))?;
    let providers: toml::Table = toml::from_str(&read("providers.toml")?)
        .map_err(|_| anyhow::anyhow!("invalid providers.toml"))?;
    let name = override_name
        .or_else(|| cfg.get("provider")?.as_str())
        .context("missing provider")?;
    ensure!(matches!(name, "sim" | "explabs"), "unknown provider");
    let int = |key: &str, default: i64| -> Result<i64> {
        match cfg.get(key) {
            None => Ok(default),
            Some(v) => v
                .as_integer()
                .filter(|x| *x >= 0)
                .context("invalid integer config"),
        }
    };
    let mut config =
        json!({"name":name,"retry_cap":int("retry_cap",2)?,"sim_speed":int("sim_speed",1)?});
    config["max_steps"] = json!(int("max_steps", 50)?);
    ensure!(config["max_steps"] != 0, "max_steps must be positive");
    ensure!(config["sim_speed"] != 0, "sim_speed must be positive");
    if name == "explabs" {
        let p = providers.get(name).context("missing explabs settings")?;
        for key in ["model", "base_url", "auth_env"] {
            config[key] = json!(
                p.get(key)
                    .and_then(|v| v.as_str())
                    .context("invalid provider settings")?
            );
        }
        ensure!(
            config["auth_env"] == "EXPLABS_API_KEY",
            "expected EXPLABS_API_KEY"
        );
        let u = reqwest::Url::parse(config["base_url"].as_str().unwrap())?;
        ensure!(
            u.username().is_empty()
                && u.password().is_none()
                && u.query().is_none()
                && u.fragment().is_none()
                && (u.scheme() == "https"
                    || (u.scheme() == "http" && u.host_str() == Some("127.0.0.1"))),
            "expected HTTPS provider URL without credentials"
        );
    }
    Ok((config, read("prompts/system.md")?))
}

pub struct Request {
    pub config: Value,
    pub messages: Vec<Value>,
    pub tools: Vec<Value>,
    pub step: usize,
    pub script: Value,
}
#[derive(Default)]
struct PartialCall {
    id: Option<String>,
    name: Option<String>,
    args: String,
}
#[derive(Default)]
pub struct Response {
    calls: std::collections::BTreeMap<u64, PartialCall>,
    finish_reason: Option<String>,
    text: String,
    reasoning: String,
}
impl Response {
    pub fn consume(&mut self, chunks: &[Value]) -> Result<()> {
        let secret = env::var("EXPLABS_API_KEY").ok().filter(|s| !s.is_empty());
        for delta in chunks {
            ensure!(self.finish_reason.is_none(), "delta after finish");
            let target = match delta["kind"].as_str() {
                Some("text") => &mut self.text,
                Some("reasoning") => &mut self.reasoning,
                Some("finish") => {
                    self.finish_reason = Some(
                        delta["text"]
                            .as_str()
                            .context("missing finish reason")?
                            .into(),
                    );
                    continue;
                }
                Some("tool-arg") => {
                    let index = delta["index"].as_u64().context("missing call index")?;
                    let call = self.calls.entry(index).or_default();
                    for (key, slot) in [("id", &mut call.id), ("name", &mut call.name)] {
                        if !delta[key].is_null() {
                            let value = delta[key].as_str().context("invalid call field")?;
                            ensure!(
                                slot.as_deref().is_none_or(|s| s == value),
                                "changed tool identity"
                            );
                            *slot = Some(value.into());
                        }
                    }
                    &mut call.args
                }
                _ => bail!("unknown delta"),
            };
            let before = target.len();
            target.push_str(delta["text"].as_str().context("missing delta text")?);
            if let Some(key) = &secret {
                ensure!(
                    !target.as_bytes()[before.saturating_sub(key.len())..]
                        .windows(key.len())
                        .any(|x| x == key.as_bytes()),
                    "credential in stream"
                );
            }
        }
        Ok(())
    }
    pub fn finish(self) -> Result<Value> {
        let mut message = json!({"text":self.text});
        if self.calls.is_empty() {
            ensure!(
                !self.text.is_empty()
                    && matches!(
                        self.finish_reason.as_deref(),
                        None | Some("stop" | "length")
                    ),
                "incomplete response"
            );
            if self.finish_reason.as_deref() == Some("length") {
                message["truncated"] = json!(true);
            }
        } else {
            ensure!(
                self.finish_reason.as_deref() == Some("tool_calls"),
                "incomplete tools"
            );
            let mut ids = std::collections::HashSet::new();
            let mut calls = Vec::new();
            for (expected, (index, call)) in self.calls.into_iter().enumerate() {
                let id = call.id.context("missing id")?;
                let name = call.name.context("missing name")?;
                ensure!(
                    index == expected as u64 && !id.is_empty() && ids.insert(id.clone()),
                    "invalid call identity"
                );
                let args: Value = serde_json::from_str(&call.args)?;
                tools::validate(&name, &args)?;
                calls.push(json!({"id":id,"name":name,"args":args}));
            }
            message["calls"] = json!(calls);
        }
        Ok(message)
    }
}
type Emit = SyncSender<Value>;
fn decode(data: &str, start: Instant, tx: &Emit) -> Result<bool> {
    if data.trim() == "[DONE]" {
        return Ok(true);
    }
    let packet: Value = serde_json::from_str(data)?;
    ensure!(packet.get("error").is_none(), "provider error");
    let d = &packet["choices"][0]["delta"];
    for (field, kind) in [
        ("reasoning", "reasoning"),
        ("reasoning_content", "reasoning"),
        ("content", "text"),
    ] {
        if let Some(text) = d[field].as_str().filter(|t| !t.is_empty()) {
            tx.send(json!({"kind":kind,"text":text,"us":start.elapsed().as_micros() as u64}))?;
        }
    }
    if !d["tool_calls"].is_null() {
        for call in d["tool_calls"].as_array().context("invalid tool calls")? {
            ensure!(
                call["type"].is_null() || call["type"] == "function",
                "invalid type"
            );
            let f = &call["function"];
            ensure!(f.is_object(), "invalid tool function");
            let args = f
                .get("arguments")
                .map_or(Some(""), Value::as_str)
                .context("invalid argument fragment")?;
            tx.send(json!({"kind":"tool-arg","index":call["index"],"id":call["id"],"name":f["name"],"text":args,"us":start.elapsed().as_micros() as u64}))?;
        }
    }
    let reason = &packet["choices"][0]["finish_reason"];
    if !reason.is_null() {
        tx.send(json!({"kind":"finish","text":reason,"us":start.elapsed().as_micros() as u64}))?;
    }
    Ok(false)
}
impl Request {
    pub fn stream(self, start: Instant, tx: Emit) -> Result<()> {
        if self.config["name"] == "sim" {
            if !self.script.is_null() {
                let packets = self.script[self.step - 1]
                    .as_array()
                    .context("missing sim step")?;
                for packet in packets {
                    if let Some(ms) = packet["at_ms"].as_u64() {
                        std::thread::sleep(
                            Duration::from_millis(ms).saturating_sub(start.elapsed()),
                        );
                    }
                    decode(&packet.to_string(), start, &tx)?;
                }
                return Ok(());
            }
            for record in include_str!("fixture.sse").lines() {
                let (ms, data) = record.split_once(" data: ").unwrap();
                let when = Duration::from_millis(ms.parse()?)
                    / self.config["sim_speed"]
                        .as_u64()
                        .unwrap()
                        .min(u32::MAX as u64) as u32;
                std::thread::sleep(when.saturating_sub(start.elapsed()));
                if decode(data, start, &tx)? {
                    return Ok(());
                }
            }
        } else {
            let key = env::var("EXPLABS_API_KEY")?;
            ensure!(
                !key.is_empty() && !key.starts_with("op://"),
                "unresolved key"
            );
            let url = format!(
                "{}/chat/completions",
                self.config["base_url"]
                    .as_str()
                    .unwrap()
                    .trim_end_matches('/')
            );
            let mut body =
                json!({"model":self.config["model"],"messages":self.messages,"stream":true});
            if !self.tools.is_empty() {
                body["tools"] = Value::Array(self.tools);
            }
            let response = reqwest::blocking::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                // The blocking Response's Read impl applies this per read, not per stream.
                .timeout(Duration::from_secs(180))
                .build()?
                .post(url)
                .bearer_auth(key)
                .json(&body)
                .send()?
                .error_for_status()?;
            let mut data = String::new();
            for line in BufReader::new(response).lines() {
                let line = line?;
                if line.is_empty() && !data.is_empty() {
                    if decode(&data, start, &tx)? {
                        return Ok(());
                    }
                    data.clear();
                } else if let Some(field) = line.strip_prefix("data:") {
                    data.push_str(field);
                    data.push('\n');
                }
            }
        }
        bail!("incomplete stream")
    }
}
