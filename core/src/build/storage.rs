//! What the database records about an attached build and a sync pass.
//!
//! A row states which build an instance is attached to, which revision of that
//! build the last pass reconciled, and which files that pass verified. It is
//! evidence about a pass, never a proof about the present: identity lives in the
//! digests, and a launch re-derives what it can trust from bytes, so the verified
//! set here only tells a host what the last completed pass saw.
//!
//! One installation row per instance and one authoritative copy per build key:
//! two instances of one build share the recorded file set, not a directory. The
//! digests in these tables are the shape `build::model` validated, which is what
//! the `0018_build_installations` CHECKs restate at the door.
//!
//! A `Conflict` or a `ForeignKey` is what the database refused; what core refused
//! before a write — a value outside the digest shape, an attachment with no
//! registered instance, a completed pass that never began — is a message core
//! states as `InvalidInput` or `NotFound`.

use std::sync::Arc;

use async_trait::async_trait;
use sha2::{Digest, Sha256};

use crate::{
    build::model::{
        BuildInstallation, BuildKey, BuildManifest, BuildRevision, SyncState, VerifiedFile,
    },
    data::db::{Database, DbError, Result as DbResult},
    instance::model::InstanceId,
    utils::files::hash_valid,
};

/// Recorded state of build installations.
#[async_trait]
pub(crate) trait BuildStore: Send + Sync {
    /// Attaches a manifest to an instance and records the digest of the document
    /// it arrived in, replacing any attachment that instance already had and the
    /// pass recorded for it.
    async fn attach(
        &self,
        instance: InstanceId,
        manifest: &BuildManifest,
        manifest_sha256: &str,
    ) -> DbResult<()>;
    /// The installation recorded for one instance.
    async fn installation(&self, instance: InstanceId) -> DbResult<Option<BuildInstallation>>;
    /// Every installation, by build key.
    async fn installations(&self) -> DbResult<Vec<BuildInstallation>>;
    /// States that a pass for one revision has started, and which manifest
    /// document it reconciles against.
    async fn begin_sync(
        &self,
        instance: InstanceId,
        revision: &BuildRevision,
        manifest_sha256: &str,
    ) -> DbResult<()>;
    /// Commits one completed pass: the verified set, its totals, and `verified`.
    async fn record_verified(&self, build: &BuildKey, files: &[VerifiedFile]) -> DbResult<()>;
    /// States that a directory no longer matches the revision it was recorded for.
    async fn mark_stale(&self, instance: InstanceId) -> DbResult<()>;
    /// Drops the attachment and every pass recorded for that build.
    async fn detach(&self, instance: InstanceId) -> DbResult<()>;
}

pub(crate) struct DbBuildStore {
    db: Arc<Database>,
}

#[derive(Debug)]
// Every column arrives in the shape SQLite reports it in — a build key and a
// revision as text, a count as an `i64`, an instant as a `NaiveDateTime`, and a
// primary key as an `Option` because that is how the query planner reports one.
// The mapping below is where a row becomes an engine form or a `ResultCorrupted`.
struct InstallationRow {
    instance_id: Option<i64>,
    build_key: String,
    manifest_revision: String,
    sync_state: String,
    verified_files: i64,
    verified_bytes: i64,
    synced_at: Option<chrono::NaiveDateTime>,
}

impl DbBuildStore {
    pub(crate) fn new(db: Arc<Database>) -> Self {
        Self { db }
    }
}

fn installation_from_row(row: InstallationRow) -> DbResult<BuildInstallation> {
    let Some(instance) = row.instance_id else {
        return Err(DbError::ResultCorrupted);
    };
    let instance = InstanceId::from(instance);
    let build = BuildKey::new(row.build_key.clone()).map_err(|_| DbError::ResultCorrupted)?;
    if !digest_valid(&row.manifest_revision) {
        return Err(DbError::ResultCorrupted);
    }
    // The words the column holds are the ones `SyncState::as_str` gives, which is
    // also what the CHECK in `0018_build_installations` allows.
    let state = [
        SyncState::Missing,
        SyncState::Stale,
        SyncState::Syncing,
        SyncState::Verified,
    ]
    .into_iter()
    .find(|candidate| candidate.as_str() == row.sync_state)
    .ok_or(DbError::ResultCorrupted)?;
    let files = u64::try_from(row.verified_files).map_err(|_| DbError::ResultCorrupted)?;
    let bytes = u64::try_from(row.verified_bytes).map_err(|_| DbError::ResultCorrupted)?;

    Ok(BuildInstallation {
        instance,
        build,
        revision: BuildRevision(row.manifest_revision),
        state,
        verified_files: files,
        verified_bytes: bytes,
        synced_at: row.synced_at.map(|at| at.and_utc()),
    })
}

