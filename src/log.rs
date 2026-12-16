use super::*;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

pub struct Log(pub Connection);
impl Log {
    pub fn open(paths: &Paths) -> Result<Self> {
        let db = Connection::open(paths.data.join("events.db"))?;
        db.execute_batch("
        PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
        CREATE TABLE IF NOT EXISTS sessions(id INTEGER PRIMARY KEY);
        INSERT OR IGNORE INTO sessions VALUES(1);
        CREATE TABLE IF NOT EXISTS events(
          session_id INTEGER NOT NULL, seq INTEGER NOT NULL, kind TEXT NOT NULL,
          turn INTEGER NOT NULL, step INTEGER NOT NULL, attempt INTEGER NOT NULL,
          call_id TEXT, ts INTEGER NOT NULL, payload TEXT NOT NULL,
          PRIMARY KEY(session_id,seq));
        CREATE UNIQUE INDEX IF NOT EXISTS requests ON events(json_extract(payload,'$.request_id')) WHERE kind='user';
        CREATE TABLE IF NOT EXISTS blobs(id TEXT PRIMARY KEY,bytes BLOB NOT NULL);
        CREATE VIEW IF NOT EXISTS session_summary AS
          SELECT session_id,max(seq) AS cursor,kind,turn,attempt FROM events GROUP BY session_id;
        ")?;
        Ok(Self(db))
    }
    pub fn blob(&self, text: &str) -> Result<String> {
        let id = format!("{:x}", Sha256::digest(text));
        self.0.execute(
            "INSERT OR IGNORE INTO blobs VALUES(?,?)",
            params![id, text.as_bytes()],
        )?;
        Ok(id)
    }
    pub fn get(&self, id: &str) -> Result<String> {
        Ok(self.0.query_row(
            "SELECT CAST(bytes AS TEXT) FROM blobs WHERE id=?",
            [id],
            |r| r.get(0),
        )?)
    }
    pub fn append(&self, turn: i64, attempt: i64, kind: &str, payload: Value) -> Result<()> {
        self.record(1, (turn, 1, attempt), None, kind, payload)
    }
    pub fn record(
        &self,
        session: i64,
        (turn, step, attempt): (i64, i64, i64),
        call_id: Option<&str>,
        kind: &str,
        payload: Value,
    ) -> Result<()> {
        let raw = payload.to_string();
        let data = if raw.len() > 128 * 1024 {
            json!({"blob_id":self.blob(&raw)?}).to_string()
        } else {
            raw
        };
        self.0.execute("INSERT INTO events SELECT ?1,coalesce(max(seq),0)+1,?2,?3,?4,?5,?6,?7,?8 FROM events WHERE session_id=?1",
            params![session,kind,turn,step,attempt,call_id,SystemTime::now().duration_since(UNIX_EPOCH)?.as_micros() as i64,data])?;
        Ok(())
    }
    pub fn cursor(&self, session: i64) -> Result<i64> {
        self.0.query_row("SELECT coalesce((SELECT max(seq) FROM events WHERE session_id=?1),0) FROM sessions WHERE id=?1",[session],|row| row.get(0)).optional()?.context("unknown session")
    }
    pub fn page(&self, session: i64, after: i64, end: i64) -> Result<Vec<Value>> {
        let mut stmt=self.0.prepare_cached("SELECT json_object('session',session_id,'seq',seq,'event',kind,
            'turn',turn,'step',step,'attempt',attempt,'call_id',call_id,'ts',ts,'payload',json(payload))
            FROM events WHERE session_id=? AND seq>? AND seq<=? ORDER BY seq LIMIT 256")?;
        let mut rows = stmt.query(params![session, after, end])?;
        let mut events = Vec::new();
        let mut size = 0;
        while let Some(row) = rows.next()? {
            let raw: String = row.get(0)?;
            size += raw.len();
            if size > MAX as usize / 2 {
                ensure!(!events.is_empty(), "event exceeds page size");
                break;
            }
            events.push(serde_json::from_str(&raw)?);
        }
        Ok(events)
    }
    pub fn next(&self, after: i64) -> Result<Value> {
        Ok(self
            .page(1, after, after.saturating_add(1))?
            .pop()
            .unwrap_or(Value::Null))
    }
    pub fn head(&self) -> Result<(i64, i64, String, i64)> {
        Ok(self
            .0
            .query_row(
                "SELECT turn,attempt,kind,cursor FROM session_summary WHERE session_id=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
            .unwrap_or_default())
    }
    pub fn messages(&self, session: i64, context: &Value, system: &str) -> Result<Vec<Value>> {
        let mut messages = vec![json!({"role":"system","content":self.get(system)?})];
        for seq in context.as_array().context("invalid context")? {
            let seq = seq.as_i64().filter(|s| *s > 0).context("invalid seq")?;
            let e = self
                .page(session, seq - 1, seq)?
                .pop()
                .context("missing context event")?;
            let payload = &e["payload"];
            let data = match payload["blob_id"].as_str() {
                Some(id) => serde_json::from_str(&self.get(id)?)?,
                None => payload.clone(),
            };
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
    pub fn context(&self) -> Result<Vec<i64>> {
        Ok(self
            .0
            .prepare(
                "SELECT seq FROM events WHERE session_id=1 AND kind IN ('user','attempt_settled') ORDER BY seq",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
}
