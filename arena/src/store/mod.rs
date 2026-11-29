//! SQLite record store (`runs/factory.db`) + JSONL event mirror (`runs/events.jsonl`).
//!
//! 100% schema-compatible with existing hackathon records so pre-run showcase results
//! appear seamlessly alongside new Rust-executed runs.

pub mod views;

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use thiserror::Error;

use crate::config::SCHEMA_VERSION;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Store error: {0}")]
    Other(String),
}

const TABLES: &[&str] = &[
    "sources",
    "runs",
    "variants",
    "eval_results",
    "heal_attempts",
    "critiques",
    "data_needs",
];

fn validate_table(table: &str) -> Result<&str, StoreError> {
    if TABLES.contains(&table) {
        Ok(table)
    } else {
        Err(StoreError::Other(format!("Unknown table: {table}")))
    }
}

#[derive(Clone)]
pub struct RecordStore {
    root: PathBuf,
    conn: Arc<Mutex<Connection>>,
}

impl RecordStore {
    pub fn open(runs_dir: &Path) -> Result<Self, StoreError> {
        fs::create_dir_all(runs_dir)?;
        let db_path = runs_dir.join("factory.db");
        let conn = Connection::open(&db_path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        init_schema(&conn)?;
        Ok(Self {
            root: runs_dir.to_path_buf(),
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn runs_dir(&self) -> &Path {
        &self.root
    }

    pub fn put(
        &self,
        table: &str,
        id: &str,
        run_id: &str,
        mut payload: Value,
    ) -> Result<Value, StoreError> {
        let tbl = validate_table(table)?;
        let now = Utc::now().to_rfc3339();
        if let Some(obj) = payload.as_object_mut() {
            obj.entry("id").or_insert_with(|| Value::String(id.to_string()));
            obj.entry("run_id")
                .or_insert_with(|| Value::String(run_id.to_string()));
            obj.entry("schema_version")
                .or_insert_with(|| Value::String(SCHEMA_VERSION.to_string()));
            obj.entry("created_at")
                .or_insert_with(|| Value::String(now.clone()));
            obj.entry("created_at_provenance")
                .or_insert_with(|| Value::String("recorded".to_string()));
            obj.entry("voided").or_insert_with(|| Value::Bool(false));
        }
        let source_id = payload
            .get("source_id")
            .and_then(|v| v.as_str())
            .or_else(|| {
                payload
                    .get("source")
                    .and_then(|s| s.get("source_id"))
                    .and_then(|v| v.as_str())
            })
            .map(str::to_string);
        let variant = payload
            .get("variant")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let status = payload
            .get("status")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let created_at = payload
            .get("created_at")
            .and_then(|v| v.as_str())
            .unwrap_or(&now)
            .to_string();
        let voided = payload
            .get("voided")
            .and_then(|v| v.as_bool())
            .unwrap_or(false) as i64;
        let json_str = serde_json::to_string(&payload)?;

        let sql = format!(
            "INSERT INTO {tbl} (id, run_id, payload, source_id, variant, status, created_at, voided)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET
               run_id=excluded.run_id,
               payload=excluded.payload,
               source_id=excluded.source_id,
               variant=excluded.variant,
               status=excluded.status,
               created_at=excluded.created_at,
               voided=excluded.voided"
        );
        let guard = self.conn.lock().unwrap();
        guard.execute(
            &sql,
            params![id, run_id, json_str, source_id, variant, status, created_at, voided],
        )?;
        Ok(payload)
    }

    pub fn get(
        &self,
        table: &str,
        id: &str,
        include_voided: bool,
    ) -> Result<Option<Value>, StoreError> {
        let tbl = validate_table(table)?;
        let sql = if include_voided {
            format!("SELECT payload FROM {tbl} WHERE id = ?1")
        } else {
            format!("SELECT payload FROM {tbl} WHERE id = ?1 AND voided = 0")
        };
        let guard = self.conn.lock().unwrap();
        let raw: Option<String> = guard.query_row(&sql, params![id], |r| r.get(0)).optional()?;
        match raw {
            Some(s) => Ok(Some(serde_json::from_str(&s)?)),
            None => Ok(None),
        }
    }

    pub fn list(
        &self,
        table: &str,
        run_id: Option<&str>,
        source_id: Option<&str>,
        variant: Option<&str>,
        status: Option<&str>,
        include_voided: bool,
        sort_desc: bool,
    ) -> Result<Vec<Value>, StoreError> {
        let tbl = validate_table(table)?;
        let mut clauses: Vec<String> = Vec::new();
        let mut bind_vals: Vec<String> = Vec::new();
        if !include_voided {
            clauses.push("voided = 0".to_string());
        }
        if let Some(v) = run_id {
            bind_vals.push(v.to_string());
            clauses.push(format!("run_id = ?{}", bind_vals.len()));
        }
        if let Some(v) = source_id {
            bind_vals.push(v.to_string());
            clauses.push(format!("source_id = ?{}", bind_vals.len()));
        }
        if let Some(v) = variant {
            bind_vals.push(v.to_string());
            clauses.push(format!("variant = ?{}", bind_vals.len()));
        }
        if let Some(v) = status {
            bind_vals.push(v.to_string());
            clauses.push(format!("status = ?{}", bind_vals.len()));
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let order = if sort_desc {
            "ORDER BY created_at DESC, id DESC"
        } else {
            "ORDER BY created_at ASC, id ASC"
        };
        let sql = format!("SELECT payload FROM {tbl} {where_sql} {order}");
        let guard = self.conn.lock().unwrap();
        let mut stmt = guard.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(bind_vals.iter()), |r| {
            r.get::<_, String>(0)
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(serde_json::from_str(&row?)?);
        }
        Ok(out)
    }

    pub fn emit_event(
        &self,
        run_id: &str,
        stage: &str,
        status: &str,
        message: &str,
        variant: Option<&str>,
        data: Value,
    ) -> Result<Value, StoreError> {
        let now = Utc::now().to_rfc3339();
        let guard = self.conn.lock().unwrap();
        // Insert placeholder first to claim monotonic autoincrement seq.
        guard.execute(
            "INSERT INTO events (payload, run_id, variant, status, created_at, voided)
             VALUES (?1, ?2, ?3, ?4, ?5, 0)",
            params!["{}", run_id, variant, status, now],
        )?;
        let seq = guard.last_insert_rowid();
        let event = json!({
            "seq": seq,
            "id": format!("evt_{seq}"),
            "ts": now,
            "created_at": now,
            "created_at_provenance": "recorded",
            "schema_version": SCHEMA_VERSION,
            "run_id": run_id,
            "stage": stage,
            "variant": variant,
            "status": status,
            "message": message,
            "data": data,
            "voided": false,
        });
        let json_str = serde_json::to_string(&event)?;
        guard.execute(
            "UPDATE events SET payload = ?1 WHERE seq = ?2",
            params![json_str, seq],
        )?;
        drop(guard);

        // Append to events.jsonl mirror (best-effort).
        let log_path = self.root.join("events.jsonl");
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path) {
            let _ = writeln!(f, "{json_str}");
        }
        Ok(event)
    }

    pub fn events(
        &self,
        run_id: &str,
        after_seq: i64,
        limit: usize,
        include_voided: bool,
    ) -> Result<Vec<Value>, StoreError> {
        let sql = if include_voided {
            "SELECT payload FROM events WHERE run_id = ?1 AND seq > ?2 ORDER BY seq ASC LIMIT ?3"
        } else {
            "SELECT payload FROM events WHERE run_id = ?1 AND seq > ?2 AND voided = 0 ORDER BY seq ASC LIMIT ?3"
        };
        let guard = self.conn.lock().unwrap();
        let mut stmt = guard.prepare(sql)?;
        let rows = stmt.query_map(params![run_id, after_seq, limit as i64], |r| {
            r.get::<_, String>(0)
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(serde_json::from_str(&row?)?);
        }
        Ok(out)
    }

    /// Global Eval 5 trial cohort across all non-void, non-control variants that reached Eval 2.
    pub fn trial_cohort(&self) -> Result<(Vec<String>, Vec<Option<f64>>), StoreError> {
        let variants = self.list("variants", None, None, None, None, false, false)?;
        let mut ids = Vec::new();
        let mut sharpes = Vec::new();
        for v in variants {
            if v.get("is_control").and_then(|x| x.as_bool()).unwrap_or(false) {
                continue;
            }
            if v.get("voided").and_then(|x| x.as_bool()).unwrap_or(false) {
                continue;
            }
            let status = v.get("status").and_then(|x| x.as_str()).unwrap_or("");
            if matches!(status, "BUG_UNRESOLVED" | "INACTIVE" | "BLOCKED_DATA" | "VOID") {
                continue;
            }
            let reached_eval_2 = v
                .get("reached_eval_2")
                .and_then(|x| x.as_bool())
                .unwrap_or_else(|| {
                    status == "VERIFIED"
                        || status == "INSUFFICIENT_SAMPLE"
                        || status.starts_with("FAILED_EVAL_")
                            && status != "FAILED_EVAL_1"
                });
            if !reached_eval_2 {
                continue;
            }
            let vid = v
                .get("variant_id")
                .or_else(|| v.get("id"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            if vid.is_empty() {
                continue;
            }
            // Per-day OOS base-cost Sharpe: stored as `oos_daily_sharpe`, or verified_sharpe / sqrt(252).
            let daily_sr = v
                .get("oos_daily_sharpe")
                .and_then(|x| x.as_f64())
                .or_else(|| {
                    v.get("verified_sharpe")
                        .and_then(|x| x.as_f64())
                        .map(|s| s / 252.0_f64.sqrt())
                });
            ids.push(vid);
            sharpes.push(daily_sr);
        }
        Ok((ids, sharpes))
    }

    /// Save a drafted StrategySpec for `POST /api/intake` -> `POST /api/runs {"spec_id": ...}`.
    pub fn put_draft_spec(&self, spec_id: &str, spec: &Value) -> Result<(), StoreError> {
        let guard = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        let payload = serde_json::to_string(spec)?;
        guard.execute(
            "INSERT INTO draft_specs (id, payload, created_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET payload = excluded.payload, created_at = excluded.created_at",
            params![spec_id, payload, now],
        )?;
        Ok(())
    }

    pub fn get_draft_spec(&self, spec_id: &str) -> Result<Option<Value>, StoreError> {
        let guard = self.conn.lock().unwrap();
        let raw: Option<String> = guard
            .query_row(
                "SELECT payload FROM draft_specs WHERE id = ?1",
                params![spec_id],
                |r| r.get(0),
            )
            .optional()?;
        match raw {
            Some(s) => Ok(Some(serde_json::from_str(&s)?)),
            None => Ok(None),
        }
    }

    /// Mark any interrupted `RUNNING` runs from a prior crash as `FAILED` on server startup.
    pub fn recover_interrupted_runs(&self) -> Result<usize, StoreError> {
        let running = self.list("runs", None, None, None, Some("RUNNING"), false, false)?;
        let mut count = 0;
        for mut run in running {
            let run_id = run
                .get("run_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if run_id.is_empty() {
                continue;
            }
            if let Some(obj) = run.as_object_mut() {
                obj.insert("status".into(), Value::String("FAILED".into()));
                obj.insert(
                    "error".into(),
                    Value::String("Server restarted while run was in progress".into()),
                );
                obj.insert("error_type".into(), Value::String("Interrupted".into()));
            }
            self.put("runs", &run_id, &run_id, run)?;
            let _ = self.emit_event(
                &run_id,
                "done",
                "failed",
                "Run interrupted by server restart",
                None,
                json!({}),
            );
            count += 1;
        }
        Ok(count)
    }
}

fn init_schema(conn: &Connection) -> Result<(), rusqlite::Error> {
    for tbl in TABLES {
        conn.execute(
            &format!(
                "CREATE TABLE IF NOT EXISTS {tbl} (
                    id TEXT PRIMARY KEY,
                    run_id TEXT NOT NULL,
                    payload TEXT NOT NULL,
                    source_id TEXT,
                    variant TEXT,
                    status TEXT,
                    created_at TEXT,
                    voided INTEGER NOT NULL DEFAULT 0
                )"
            ),
            [],
        )?;
    }
    conn.execute(
        "CREATE TABLE IF NOT EXISTS events (
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            payload TEXT NOT NULL,
            run_id TEXT,
            source_id TEXT,
            variant TEXT,
            status TEXT,
            created_at TEXT,
            voided INTEGER NOT NULL DEFAULT 0
        )",
        [],
    )?;
    conn.execute(
        "CREATE TABLE IF NOT EXISTS draft_specs (
            id TEXT PRIMARY KEY,
            payload TEXT NOT NULL,
            created_at TEXT NOT NULL
        )",
        [],
    )?;
    Ok(())
}
