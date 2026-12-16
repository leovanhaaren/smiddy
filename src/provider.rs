use super::*;
use std::sync::mpsc::SyncSender;
use std::time::Instant;

pub fn defaults(paths: &Paths) -> Result<()> {
    fs::create_dir_all(paths.config.join("prompts"))?;
    for (name, data) in [
        (
            "config.toml",
            "provider = \"explabs\"\nretry_cap = 2\nsim_speed = 1\n",
        ),
        (
            "providers.toml",
            "[explabs]\nbase_url = \"https://api.experientiallabs.ai/v1\"\nmodel = \"claude-opus-5.5\"\nauth_env = \"EXPLABS_API_KEY\"\n",
        ),
        ("prompts/system.md", "You are a helpful coding assistant.\n"),
    ] {
        let path = paths.config.join(name);
        if !path.try_exists()? {
            fs::write(path, data)?
        }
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
}
#[derive(Default)]
pub struct Response {
    text: String,
    reasoning: String,
}
impl Response {
    pub fn consume(&mut self, chunks: &[Value]) -> Result<()> {
        let secret = env::var("EXPLABS_API_KEY").ok().filter(|s| !s.is_empty());
        for delta in chunks {
            let target = if delta["kind"] == "text" {
                &mut self.text
            } else {
                &mut self.reasoning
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
    pub fn finish(self) -> Result<String> {
        ensure!(!self.text.is_empty(), "empty response");
        Ok(self.text)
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
    if let Some(calls) = d["tool_calls"].as_array() {
        for call in calls {
            if let Some(text) = call["function"]["arguments"].as_str() {
                tx.send(json!({"kind":"tool-arg","index":call["index"],"text":text,"us":start.elapsed().as_micros() as u64}))?;
            }
        }
    }
    Ok(false)
}
impl Request {
    pub fn stream(self, start: Instant, tx: Emit) -> Result<()> {
        if self.config["name"] == "sim" {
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
            let response = reqwest::blocking::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                // The blocking Response's Read impl applies this per read, not per stream.
                .timeout(Duration::from_secs(180))
                .build()?
                .post(url)
                .bearer_auth(key)
                .json(&json!({"model":self.config["model"],"messages":self.messages,"stream":true}))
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
