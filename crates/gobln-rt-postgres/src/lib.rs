//! Minimal parameterized-query-only PostgreSQL client wrapper built on `tokio-postgres`.
//!
//! No ORM, no compile-time database macros, and no SQL string-interpolation helpers.
//! Every query method accepts `(sql: &str, params: &[&(dyn ToSql + Sync)])`.

use std::error::Error as StdError;
use std::fmt;

use tokio::task::JoinHandle;
use tokio_postgres::NoTls;
pub use tokio_postgres::Row;
pub use tokio_postgres::types::{FromSql, ToSql};

/// Error returned by [`PgClient`] operations.
#[derive(Debug)]
pub enum PgError {
    /// Invalid or empty connection configuration / DSN.
    Config(String),
    /// Failure establishing a PostgreSQL connection.
    Connect(tokio_postgres::Error),
    /// Failure executing a parameterized query or statement.
    Query(tokio_postgres::Error),
}

impl fmt::Display for PgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(msg) => write!(f, "postgres config error: {msg}"),
            Self::Connect(err) => write!(f, "postgres connect error: {err}"),
            Self::Query(err) => write!(f, "postgres query error: {err}"),
        }
    }
}

impl StdError for PgError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Config(_) => None,
            Self::Connect(err) | Self::Query(err) => Some(err),
        }
    }
}

impl From<tokio_postgres::Error> for PgError {
    fn from(err: tokio_postgres::Error) -> Self {
        Self::Query(err)
    }
}

/// Minimal async PostgreSQL client exposing parameterized queries only.
pub struct PgClient {
    client: tokio_postgres::Client,
    _connection_task: JoinHandle<()>,
}

impl PgClient {
    /// Connects to PostgreSQL using `NoTls` and spawns the background connection driver task.
    pub async fn connect(dsn: &str) -> Result<Self, PgError> {
        let trimmed = dsn.trim();
        if trimmed.is_empty() {
            return Err(PgError::Config("DSN must not be empty".to_string()));
        }
        let (client, connection) = tokio_postgres::connect(trimmed, NoTls)
            .await
            .map_err(PgError::Connect)?;
        let connection_task = tokio::spawn(async move {
            if let Err(err) = connection.await {
                eprintln!("gobln-rt-postgres connection error: {err}");
            }
        });
        Ok(Self {
            client,
            _connection_task: connection_task,
        })
    }

    /// Executes a parameterized query and returns all matching rows.
    pub async fn query(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, PgError> {
        self.client.query(sql, params).await.map_err(PgError::Query)
    }

    /// Executes a parameterized query and requires exactly one row.
    pub async fn query_one(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Row, PgError> {
        self.client
            .query_one(sql, params)
            .await
            .map_err(PgError::Query)
    }

    /// Executes a parameterized query returning zero or one row.
    pub async fn query_opt(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Option<Row>, PgError> {
        self.client
            .query_opt(sql, params)
            .await
            .map_err(PgError::Query)
    }

    /// Executes a parameterized statement and returns the number of affected rows.
    pub async fn execute(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<u64, PgError> {
        self.client
            .execute(sql, params)
            .await
            .map_err(PgError::Query)
    }

    /// Starts a PostgreSQL transaction using parameterized queries only.
    pub async fn begin(&mut self) -> Result<PgTransaction<'_>, PgError> {
        let tx = self.client.transaction().await.map_err(PgError::Query)?;
        Ok(PgTransaction { inner: tx })
    }
}

/// Active PostgreSQL transaction exposing parameterized queries only.
///
/// Dropping a `PgTransaction` without calling [`PgTransaction::commit`] rolls it back
/// automatically via `tokio-postgres`.
pub struct PgTransaction<'a> {
    inner: tokio_postgres::Transaction<'a>,
}

impl<'a> PgTransaction<'a> {
    /// Executes a parameterized query within this transaction and returns all matching rows.
    pub async fn query(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, PgError> {
        self.inner.query(sql, params).await.map_err(PgError::Query)
    }

    /// Executes a parameterized query within this transaction and requires exactly one row.
    pub async fn query_one(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Row, PgError> {
        self.inner
            .query_one(sql, params)
            .await
            .map_err(PgError::Query)
    }

    /// Executes a parameterized query within this transaction returning zero or one row.
    pub async fn query_opt(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Option<Row>, PgError> {
        self.inner
            .query_opt(sql, params)
            .await
            .map_err(PgError::Query)
    }

    /// Executes a parameterized statement within this transaction and returns affected row count.
    pub async fn execute(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<u64, PgError> {
        self.inner
            .execute(sql, params)
            .await
            .map_err(PgError::Query)
    }

    /// Commits this transaction, consuming it.
    pub async fn commit(self) -> Result<(), PgError> {
        self.inner.commit().await.map_err(PgError::Query)
    }

    /// Rolls back this transaction, consuming it.
    pub async fn rollback(self) -> Result<(), PgError> {
        self.inner.rollback().await.map_err(PgError::Query)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_std_error<E: StdError>(_: &E) {}

    #[test]
    fn pg_error_display_and_std_error_impl() {
        let err = PgError::Config("DSN must not be empty".to_string());
        assert_std_error(&err);
        assert_eq!(err.to_string(), "postgres config error: DSN must not be empty");
        assert!(err.source().is_none());
    }

    #[tokio::test]
    async fn connect_rejects_empty_and_malformed_dsn() {
        let empty = PgClient::connect("").await;
        assert!(matches!(empty, Err(PgError::Config(_))));

        let malformed = PgClient::connect("not-a-valid-dsn://[bad").await;
        assert!(matches!(malformed, Err(PgError::Connect(_))));
    }

    #[test]
    fn parameterized_signatures_compile_with_mixed_params() {
        async fn _check_signatures(client: &PgClient) -> Result<(), PgError> {
            let params: &[&(dyn ToSql + Sync)] = &[&1i64, &"hello"];
            let _rows: Vec<Row> = client
                .query("SELECT $1::bigint, $2::text", params)
                .await?;
            let _one: Row = client
                .query_one("SELECT $1::bigint, $2::text", params)
                .await?;
            let _opt: Option<Row> = client
                .query_opt("SELECT $1::bigint, $2::text", params)
                .await?;
            let _count: u64 = client
                .execute("UPDATE items SET name = $2 WHERE id = $1", params)
                .await?;
            Ok(())
        }
        let _ = _check_signatures;
    }

    #[test]
    fn transaction_signatures_compile_with_mixed_params_and_consume_on_finish() {
        async fn _check_commit(client: &mut PgClient) -> Result<(), PgError> {
            let params: &[&(dyn ToSql + Sync)] = &[&1i64, &"hello"];
            let tx: PgTransaction<'_> = client.begin().await?;
            let _rows: Vec<Row> = tx.query("SELECT $1::bigint, $2::text", params).await?;
            let _one: Row = tx.query_one("SELECT $1::bigint, $2::text", params).await?;
            let _opt: Option<Row> = tx.query_opt("SELECT $1::bigint, $2::text", params).await?;
            let _count: u64 = tx
                .execute("UPDATE items SET name = $2 WHERE id = $1", params)
                .await?;
            tx.commit().await?;
            Ok(())
        }

        async fn _check_rollback(client: &mut PgClient) -> Result<(), PgError> {
            let tx: PgTransaction<'_> = client.begin().await?;
            let _count: u64 = tx.execute("DELETE FROM items WHERE id = $1", &[&1i64]).await?;
            tx.rollback().await?;
            Ok(())
        }

        let _ = _check_commit;
        let _ = _check_rollback;
    }
}