#[async_trait]
impl BuildStore for DbBuildStore {
    async fn attach(
        &self,
        instance: InstanceId,
        manifest: &BuildManifest,
        manifest_sha256: &str,
    ) -> DbResult<()> {
        let manifest_sha256 = checked_digest(manifest_sha256, "manifest")?;
        let revision = manifest.revision().0;
        let build = manifest.build.as_str();
        let mut tx = self.db.pool.begin().await?;

        // An attachment carries no pass yet, and a prior attachment's evidence is
        // about content this manifest no longer states: drop it, and with it the
        // rows that cascade from it, before recording the new manifest. A build
        // key already attached elsewhere is a `Conflict`, never a second copy.
        sqlx::query!(
            "DELETE FROM build_installations WHERE instance_id = ?",
            instance
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            r#"
                INSERT INTO build_installations (
                    instance_id, build_key, manifest_revision, manifest_sha256, sync_state
                )
                VALUES (?, ?, ?, ?, 'missing')
            "#,
            instance,
            build,
            revision,
            manifest_sha256
        )
        .execute(&mut *tx)
        .await?;
        for rule in &manifest.cleanup {
            let folder = rule.folder.as_str();
            let strict = i64::from(rule.strict);
            sqlx::query!(
                r#"
                    INSERT INTO build_cleanup_rules (build_key, folder, strict)
                    VALUES (?, ?, ?)
                    ON CONFLICT(build_key, folder) DO UPDATE SET strict = excluded.strict
                "#,
                build,
                folder,
                strict
            )
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(())
    }

    async fn installation(&self, instance: InstanceId) -> DbResult<Option<BuildInstallation>> {
        let row = sqlx::query_as!(
            InstallationRow,
            r#"
                SELECT instance_id, build_key, manifest_revision, sync_state,
                    verified_files, verified_bytes, synced_at
                FROM build_installations
                WHERE instance_id = ?
            "#,
            instance
        )
        .fetch_optional(&self.db.pool)
        .await?;

        row.map(installation_from_row).transpose()
    }

    async fn installations(&self) -> DbResult<Vec<BuildInstallation>> {
        let rows = sqlx::query_as!(
            InstallationRow,
            r#"
                SELECT instance_id, build_key, manifest_revision, sync_state,
                    verified_files, verified_bytes, synced_at
                FROM build_installations
                ORDER BY build_key
            "#
        )
        .fetch_all(&self.db.pool)
        .await?;

        rows.into_iter().map(installation_from_row).collect()
    }

    async fn begin_sync(
        &self,
        instance: InstanceId,
        revision: &BuildRevision,
        manifest_sha256: &str,
    ) -> DbResult<()> {
        let manifest_sha256 = checked_digest(manifest_sha256, "manifest")?;
        let revision = checked_digest(revision.as_str(), "revision")?;
        let changed = sqlx::query!(
            r#"
                UPDATE build_installations
                SET manifest_revision = ?, manifest_sha256 = ?, sync_state = 'syncing',
                    synced_at = NULL, updated_at = datetime('now')
                WHERE instance_id = ?
            "#,
            revision,
            manifest_sha256,
            instance
        )
        .execute(&self.db.pool)
        .await?;
        require_installation(changed.rows_affected(), instance)?;

        Ok(())
    }

    async fn record_verified(&self, build: &BuildKey, files: &[VerifiedFile]) -> DbResult<()> {
        let build = build.as_str();
        let mut bytes = 0u64;
        for file in files {
            if !digest_valid(&file.sha256) {
                return Err(DbError::InvalidInput(format!(
                    "{} answers with a digest that is not 64 lowercase hex digits",
                    file.path
                )));
            }
            bytes = bytes.checked_add(file.size).ok_or_else(|| {
                DbError::InvalidInput("the verified sizes do not fit in a byte count".to_string())
            })?;
        }
        let verified_files = count(files.len(), "files")?;
        let verified_bytes = count(bytes, "bytes")?;

        // A completed pass settles only a build whose pass is running: `syncing` is
        // the state `begin_sync` recorded, and a set proved for a build standing in
        // any other state cannot rewrite that installation. The guard is in the
        // UPDATE itself, so what was refused is what the row actually said.
        let mut tx = self.db.pool.begin().await?;
        let recorded = sqlx::query!(
            r#"
                UPDATE build_installations
                SET verified_files = ?, verified_bytes = ?, synced_at = datetime('now'),
                    sync_state = 'verified', updated_at = datetime('now')
                WHERE build_key = ? AND sync_state = 'syncing'
            "#,
            verified_files,
            verified_bytes,
            build
        )
        .execute(&mut *tx)
        .await?;
        if recorded.rows_affected() != 1 {
            let state = sqlx::query_scalar!(
                "SELECT sync_state FROM build_installations WHERE build_key = ?",
                build
            )
            .fetch_optional(&mut *tx)
            .await
            .map_err(DbError::from)?;
            return Err(match state {
                Some(state) => DbError::InvalidInput(format!(
                    "build {build} stands in state {state}: a verified set settles only a pass that began"
                )),
                None => DbError::NotFound(format!("no installation recorded for build {build}")),
            });
        }

        // The recorded set is exactly the set this pass verified: a file this pass
        // did not see must not remain in it.
        sqlx::query!("DELETE FROM build_sync_files WHERE build_key = ?", build)
            .execute(&mut *tx)
            .await?;
        for file in files {
            let size = count(file.size, "bytes")?;
            let path = file.path.as_str();
            let sha256 = &file.sha256;
            sqlx::query!(
                r#"
                    INSERT INTO build_sync_files (build_key, relative_path, sha256, size_bytes)
                    VALUES (?, ?, ?, ?)
                "#,
                build,
                path,
                sha256,
                size
            )
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(())
    }

    async fn mark_stale(&self, instance: InstanceId) -> DbResult<()> {
        let changed = sqlx::query!(
            r#"
                UPDATE build_installations
                SET sync_state = 'stale', updated_at = datetime('now')
                WHERE instance_id = ?
            "#,
            instance
        )
        .execute(&self.db.pool)
        .await?;
        require_installation(changed.rows_affected(), instance)?;

        Ok(())
    }

    async fn detach(&self, instance: InstanceId) -> DbResult<()> {
        let deleted = sqlx::query!(
            "DELETE FROM build_installations WHERE instance_id = ?",
            instance
        )
        .execute(&self.db.pool)
        .await?;
        require_installation(deleted.rows_affected(), instance)?;

        Ok(())
    }
}

fn require_installation(rows: u64, instance: InstanceId) -> DbResult<()> {
    if rows == 1 {
        return Ok(());
    }
    Err(DbError::NotFound(format!(
        "no build installation recorded for instance {instance}"
    )))
}

fn digest_valid(value: &str) -> bool {
    hash_valid(value, 64) && value == value.to_ascii_lowercase()
}

fn checked_digest(value: &str, what: &str) -> DbResult<String> {
    if digest_valid(value) {
        return Ok(value.to_string());
    }
    Err(DbError::InvalidInput(format!(
        "{what} digest {value:?} is not 64 lowercase hex digits"
    )))
}

fn count(value: impl TryInto<i64>, what: &str) -> DbResult<i64> {
    value.try_into().map_err(|_| {
        DbError::InvalidInput(format!(
            "too many verified {what} to record in a SQLite integer"
        ))
    })
}

/// The digest of a manifest document as its provider sent it, which is what
/// `manifest_sha256` stores: proof of what was fetched, distinct from
/// `BuildManifest::revision`, which is content-independent by construction.
pub(crate) fn manifest_document_sha256(manifest: &BuildManifest) -> DbResult<String> {
    let document = serde_json::to_vec(manifest)
        .map_err(|error| DbError::InvalidInput(format!("manifest is not storable: {error}")))?;
    Ok(format!("{:x}", Sha256::digest(document)))
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};

    use crate::{
        build::model::{
            BuildFile, BuildPath, BuildTotals, CleanupRule, LoaderRequirement, ManifestSignature,
        },
        modloader::model::LoaderKind,
    };

    use super::*;

    fn digest(seed: u64) -> String {
        format!("{seed:064x}")
    }

    fn build_path(value: &str) -> BuildPath {
        BuildPath::new(value).expect("fixture path")
    }

    fn file(path: &str, sha256: &str, size: u64) -> BuildFile {
        BuildFile {
            path: build_path(path),
            sha256: sha256.to_string(),
            size,
            url: format!("https://example.invalid/{path}"),
        }
    }

    fn fixture_manifest(build: &str) -> BuildManifest {
        let files = vec![
            file("mods/a.jar", &digest(1), 4),
            file("options.txt", &digest(2), 3),
        ];
        BuildManifest {
            build: BuildKey::new(build).expect("fixture build key"),
            game_version: "1.21".to_string(),
            loader: LoaderRequirement {
                kind: LoaderKind::Vanilla,
                version: String::new(),
            },
            java: crate::build::model::JavaRequirement {
                majors: vec![21],
                allow_newer: false,
            },
            cleanup: vec![
                CleanupRule {
                    folder: build_path("mods"),
                    strict: true,
                },
                CleanupRule {
                    folder: build_path("coremods"),
                    strict: false,
                },
            ],
            totals: BuildTotals { files: 2, bytes: 7 },
            files,
            generated_at: DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
                .expect("fixture instant")
                .with_timezone(&Utc),
            signature: None,
        }
    }

    fn verified(path: &str, sha256: &str, size: u64) -> VerifiedFile {
        VerifiedFile {
            path: build_path(path),
            sha256: sha256.to_string(),
            size,
        }
    }

    fn pass() -> Vec<VerifiedFile> {
        vec![
            verified("mods/a.jar", &digest(1), 4),
            verified("options.txt", &digest(2), 3),
        ]
    }

    async fn database() -> Arc<Database> {
        Arc::new(
            Database::init("sqlite::memory:")
                .await
                .expect("test database"),
        )
    }

    async fn instance(db: &Database, id: i64) -> InstanceId {
        sqlx::query(
            "INSERT INTO instances(id,name,dir,version,loader,manifest_url,meta_provider)
             VALUES(?,?,'dir-' || ?,'1.21','vanilla','https://example.invalid','prism')",
        )
        .bind(id)
        .bind(format!("instance-{id}"))
        .bind(id)
        .execute(&db.pool)
        .await
        .expect("instance row");
        InstanceId::from(id)
    }

    async fn count(db: &Database, table: &str) -> i64 {
        sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&db.pool)
            .await
            .expect("count")
    }

