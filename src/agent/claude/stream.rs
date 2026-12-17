use super::*;
use std::collections::HashSet;

pub(super) struct Stream<'a> {
    job: &'a Job,
    pos: Position,
    intent: &'a Value,
    start: Instant,
    message: String,
    partial: String,
    text: String,
    seen: HashSet<String>,
    calls: HashSet<String>,
    results: HashSet<String>,
    usage: Option<Value>,
    after_result: bool,
    pub overage: bool,
    pub rejected: bool,
}
impl<'a> Stream<'a> {
    pub fn new(job: &'a Job, pos: Position, intent: &'a Value) -> Self {
        Self {
            job,
            pos,
            intent,
            start: Instant::now(),
            message: String::new(),
            partial: String::new(),
            text: String::new(),
            seen: HashSet::new(),
            calls: HashSet::new(),
            results: HashSet::new(),
            usage: None,
            after_result: false,
            overage: false,
            rejected: false,
        }
    }
    fn record(&self, kind: &str, id: Option<&str>, payload: Value) -> Result<()> {
        check_secret(&payload)?;
        self.job
            .lock()?
            .record(self.job.session, self.pos, id, kind, payload)
    }
    fn delta(&mut self, kind: &str, text: &str) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        if kind == "text" {
            self.after_result = false;
            self.text.push_str(text);
            self.partial.push_str(text);
            // Check across a delta boundary without rescanning the entire reply.
            for key in secrets() {
                let start = self.text.len().saturating_sub(text.len() + key.len());
                ensure!(
                    !self.text[self.text.floor_char_boundary(start)..].contains(&key),
                    "credential in text"
                );
            }
        }
        self.record(
            "chunk_batch",
            None,
            json!({"claude":self.intent["claude"],"message":self.message,
            "deltas":[{"us":self.start.elapsed().as_micros(),"kind":kind,"text":text}]}),
        )
    }
    fn begin_message(&mut self, id: &str) {
        if id != self.message && !self.message.is_empty() {
            if !self.text.is_empty() && !self.text.ends_with('\n') {
                self.text.push('\n');
            }
            self.partial.clear();
        }
        self.message = id.into();
    }
    fn partial_event(&mut self, event: &Value) -> Result<()> {
        if event["type"] == "message_start" {
            self.begin_message(event["message"]["id"].as_str().unwrap_or_default());
            self.partial.clear();
        }
        if event["type"] == "content_block_start"
            && let Some(s) = event["content_block"]["text"].as_str()
        {
            self.delta("text", s)?;
        }
        let d = &event["delta"];
        if let Some(text) = d["text"].as_str() {
            self.delta("text", text)?;
        }
        if let Some(args) = d["partial_json"].as_str() {
            self.delta("tool-arg", args)?;
        }
        if let Some(thinking) = d["thinking"].as_str() {
            self.delta("reasoning", thinking)?;
        }
        Ok(())
    }
    fn assistant(&mut self, message: &Value) -> Result<()> {
        if let Some(id) = message["id"].as_str() {
            self.begin_message(id);
        }
        // Partial messages precede the corresponding complete content blocks.
        // Emit only the missing suffix, not a second copy of streamed prose.
        let blocks = message["content"]
            .as_array()
            .context("missing assistant content")?;
        let mut remaining = blocks.iter().filter(|b| b["type"] == "text").count();
        for block in blocks {
            match block["type"].as_str() {
                Some("text") => {
                    let text = block["text"].as_str().context("missing text")?;
                    remaining -= 1;
                    if remaining > 0 && self.partial.starts_with(text) {
                        self.partial.drain(..text.len());
                    } else {
                        if let Some(suffix) = text.strip_prefix(&self.partial) {
                            self.delta("text", suffix)?;
                        } else {
                            // Preserve streamed evidence; replace only this unconfirmed suffix.
                            self.after_result = false;
                            let bytes = self.partial.len();
                            self.text.truncate(self.text.len() - bytes);
                            self.text.push_str(text);
                            check_secret(&json!(self.text))?;
                            self.record("chunk_batch",None,json!({"claude":self.intent["claude"],"message":self.message,
                                "deltas":[{"us":self.start.elapsed().as_micros(),"kind":"correction","bytes":bytes,"text":text}]}))?;
                        }
                        self.partial.clear();
                    }
                }
                Some("tool_use") => {
                    let id = block["id"].as_str().context("missing call id")?;
                    if self.calls.insert(id.into()) {
                        self.record("claude_tool",Some(id),json!({"message":self.message,"name":block["name"],"args":block["input"]}))?;
                    }
                }
                _ => (),
            }
        }
        Ok(())
    }
    fn user(&mut self, message: &Value) -> Result<()> {
        for block in message["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|b| b["type"] == "tool_result")
        {
            let id = block["tool_use_id"].as_str().context("missing result id")?;
            if self.results.insert(id.into()) {
                self.after_result = true;
                let content = &block["content"];
                self.record(
                    "claude_result",
                    Some(id),
                    json!({"failed":block["is_error"]==true,"result":content}),
                )?;
            }
        }
        Ok(())
    }
    pub fn accept(&mut self, frame: Value) -> Result<()> {
        if frame["type"] == "rate_limit_event" {
            if self.intent["allow_overage"] != true
                && (frame["rate_limit_info"]["isUsingOverage"] == true
                    || frame["isUsingOverage"] == true)
            {
                self.overage = true;
                bail!("overage refused");
            }
            return Ok(());
        }
        ensure!(
            frame.get("session_id").is_none() || frame["session_id"] == self.intent["claude"],
            "wrong Claude session"
        );
        if let Some(uuid) = frame["uuid"].as_str()
            && !self.seen.insert(uuid.into())
        {
            return Ok(());
        }
        ensure!(self.usage.is_none(), "frame after result");
        match frame["type"].as_str() {
            Some("stream_event") => self.partial_event(&frame["event"])?,
            Some("assistant") => self.assistant(&frame["message"])?,
            Some("user") => self.user(&frame["message"])?,
            Some("result") => {
                if frame["is_error"] == true
                    || frame["subtype"].as_str().is_some_and(|s| s != "success")
                {
                    self.rejected = true;
                    bail!("Claude failed");
                }
                if let Some(s) = frame["result"].as_str()
                    && (self.text.is_empty()
                        || (!self.results.is_empty()
                            && !self.text.ends_with(s)
                            && self.after_result))
                {
                    self.delta("text", s)?;
                }
                check_secret(&frame["usage"])?;
                self.usage = Some(frame["usage"].clone());
            }
            _ => (),
        }
        Ok(())
    }
    pub fn settlement(self) -> Option<Value> {
        Some(json!({"claude":self.intent["claude"],"text":self.text,"usage":self.usage?}))
    }
}
