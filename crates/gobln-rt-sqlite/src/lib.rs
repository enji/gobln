//! Minimal parameterized-query-only SQLite client wrapper built on `rusqlite` + `spawn_blocking`.
//!
//! Intended for local verification, E2E mocking, and in-memory testing.
//! No ORM, no compile-time database macros, and no SQL string-interpolation helpers.

use std::error::Error as StdError;
use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::Connection;
pub use rusqlite::Row;
use rusqlite::params_from_iter;
pub use rusqlite::types::Value;

/// Error returned by [`SqliteClient`] operations.
#[derive(Debug)]
pub enum SqliteError {
    /// Invalid configuration or open path.
    Config(String),
    /// Error reported by SQLite / `rusqlite`.
    Query(rusqlite::Error),
    /// Failure joining a `spawn_blocking` task or acquiring a poisoned connection mutex.
    Task(String),
}

impl fmt::Display for SqliteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(msg) => write!(f, "sqlite config error: {msg}"),
            Self::Query(err) => write!(f, "sqlite query error: {err}"),
            Self::Task(msg) => write!(f, "sqlite task error: {msg}"),
        }
    }
}

impl StdError for SqliteError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Query(err) => Some(err),
            Self::Config(_) | Self::Task(_) => None,
        }
    }
}

impl From<rusqlite::Error> for SqliteError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Query(err)
    }
}

/// Minimal async SQLite client wrapping a synchronous `rusqlite::Connection` behind
/// `Arc<Mutex<Connection>>` and `tokio::task::spawn_blocking`.
#[derive(Clone)]
pub struct SqliteClient {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteClient {
    /// Opens an isolated in-memory SQLite database.
    pub fn open_in_memory() -> Result<Self, SqliteError> {
        let conn = Connection::open_in_memory().map_err(SqliteError::Query)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Opens or creates a SQLite database file at `path`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SqliteError> {
        let p = path.as_ref();
        if p.as_os_str().is_empty() {
            return Err(SqliteError::Config("database path must not be empty".to_string()));
        }
        let conn = Connection::open(p).map_err(SqliteError::Query)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Executes a parameterized SQL statement and returns the number of affected rows.
    pub async fn execute(&self, sql: String, params: Vec<Value>) -> Result<usize, SqliteError> {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let guard = conn
                .lock()
                .map_err(|_| SqliteError::Task("sqlite connection mutex poisoned".to_string()))?;
            guard
                .execute(&sql, params_from_iter(params))
                .map_err(SqliteError::Query)
        })
        .await
        .map_err(|e| SqliteError::Task(format!("spawn_blocking join error: {e}")))?
    }

