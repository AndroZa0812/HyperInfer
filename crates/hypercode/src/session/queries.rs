use super::{PersistedSession, SessionError, SessionListEntry, SessionStatus, SessionStore};
use chrono::{DateTime, Utc};
use rusqlite::OptionalExtension;
use serde::de::Error as SerdeError;

impl SessionStore {
    pub fn latest_session(
        &self,
        workspace: Option<&str>,
    ) -> Result<Option<PersistedSession>, SessionError> {
        let conn = self.lock_conn()?;
        match workspace {
            Some(ws) => {
                let row = conn
                    .query_row(
                        "SELECT * FROM sessions WHERE workspace = ?1 ORDER BY updated_at DESC LIMIT 1",
                        rusqlite::params![ws],
                        Self::row_to_session,
                    )
                    .optional()?;
                Ok(row)
            }
            None => {
                let row = conn
                    .query_row(
                        "SELECT * FROM sessions ORDER BY updated_at DESC LIMIT 1",
                        rusqlite::params![],
                        Self::row_to_session,
                    )
                    .optional()?;
                Ok(row)
            }
        }
    }

    pub fn find_by_prefix(
        &self,
        prefix_or_latest: &str,
        workspace: Option<&str>,
    ) -> Result<Option<PersistedSession>, SessionError> {
        if prefix_or_latest.eq_ignore_ascii_case("latest") {
            return self.latest_session(workspace);
        }

        let conn = self.lock_conn()?;

        // Try exact match first
        match workspace {
            Some(ws) => {
                let row = conn
                    .query_row(
                        "SELECT * FROM sessions WHERE id = ?1 AND workspace = ?2",
                        rusqlite::params![prefix_or_latest, ws],
                        Self::row_to_session,
                    )
                    .optional()?;
                if row.is_some() {
                    return Ok(row);
                }
            }
            None => {
                let row = conn
                    .query_row(
                        "SELECT * FROM sessions WHERE id = ?1",
                        rusqlite::params![prefix_or_latest],
                        Self::row_to_session,
                    )
                    .optional()?;
                if row.is_some() {
                    return Ok(row);
                }
            }
        }

        // Prefix match - use Rust filtering for safety
        let candidates = match workspace {
            Some(ws) => {
                let mut stmt = conn.prepare(
                    "SELECT * FROM sessions WHERE workspace = ?1 ORDER BY updated_at DESC",
                )?;
                let rows = stmt.query(rusqlite::params![ws])?;
                let mut results = Vec::new();
                let mut row_iter = rows;
                loop {
                    match row_iter.next() {
                        Ok(Some(row)) => {
                            if let Ok(session) = Self::row_to_session(row) {
                                results.push(session);
                            }
                        }
                        Ok(None) => break,
                        Err(e) => return Err(SessionError::Sqlite(e)),
                    }
                }
                results
            }
            None => {
                let mut stmt = conn.prepare("SELECT * FROM sessions ORDER BY updated_at DESC")?;
                let rows = stmt.query(rusqlite::params![])?;
                let mut results = Vec::new();
                let mut row_iter = rows;
                loop {
                    match row_iter.next() {
                        Ok(Some(row)) => {
                            if let Ok(session) = Self::row_to_session(row) {
                                results.push(session);
                            }
                        }
                        Ok(None) => break,
                        Err(e) => return Err(SessionError::Sqlite(e)),
                    }
                }
                results
            }
        };

        let matches: Vec<_> = candidates
            .into_iter()
            .filter(|s| s.id.starts_with(prefix_or_latest))
            .collect();

        match matches.len() {
            0 => Ok(None),
            1 => Ok(Some(matches.into_iter().next().unwrap())),
            n => Err(SessionError::AmbiguousPrefix(
                prefix_or_latest.to_string(),
                n,
            )),
        }
    }

