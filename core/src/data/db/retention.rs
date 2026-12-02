//! Infrastructure for resource-scoped snapshots of every catalogued owner.
//! Domain roots stay in content/runtime. A snapshot owns the maintenance guard.
use crate::utils::object_store::{catalog::RootCatalog, StoreMaintenance};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    Sqlite, SqlitePool, Transaction,
};
use std::{collections::HashMap, fs, sync::Arc};

pub(crate) struct LockedDatabases {
    pub(crate) transactions: Vec<Transaction<'static, Sqlite>>,
    pools: Vec<SqlitePool>,
    _maintenance: Arc<StoreMaintenance>,
}

impl LockedDatabases {
    pub(crate) async fn open(maintenance: Arc<StoreMaintenance>) -> Result<Self, sqlx::Error> {
        let mut owners = RootCatalog::owners(&maintenance)?;
        owners.sort_by(|a, b| {
            a.path
                .cmp(&b.path)
                .then_with(|| a.identity.cmp(&b.identity))
        });
        let mut result = Self {
            transactions: Vec::new(),
            pools: Vec::new(),
            _maintenance: maintenance,
        };
        let open_all: Result<(), sqlx::Error> = async {
            let mut paths = HashMap::new();
            for owner in owners {
                if let Some(previous) = paths.insert(owner.path.clone(), owner.identity.clone()) {
                    if previous != owner.identity {
                        return Err(sqlx::Error::Protocol(
                            "database replaced in retention catalogue".into(),
                        ));
                    }
                    continue;
                }
                if !fs::symlink_metadata(&owner.path)?.is_file()
                    || fs::canonicalize(&owner.path)? != owner.path
                {
                    return Err(sqlx::Error::Protocol(
                        "catalogued database is missing or replaced by a link".into(),
                    ));
                }
                let pool = SqlitePoolOptions::new()
                    .max_connections(1)
                    .connect_with(
                        SqliteConnectOptions::new()
                            .filename(&owner.path)
                            .create_if_missing(false)
                            .foreign_keys(true),
                    )
                    .await?;
                result.pools.push(pool);
                let pool_ref = result.pools.last().expect("pool just pushed");
                let mut transaction = pool_ref.begin_with("BEGIN IMMEDIATE").await?;
                let identity: String = match sqlx::query_scalar(
                    "SELECT identity FROM retention_identity WHERE singleton=1",
                )
                .fetch_one(&mut *transaction)
                .await
                {
                    Ok(identity) => identity,
                    Err(err) => {
                        let _ = transaction.rollback().await;
                        return Err(err);
                    }
                };
                if identity != owner.identity {
                    let _ = transaction.rollback().await;
                    return Err(sqlx::Error::Protocol(
                        "retention database identity changed".into(),
                    ));
                }
                result.transactions.push(transaction);
            }
            Ok(())
        }
        .await;

        match open_all {
            Ok(()) => Ok(result),
            Err(err) => {
                result.close().await;
                Err(err)
            }
        }
    }

    pub(crate) async fn close(self) {
        for transaction in self.transactions {
            let _ = transaction.rollback().await;
        }
        for pool in self.pools {
            pool.close().await;
        }
    }
}
