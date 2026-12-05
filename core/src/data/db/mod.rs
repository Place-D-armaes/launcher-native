use sqlx::{
    migrate::{MigrateDatabase, MigrateError},
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    Sqlite, SqlitePool,
};
use std::{path::Path, str::FromStr, sync::Arc};
use thiserror::Error;

pub(crate) mod retention;
#[cfg(test)]
mod tests;

pub const DEFAULT_DB_NAME: &'static str = "cache.db";

#[derive(Debug, Clone)]
pub struct Database {
    pub pool: SqlitePool,
    pub(crate) layout_lease: Option<Arc<super::ownership::LayoutLease>>,
}

#[derive(Debug, Error)]
pub enum DbError {
    #[error("Database error: {0}")]
    Db(#[source] sqlx::Error),

    #[error("Conflict: {0}")]
    Conflict(#[source] sqlx::Error),

    #[error("foreign key violation: {0}")]
    ForeignKey(#[source] sqlx::Error),

    #[error("filesystem validation: {0}")]
    File(#[from] crate::utils::files::FileError),

    #[error("Invalid input: {0}")]
    InvalidInput(String),

    #[error("database is already bound to a different launcher resource layout")]
    LayoutConflict,

    #[error("Not found: {0}")]
    NotFound(String),

    #[error("Data corrupted")]
    ResultCorrupted,

    #[error("Insufficient data: {0}")]
    InsufficientData(String),

    #[error("Migration error: {0}")]
    MigrateError(#[source] MigrateError),
}

pub type Result<T> = std::result::Result<T, DbError>;

impl Database {
    pub(crate) async fn retention_owner(
        &self,
    ) -> std::result::Result<Option<crate::utils::object_store::catalog::DatabaseOwner>, sqlx::Error>
    {
        let (_, _, path): (i64, String, String) = sqlx::query_as("PRAGMA database_list")
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .find(|(_, name, _)| name == "main")
            .ok_or_else(|| sqlx::Error::Protocol("missing main database".into()))?;
        if path.is_empty() {
            return Ok(None);
        }
        let identity =
            sqlx::query_scalar("SELECT identity FROM retention_identity WHERE singleton=1")
                .fetch_one(&self.pool)
                .await?;
        Ok(Some(crate::utils::object_store::catalog::DatabaseOwner {
            identity,
            path: std::fs::canonicalize(path)?,
        }))
    }

    pub async fn init(url: &str) -> Result<Self> {
        validate_sqlite_url(url)?;
        tracing::info!(%url, "opening database");

        if !Sqlite::database_exists(url).await.unwrap_or(false) {
            Sqlite::create_database(url).await?;
        }

        let pool = SqlitePool::connect(url).await?;
        if let Err(err) = run_migrations(&pool).await {
            pool.close().await;
            return Err(err);
        }

        Ok(Self {
            pool,
            layout_lease: None,
        })
    }

    pub async fn init_path(path: &Path) -> Result<Self> {
        tracing::info!(path = %path.display(), "opening database");
        ensure_parent_dir(path).await?;
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true);
        let pool = SqlitePool::connect_with(options).await?;
        if let Err(err) = run_migrations(&pool).await {
            pool.close().await;
            return Err(err);
        }

        Ok(Self {
            pool,
            layout_lease: None,
        })
    }

    pub(crate) async fn init_owned(
        url: &str,
        paths: &super::layout::LauncherPaths,
        lease: Arc<super::ownership::LayoutLease>,
    ) -> Result<Self> {
        validate_sqlite_url(url)?;
        let key =
            super::ownership::layout_key(paths).map_err(crate::utils::files::FileError::from)?;
        let options = SqliteConnectOptions::from_str(url)?;
        if !is_memory_url(url) && Sqlite::database_exists(url).await.unwrap_or(false) {
            check_existing_layout(options, &key).await?;
        }

        tracing::info!(%url, "opening database");
        if !Sqlite::database_exists(url).await.unwrap_or(false) {
            Sqlite::create_database(url).await?;
        }
        let pool = SqlitePool::connect(url).await?;
        Self::finish_owned(pool, &key, lease).await
    }

    pub(crate) async fn init_owned_path(
        path: &Path,
        paths: &super::layout::LauncherPaths,
        lease: Arc<super::ownership::LayoutLease>,
    ) -> Result<Self> {
        let key =
            super::ownership::layout_key(paths).map_err(crate::utils::files::FileError::from)?;
        let options = SqliteConnectOptions::new().filename(path);
        if path.exists() {
            check_existing_layout(options.clone(), &key).await?;
        }

        ensure_parent_dir(path).await?;
        tracing::info!(path = %path.display(), "opening database");
        let pool = SqlitePool::connect_with(options.create_if_missing(true)).await?;
        Self::finish_owned(pool, &key, lease).await
    }

    async fn finish_owned(
        pool: SqlitePool,
        key: &str,
        lease: Arc<super::ownership::LayoutLease>,
    ) -> Result<Self> {
        if let Err(err) = verify_layout_if_present(&pool, key).await {
            pool.close().await;
            return Err(err);
        }

        if let Err(err) = run_migrations(&pool).await {
            pool.close().await;
            return Err(err);
        }

        let bind_result: Result<()> = async {
            let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query(
                "INSERT INTO launcher_state(key,value) VALUES('database_layout_v1',?)
                         ON CONFLICT(key) DO NOTHING",
            )
            .bind(key)
            .execute(&mut *tx)
            .await?;
            let stored: String = sqlx::query_scalar(
                "SELECT value FROM launcher_state WHERE key='database_layout_v1'",
            )
            .fetch_one(&mut *tx)
            .await?;
            if stored != key {
                return Err(DbError::LayoutConflict);
            }
            tx.commit().await?;
            Ok(())
        }
        .await;

        if let Err(err) = bind_result {
            pool.close().await;
            return Err(err);
        }

        Ok(Self {
            pool,
            layout_lease: Some(lease),
        })
    }
}

fn validate_sqlite_url(url: &str) -> Result<()> {
    if !url.starts_with("sqlite:") || url == "sqlite:" || url == "sqlite://" {
        return Err(DbError::InvalidInput(format!(
            "database URL must start with sqlite:: {url:?}"
        )));
    }
    Ok(())
}

fn is_memory_url(url: &str) -> bool {
    let rest = url.strip_prefix("sqlite:").unwrap_or(url);
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    path == ":memory:"
        || path == "file::memory:"
        || query.split('&').any(|param| param == "mode=memory")
}

async fn ensure_parent_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            async_std::fs::create_dir_all(parent)
                .await
                .map_err(crate::utils::files::FileError::from)?;
        }
    }
    Ok(())
}

async fn check_existing_layout(options: SqliteConnectOptions, expected_key: &str) -> Result<()> {
    let ro_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options.read_only(true).create_if_missing(false))
        .await?;
    let check = verify_layout_if_present(&ro_pool, expected_key).await;
    ro_pool.close().await;
    check
}

