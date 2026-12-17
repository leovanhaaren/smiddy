use super::*;

// One item per turn. An uncertain effect outranks a subsequent model answer.
// Only the read receipts persist; summaries are disposable, including on upgrade.
impl Log {
    pub(super) fn rebuild(&self) -> Result<()> {
        self.0.execute_batch(
            "CREATE TEMP TABLE outcomes(
            session INTEGER, turn INTEGER, ts INTEGER, status TEXT, summary TEXT,
            PRIMARY KEY(session,turn));
            CREATE INDEX oldest ON outcomes(ts,session,turn);",
        )?;
        let mut stmt=self.0.prepare("SELECT session_id,turn,ts,kind,payload FROM events
            WHERE kind IN ('claude_uncertain','attempt_settled','attempt_failed','turn_failed','tool_finished','turn_cancelled')
            ORDER BY session_id,seq")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let mut p: Value = serde_json::from_str(row.get_ref(4)?.as_str()?)?;
            if let Some(id) = p["blob_id"].as_str() {
                p = serde_json::from_str(&self.get(id)?)?;
            }
            self.project(
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get_ref(3)?.as_str()?,
                &p,
            )?;
        }
        Ok(())
    }
    pub(super) fn project(
        &self,
        session: i64,
        turn: i64,
        ts: i64,
        kind: &str,
        p: &Value,
    ) -> Result<()> {
        let Some((status, summary)) = Self::outcome(kind, p) else {
            return Ok(());
        };
        let summary: String = summary
            .chars()
            .take(100)
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        self.0.execute(
            "INSERT OR IGNORE INTO outcomes VALUES(?,?,?,?,?)",
            params![session, turn, ts, status, summary],
        )?;
        Ok(())
    }
    pub(crate) fn outcome<'a>(kind: &str, p: &'a Value) -> Option<(&'static str, &'a str)> {
        let text = p["text"].as_str().unwrap_or_default().trim();
        Some(match kind {
            "claude_uncertain" => ("uncertain", text),
            "tool_finished" if p["attention"] == true => {
                ("uncertain", "interrupted: outcome unknown")
            }
            "attempt_failed" | "turn_failed" => ("failed", text),
            "attempt_settled" if !p["calls"].is_array() => {
                let asks = p["truncated"] == true || text.ends_with(['?', '？']);
                (if asks { "needs input" } else { "finished" }, text)
            }
            "turn_cancelled" => ("stopped", text),
            _ => return None,
        })
    }
    pub fn live(&self, id: i64) -> Result<bool> {
        Ok(self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM live_sessions WHERE id=?)",
            [id],
            |r| r.get(0),
        )?)
    }
    pub fn create(&self) -> Result<i64> {
        let tx = self.0.unchecked_transaction()?;
        tx.execute("INSERT INTO sessions DEFAULT VALUES", [])?;
        let id = tx.last_insert_rowid();
        tx.execute("INSERT INTO live_sessions VALUES(?)", [id])?;
        tx.commit()?;
        Ok(id)
    }
    pub fn pending(&self) -> Result<Value> {
        Ok(self.0.query_row("SELECT o.session,o.status FROM outcomes o JOIN live_sessions l ON l.id=o.session
            LEFT JOIN handled h USING(session,turn) WHERE h.turn IS NULL AND o.status!='stopped' ORDER BY o.ts,o.session,o.turn LIMIT 1",[],
            |r|Ok(json!({"session":r.get::<_,i64>(0)?,"reason":r.get::<_,String>(1)?}))).optional()?.unwrap_or_default())
    }
    pub fn uncertain(&self, id: i64) -> Result<bool> {
        Ok(self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM outcomes o LEFT JOIN handled h USING(session,turn)
          WHERE o.session=? AND o.status='uncertain' AND h.turn IS NULL)",
            [id],
            |r| r.get(0),
        )?)
    }
    pub fn handle(&self, id: i64, turn: i64) -> Result<()> {
        self.0.execute("INSERT OR IGNORE INTO handled SELECT session,turn FROM outcomes WHERE session=? AND turn=?",[id,turn])?;
        Ok(())
    }
    pub fn list(&self, after: i64) -> Result<Vec<Value>> {
        let mut stmt=self.0.prepare_cached("SELECT s.id,l.id IS NOT NULL,(SELECT max(seq) FROM events WHERE session_id=s.id),e.turn,e.kind,o.turn,o.status,o.summary,a.turn,a.status,a.ts,
            substr(json_extract(first.payload,'$.text'),1,80)
            FROM sessions s LEFT JOIN live_sessions l ON l.id=s.id
            LEFT JOIN events e ON e.session_id=s.id AND e.seq=(SELECT max(seq) FROM events WHERE session_id=s.id AND kind!='upgrade_rejected' AND kind NOT GLOB 'plugin_*')
            LEFT JOIN events first ON first.session_id=s.id AND first.seq=(SELECT min(seq) FROM events WHERE session_id=s.id AND kind='user')
            LEFT JOIN outcomes o ON o.session=s.id AND o.turn=(SELECT max(turn) FROM outcomes WHERE session=s.id)
            LEFT JOIN outcomes a ON a.session=l.id AND a.turn=(SELECT x.turn FROM outcomes x
              LEFT JOIN handled h USING(session,turn) WHERE x.session=l.id AND h.turn IS NULL AND x.status!='stopped' ORDER BY x.turn LIMIT 1)
            WHERE s.id>? ORDER BY s.id LIMIT 256")?;
        let rows=stmt.query_map([after],|r|{
            let live:bool=r.get(1)?;
            let turn:Option<i64>=r.get(3)?;
            let status=if !live {"replay"} else if turn.is_none(){"idle"}
                else if r.get_ref(4)?.as_str()?=="agent_paused" {"paused"}
                else if turn==r.get(5)? {r.get_ref(6)?.as_str()?} else {"running"};
            Ok(json!({"session":r.get::<_,i64>(0)?,"cursor":r.get::<_,Option<i64>>(2)?.unwrap_or(0),"turn":turn,
                "status":status,"outcome":r.get::<_,Option<String>>(7)?,"attention":r.get::<_,Option<i64>>(8)?,
                "reason":r.get::<_,Option<String>>(9)?,"since":r.get::<_,Option<i64>>(10)?,"title":r.get::<_,Option<String>>(11)?}))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
