//! SQLite 存储：只追加的事实日志，当前状态与日志在同一个事务里写入。
use crate::config::home;
use crate::kernel::{Fact, State, apply};
use rusqlite::{Connection, params};

pub struct Store {
    conn: Connection,
    pub state: State,
}

impl Store {
    pub fn open() -> Result<Store, String> {
        let dir = home();
        std::fs::create_dir_all(&dir).map_err(|e| format!("建不了 {}：{e}", dir.display()))?;
        let path = dir.join("hub.db");
        let conn =
            Connection::open(&path).map_err(|e| format!("打不开 {}：{e}", path.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             PRAGMA busy_timeout=5000;
             CREATE TABLE IF NOT EXISTS facts (seq INTEGER PRIMARY KEY, at INTEGER NOT NULL, input TEXT NOT NULL, fact TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS snapshot (id INTEGER PRIMARY KEY CHECK (id = 1), seq INTEGER NOT NULL, state TEXT NOT NULL);",
        )
        .map_err(|e| e.to_string())?;
        let mut store = Store {
            conn,
            state: State::default(),
        };
        store.state = store.load_state()?;
        Ok(store)
    }

    fn load_state(&mut self) -> Result<State, String> {
        let snap: Option<(i64, String)> = self
            .conn
            .query_row("SELECT seq, state FROM snapshot WHERE id = 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .ok();
        let mut state = State::default();
        if let Some((seq, text)) = snap {
            if let Ok(s) = serde_json::from_str::<State>(&text) {
                if s.seq == seq {
                    state = s;
                }
            }
        }
        // 快照之后的日志补上；快照坏了或没有时从头重放。
        let mut stmt = self
            .conn
            .prepare("SELECT fact FROM facts WHERE seq > ? ORDER BY seq")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([state.seq], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        for row in rows {
            let text = row.map_err(|e| e.to_string())?;
            let fact: Fact = serde_json::from_str(&text).map_err(|e| format!("日志读不懂：{e}"))?;
            apply(&mut state, &fact);
        }
        Ok(state)
    }

    /// 追加事实并更新快照，同一个事务，提交后才返回。
    pub fn commit(&mut self, fact: &Fact) -> Result<(), String> {
        let mut next = self.state.clone();
        apply(&mut next, fact);
        let tx = self.conn.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO facts (seq, at, input, fact) VALUES (?1, ?2, ?3, ?4)",
            params![
                fact.seq,
                fact.at,
                fact.input,
                serde_json::to_string(fact).map_err(|e| e.to_string())?
            ],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO snapshot (id, seq, state) VALUES (1, ?1, ?2)
             ON CONFLICT(id) DO UPDATE SET seq = excluded.seq, state = excluded.state",
            params![
                next.seq,
                serde_json::to_string(&next).map_err(|e| e.to_string())?
            ],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        self.state = next;
        Ok(())
    }

    pub fn fact_count(&self) -> i64 {
        self.conn
            .query_row("SELECT COUNT(*) FROM facts", [], |r| r.get(0))
            .unwrap_or(-1)
    }

    /// 全部事实，按顺序。
    pub fn facts(&self) -> Result<Vec<Fact>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT fact FROM facts ORDER BY seq")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let mut out = vec![];
        for row in rows {
            out.push(
                serde_json::from_str(&row.map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?,
            );
        }
        Ok(out)
    }

    /// 只从日志重算，用来核对快照和日志一致。
    pub fn replay_only(&self) -> Result<State, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT fact FROM facts ORDER BY seq")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let mut state = State::default();
        for row in rows {
            let fact: Fact = serde_json::from_str(&row.map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
            apply(&mut state, &fact);
        }
        Ok(state)
    }
}
