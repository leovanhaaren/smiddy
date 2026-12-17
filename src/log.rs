use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

#[path = "workspace.rs"]
mod workspace;
pub struct Log(pub Connection);
impl Log {
    pub fn open(data: &std::path::Path) -> Result<Self> {
        let db = Connection::open(data.join("events.db"))?;
        db.execute_batch("
        PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
        CREATE TABLE IF NOT EXISTS sessions(id INTEGER PRIMARY KEY);
        INSERT OR IGNORE INTO sessions VALUES(1);
        -- S1-S3 allocated every additional session for read-only replay.
        CREATE TABLE IF NOT EXISTS live_sessions(id INTEGER PRIMARY KEY);
        INSERT OR IGNORE INTO live_sessions VALUES(1);
        CREATE TABLE IF NOT EXISTS provider_sessions(session INTEGER PRIMARY KEY,identity TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS handled(session INTEGER,turn INTEGER,PRIMARY KEY(session,turn));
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
        let log = Self(db);
        log.rebuild()?;
        Ok(log)
    }
    pub fn provider_session(&self, session: i64) -> Result<String> {
        // Allocate on first use, including pre-catalog sessions. Local row ids collide across homes.
        self.0.execute(
            "INSERT OR IGNORE INTO provider_sessions VALUES(?,lower(hex(randomblob(16))))",
            [session],
        )?;
        Ok(self.0.query_row(
            "SELECT identity FROM provider_sessions WHERE session=?",
            [session],
            |r| r.get(0),
        )?)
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
    pub fn record(
        &self,
        session: i64,
        (turn, step, attempt): (i64, i64, i64),
        call_id: Option<&str>,
        kind: &str,
        payload: Value,
    ) -> Result<()> {
        let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_micros() as i64;
        let raw = payload.to_string();
        let data = if raw.len() > 128 * 1024 {
            json!({"blob_id":self.blob(&raw)?}).to_string()
        } else {
            raw
        };
        self.0.execute("INSERT INTO events SELECT ?1,coalesce(max(seq),0)+1,?2,?3,?4,?5,?6,?7,?8 FROM events WHERE session_id=?1",
            params![session,kind,turn,step,attempt,call_id,ts,data])?;
        self.project(session, turn, ts, kind, &payload)
    }
    pub fn cursor(&self, session: i64) -> Result<i64> {
        // Session zero is the daemon lifecycle journal, never a conversation.
        if session == 0 {
            return Ok(self.0.query_row(
                "SELECT coalesce(max(seq),0) FROM events WHERE session_id=0",
                [],
                |row| row.get(0),
            )?);
        }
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
            // Leave room for the envelope under the 1 MiB wire limit.
            if size > 512 * 1024 {
                ensure!(!events.is_empty(), "event exceeds page size");
                break;
            }
            events.push(serde_json::from_str(&raw)?);
        }
        Ok(events)
    }
    pub fn next(&self, session: i64, after: i64) -> Result<Value> {
        Ok(self
            .page(session, after, after.saturating_add(1))?
            .pop()
            .unwrap_or(Value::Null))
    }
    pub fn head(&self, session: i64) -> Result<(i64, i64, String, i64)> {
        let head=self
            .0
            .query_row(
                "SELECT turn,attempt,kind,(SELECT max(seq) FROM events WHERE session_id=?1)
                 FROM events WHERE session_id=?1 AND kind!='upgrade_rejected' AND kind NOT GLOB 'plugin_*' ORDER BY seq DESC LIMIT 1",
                [session],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        match head {
            Some(h) => Ok(h),
            None => Ok((0, 0, String::new(), self.cursor(session)?)),
        }
    }
    pub fn messages(&self, session: i64, context: &Value, system: &str) -> Result<Vec<Value>> {
        crate::context::messages(self.get(system)?, context, |seq| {
            let mut e = self
                .page(session, seq - 1, seq)?
                .pop()
                .context("missing context event")?;
            if let Some(id) = e["payload"]["blob_id"].as_str() {
                e["payload"] = serde_json::from_str(&self.get(id)?)?;
            }
            Ok(e)
        })
    }
    pub fn context(&self, session: i64) -> Result<Vec<i64>> {
        Ok(self
            .0
            .prepare(
                "SELECT seq FROM events WHERE session_id=? AND (kind IN ('user','attempt_settled')
                 OR (kind='tool_finished' AND (json_extract(payload,'$.name') IS NOT NULL OR json_extract(payload,'$.blob_id') IS NOT NULL))) ORDER BY seq",
            )?
            .query_map([session], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
}