    /// Executes a parameterized SQL query and maps every returned row.
    pub async fn query_rows<T, F>(
        &self,
        sql: String,
        params: Vec<Value>,
        mut map: F,
    ) -> Result<Vec<T>, SqliteError>
    where
        T: Send + 'static,
        F: FnMut(&Row<'_>) -> Result<T, rusqlite::Error> + Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let guard = conn
                .lock()
                .map_err(|_| SqliteError::Task("sqlite connection mutex poisoned".to_string()))?;
            let mut stmt = guard.prepare(&sql).map_err(SqliteError::Query)?;
            let mapped = stmt
                .query_map(params_from_iter(params), |row| map(row))
                .map_err(SqliteError::Query)?;
            let mut out = Vec::new();
            for item in mapped {
                out.push(item.map_err(SqliteError::Query)?);
            }
            Ok(out)
        })
        .await
        .map_err(|e| SqliteError::Task(format!("spawn_blocking join error: {e}")))?
    }

    /// Executes a parameterized SQL query returning at most one mapped row.
    pub async fn query_opt<T, F>(
        &self,
        sql: String,
        params: Vec<Value>,
        map: F,
    ) -> Result<Option<T>, SqliteError>
    where
        T: Send + 'static,
        F: FnOnce(&Row<'_>) -> Result<T, rusqlite::Error> + Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let guard = conn
                .lock()
                .map_err(|_| SqliteError::Task("sqlite connection mutex poisoned".to_string()))?;
            let mut stmt = guard.prepare(&sql).map_err(SqliteError::Query)?;
            let mut rows = stmt
                .query(params_from_iter(params))
                .map_err(SqliteError::Query)?;
            match rows.next().map_err(SqliteError::Query)? {
                Some(row) => Ok(Some(map(row).map_err(SqliteError::Query)?)),
                None => Ok(None),
            }
        })
        .await
        .map_err(|e| SqliteError::Task(format!("spawn_blocking join error: {e}")))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_std_error<E: StdError>(_: &E) {}

    #[test]
    fn sqlite_error_display_and_std_error_impl() {
        let cfg = SqliteError::Config("database path must not be empty".to_string());
        assert_std_error(&cfg);
        assert_eq!(cfg.to_string(), "sqlite config error: database path must not be empty");
        assert!(cfg.source().is_none());

        let task = SqliteError::Task("mutex poisoned".to_string());
        assert_std_error(&task);
        assert_eq!(task.to_string(), "sqlite task error: mutex poisoned");
        assert!(task.source().is_none());

        let empty_path = SqliteClient::open("");
        assert!(matches!(empty_path, Err(SqliteError::Config(_))));
    }

    #[tokio::test]
    async fn in_memory_crud_round_trip() {
        let db = SqliteClient::open_in_memory().expect("open in memory");
        db.execute(
            "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL, done INTEGER NOT NULL)"
                .to_string(),
            vec![],
        )
        .await
        .expect("create table");

        // INSERT
        let inserted = db
            .execute(
                "INSERT INTO items (id, name, done) VALUES (?1, ?2, ?3)".to_string(),
                vec![
                    Value::Integer(1),
                    Value::Text("first".to_string()),
                    Value::Integer(0),
                ],
            )
            .await
            .expect("insert");
        assert_eq!(inserted, 1);

        // SELECT
        let rows = db
            .query_rows(
                "SELECT id, name, done FROM items WHERE id = ?1".to_string(),
                vec![Value::Integer(1)],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .await
            .expect("select");
        assert_eq!(rows, vec![(1, "first".to_string(), 0)]);

        // UPDATE
        let updated = db
            .execute(
                "UPDATE items SET name = ?1, done = ?2 WHERE id = ?3".to_string(),
                vec![
                    Value::Text("updated".to_string()),
                    Value::Integer(1),
                    Value::Integer(1),
                ],
            )
            .await
            .expect("update");
        assert_eq!(updated, 1);

        let found = db
            .query_opt(
                "SELECT name FROM items WHERE id = ?1".to_string(),
                vec![Value::Integer(1)],
                |r| r.get::<_, String>(0),
            )
            .await
            .expect("query_opt hit");
        assert_eq!(found, Some("updated".to_string()));

        // DELETE
        let deleted = db
            .execute(
                "DELETE FROM items WHERE id = ?1".to_string(),
                vec![Value::Integer(1)],
            )
            .await
            .expect("delete");
        assert_eq!(deleted, 1);

        let missing = db
            .query_opt(
                "SELECT name FROM items WHERE id = ?1".to_string(),
                vec![Value::Integer(1)],
                |r| r.get::<_, String>(0),
            )
            .await
            .expect("query_opt miss");
        assert_eq!(missing, None);
    }

    #[tokio::test]
    async fn malformed_sql_and_constraint_violation_return_query_error() {
        let db = SqliteClient::open_in_memory().expect("open in memory");
        let bad = db.execute("NOT VALID SQL".to_string(), vec![]).await;
        assert!(matches!(bad, Err(SqliteError::Query(_))));

        db.execute(
            "CREATE TABLE uniq (id INTEGER PRIMARY KEY, code TEXT NOT NULL UNIQUE)".to_string(),
            vec![],
        )
        .await
        .expect("create uniq");
        db.execute(
            "INSERT INTO uniq (id, code) VALUES (?1, ?2)".to_string(),
            vec![Value::Integer(1), Value::Text("dup".to_string())],
        )
        .await
        .expect("insert first");

        let dup = db
            .execute(
                "INSERT INTO uniq (id, code) VALUES (?1, ?2)".to_string(),
                vec![Value::Integer(2), Value::Text("dup".to_string())],
            )
            .await;
        assert!(matches!(dup, Err(SqliteError::Query(_))));
    }
}
