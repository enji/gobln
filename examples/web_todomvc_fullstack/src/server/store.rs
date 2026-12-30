//! Parameterized-query-only `TodoStore` backed by `gobln-rt-sqlite` (default) or `gobln-rt-postgres`.

use std::error::Error as StdError;
use std::fmt;
use std::path::PathBuf;

use gobln_rt_postgres::{PgClient, PgError};
use gobln_rt_sqlite::{SqliteClient, SqliteError, Value as SqliteValue};

/// Single persisted Todo item matching the existing `/_rpc/todos/*` wire layout `[id, title, completed]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoItem {
    pub id: i64,
    pub title: String,
    pub completed: bool,
}

/// Errors produced while configuring or querying [`TodoStore`].
#[derive(Debug)]
pub enum StoreError {
    Config(String),
    Postgres(PgError),
    Sqlite(SqliteError),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(msg) => write!(f, "store config error: {msg}"),
            Self::Postgres(err) => write!(f, "{err}"),
            Self::Sqlite(err) => write!(f, "{err}"),
        }
    }
}

impl StdError for StoreError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Config(_) => None,
            Self::Postgres(err) => Some(err),
            Self::Sqlite(err) => Some(err),
        }
    }
}

impl From<PgError> for StoreError {
    fn from(err: PgError) -> Self {
        Self::Postgres(err)
    }
}

impl From<SqliteError> for StoreError {
    fn from(err: SqliteError) -> Self {
        Self::Sqlite(err)
    }
}

/// Parsed database backend target derived from `DATABASE_URL`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatabaseTarget {
    SqliteMemory,
    SqliteFile(PathBuf),
    Postgres(String),
}

/// Parses an optional `DATABASE_URL` string into a [`DatabaseTarget`].
///
/// - Unset, empty, or `sqlite::memory:` -> [`DatabaseTarget::SqliteMemory`]
/// - `sqlite://<path>` -> [`DatabaseTarget::SqliteFile`]
/// - `postgres://...` or `postgresql://...` -> [`DatabaseTarget::Postgres`]
/// - Any other value -> [`StoreError::Config`]
pub fn parse_database_url(raw: Option<&str>) -> Result<DatabaseTarget, StoreError> {
    let Some(val) = raw else {
        return Ok(DatabaseTarget::SqliteMemory);
    };
    let trimmed = val.trim();
    if trimmed.is_empty() || trimmed == "sqlite::memory:" {
        return Ok(DatabaseTarget::SqliteMemory);
    }
    if let Some(rest) = trimmed.strip_prefix("sqlite://") {
        if rest.is_empty() {
            return Err(StoreError::Config(
                "DATABASE_URL `sqlite://` must specify a file path".to_string(),
            ));
        }
        return Ok(DatabaseTarget::SqliteFile(PathBuf::from(rest)));
    }
    if trimmed.starts_with("postgres://") || trimmed.starts_with("postgresql://") {
        return Ok(DatabaseTarget::Postgres(trimmed.to_string()));
    }
    Err(StoreError::Config(format!(
        "unsupported DATABASE_URL scheme: `{trimmed}` (expected postgres://, postgresql://, sqlite::memory:, or sqlite://<path>)"
    )))
}

/// Minimal Todo persistence layer backed by either SQLite or PostgreSQL.
pub enum TodoStore {
    Sqlite(SqliteClient),
    Postgres(PgClient),
}

impl TodoStore {
    /// Selects and opens the store backend from the `DATABASE_URL` environment variable.
    pub async fn from_env() -> Result<Self, StoreError> {
        let env_val = std::env::var("DATABASE_URL").ok();
        Self::from_url(env_val.as_deref()).await
    }

    /// Selects and opens the store backend from an optional `DATABASE_URL` string.
    pub async fn from_url(raw: Option<&str>) -> Result<Self, StoreError> {
        match parse_database_url(raw)? {
            DatabaseTarget::SqliteMemory => Ok(Self::Sqlite(SqliteClient::open_in_memory()?)),
            DatabaseTarget::SqliteFile(path) => Ok(Self::Sqlite(SqliteClient::open(path)?)),
            DatabaseTarget::Postgres(url) => Ok(Self::Postgres(PgClient::connect(&url).await?)),
        }
    }

