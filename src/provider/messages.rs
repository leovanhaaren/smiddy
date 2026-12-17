use super::*;

// Context is stored once. Only the wire projection groups results into user blocks.
pub(super) fn body(request: &Request) -> Result<Value> {
    let mut messages: Vec<Value> = Vec::new();
    let mut ids = std::collections::HashMap::new();
    let mut used = std::collections::HashSet::new();
    let turn = request
        .messages
        .iter()
        .rposition(|m| m["role"] == "user")
        .context("missing user message")?;
    for (index, m) in request.messages.iter().enumerate().skip(1) {
        let role = if m["role"] == "assistant" {
            "assistant"
        } else {
            "user"
        };
        if messages.last().is_none_or(|last| last["role"] != role) {
            messages.push(json!({"role":role,"content":[]}));
        }
        let blocks = messages.last_mut().unwrap()["content"]
            .as_array_mut()
            .unwrap();
        if m["role"] == "tool" {
            let id = ids
                .get(&m["tool_call_id"])
                .context("unmatched tool result")?;
            blocks.push(json!({"type":"tool_result","tool_use_id":id,"content":m["content"]}));
            continue;
        }
        // A provider switch starts a new user turn. Never forward a previous turn's signatures.
        if index > turn
            && let Some(thinking) = m["thinking_blocks"].as_array()
        {
            blocks.extend_from_slice(thinking);
        }
        if m["content"].as_str().is_some_and(|s| !s.is_empty()) {
            blocks.push(json!({"type":"text","text":m["content"]}));
        }
        for call in m["tool_calls"].as_array().into_iter().flatten() {
            let mut id = call["id"].as_str().context("missing tool id")?.to_owned();
            // Some Chat providers include punctuation or reuse ids between turns.
            if id.len() > 64
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                || used.contains(&id)
            {
                let mut n = used.len();
                loop {
                    id = format!("call_{n}");
                    if !used.contains(&id) {
                        break;
                    }
                    n += 1;
                }
            }
            used.insert(id.clone());
            ids.insert(call["id"].clone(), id.clone());
            let f = &call["function"];
            let input: Value =
                serde_json::from_str(f["arguments"].as_str().context("missing arguments")?)?;
            blocks.push(json!({"type":"tool_use","id":id,"name":f["name"],"input":input}));
        }
    }
    let tools: Vec<_> = request
        .tools
        .iter()
        .map(|t| {
            let f = &t["function"];
            json!({"name":f["name"],"description":f["description"],"input_schema":f["parameters"]})
        })
        .collect();
    Ok(
        json!({"model":request.config["model"],"system":request.messages[0]["content"],"messages":messages,"stream":true,"max_tokens":8192,"tools":tools}),
    )
}

#[derive(Default)]
pub(super) struct Stream {
    started: bool,
    finished: bool,
    index: u64,
    block: Option<String>,
    calls: u64,
}
impl Stream {
    pub(super) fn consume(&mut self, p: Value, start: Instant, tx: &Emit) -> Result<bool> {
        let emit = |mut delta: Value| -> Result<()> {
            delta["us"] = json!(start.elapsed().as_micros() as u64);
            tx.send(delta)?;
            Ok(())
        };
        let kind = p["type"].as_str().context("missing Messages event")?;
        ensure!(p.get("error").is_none(), "provider error");
        if kind == "ping" {
            return Ok(false);
        }
        if !self.started {
            ensure!(kind == "message_start", "missing message start");
            self.started = true;
            return Ok(false);
        }
        if self.finished {
            ensure!(kind == "message_stop", "expected message stop");
            return Ok(true);
        }
        if kind.starts_with("content_block_") {
            ensure!(p["index"] == self.index, "unexpected block index");
        }
        let d = &p["delta"];
        match kind {
            "content_block_start" if self.block.is_none() => {
                let b = &p["content_block"];
                let ty = b["type"].as_str().context("missing block type")?;
                match ty {
                    "tool_use" => {
                        ensure!(
                            b["input"].as_object().is_some_and(|o| o.is_empty()),
                            "unexpected tool input"
                        );
                        emit(
                            json!({"kind":"tool-arg","index":self.calls,"id":b["id"],"name":b["name"],"text":""}),
                        )?;
                        self.calls += 1;
                    }
                    "text" => {
                        if let Some(s) = b["text"].as_str().filter(|s| !s.is_empty()) {
                            emit(json!({"kind":"text","text":s}))?
                        }
                    }
                    "thinking" => emit(
                        json!({"kind":"thinking_start","text":b["thinking"].as_str().unwrap_or("")}),
                    )?,
                    "redacted_thinking" => {
                        emit(json!({"kind":"redacted_thinking","text":b["data"]}))?
                    }
                    _ => bail!("unsupported block"),
                }
                self.block = Some(ty.into());
            }
            "content_block_delta" => match (self.block.as_deref(), d["type"].as_str()) {
                (Some("tool_use"), Some("input_json_delta")) => {
                    emit(json!({"kind":"tool-arg","index":self.calls-1,"text":d["partial_json"]}))?
                }
                (Some("text"), Some("text_delta")) => {
                    emit(json!({"kind":"text","text":d["text"]}))?
                }
                (Some("thinking"), Some("thinking_delta")) => {
                    emit(json!({"kind":"reasoning","text":d["thinking"]}))?
                }
                (Some("thinking"), Some("signature_delta")) => {
                    emit(json!({"kind":"signature","text":d["signature"]}))?
                }
                _ => bail!("invalid block delta"),
            },
            "content_block_stop" if self.block.is_some() => {
                if self.block.take().as_deref() == Some("thinking") {
                    emit(json!({"kind":"thinking_end"}))?;
                }
                self.index += 1;
            }
            "message_delta" if self.block.is_none() => {
                let reason = match d["stop_reason"].as_str() {
                    Some("tool_use") if self.calls > 0 => "tool_calls",
                    Some("max_tokens") if self.calls == 0 => "length",
                    Some("end_turn" | "stop_sequence") if self.calls == 0 => "stop",
                    _ => bail!("incomplete Messages response"),
                };
                emit(json!({"kind":"finish","text":reason}))?;
                self.finished = true;
            }
            _ => bail!("unexpected Messages event"),
        }
        Ok(false)
    }
}
