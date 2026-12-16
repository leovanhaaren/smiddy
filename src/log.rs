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
        let raw = payload.to_string();
        let data = if raw.len() > 128 * 1024 {
            json!({"blob_id":self.blob(&raw)?}).to_string()
        } else {
            raw
        };
        self.0.execute("INSERT INTO events SELECT 1,coalesce(max(seq),0)+1,?,?,1,?,NULL,?,? FROM events WHERE session_id=1",
            params![kind,turn,attempt,SystemTime::now().duration_since(UNIX_EPOCH)?.as_micros() as i64,data])?;
        Ok(())
    }
    pub fn next(&self, after: i64) -> Result<Value> {
        let sql = "SELECT json_object('session',session_id,'seq',seq,'event',kind,
            'turn',turn,'step',step,'attempt',attempt,'ts',ts,'payload',json(payload))
            FROM events WHERE session_id=1 AND seq>? ORDER BY seq LIMIT 1";
        let raw = self
            .0
            .query_row(sql, [after], |r| r.get::<_, String>(0))
            .optional()?;
        Ok(raw
            .map(|s| serde_json::from_str(&s))
            .transpose()?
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
    pub fn messages(&self, context: &Value, system: &str) -> Result<Vec<Value>> {
        let mut messages = vec![json!({"role":"system","content":self.get(system)?})];
        for seq in context.as_array().context("invalid context")? {
            let e = self.next(seq.as_i64().context("invalid seq")? - 1)?;
            let payload = &e["payload"];
            let data = match payload["blob_id"].as_str() {
                Some(id) => serde_json::from_str(&self.get(id)?)?,
                None => payload.clone(),
            };
            messages.push(json!({"role":if e["event"]=="user"{"user"}else{"assistant"},"content":data["text"]}));
        }
        Ok(messages)
    }
    pub fn context(&self) -> Result<Vec<i64>> {
        Ok(self
            .0
            .prepare(
                "SELECT seq FROM events WHERE kind IN ('user','attempt_settled') ORDER BY seq",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
}
