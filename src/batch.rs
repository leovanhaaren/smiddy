use serde_json::Value;
use std::{sync::mpsc::RecvTimeoutError, time::Duration};

pub fn drain(
    now: impl Fn() -> Duration,
    mut receive: impl FnMut(Duration) -> Result<Value, RecvTimeoutError>,
    mut commit: impl FnMut(&[Value]) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let mut pending = Vec::new();
    let period = Duration::from_millis(100);
    let mut deadline = period;
    loop {
        let remaining = deadline.saturating_sub(now());
        let next = if remaining.is_zero() {
            Err(RecvTimeoutError::Timeout)
        } else {
            receive(remaining)
        };
        match next {
            Ok(delta) => pending.push(delta),
            Err(reason) => {
                if !pending.is_empty() {
                    commit(&pending)?;
                    pending.clear();
                }
                if reason == RecvTimeoutError::Disconnected {
                    return Ok(());
                }
                deadline = now() + period;
            }
        }
    }
}