    #[async_std::test]
    async fn a_digest_or_revision_outside_its_shape_refuses_storage() {
        let db = database().await;
        let store = DbBuildStore::new(Arc::clone(&db));
        let instance = instance(&db, 1).await;
        let manifest = fixture_manifest("pack-1.21");
        let revision = manifest.revision();

        // A digest column can hold a 64-character GLOB match of any case, so the
        // shape these values answer to is core's rule, stated before the write.
        for document in [
            "not a digest".to_string(),
            digest(7).chars().take(63).collect(),
            digest(7) + "g",
            digest(0xa).to_uppercase(),
            String::new(),
        ] {
            let error = store
                .attach(instance, &manifest, &document)
                .await
                .expect_err("a value outside the digest shape core names");
            assert!(
                matches!(error, DbError::InvalidInput { .. }),
                "core, not the column, refused: {error:?}"
            );
        }
        assert!(
            store
                .installation(instance)
                .await
                .expect("installation read")
                .is_none(),
            "a refused attachment records no row"
        );

        // A pass refuses the same shapes: a revision the manifest never stated, and
        // a document digest core cannot name.
        let document = manifest_document_sha256(&manifest).expect("document digest");
        store
            .attach(instance, &manifest, &document)
            .await
            .expect("attachment");
        let lookalike = BuildRevision(digest(7).chars().take(63).collect());
        let error = store
            .begin_sync(instance, &lookalike, &document)
            .await
            .expect_err("a revision outside the digest shape");
        assert!(matches!(error, DbError::InvalidInput { .. }), "{error:?}");
        let error = store
            .begin_sync(instance, &revision, &digest(0xa).to_uppercase())
            .await
            .expect_err("a document digest outside the digest shape");
        assert!(matches!(error, DbError::InvalidInput { .. }), "{error:?}");

        // Both refusals left the attachment exactly as it was recorded.
        let recorded = store
            .installation(instance)
            .await
            .expect("installation read")
            .expect("attached instance");
        assert_eq!(recorded.revision, revision);
        assert_eq!(recorded.state, SyncState::Missing);
    }