async fn verify_layout_if_present(pool: &SqlitePool, expected_key: &str) -> Result<()> {
    let has_state_table: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'launcher_state'",
    )
    .fetch_optional(pool)
    .await?;
    if has_state_table.is_none() {
        return Ok(());
    }
    let stored: Option<String> =
        sqlx::query_scalar("SELECT value FROM launcher_state WHERE key = 'database_layout_v1'")
            .fetch_optional(pool)
            .await?;
    if let Some(stored) = stored {
        if stored != expected_key {
            return Err(DbError::LayoutConflict);
        }
    }
    Ok(())
}

async fn run_migrations(pool: &SqlitePool) -> Result<()> {
    sanitize_pre_0012_library_placements(pool).await?;
    sqlx::migrate!("./migrations").run(pool).await?;
    Ok(())
}

async fn sanitize_pre_0012_library_placements(pool: &SqlitePool) -> Result<()> {
    let existing_tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master
         WHERE type = 'table'
           AND name IN ('instances_libraries', 'libraries', 'instance_library_placements')",
    )
    .fetch_all(pool)
    .await?;

    let has_legacy = existing_tables
        .iter()
        .any(|name| name == "instances_libraries")
        && existing_tables.iter().any(|name| name == "libraries");
    let has_placements = existing_tables
        .iter()
        .any(|name| name == "instance_library_placements");

    if !has_legacy || has_placements {
        return Ok(());
    }

    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;

    sqlx::query(
        "DELETE FROM instances_libraries
         WHERE library_id NOT IN (
             SELECT id FROM libraries
             WHERE length(hash) = 40 AND native IN (0, 1)
         )",
    )
    .execute(&mut *tx)
    .await?;

    let has_instances: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'instances'",
    )
    .fetch_optional(&mut *tx)
    .await?;
    if has_instances.is_some() {
        sqlx::query(
            "DELETE FROM instances_libraries
             WHERE instance_id NOT IN (SELECT id FROM instances)",
        )
        .execute(&mut *tx)
        .await?;
    }

    let affected_instances: Vec<i64> = sqlx::query_scalar(
        "SELECT DISTINCT instance_id FROM (
             SELECT instance_id
             FROM instances_libraries
             WHERE position < 0
             UNION
             SELECT instance_id
             FROM instances_libraries
             GROUP BY instance_id, position
             HAVING COUNT(*) > 1
         )",
    )
    .fetch_all(&mut *tx)
    .await?;

    for instance_id in affected_instances {
        let library_ids: Vec<i64> = sqlx::query_scalar(
            "SELECT library_id
             FROM instances_libraries
             WHERE instance_id = ?
             ORDER BY position ASC, library_id ASC",
        )
        .bind(instance_id)
        .fetch_all(&mut *tx)
        .await?;

        for (position, library_id) in library_ids.into_iter().enumerate() {
            sqlx::query(
                "UPDATE instances_libraries
                 SET position = ?
                 WHERE instance_id = ? AND library_id = ?",
            )
            .bind(position as i64)
            .bind(instance_id)
            .bind(library_id)
            .execute(&mut *tx)
            .await?;
        }
    }

    tx.commit().await?;
    Ok(())
}

impl From<sqlx::Error> for DbError {
    fn from(err: sqlx::Error) -> Self {
        match &err {
            sqlx::Error::Database(db_err) => {
                if db_err.is_unique_violation() {
                    DbError::Conflict(err)
                } else if db_err.is_foreign_key_violation()
                    || (db_err.code().as_deref() == Some("1811")
                        && db_err.message().contains("FOREIGN KEY"))
                {
                    // `ON DELETE RESTRICT` is enforced by an internal trigger,
                    // which SQLite reports as SQLITE_CONSTRAINT_TRIGGER (1811)
                    // rather than SQLITE_CONSTRAINT_FOREIGNKEY. The message
                    // keeps a user `RAISE(ABORT, ...)` from being misread.
                    DbError::ForeignKey(err)
                } else {
                    DbError::Db(err)
                }
            }

            sqlx::Error::RowNotFound => DbError::NotFound("Row not found".to_string()),
            _ => DbError::Db(err),
        }
    }
}

impl From<MigrateError> for DbError {
    fn from(err: MigrateError) -> Self {
        DbError::MigrateError(err)
    }
}
