use anyhow::{Context, Result, bail};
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
        messages.push(match e["event"].as_str() {
            Some("user") => json!({"role":"user","content":data["text"]}),
            Some("attempt_settled") => json!({"role":"assistant","content":data["text"]}),
            Some("tool_finished") => {
                json!({"role":"tool","tool_call_id":e["call_id"],"content":data["result"]})
            }
            _ => bail!("invalid context event"),
        });
    }
    Ok(messages)
}