    #[async_std::test]
    async fn attachment_starts_missing_and_records_the_cleanup_rules_it_stated() {
        let db = database().await;
        let store = DbBuildStore::new(Arc::clone(&db));
        let instance = instance(&db, 1).await;
        let manifest = fixture_manifest("pack-1.21");
        let document = manifest_document_sha256(&manifest).expect("document digest");

        store
            .attach(instance, &manifest, &document)
            .await
            .expect("attachment");

        let recorded = store
            .installation(instance)
            .await
            .expect("installation read")
            .expect("attached instance");
        assert_eq!(recorded.instance, instance);
        assert_eq!(recorded.build, manifest.build);
        assert_eq!(recorded.revision, manifest.revision());
        assert_eq!(recorded.state, SyncState::Missing);
        assert_eq!((recorded.verified_files, recorded.verified_bytes), (0, 0));
        assert!(recorded.synced_at.is_none());

        let rules: Vec<(String, i64)> = sqlx::query_as(
            "SELECT folder, strict FROM build_cleanup_rules WHERE build_key = 'pack-1.21' ORDER BY folder",
        )
        .fetch_all(&db.pool)
        .await
        .expect("cleanup rules");
        assert_eq!(
            rules,
            vec![("coremods".to_string(), 0), ("mods".to_string(), 1)],
            "the manifest's rules are what a later pass has to honor"
        );

        let stored_document: String = sqlx::query_scalar(
            "SELECT manifest_sha256 FROM build_installations WHERE instance_id = 1",
        )
        .fetch_one(&db.pool)
        .await
        .expect("document digest");
        assert_eq!(stored_document, document);

        // A document digest records exactly what was fetched, down to a
        // signature the provider added; a revision does not.
        let mut regenerated = manifest.clone();
        regenerated.signature = Some(ManifestSignature {
            hex: digest(9).repeat(2),
        });
        assert_eq!(regenerated.revision(), manifest.revision());
        assert_ne!(
            manifest_document_sha256(&regenerated).expect("document digest"),
            document
        );
    }

