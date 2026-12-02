//! User policy for published storage collection. Recovery and scratch cleanup
//! continue in either mode; manual collection uses the same ownership gates.
use std::{sync::Arc, time::Duration};

use serde::{Deserialize, Serialize};

use crate::{data::db::Database, DbError, GlobalState};

const MODE_KEY: &str = "storage_cleanup_mode_v1";
pub(crate) const MINIMUM_AGE: Duration = Duration::from_secs(7 * 86400);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupMode {
    #[default]
    Automatic,
    Manual,
}

#[derive(Debug, thiserror::Error)]
pub enum MaintenanceError {
    #[error(transparent)]
    Database(#[from] DbError),
    #[error(transparent)]
    Task(#[from] crate::operations::TaskError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupDomain {
    Content,
    RuntimeGenerations,
    RuntimeObjects,
    Assets,
    Java,
}

#[derive(Debug, thiserror::Error)]
pub enum CleanupFailure {
    #[error(transparent)]
    Content(#[from] crate::instance::content::error::ContentError),
    #[error(transparent)]
    Runtime(#[from] crate::instance::error::InitError),
    #[error(transparent)]
    Assets(#[from] DbError),
    #[error(transparent)]
    Java(#[from] crate::java::managed::ManagedJavaError),
}

/// Counts removed entries, never estimated disk space. A deferred domain keeps
/// its typed reason and does not prevent independent domains being inspected.
#[derive(Debug)]
pub struct CleanupResult {
    pub domain: CleanupDomain,
    pub removed: usize,
    pub error: Option<CleanupFailure>,
}

fn outcome<E: Into<CleanupFailure>>(
    domain: CleanupDomain,
    result: Result<usize, E>,
) -> CleanupResult {
    match result {
        Ok(removed) => CleanupResult {
            domain,
            removed,
            error: None,
        },
        Err(error) => CleanupResult {
            domain,
            removed: 0,
            error: Some(error.into()),
        },
    }
}

pub(crate) async fn automatic(db: &Database) -> Result<bool, DbError> {
    Ok(read_mode(db).await? == CleanupMode::Automatic)
}

async fn read_mode(db: &Database) -> Result<CleanupMode, DbError> {
    let value: Option<String> = sqlx::query_scalar("SELECT value FROM launcher_state WHERE key=?")
        .bind(MODE_KEY)
        .fetch_optional(&db.pool)
        .await?;
    match value.as_deref() {
        None | Some("automatic") => Ok(CleanupMode::Automatic),
        Some("manual") => Ok(CleanupMode::Manual),
        Some(_) => Err(DbError::InvalidInput(
            "unsupported storage cleanup mode".into(),
        )),
    }
}

impl GlobalState {
    pub async fn cleanup_mode(&self) -> Result<CleanupMode, MaintenanceError> {
        Ok(read_mode(&self.db).await?)
    }

    /// Persists policy before returning. An admitted write survives caller drop
    /// and is included in cooperative shutdown.
    pub async fn set_cleanup_mode(&self, mode: CleanupMode) -> Result<(), MaintenanceError> {
        let db = self.db.clone();
        self.operations.tasks.spawn("set storage cleanup mode", None, async move {
            let value = match mode {
                CleanupMode::Automatic => "automatic",
                CleanupMode::Manual => "manual",
            };
            sqlx::query("INSERT INTO launcher_state(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value")
                .bind(MODE_KEY).bind(value).execute(&db.pool).await.map_err(DbError::from)?;
            Ok::<_, MaintenanceError>(())
        })?.await?
    }

    /// Runs conservative collection on demand in either mode. It never lowers
    /// the age threshold or bypasses roots, leases, process pins or ownership.
    pub async fn cleanup_storage(&self) -> Result<Vec<CleanupResult>, MaintenanceError> {
        let paths = self.paths.clone();
        let db = self.db.clone();
        let cleanup_lock = self.cleanup_lock.clone();
        let store = Arc::new(
            db.layout_lease
                .as_ref()
                .ok_or_else(|| {
                    DbError::InvalidInput("storage cleanup requires layout ownership".into())
                })?
                .content_store(),
        );
        self.operations
            .tasks
            .spawn("collect storage", None, async move {
                let _guard = cleanup_lock.lock().await;
                let _db = db; // Keep the layout lease through all workers and SQL.
                use crate::instance::{content, download::assets, init};
                let mut results = vec![outcome(
                    CleanupDomain::Content,
                    content::retention::collect(store, MINIMUM_AGE).await,
                )];
                results.push(outcome(
                    CleanupDomain::RuntimeGenerations,
                    init::generation_gc::collect(paths.clone(), MINIMUM_AGE).await,
                ));
                results.push(outcome(
                    CleanupDomain::RuntimeObjects,
                    init::blob_gc::collect(paths.clone(), MINIMUM_AGE).await,
                ));
                results.push(outcome(
                    CleanupDomain::Assets,
                    assets::retention::collect(paths.assets().clone(), MINIMUM_AGE).await,
                ));
                results.push(outcome(
                    CleanupDomain::Java,
                    crate::java::managed::gc::collect(paths.java_runtimes().clone(), MINIMUM_AGE)
                        .await
                        .map(|(homes, archives)| homes + archives),
                ));
                results
            })?
            .await
            .map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{utils::cancellation::Cancellation, Config};

    fn config(root: &std::path::Path) -> Config {
        Config {
            root_override: Some(root.to_owned()),
            discover_java_on_startup: false,
            ..Config::init()
        }
    }

    #[async_std::test]
    async fn manual_policy_survives_restart_and_preserves_collectable_content_until_requested() {
        let root = tempfile::tempdir().unwrap();
        let core = GlobalState::new(config(root.path())).await.unwrap();
        assert_eq!(core.cleanup_mode().await.unwrap(), CleanupMode::Automatic);
        core.set_cleanup_mode(CleanupMode::Manual).await.unwrap();
        let store = core.db.layout_lease.as_ref().unwrap().content_store();
        let source = root.path().join("source");
        std::fs::write(&source, b"unreferenced object").unwrap();
        let object = store
            .import_file(&source, None, &Cancellation::new())
            .unwrap();
        sqlx::query("INSERT INTO content_objects(sha256,size_bytes,sha1,sha512,store_state) VALUES(?,?,?,?,'ready')")
            .bind(&object.digests.sha256).bind(object.digests.size_bytes as i64)
            .bind(&object.digests.sha1).bind(&object.digests.sha512)
            .execute(&core.db.pool).await.unwrap();
        std::fs::File::options()
            .write(true)
            .open(&object.path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(9 * 86400))
            .unwrap();
        core.shutdown().await;
        drop(store);
        drop(core);

        let core = GlobalState::new(config(root.path())).await.unwrap();
        assert_eq!(core.cleanup_mode().await.unwrap(), CleanupMode::Manual);
        assert!(
            object.path.is_file(),
            "startup must respect the persisted policy"
        );
        let report = core.cleanup_storage().await.unwrap();
        assert_eq!(report.len(), 5);
        let content = report
            .iter()
            .find(|item| item.domain == CleanupDomain::Content)
            .unwrap();
        assert!(content.error.is_none(), "{:?}", content.error);
        assert_eq!(content.removed, 1);
        assert!(!object.path.exists());
        assert_eq!(core.cleanup_mode().await.unwrap(), CleanupMode::Manual);
        core.set_cleanup_mode(CleanupMode::Automatic).await.unwrap();
        core.shutdown().await;
        assert!(matches!(
            core.set_cleanup_mode(CleanupMode::Manual).await,
            Err(MaintenanceError::Task(
                crate::operations::TaskError::ShuttingDown
            ))
        ));
        assert!(matches!(
            core.cleanup_storage().await,
            Err(MaintenanceError::Task(
                crate::operations::TaskError::ShuttingDown
            ))
        ));
        drop(core);
        let core = GlobalState::new(config(root.path())).await.unwrap();
        assert_eq!(core.cleanup_mode().await.unwrap(), CleanupMode::Automatic);
        core.shutdown().await;
    }

    #[async_std::test]
    async fn unknown_cleanup_policy_never_enables_automatic_collection() {
        let db = Database::init("sqlite::memory:").await.unwrap();
        sqlx::query("INSERT INTO launcher_state(key,value) VALUES(?, 'future-policy')")
            .bind(MODE_KEY)
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(matches!(
            automatic(&db).await,
            Err(DbError::InvalidInput(_))
        ));
    }
}
