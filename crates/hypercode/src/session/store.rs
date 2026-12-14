use super::{
    default_sessions_db_path, ParkedApproval, PersistedSession, SessionError, SessionStatus,
    SessionStepRecord,
};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Row};
use std::fs;
use std::path::Path;
use std::sync::MutexGuard;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct SessionStore {
    pub(super) conn: Arc<Mutex<Connection>>,
}

impl SessionStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SessionError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.exists() {
                fs::create_dir_all(parent)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
                }
            }
        }
        let conn = Connection::open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                model TEXT NOT NULL,
                workspace TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'active',
                pending_approval_json TEXT,
                ui_state_json TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS session_steps (
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                step_index INTEGER NOT NULL,
                messages_json TEXT NOT NULL,
                tool_results_json TEXT NOT NULL,
                token_usage_json TEXT,
                pending_approval_json TEXT,
                git_snapshot_ref TEXT,
                created_at TEXT NOT NULL,
                PRIMARY KEY (session_id, step_index)
            );
            CREATE INDEX IF NOT EXISTS idx_sessions_updated_at ON sessions(updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_sessions_workspace_updated ON sessions(workspace, updated_at DESC);",
        )?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn open_default() -> Result<Self, SessionError> {
        Self::open(default_sessions_db_path())
    }

    pub fn in_memory() -> Result<Self, SessionError> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                model TEXT NOT NULL,
                workspace TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'active',
                pending_approval_json TEXT,
                ui_state_json TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS session_steps (
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                step_index INTEGER NOT NULL,
                messages_json TEXT NOT NULL,
                tool_results_json TEXT NOT NULL,
                token_usage_json TEXT,
                pending_approval_json TEXT,
                git_snapshot_ref TEXT,
                created_at TEXT NOT NULL,
                PRIMARY KEY (session_id, step_index)
            );
            CREATE INDEX IF NOT EXISTS idx_sessions_updated_at ON sessions(updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_sessions_workspace_updated ON sessions(workspace, updated_at DESC);",
        )?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub(super) fn lock_conn(&self) -> Result<MutexGuard<'_, Connection>, SessionError> {
        self.conn.lock().map_err(|_| SessionError::LockPoisoned)
    }

    pub(super) fn row_to_session(row: &Row<'_>) -> rusqlite::Result<PersistedSession> {
        let status_str: String = row.get("status")?;
        let status = SessionStatus::parse_str(&status_str).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(e))
        })?;
        let pending_approval_json: Option<String> = row.get("pending_approval_json")?;
        let pending_approval = match pending_approval_json {
            Some(json) => Some(serde_json::from_str(&json).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    5,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?),
            None => None,
        };
        Ok(PersistedSession {
            id: row.get("id")?,
            title: row.get("title")?,
            model: row.get("model")?,
            workspace: row.get("workspace")?,
            status,
            pending_approval,
            ui_state_json: row.get("ui_state_json")?,
            created_at: DateTime::parse_from_rfc3339(&row.get::<_, String>("created_at")?)
                .map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        7,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?
                .with_timezone(&Utc),
            updated_at: DateTime::parse_from_rfc3339(&row.get::<_, String>("updated_at")?)
                .map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        8,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?
                .with_timezone(&Utc),
        })
    }

    pub(super) fn row_to_step(row: &Row<'_>) -> rusqlite::Result<SessionStepRecord> {
        let pending_approval_json: Option<String> = row.get("pending_approval_json")?;
        let pending_approval = match pending_approval_json {
            Some(json) => Some(serde_json::from_str(&json).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    5,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?),
            None => None,
        };
        Ok(SessionStepRecord {
            session_id: row.get("session_id")?,
            step_index: row.get("step_index")?,
            messages: serde_json::from_str(&row.get::<_, String>("messages_json")?).map_err(
                |e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        2,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                },
            )?,
            tool_results: serde_json::from_str(&row.get::<_, String>("tool_results_json")?)
                .map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        3,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?,
            token_usage: None,
            pending_approval,
            git_snapshot_ref: row.get("git_snapshot_ref")?,
            created_at: DateTime::parse_from_rfc3339(&row.get::<_, String>("created_at")?)
                .map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        7,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?
                .with_timezone(&Utc),
        })
    }

    pub fn upsert_session(&self, session: &PersistedSession) -> Result<(), SessionError> {
        let conn = self.lock_conn()?;
        let pending_approval_json = match &session.pending_approval {
            Some(a) => Some(serde_json::to_string(a)?),
            None => None,
        };
        conn.execute(
            "INSERT INTO sessions (id, title, model, workspace, status, pending_approval_json, ui_state_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                 title = excluded.title,
                 model = excluded.model,
                 workspace = excluded.workspace,
                 status = excluded.status,
                 pending_approval_json = excluded.pending_approval_json,
                 ui_state_json = excluded.ui_state_json,
                 updated_at = excluded.updated_at",
            rusqlite::params![
                session.id,
                session.title,
                session.model,
                session.workspace,
                session.status.as_str(),
                pending_approval_json,
                session.ui_state_json,
                session.created_at.to_rfc3339(),
                session.updated_at.to_rfc3339()
            ],
        )?;
        Ok(())
    }

    pub fn update_status(
        &self,
        session_id: &str,
        status: SessionStatus,
    ) -> Result<(), SessionError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE sessions SET status = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![status.as_str(), Utc::now().to_rfc3339(), session_id],
        )?;
        Ok(())
    }

    pub fn update_title(&self, session_id: &str, title: &str) -> Result<(), SessionError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE sessions SET title = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![title, Utc::now().to_rfc3339(), session_id],
        )?;
        Ok(())
    }

    pub fn update_ui_state(
        &self,
        session_id: &str,
        ui_state_json: &str,
    ) -> Result<(), SessionError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE sessions SET ui_state_json = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![ui_state_json, Utc::now().to_rfc3339(), session_id],
        )?;
        Ok(())
    }

    pub fn get_session(&self, id: &str) -> Result<Option<PersistedSession>, SessionError> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT * FROM sessions WHERE id = ?1",
                rusqlite::params![id],
                Self::row_to_session,
            )
            .optional()?;
        Ok(row)
    }

    pub fn delete_session(&self, id: &str) -> Result<bool, SessionError> {
        let conn = self.lock_conn()?;
        let rows = conn.execute("DELETE FROM sessions WHERE id = ?1", rusqlite::params![id])?;
        Ok(rows > 0)
    }

    pub fn append_step(&self, step: &SessionStepRecord) -> Result<(), SessionError> {
        let conn = self.lock_conn()?;
        let pending_approval_json = match &step.pending_approval {
            Some(a) => Some(serde_json::to_string(a)?),
            None => None,
        };
        conn.execute(
            "INSERT INTO session_steps (session_id, step_index, messages_json, tool_results_json, token_usage_json, pending_approval_json, git_snapshot_ref, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                step.session_id,
                step.step_index,
                serde_json::to_string(&step.messages)?,
                serde_json::to_string(&step.tool_results)?,
                None::<String>,
                pending_approval_json,
                step.git_snapshot_ref,
                step.created_at.to_rfc3339()
            ],
        )?;
        conn.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            rusqlite::params![Utc::now().to_rfc3339(), step.session_id],
        )?;
        Ok(())
    }

    pub fn latest_step(&self, session_id: &str) -> Result<Option<SessionStepRecord>, SessionError> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT * FROM session_steps WHERE session_id = ?1 ORDER BY step_index DESC LIMIT 1",
                rusqlite::params![session_id],
                Self::row_to_step,
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_steps(&self, session_id: &str) -> Result<Vec<SessionStepRecord>, SessionError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare("SELECT * FROM session_steps WHERE session_id = ?1 ORDER BY step_index ASC")?;
        let rows = stmt.query(rusqlite::params![session_id])?;
        let mut steps = Vec::new();
        let mut row_iter = rows;
        loop {
            match row_iter.next() {
                Ok(Some(row)) => {
                    steps.push(Self::row_to_step(row)?);
                }
                Ok(None) => break,
                Err(e) => return Err(SessionError::Sqlite(e)),
            }
        }
        Ok(steps)
    }

    pub fn list_workspace_sessions(
        &self,
        workspace: &str,
        limit: usize,
    ) -> Result<Vec<PersistedSession>, SessionError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT * FROM sessions WHERE workspace = ?1 ORDER BY updated_at DESC LIMIT ?2",
        )?;
        let rows = stmt.query(rusqlite::params![workspace, limit])?;
        let mut sessions = Vec::new();
        let mut row_iter = rows;
        loop {
            match row_iter.next() {
                Ok(Some(row)) => {
                    sessions.push(Self::row_to_session(row)?);
                }
                Ok(None) => break,
                Err(e) => return Err(SessionError::Sqlite(e)),
            }
        }
        Ok(sessions)
    }

    pub fn park_approval(
        &self,
        session_id: &str,
        approval: &ParkedApproval,
    ) -> Result<(), SessionError> {
        let conn = self.lock_conn()?;
        let approval_json = serde_json::to_string(approval)?;
        conn.execute(
            "UPDATE sessions SET status = 'parked_approval', pending_approval_json = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![approval_json, Utc::now().to_rfc3339(), session_id],
        )?;
        Ok(())
    }

    pub fn clear_parked_approval(
        &self,
        session_id: &str,
        new_status: SessionStatus,
    ) -> Result<(), SessionError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE sessions SET status = ?1, pending_approval_json = NULL, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![new_status.as_str(), Utc::now().to_rfc3339(), session_id],
        )?;
        Ok(())
    }

    pub fn resolve_parked_approval(
        &self,
        session_id: &str,
        approval_id: &str,
    ) -> Result<Option<ParkedApproval>, SessionError> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT pending_approval_json FROM sessions WHERE id = ?1 AND status = 'parked_approval'",
                rusqlite::params![session_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        match row {
            Some(json) => {
                let approval: ParkedApproval = serde_json::from_str(&json)?;
                if approval.approval_id == approval_id {
                    conn.execute(
                        "UPDATE sessions SET status = 'active', pending_approval_json = NULL, updated_at = ?1 WHERE id = ?2",
                        rusqlite::params![Utc::now().to_rfc3339(), session_id],
                    )?;
                    Ok(Some(approval))
                } else {
                    Ok(None)
                }
            }
            None => Ok(None),
        }
    }
}