    #[async_std::test]
    async fn one_build_key_belongs_to_one_instance_and_one_instance_to_one_build() {
        let db = database().await;
        let store = DbBuildStore::new(Arc::clone(&db));
        let first = instance(&db, 1).await;
        let second = instance(&db, 2).await;
        let manifest = fixture_manifest("pack-1.21");
        let document = manifest_document_sha256(&manifest).expect("document digest");

        store
            .attach(first, &manifest, &document)
            .await
            .expect("first attachment");
        let shared = store
            .attach(second, &manifest, &document)
            .await
            .expect_err("a second copy of one build key");
        assert!(matches!(shared, DbError::Conflict(_)), "{shared:?}");

        // Re-attaching the same instance replaces its attachment instead of
        // stacking a second one.
        let other = {
            let mut manifest = fixture_manifest("pack-1.20");
            manifest.files = vec![file("mods/b.jar", &digest(3), 9)];
            manifest.totals = BuildTotals { files: 1, bytes: 9 };
            manifest
        };
        store
            .attach(
                first,
                &other,
                &manifest_document_sha256(&other).expect("digest"),
            )
            .await
            .expect("re-attachment");
        let installations = store.installations().await.expect("installations");
        assert_eq!(installations.len(), 1);
        assert_eq!(installations[0].build, other.build);
        assert_eq!(installations[0].instance, first);
    }