    /// Creates the `todos` table if it does not already exist.
    pub async fn init_schema(&self) -> Result<(), StoreError> {
        match self {
            Self::Postgres(pg) => {
                pg.execute(
                    "CREATE TABLE IF NOT EXISTS todos (
                        id        BIGSERIAL PRIMARY KEY,
                        title     TEXT NOT NULL,
                        completed BOOLEAN NOT NULL DEFAULT FALSE
                    )",
                    &[],
                )
                .await?;
                Ok(())
            }
            Self::Sqlite(sq) => {
                sq.execute(
                    "CREATE TABLE IF NOT EXISTS todos (
                        id        INTEGER PRIMARY KEY AUTOINCREMENT,
                        title     TEXT NOT NULL,
                        completed INTEGER NOT NULL DEFAULT 0
                    )"
                    .to_string(),
                    vec![],
                )
                .await?;
                Ok(())
            }
        }
    }

    /// Returns all persisted todos ordered by ascending `id`.
    pub async fn list(&self) -> Result<Vec<TodoItem>, StoreError> {
        match self {
            Self::Postgres(pg) => {
                let rows = pg
                    .query(
                        "SELECT id, title, completed FROM todos ORDER BY id ASC",
                        &[],
                    )
                    .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| TodoItem {
                        id: r.get(0),
                        title: r.get(1),
                        completed: r.get(2),
                    })
                    .collect())
            }
            Self::Sqlite(sq) => Ok(sq
                .query_rows(
                    "SELECT id, title, completed FROM todos ORDER BY id ASC".to_string(),
                    vec![],
                    |r| {
                        Ok(TodoItem {
                            id: r.get(0)?,
                            title: r.get(1)?,
                            completed: r.get::<_, i64>(2)? != 0,
                        })
                    },
                )
                .await?),
        }
    }

    /// Inserts a new incomplete todo item and returns the persisted row.
    pub async fn add(&self, title: &str) -> Result<TodoItem, StoreError> {
        match self {
            Self::Postgres(pg) => {
                let row = pg
                    .query_one(
                        "INSERT INTO todos (title, completed) VALUES ($1, FALSE) RETURNING id, title, completed",
                        &[&title],
                    )
                    .await?;
                Ok(TodoItem {
                    id: row.get(0),
                    title: row.get(1),
                    completed: row.get(2),
                })
            }
            Self::Sqlite(sq) => {
                let item = sq
                    .query_opt(
                        "INSERT INTO todos (title, completed) VALUES (?1, 0) RETURNING id, title, completed"
                            .to_string(),
                        vec![SqliteValue::Text(title.to_string())],
                        |r| {
                            Ok(TodoItem {
                                id: r.get(0)?,
                                title: r.get(1)?,
                                completed: r.get::<_, i64>(2)? != 0,
                            })
                        },
                    )
                    .await?;
                item.ok_or_else(|| {
                    StoreError::Config("SQLite INSERT ... RETURNING produced no row".to_string())
                })
            }
        }
    }

    /// Toggles `completed` for `id`, returning the updated row or `None` if absent.
    pub async fn toggle(&self, id: i64) -> Result<Option<TodoItem>, StoreError> {
        match self {
            Self::Postgres(pg) => {
                let row = pg
                    .query_opt(
                        "UPDATE todos SET completed = NOT completed WHERE id = $1 RETURNING id, title, completed",
                        &[&id],
                    )
                    .await?;
                Ok(row.map(|r| TodoItem {
                    id: r.get(0),
                    title: r.get(1),
                    completed: r.get(2),
                }))
            }
            Self::Sqlite(sq) => Ok(sq
                .query_opt(
                    "UPDATE todos SET completed = CASE WHEN completed = 0 THEN 1 ELSE 0 END WHERE id = ?1 RETURNING id, title, completed"
                        .to_string(),
                    vec![SqliteValue::Integer(id)],
                    |r| {
                        Ok(TodoItem {
                            id: r.get(0)?,
                            title: r.get(1)?,
                            completed: r.get::<_, i64>(2)? != 0,
                        })
                    },
                )
                .await?),
        }
    }

    /// Deletes the todo item with `id`, returning `true` if a row was removed.
    pub async fn remove(&self, id: i64) -> Result<bool, StoreError> {
        match self {
            Self::Postgres(pg) => {
                let affected = pg
                    .execute("DELETE FROM todos WHERE id = $1", &[&id])
                    .await?;
                Ok(affected > 0)
            }
            Self::Sqlite(sq) => {
                let affected = sq
                    .execute(
                        "DELETE FROM todos WHERE id = ?1".to_string(),
                        vec![SqliteValue::Integer(id)],
                    )
                    .await?;
                Ok(affected > 0)
            }
        }
    }

    /// Deletes all completed todo items and returns the number of rows removed.
    pub async fn clear_completed(&self) -> Result<u64, StoreError> {
        match self {
            Self::Postgres(pg) => Ok(pg
                .execute("DELETE FROM todos WHERE completed = TRUE", &[])
                .await?),
            Self::Sqlite(sq) => Ok(sq
                .execute("DELETE FROM todos WHERE completed != 0".to_string(), vec![])
                .await? as u64),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_database_url_variants() {
        assert_eq!(parse_database_url(None).unwrap(), DatabaseTarget::SqliteMemory);
        assert_eq!(
            parse_database_url(Some("")).unwrap(),
            DatabaseTarget::SqliteMemory
        );
        assert_eq!(
            parse_database_url(Some("   ")).unwrap(),
            DatabaseTarget::SqliteMemory
        );
        assert_eq!(
            parse_database_url(Some("sqlite::memory:")).unwrap(),
            DatabaseTarget::SqliteMemory
        );
        assert_eq!(
            parse_database_url(Some("sqlite:///tmp/todomvc.db")).unwrap(),
            DatabaseTarget::SqliteFile(PathBuf::from("/tmp/todomvc.db"))
        );
        assert_eq!(
            parse_database_url(Some("postgres://user:pass@localhost/db")).unwrap(),
            DatabaseTarget::Postgres("postgres://user:pass@localhost/db".to_string())
        );
        assert_eq!(
            parse_database_url(Some("postgresql://localhost/db")).unwrap(),
            DatabaseTarget::Postgres("postgresql://localhost/db".to_string())
        );
        assert!(matches!(
            parse_database_url(Some("mysql://localhost/db")),
            Err(StoreError::Config(_))
        ));
        assert!(matches!(
            parse_database_url(Some("sqlite://")),
            Err(StoreError::Config(_))
        ));
    }

    #[tokio::test]
    async fn sqlite_store_schema_idempotent_and_crud_lifecycle() {
        let store = TodoStore::Sqlite(SqliteClient::open_in_memory().expect("open sqlite"));
        // init_schema must be idempotent.
        store.init_schema().await.expect("init_schema 1");
        store.init_schema().await.expect("init_schema 2");

        assert!(store.list().await.expect("empty list").is_empty());

        let t1 = store.add("buy milk").await.expect("add 1");
        let t2 = store.add("write docs").await.expect("add 2");
        assert!(t1.id < t2.id);
        assert_eq!(t1.title, "buy milk");
        assert!(!t1.completed);

        let listed = store.list().await.expect("list");
        assert_eq!(listed, vec![t1.clone(), t2.clone()]);

        // Toggle hit & miss.
        let toggled = store.toggle(t1.id).await.expect("toggle hit");
        assert_eq!(
            toggled,
            Some(TodoItem {
                id: t1.id,
                title: "buy milk".to_string(),
                completed: true,
            })
        );
        assert_eq!(store.toggle(9999).await.expect("toggle miss"), None);

        // Clear completed removes only t1.
        assert_eq!(store.clear_completed().await.expect("clear completed"), 1);
        assert_eq!(store.list().await.expect("after clear"), vec![t2.clone()]);

        // Remove hit & miss.
        assert!(store.remove(t2.id).await.expect("remove hit"));
        assert!(!store.remove(t2.id).await.expect("remove miss"));
        assert!(store.list().await.expect("final list").is_empty());
    }
}
