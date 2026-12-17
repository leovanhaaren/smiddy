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
        ("plugins.toml", plugins::DEFAULTS),
        ("tools/audit_echo.md", "Echo the supplied text."),
        ("providers.toml", include_str!("../providers.toml")),
        ("prompts/system.md", "You are a helpful coding assistant.\n"),
    ] {
        create(paths.config.join(name), data)?;
    }
    Ok(())
}

fn configuration(paths: &Paths) -> Result<(toml::Table, toml::Table)> {
    let read = |name: &str| fs::read_to_string(paths.config.join(name));
    let cfg: toml::Table = toml::from_str(&read("config.toml")?)
        .map_err(|_| anyhow::anyhow!("invalid config.toml"))?;
    let providers: toml::Table = toml::from_str(&read("providers.toml")?)
        .map_err(|_| anyhow::anyhow!("invalid providers.toml"))?;
    for p in providers.values() {
        if let Some(auth) = p.get("auth_env").and_then(|v| v.as_str()) {
            agent::protect(auth);
        }
    }
    Ok((cfg, providers))
}

pub fn settings(paths: &Paths, override_name: Option<&str>) -> Result<(Value, String)> {
    let (cfg, providers) = configuration(paths)?;
    let name = override_name
        .or_else(|| cfg.get("provider")?.as_str())
        .context("missing provider")?;
    let (name, selection) = name
        .split_once(':')
        .map_or((name, None), |(n, m)| (n, Some(m)));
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
    if name == "claude-code" {
        ensure!(
            selection.is_none(),
            "Use /model claude-code without a model suffix"
        );
        config["allow_overage"] =
            json!(cfg.get("claude_allow_overage").and_then(|v| v.as_bool()) == Some(true));
        return Ok((config, String::new()));
    }
    if name != "sim" {
        let p = providers
            .get(name)
            .and_then(toml::Value::as_table)
            .context("unknown provider: check providers.toml")?;
        let field = |key: &str| {
            p.get(key)
                .and_then(|v| v.as_str())
                .filter(|v| !v.trim().is_empty())
                .with_context(|| format!("providers.toml: missing or invalid {key}"))
        };
        let auth = field("auth_env")?;
        ensure!(
            auth.ends_with("_API_KEY")
                && auth
                    .bytes()
                    .all(|c| c.is_ascii_uppercase() || c == b'_' || c.is_ascii_digit()),
            "providers.toml: auth_env must name an uppercase *_API_KEY variable"
        );
        let default = field("model")?;
        let model = selection.unwrap_or(default);
        let protocol = if let Some(models) = p.get("models") {
            let entries = models
                .as_table()
                .context("providers.toml: expected models table")?;
            ensure!(
                entries.contains_key(default)
                    && entries
                        .values()
                        .all(|v| matches!(v.as_str(), Some("chat" | "messages"))),
                "providers.toml: map default and other models to chat or messages"
            );
            entries
                .get(model)
                .and_then(|m| m.as_str())
                .context("unknown model: check providers.toml models")?
        } else {
            ensure!(
                model == default,
                "unknown model: check providers.toml model"
            );
            "chat"
        };
        let base = field(
            if protocol == "messages" && p.contains_key("messages_url") {
                "messages_url"
            } else {
                "base_url"
            },
        )?;
        let u = reqwest::Url::parse(base).context("providers.toml: invalid provider URL")?;
        ensure!(
            u.username().is_empty()
                && u.password().is_none()
                && u.query().is_none()
                && u.fragment().is_none()
                && (u.scheme() == "https"
                    || (u.scheme() == "http" && u.host_str() == Some("127.0.0.1"))),
            "providers.toml: expected HTTPS provider URL without credentials"
        );
        config["auth_env"] = json!(auth);
        config["base_url"] = json!(u.as_str());
        config["model"] = json!(model);
        config["protocol"] = json!(protocol);
    } else {
        ensure!(selection.is_none(), "sim takes no model");
    }
    Ok((
        config,
        fs::read_to_string(paths.config.join("prompts/system.md"))?,
    ))
}

pub fn catalog(paths: &Paths, selected: Option<&str>) -> Result<Value> {
    let (cfg, providers) = configuration(paths)?;
    let selected = selected.or_else(|| cfg.get("provider")?.as_str());
    let mut entries = Vec::new();
    let mut current = None;
    for (name, p) in &providers {
        ensure!(
            !matches!(name.as_str(), "sim" | "claude-code")
                && !name.contains(':')
                && !name.is_empty()
                && name.trim() == name
                && !name.chars().any(char::is_control),
            "providers.toml: invalid provider name"
        );
        let default = p
            .get("model")
            .and_then(toml::Value::as_str)
            .context("providers.toml: missing or invalid model")?;
        let mut add = |model: &str| -> Result<()> {
            ensure!(
                !model.trim().is_empty()
                    && model.trim_end() == model
                    && !model.chars().any(char::is_control),
                "providers.toml: invalid model name"
            );
            let entry = format!("{name}:{model}");
            if selected == Some(&entry) || (selected == Some(name) && model == default) {
                current = Some(entries.len());
            }
            entries.push(entry);
            Ok(())
        };
        if let Some(models) = p.get("models") {
            let models = models
                .as_table()
                .context("providers.toml: expected models table")?;
            ensure!(
                models.contains_key(default),
                "providers.toml: missing default model"
            );
            for model in models.keys() {
                add(model)?;
            }
        } else {
            add(default)?;
        }
    }
    if selected == Some("claude-code") {
        current = Some(entries.len());
        entries.push("claude-code".into());
    }
    if selected == Some("sim") {
        current = Some(entries.len());
    }
    entries.push("sim".into());
    let result = json!({"entries":entries, "current":current});
    agent::check_secret(&result)?;
    Ok(result)
}

