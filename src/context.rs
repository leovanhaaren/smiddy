use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

pub fn messages(
    system: String,
    context: &Value,
    mut resolve: impl FnMut(i64) -> Result<Value>,
) -> Result<Vec<Value>> {
    let mut messages = vec![json!({"role":"system","content":system})];
    for seq in context.as_array().context("invalid context")? {
        let seq = seq.as_i64().filter(|s| *s > 0).context("invalid seq")?;
        let e = resolve(seq)?;
        let data = &e["payload"];
        // Older inspector traces recorded a result and adjacent intent
        // without embedding the call in the assistant settlement.
        if e["event"] == "tool_finished" && data["name"].is_null() {
            let start = resolve(seq - 1)?;
            ensure!(
                start["event"] == "tool_started" && start["call_id"] == e["call_id"],
                "missing tool intent"
            );
            let call = &start["payload"];
            let assistant = messages.last_mut().context("missing assistant")?;
            ensure!(assistant["role"] == "assistant", "missing assistant call");
            assistant["tool_calls"] = json!([{"id":e["call_id"],"type":"function",
                "function":{"name":call["name"],"arguments":call["args"].to_string()}}]);
        }
        messages.push(match e["event"].as_str() {
            Some("user") => json!({"role":"user","content":data["text"]}),
            Some("attempt_settled") => {
                let mut m = json!({"role":"assistant","content":data["text"]});
                if data["thinking_blocks"].is_array() {
                    m["thinking_blocks"] = data["thinking_blocks"].clone();
                }
                if data["reasoning_content"].is_string() {
                    m["reasoning_content"] = data["reasoning_content"].clone();
                }
                if let Some(calls) = data["calls"].as_array() {
                    m["tool_calls"] = Value::Array(
                        calls
                            .iter()
                            .map(|call| {
                                json!({"id":call["id"],"type":"function",
                        "function":{"name":call["name"],"arguments":call["args"].to_string()}})
                            })
                            .collect(),
                    );
                }
                m
            }
            Some("tool_finished") => {
                json!({"role":"tool","tool_call_id":e["call_id"],"content":data["result"]})
            }
            _ => bail!("invalid context event"),
        });
    }
    Ok(messages)
}
