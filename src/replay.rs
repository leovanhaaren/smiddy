use super::*;
use crate::{log::Log, provider::Response};

// Replay drives the same response reducer at recorded batch boundaries, without
// a clock, network transport or tool dispatcher. A partial replay is never visible.
impl Log {
    pub fn replay(&self, source: i64) -> Result<i64> {
        let end = self.cursor(source)?;
        let tx = self.0.unchecked_transaction()?;
        tx.execute("INSERT INTO sessions DEFAULT VALUES", [])?;
        let dest = tx.last_insert_rowid();
        let config =
            self.blob(&json!({"name":"sim","source":source,"source_cursor":end}).to_string())?;
        let mut after = 0;
        let mut response = Response::default();
        let mut registered = Value::Null;
        while after < end {
            let events = self.page(source, after, end)?;
            ensure!(!events.is_empty(), "missing source events");
            for mut event in events {
                after += 1;
                ensure!(event["seq"] == after, "source event gap");
                let mut payload = event["payload"].take();
                if let Some(id) = payload["blob_id"].as_str() {
                    payload = serde_json::from_str(&self.get(id)?)?;
                }
                let kind = event["event"].as_str().context("missing kind")?;
                match kind {
                    "user" => {
                        // Request ids deduplicate real submissions globally.
                        if let Some(id) = payload
                            .as_object_mut()
                            .context("invalid user")?
                            .remove("request_id")
                        {
                            payload["source_request_id"] = id;
                        }
                    }
                    "attempt_started" if payload["claude"].is_string() => {
                        response = Response::default();
                    }
                    "attempt_started" => {
                        registered = payload["plugin_tools"].clone();
                        let system = payload["system"].as_str().context("missing system")?;
                        let context = &payload["context"];
                        ensure!(
                            self.messages(source, context, system)?
                                == self.messages(dest, context, system)?,
                            "replay context diverged"
                        );
                        payload["config"] = json!(config);
                        response = Response::default();
                    }
                    "chunk_batch" if payload["claude"].is_string() => {}
                    "chunk_batch" => {
                        response.consume(payload["deltas"].as_array().context("missing deltas")?)?
                    }
                    "claude_started" | "claude_tool" | "claude_result" | "claude_uncertain" => {}
                    "attempt_settled" if payload["claude"].is_string() => {}
                    "attempt_settled" => {
                        let message = std::mem::take(&mut response).finish(&registered)?;
                        ensure!(
                            payload == message,
                            "recorded deltas disagree with settlement"
                        );
                    }
                    "request_preparing"
                    | "upgrade_rejected"
                    | "plugin_disabled"
                    | "plugin_dropped"
                    | "plugin_record"
                    | "turn_cancelled"
                    | "agent_paused"
                    | "turn_failed"
                    | "attempt_interrupted"
                    | "attempt_failed"
                    | "tool_started"
                    | "tool_finished" => {}
                    _ => bail!("unsupported replay event: {kind}"),
                }
                let number = |key: &str| event[key].as_i64().context("invalid event path");
                self.record(
                    dest,
                    (number("turn")?, number("step")?, number("attempt")?),
                    event["call_id"].as_str(),
                    kind,
                    payload,
                )?;
            }
        }
        tx.commit()?;
        Ok(dest)
    }
}