    #[async_std::test]
    async fn a_replacement_attachment_discards_the_pass_recorded_for_what_it_replaced() {
        let db = database().await;
        let store = DbBuildStore::new(Arc::clone(&db));
        let instance = instance(&db, 1).await;
        let manifest = fixture_manifest("pack-1.21");
        let document = manifest_document_sha256(&manifest).expect("document digest");

        store
            .attach(instance, &manifest, &document)
            .await
            .expect("attachment");
        store
            .begin_sync(instance, &manifest.revision(), &document)
            .await
            .expect("pass begins");
        store
            .record_verified(&manifest.build, &pass())
            .await
            .expect("pass commits");

        let replacement = {
            let mut manifest = fixture_manifest("pack-nightly");
            manifest.files = vec![file("mods/c.jar", &digest(4), 1)];
            manifest.totals = BuildTotals { files: 1, bytes: 1 };
            manifest
        };
        store
            .attach(
                instance,
                &replacement,
                &manifest_document_sha256(&replacement).expect("digest"),
            )
            .await
            .expect("replacement attachment");

        let recorded = store
            .installation(instance)
            .await
            .expect("installation read")
            .expect("replacement attachment");
        assert_eq!(recorded.state, SyncState::Missing);
        assert_eq!((recorded.verified_files, recorded.verified_bytes), (0, 0));
        assert!(recorded.synced_at.is_none());
        assert_eq!(count(&db, "build_sync_files").await, 0);
    }

    #[async_std::test]
    async fn a_pass_progresses_from_syncing_to_verified_and_records_only_its_own_set() {
        let db = database().await;
        let store = DbBuildStore::new(Arc::clone(&db));
        let instance = instance(&db, 1).await;
        let manifest = fixture_manifest("pack-1.21");
        let document = manifest_document_sha256(&manifest).expect("document digest");
        let revision = manifest.revision();

        assert!(store
            .installation(instance)
            .await
            .expect("no attachment yet")
            .is_none());
        let error = store
            .begin_sync(instance, &revision, &document)
            .await
            .expect_err("an instance with no attachment");
        assert!(matches!(error, DbError::NotFound(_)), "{error:?}");

        store
            .attach(instance, &manifest, &document)
            .await
            .expect("attachment");
        store
            .begin_sync(instance, &revision, &document)
            .await
            .expect("pass begins");
        let syncing = store
            .installation(instance)
            .await
            .expect("installation read")
            .expect("attached instance");
        assert_eq!(syncing.state, SyncState::Syncing);
        assert!(syncing.synced_at.is_none());

        store
            .record_verified(&manifest.build, &pass())
            .await
            .expect("pass commits");
        let verified_pass = store
            .installation(instance)
            .await
            .expect("installation read")
            .expect("attached instance");
        assert_eq!(verified_pass.state, SyncState::Verified);
        assert_eq!(
            (verified_pass.verified_files, verified_pass.verified_bytes),
            (2, 7)
        );
        assert!(verified_pass.synced_at.is_some());

        let stored: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT relative_path, sha256, size_bytes FROM build_sync_files ORDER BY relative_path",
        )
        .fetch_all(&db.pool)
        .await
        .expect("verified set");
        assert_eq!(
            stored,
            vec![
                ("mods/a.jar".to_string(), digest(1), 4),
                ("options.txt".to_string(), digest(2), 3),
            ]
        );