#[cfg(test)]
mod live;
mod messages;

pub struct Request {
    pub session: String,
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
    retain_reasoning: bool,
    router: bool,
    signature: String,
    thinking: Vec<Value>,
    unindexed: Vec<PartialCall>,
}
impl Response {
    pub fn for_request(request: &Request) -> Self {
        Self {
            router: request.config["name"] == "openrouter",
            ..Self::default()
        }
    }
    fn partial(&mut self, delta: &Value) -> Result<&mut PartialCall> {
        let id = delta["id"].as_str().filter(|s| !s.is_empty());
        if !delta["index"].is_null() {
            let index = delta["index"].as_u64().context("invalid call index")?;
            let slot = self.calls.entry(index).or_default();
            if index != 0 || slot.id.is_none() || slot.id.as_deref() == id || id.is_none() {
                ensure!(
                    index != 0 || id.is_some() || self.unindexed.is_empty(),
                    "ambiguous call"
                );
                return Ok(slot);
            }
            // Some Chat streams send zero for every call. Once shared, zero alone is ambiguous.
        } else if let Some(slot) = self
            .calls
            .values_mut()
            .find(|c| id.is_some() && c.id.as_deref() == id)
        {
            return Ok(slot);
        }
        let id = id.context("missing call identity")?;
        if let Some(n) = self
            .unindexed
            .iter()
            .position(|c| c.id.as_deref() == Some(id))
        {
            return Ok(&mut self.unindexed[n]);
        }
        self.unindexed.push(PartialCall::default());
        Ok(self.unindexed.last_mut().unwrap())
    }
    pub fn consume(&mut self, chunks: &[Value]) -> Result<()> {
        let secrets = agent::secrets();
        for delta in chunks {
            if let Some(reason) = &self.finish_reason {
                ensure!(
                    delta["kind"] == "finish" && delta["text"] == *reason,
                    "delta after finish"
                );
                continue;
            }
            let target = match delta["kind"].as_str() {
                Some("text") => &mut self.text,
                Some("thinking_start") => &mut self.reasoning,
                Some("signature") => &mut self.signature,
                Some("thinking_end") => {
                    self.thinking.push(json!({"type":"thinking","thinking":std::mem::take(&mut self.reasoning),"signature":std::mem::take(&mut self.signature)}));
                    continue;
                }
                Some("redacted_thinking") => {
                    self.thinking.push(json!({"type":"redacted_thinking","data":delta["text"].as_str().context("missing redacted block")?}));
                    continue;
                }
                Some("reasoning") => {
                    self.retain_reasoning |= delta["replay"] == true;
                    &mut self.reasoning
                }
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
                    let call = self.partial(delta)?;
                    for (key, slot) in [("id", &mut call.id), ("name", &mut call.name)] {
                        if !delta[key].is_null() {
                            let value = delta[key].as_str().context("invalid call field")?;
                            if value.is_empty() {
                                continue;
                            }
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
            for key in &secrets {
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
    pub fn finish(self, registered: &Value) -> Result<Value> {
        self.finish_with(|name, args| plugins::validate(registered, name, args))
    }
    fn finish_with(self, validate: impl Fn(&str, &Value) -> Result<()>) -> Result<Value> {
        let stop = self.finish_reason.as_deref();
        ensure!(
            !self.router || stop != Some("stop") || !self.text.trim().is_empty(),
            "empty OpenRouter stop"
        );
        let mut message = json!({"text":self.text});
        if self.calls.is_empty() && self.unindexed.is_empty() {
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
                matches!(self.finish_reason.as_deref(), Some("tool_calls" | "stop")),
                "incomplete tools"
            );
            let mut ids = std::collections::HashSet::new();
            let mut calls = Vec::new();
            // Some providers count text and thinking blocks too, so tool indexes can have gaps.
            for call in self.calls.into_values().chain(self.unindexed) {
                let id = call.id.context("missing id")?;
                let name = call.name.context("missing name")?;
                ensure!(
                    !id.is_empty() && ids.insert(id.clone()),
                    "invalid call identity"
                );
                let args: Value = serde_json::from_str(&call.args)?;
                validate(&name, &args)?;
                calls.push(json!({"id":id,"name":name,"args":args}));
            }
            if !self.thinking.is_empty() {
                ensure!(
                    self.thinking
                        .iter()
                        .all(|b| b["type"] == "redacted_thinking" || b["signature"] != ""),
                    "unsigned thinking"
                );
                message["thinking_blocks"] = Value::Array(self.thinking);
            }
            if self.retain_reasoning {
                message["reasoning_content"] = json!(self.reasoning);
            }
            message["calls"] = json!(calls);
        }
        Ok(message)
    }
}
type Emit = SyncSender<Value>;
fn decode(data: &str, start: Instant, tx: &Emit, go: bool) -> Result<bool> {
    if data.trim() == "[DONE]" {
        return Ok(true);
    }
    let packet: Value = serde_json::from_str(data)?;
    ensure!(packet.get("error").is_none(), "provider error");
    let choice = &packet["choices"][0];
    ensure!(
        choice.get("error").is_none()
            && packet["choices"].as_array().is_none_or(|a| a.len() <= 1)
            && (choice["index"].is_null() || choice["index"] == 0),
        "ambiguous or failed completion"
    );
    let d = &choice["delta"];
    for (field, kind) in [
        (
            if d["reasoning"].as_str().is_some_and(|s| !s.is_empty()) {
                "reasoning"
            } else {
                "reasoning_content"
            },
            "reasoning",
        ),
        ("content", "text"),
    ] {
        if let Some(text) = d[field].as_str().filter(|t| !t.is_empty()) {
            let mut delta =
                json!({"kind":kind,"text":text,"us":start.elapsed().as_micros() as u64});
            if go && kind == "reasoning" {
                delta["replay"] = json!(true);
            }
            tx.send(delta)?;
        }
    }
    if !d["tool_calls"].is_null() {
        for call in d["tool_calls"].as_array().context("invalid tool calls")? {
            ensure!(
                call["type"].is_null() || call["type"] == "function",
                "invalid type"
            );
            let f = &call["function"];
            ensure!(
                f.is_object() || (f.is_null() && call["id"].is_string()),
                "invalid tool function"
            );
            let args = if f["arguments"].is_null() {
                ""
            } else {
                f["arguments"]
                    .as_str()
                    .context("invalid argument fragment")?
            };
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
        self.stream_observed(start, tx, |_| {})
    }
    fn stream_observed(
        self,
        start: Instant,
        tx: Emit,
        mut observe: impl FnMut(&str),
    ) -> Result<()> {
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
                    decode(&packet.to_string(), start, &tx, false)?;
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
                if decode(data, start, &tx, false)? {
                    return Ok(());
                }
            }
        } else {
            let key = env::var(
                self.config["auth_env"]
                    .as_str()
                    .context("missing auth_env")?,
            )?;
            ensure!(
                !key.is_empty() && !key.starts_with("op://"),
                "unresolved key"
            );
            let anthropic = self.config["protocol"] == "messages";
            let go = self.config["name"] == "opencode-go";
            let base = self.config["base_url"]
                .as_str()
                .context("missing base URL")?
                .trim_end_matches('/');
            let suffix = if anthropic {
                "v1/messages"
            } else {
                "chat/completions"
            };
            let mut request = reqwest::blocking::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                // The blocking Response's Read impl applies this per read, not per stream.
                .timeout(Duration::from_secs(180))
                .build()?
                .post(format!("{base}/{suffix}"));
            if go {
                request = request.header("x-opencode-session", format!("smiddy-{}", self.session));
            }
            let body = if anthropic {
                request = request
                    .header("anthropic-version", "2023-06-01")
                    .header("x-api-key", key);
                messages::body(&self)?
            } else {
                request = request.bearer_auth(key);
                let mut messages = self.messages;
                // Replay Go reasoning only for tool continuations in this turn, never to another provider.
                let mut continuation = go;
                for m in messages.iter_mut().rev() {
                    m.as_object_mut().unwrap().remove("thinking_blocks");
                    continuation &= m["role"] != "user";
                    if !continuation {
                        m.as_object_mut().unwrap().remove("reasoning_content");
                    }
                }
                let mut body =
                    json!({"model":self.config["model"],"messages":messages,"stream":true});
                if !self.tools.is_empty() {
                    body["tools"] = Value::Array(self.tools);
                }
                body
            };
            #[cfg(test)]
            let body = {
                let mut body = body;
                if self.config["test_limit"].is_number() {
                    body["max_tokens"] = self.config["test_limit"].clone();
                }
                body
            };
            let response = request.json(&body).send()?.error_for_status()?;
            ensure!(response.status().is_success(), "unexpected HTTP response");
            let mut blocks = messages::Stream::default();
            let mut data = String::new();
            for line in BufReader::new(response).lines() {
                let line = line?;
                if line.is_empty() && !data.is_empty() {
                    observe(data.trim());
                    if anthropic {
                        if blocks.consume(serde_json::from_str(&data)?, start, &tx)? {
                            return Ok(());
                        }
                    } else if decode(&data, start, &tx, go)? {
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