    pub fn list_sessions(
        &self,
        workspace: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<SessionListEntry>, SessionError> {
        let conn = self.lock_conn()?;

        let (sql, params) = match workspace {
            Some(ws) => (
                "SELECT s.*, 
                    (SELECT COUNT(*) FROM session_steps ss WHERE ss.session_id = s.id) as step_count,
                    (SELECT ss.messages_json FROM session_steps ss WHERE ss.session_id = s.id ORDER BY ss.step_index DESC LIMIT 1) as latest_messages_json
                 FROM sessions s WHERE s.workspace = ?1 ORDER BY s.updated_at DESC",
                rusqlite::params![ws.to_string()],
            ),
            None => (
                "SELECT s.*, 
                    (SELECT COUNT(*) FROM session_steps ss WHERE ss.session_id = s.id) as step_count,
                    (SELECT ss.messages_json FROM session_steps ss WHERE ss.session_id = s.id ORDER BY ss.step_index DESC LIMIT 1) as latest_messages_json
                 FROM sessions s ORDER BY s.updated_at DESC",
                rusqlite::params![],
            ),
        };

        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query(params)?;

        let mut entries = Vec::new();
        let mut row_iter = rows;
        loop {
            match row_iter.next() {
                Ok(Some(row)) => {
                    let status_str: String = row.get("status")?;
                    let status = SessionStatus::parse_str(&status_str)?;
                    let pending_approval_json: Option<String> = row.get("pending_approval_json")?;
                    let pending_approval = match pending_approval_json {
                        Some(json) => Some(serde_json::from_str(&json)?),
                        None => None,
                    };
                    let latest_messages_json: Option<String> = row.get("latest_messages_json")?;
                    let (message_count, prompt_preview) = match latest_messages_json {
                        Some(json) => {
                            match serde_json::from_str::<Vec<hyperinfer_core::ChatMessage>>(&json) {
                                Ok(msgs) => {
                                    let count = msgs
                                        .iter()
                                        .filter(|m| m.role != hyperinfer_core::MessageRole::System)
                                        .count();
                                    let preview = msgs
                                        .iter()
                                        .find(|m| m.role == hyperinfer_core::MessageRole::User)
                                        .map(|m| {
                                            let trimmed = m.content.trim();
                                            if trimmed.len() > 80 {
                                                format!("{}...", &trimmed[..80])
                                            } else {
                                                trimmed.to_string()
                                            }
                                        })
                                        .unwrap_or_else(|| {
                                            row.get::<_, String>("title").unwrap_or_default()
                                        });
                                    (count, preview)
                                }
                                Err(_) => (0, row.get::<_, String>("title").unwrap_or_default()),
                            }
                        }
                        None => (0, row.get::<_, String>("title").unwrap_or_default()),
                    };

                    entries.push(SessionListEntry {
                        id: row.get("id")?,
                        title: row.get("title")?,
                        model: row.get("model")?,
                        workspace: row.get("workspace")?,
                        status,
                        message_count,
                        step_count: row.get::<_, i64>("step_count")? as usize,
                        prompt_preview,
                        pending_approval,
                        created_at: DateTime::parse_from_rfc3339(
                            &row.get::<_, String>("created_at")?,
                        )
                        .map_err(|e| {
                            SessionError::Serialization(SerdeError::custom(
                                serde_json::Error::custom(e.to_string()),
                            ))
                        })?
                        .with_timezone(&Utc),
                        updated_at: DateTime::parse_from_rfc3339(
                            &row.get::<_, String>("updated_at")?,
                        )
                        .map_err(|e| {
                            SessionError::Serialization(SerdeError::custom(
                                serde_json::Error::custom(e.to_string()),
                            ))
                        })?
                        .with_timezone(&Utc),
                    });

                    if let Some(lim) = limit {
                        if entries.len() >= lim {
                            break;
                        }
                    }
                }
                Ok(None) => break,
                Err(e) => return Err(SessionError::Sqlite(e)),
            }
        }

        Ok(entries)
    }
}