        // The recorded set is the set of the pass that committed last.
        let partial = vec![verified("mods/a.jar", &digest(1), 4)];
        store
            .begin_sync(instance, &revision, &document)
            .await
            .expect("second pass begins");
        store
            .record_verified(&manifest.build, &partial)
            .await
            .expect("second pass commits");
        let stored: Vec<(String, i64)> =
            sqlx::query_as("SELECT relative_path, size_bytes FROM build_sync_files")
                .fetch_all(&db.pool)
                .await
                .expect("verified set");
        assert_eq!(stored, vec![("mods/a.jar".to_string(), 4)]);
        let recorded = store
            .installation(instance)
            .await
            .expect("installation read")
            .expect("attached instance");
        assert_eq!((recorded.verified_files, recorded.verified_bytes), (1, 4));
    }

    #[async_std::test]
    async fn a_verified_set_is_committed_only_for_a_pass_that_began() {
        let db = database().await;
        let store = DbBuildStore::new(Arc::clone(&db));
        let instance = instance(&db, 1).await;
        let manifest = fixture_manifest("pack-1.21");
        let document = manifest_document_sha256(&manifest).expect("document digest");

        store
            .attach(instance, &manifest, &document)
            .await
            .expect("attachment");
        let error = store
            .record_verified(&manifest.build, &pass())
            .await
            .expect_err("no pass has begun");
        assert!(matches!(error, DbError::InvalidInput { .. }), "{error:?}");
        assert_eq!(count(&db, "build_sync_files").await, 0);
        let recorded = store
            .installation(instance)
            .await
            .expect("installation read")
            .expect("attached instance");
        assert_eq!(recorded.state, SyncState::Missing);

        let ghost = BuildKey::new("ghost-pack").expect("fixture build key");
        let error = store
            .record_verified(&ghost, &pass())
            .await
            .expect_err("a build with no installation");
        assert!(matches!(error, DbError::NotFound(_)), "{error:?}");

        // A digest outside the shape core names is refused before the pass state is
        // consulted, whatever that state is.
        for seed in [0u64, 1] {
            let mut malformed = pass();
            malformed[0].sha256 = if seed == 0 {
                digest(0xa).to_uppercase()
            } else {
                "not a digest".to_string()
            };
            let error = store
                .record_verified(&manifest.build, &malformed)
                .await
                .expect_err("a value outside the digest shape core names");
            assert!(
                matches!(error, DbError::InvalidInput { .. }),
                "core, not the column, refused: {error:?}"
            );
        }
    }

    #[async_std::test]
    async fn staleness_and_detachment_answer_for_an_attachment_that_is_not_there() {
        let db = database().await;
        let store = DbBuildStore::new(Arc::clone(&db));
        let instance = instance(&db, 1).await;
        let manifest = fixture_manifest("pack-1.21");
        let document = manifest_document_sha256(&manifest).expect("document digest");

        let error = store.mark_stale(instance).await.expect_err("no attachment");
        assert!(matches!(error, DbError::NotFound(_)), "{error:?}");
        let error = store.detach(instance).await.expect_err("no attachment");
        assert!(matches!(error, DbError::NotFound(_)), "{error:?}");

        store
            .attach(instance, &manifest, &document)
            .await
            .expect("attachment");
        store.mark_stale(instance).await.expect("stale");
        let recorded = store
            .installation(instance)
            .await
            .expect("installation read")
            .expect("attached instance");
        assert_eq!(recorded.state, SyncState::Stale);

        store
            .begin_sync(instance, &manifest.revision(), &document)
            .await
            .expect("pass begins");
        store
            .record_verified(&manifest.build, &pass())
            .await
            .expect("pass commits");
        store.detach(instance).await.expect("detach");

        assert!(store
            .installation(instance)
            .await
            .expect("installation read")
            .is_none());
        assert!(store
            .installations()
            .await
            .expect("installations")
            .is_empty());
        for table in ["build_sync_files", "build_cleanup_rules"] {
            assert_eq!(count(&db, table).await, 0, "{table} outlived its build");
        }

        // The instance is deletable once nothing restricts it.
        sqlx::query("DELETE FROM instances WHERE id = 1")
            .execute(&db.pool)
            .await
            .expect("instance row");
    }

    #[async_std::test]
    async fn an_attachment_cannot_name_an_instance_that_is_not_registered() {
        let db = database().await;
        let store = DbBuildStore::new(Arc::clone(&db));
        let manifest = fixture_manifest("pack-1.21");
        let document = manifest_document_sha256(&manifest).expect("document digest");

        let error = store
            .attach(InstanceId::from(99), &manifest, &document)
            .await
            .expect_err("an unregistered instance");
        assert!(matches!(error, DbError::ForeignKey(_)), "{error:?}");
        assert!(store
            .installations()
            .await
            .expect("installations")
            .is_empty());
    }
}
