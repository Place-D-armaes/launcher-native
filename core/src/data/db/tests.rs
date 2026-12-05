use super::*;

#[async_std::test]
async fn retention_upgrade_adds_stable_immutable_database_identity_without_touching_content() {
    let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
    for migration in sqlx::migrate!("./migrations")
        .iter()
        .filter(|m| m.version <= 14)
    {
        sqlx::raw_sql(&migration.sql).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO content_objects(sha256,size_bytes,store_state) VALUES(?,3,'ready')")
        .bind(format!("{:064x}", 1))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!(
        "../../../migrations/0015_retention_identity.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let identity: String = sqlx::query_scalar("SELECT identity FROM retention_identity")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(crate::utils::files::hash_valid(&identity, 32));
    assert!(
        sqlx::query("UPDATE retention_identity SET identity=lower(hex(randomblob(16)))")
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(sqlx::query("DELETE FROM retention_identity")
        .execute(&pool)
        .await
        .is_err());
    let unchanged: String = sqlx::query_scalar("SELECT identity FROM retention_identity")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(identity, unchanged);
    let state: String = sqlx::query_scalar("SELECT store_state FROM content_objects")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(state, "ready");
}

#[async_std::test]
async fn preparation_upgrade_preserves_pending_journals_and_restricts_new_states() {
    let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
    for migration in sqlx::migrate!("./migrations")
        .iter()
        .filter(|m| m.version <= 13)
    {
        sqlx::raw_sql(&migration.sql).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO instances(id,name,dir,version,loader,manifest_url,meta_provider) VALUES(1,'old','old','1.21','vanilla','https://example.invalid','prism')").execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO content_objects(id,sha256,size_bytes) VALUES(1,?,3)")
        .bind(format!("{:064x}", 1))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO content_operations(id,instance_id,state,recovery_json) VALUES('pending',1,'publishing','[]')").execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO content_object_leases(operation_id,object_id) VALUES('pending',1)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!(
        "../../../migrations/0014_content_preparation_leases.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let row: (String, Option<Vec<u8>>, i64) = sqlx::query_as("SELECT o.recovery_json,o.store_root,l.object_id FROM content_operations o JOIN content_object_leases l ON l.operation_id=o.id").fetch_one(&pool).await.unwrap();
    assert_eq!(row, ("[]".into(), None, 1));
    for statement in [
        "INSERT INTO content_operations(id,instance_id,state,recovery_json) VALUES('bad',1,'preparing','[]')",
        "INSERT INTO content_operations(id,instance_id,state,recovery_json) VALUES('bad',1,'completed','[]')",
        "UPDATE content_operations SET state='preparing' WHERE id='pending'",
    ] {
        assert!(sqlx::query(statement).execute(&pool).await.is_err(), "{statement}");
    }
    sqlx::query("INSERT INTO content_operations(id,instance_id,state,recovery_json,store_root) VALUES('new',1,'preparing','[]',X'01')").execute(&pool).await.unwrap();
    assert!(
        sqlx::query("UPDATE content_operations SET state='completed' WHERE id='new'")
            .execute(&pool)
            .await
            .is_err()
    );
    sqlx::query("UPDATE content_operations SET state='publishing' WHERE id='new'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE content_operations SET state='completed' WHERE id IN ('new','pending')")
        .execute(&pool)
        .await
        .unwrap();
    assert!(sqlx::query("DELETE FROM content_objects WHERE id=1")
        .execute(&pool)
        .await
        .is_err());
}

#[async_std::test]
async fn object_path_upgrade_keeps_identity_links_and_journal_leases() {
    let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
    for migration in sqlx::migrate!("./migrations")
        .iter()
        .filter(|m| m.version <= 12)
    {
        sqlx::raw_sql(&migration.sql).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO instances(id,name,dir,version,loader,manifest_url,meta_provider) VALUES(1,'old','old','1.21','vanilla','https://example.invalid','prism')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO content_objects(id,sha256,size_bytes,store_path,store_state) VALUES(1,?,3,'/old/root/object','ready')")
        .bind(format!("{:064x}", 1)).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO content_operations(id,instance_id,state,recovery_json) VALUES('pending',1,'publishing','[]')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO content_object_leases(operation_id,object_id) VALUES('pending',1)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!(
        "../../../migrations/0013_content_object_paths.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let row: (Option<String>, String, i64) = sqlx::query_as("SELECT o.store_path,o.store_state,l.object_id FROM content_objects o JOIN content_object_leases l ON l.object_id=o.id")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(row, (None, "ready".into(), 1));
    assert!(
        sqlx::query("UPDATE content_objects SET store_path='/new/absolute' WHERE id=1")
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(sqlx::query("DELETE FROM content_objects WHERE id=1")
        .execute(&pool)
        .await
        .is_err());
}

#[async_std::test]
async fn library_placement_upgrade_preserves_legacy_order_paths_and_roles() {
    let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
    for migration in sqlx::migrate!("./migrations")
        .iter()
        .filter(|m| m.version <= 11)
    {
        sqlx::raw_sql(&migration.sql).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO instances(id,name,dir,version,loader,manifest_url,meta_provider) VALUES(1,'old','old','1.21','vanilla','https://example.invalid','prism')")
        .execute(&pool).await.unwrap();
    for (id, native, position) in [(1, false, 1), (2, true, 0)] {
        sqlx::query("INSERT INTO libraries(id,name,hash,path,native,url) VALUES(?,'library',?,?,?,'https://example.invalid')")
            .bind(id).bind(format!("{id:040x}")).bind(format!("/legacy/{id}.jar")).bind(native).execute(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO instances_libraries(instance_id,library_id,position) VALUES(1,?,?)",
        )
        .bind(id)
        .bind(position)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::raw_sql(include_str!(
        "../../../migrations/0012_instance_library_placements.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let rows: Vec<(String, bool)> =
        sqlx::query_as("SELECT path,native FROM instance_library_placements ORDER BY position")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        rows,
        vec![
            ("/legacy/2.jar".into(), true),
            ("/legacy/1.jar".into(), false)
        ]
    );
    // The old tables are retained solely as a migration snapshot.
    let old: i64 = sqlx::query_scalar("SELECT count(*) FROM libraries")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(old, 2);
}

#[async_std::test]
async fn provider_ownership_upgrade_preserves_files_and_enforces_all_mutations() {
    let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
    let migrations = sqlx::migrate!("./migrations");
    for migration in migrations
        .iter()
        .filter(|migration| migration.version <= 10)
    {
        sqlx::raw_sql(&migration.sql).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO instances(id,name,dir,version,loader,manifest_url,meta_provider) VALUES(1,'old','old','1.21','vanilla','https://example.invalid','prism')")
        .execute(&pool).await.unwrap();
    for id in [1, 2] {
        sqlx::query("INSERT INTO content_objects(id,sha256,size_bytes) VALUES(?,?,3)")
            .bind(id)
            .bind(format!("{id:064x}"))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO content_provider_files(id,object_id,provider,project_id,release_id,file_key,match_evidence) VALUES(?,?,'modrinth','project','release','mod.jar','verified_hash')")
            .bind(id).bind(id).execute(&pool).await.unwrap();
    }
    // Both a valid and a historically mismatched association, plus a pending journal.
    for (path, provider) in [("mods/valid.jar", 1), ("mods/invalid.jar", 2)] {
        sqlx::query("INSERT INTO instance_content(instance_id,object_id,kind,relative_path,path_key,mod_enabled,placement,preferred_provider_file_id) VALUES(1,1,'mod',?,?,1,'copy',?)")
            .bind(path).bind(path.as_bytes()).bind(provider).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO content_operations(id,instance_id,state,recovery_json) VALUES('pending',1,'publishing','[]')")
        .execute(&pool).await.unwrap();
    sqlx::raw_sql(include_str!(
        "../../../migrations/0011_content_provider_ownership.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let rows: Vec<(String, i64, Option<i64>)> = sqlx::query_as(
        "SELECT relative_path,object_id,preferred_provider_file_id FROM instance_content ORDER BY id",
    ).fetch_all(&pool).await.unwrap();
    assert_eq!(
        rows,
        vec![
            ("mods/valid.jar".into(), 1, Some(1)),
            ("mods/invalid.jar".into(), 1, None)
        ]
    );
    let journal: String =
        sqlx::query_scalar("SELECT recovery_json FROM content_operations WHERE id='pending'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(journal, "[]");
    for statement in [
        "UPDATE instance_content SET preferred_provider_file_id=2 WHERE relative_path='mods/valid.jar'",
        "UPDATE instance_content SET object_id=2 WHERE relative_path='mods/valid.jar'",
        "UPDATE instance_content SET object_id=NULL WHERE relative_path='mods/valid.jar'",
        "UPDATE content_provider_files SET object_id=2 WHERE id=1",
        "INSERT INTO instance_content(instance_id,object_id,kind,relative_path,path_key,mod_enabled,placement,preferred_provider_file_id) VALUES(1,1,'mod','mods/new.jar',X'00',1,'copy',2)",
    ] {
        assert!(sqlx::query(statement).execute(&pool).await.is_err(), "{statement}");
    }
    // Existing FK actions must remain usable: deleting provenance clears the preference.
    sqlx::query("DELETE FROM content_provider_files WHERE id=1")
        .execute(&pool)
        .await
        .unwrap();
    let preferred: Option<i64> = sqlx::query_scalar("SELECT preferred_provider_file_id FROM instance_content WHERE relative_path='mods/valid.jar'")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(preferred, None);
    assert!(sqlx::query("DELETE FROM instances WHERE id=1")
        .execute(&pool)
        .await
        .is_err());
    sqlx::query("DELETE FROM content_operations")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM instances WHERE id=1")
        .execute(&pool)
        .await
        .unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM instance_content")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}
#[async_std::test]
async fn constraint_mapping_uses_database_metadata_and_keeps_sql_source() {
    use std::error::Error;
    let db = super::Database::init("sqlite::memory:").await.unwrap();
    sqlx::query("CREATE TABLE q07_parent (id INTEGER PRIMARY KEY, name TEXT UNIQUE NOT NULL)")
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("CREATE TABLE q07_child (parent INTEGER REFERENCES q07_parent(id))")
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO q07_parent VALUES (1, 'same')")
        .execute(&db.pool)
        .await
        .unwrap();
    let unique = super::DbError::from(
        sqlx::query("INSERT INTO q07_parent VALUES (2, 'same')")
            .execute(&db.pool)
            .await
            .unwrap_err(),
    );
    assert!(matches!(unique, super::DbError::Conflict(_)));
    assert!(unique
        .source()
        .unwrap()
        .downcast_ref::<sqlx::Error>()
        .is_some());
    let foreign = super::DbError::from(
        sqlx::query("INSERT INTO q07_child VALUES (999)")
            .execute(&db.pool)
            .await
            .unwrap_err(),
    );
    assert!(matches!(foreign, super::DbError::ForeignKey(_)));
    assert!(foreign
        .source()
        .unwrap()
        .downcast_ref::<sqlx::Error>()
        .is_some());
    sqlx::query("CREATE TRIGGER q07_misleading BEFORE INSERT ON q07_child BEGIN SELECT RAISE(ABORT, 'UNIQUE constraint failed'); END").execute(&db.pool).await.unwrap();
    let misleading = super::DbError::from(
        sqlx::query("INSERT INTO q07_child VALUES (1)")
            .execute(&db.pool)
            .await
            .unwrap_err(),
    );
    assert!(matches!(misleading, super::DbError::Db(_)));
}

#[async_std::test]
async fn delete_restrict_is_typed_as_a_foreign_key_refusal() {
    // SQLite enforces `ON DELETE RESTRICT` through an internal trigger and
    // reports SQLITE_CONSTRAINT_TRIGGER (1811), not FOREIGNKEY (787). The
    // conversion still answers the typed refusal, and a user `RAISE(ABORT)`
    // with an unrelated message remains an ordinary database error.
    let db = super::Database::init("sqlite::memory:").await.unwrap();
    sqlx::query("CREATE TABLE q07_owner (id INTEGER PRIMARY KEY)")
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TABLE q07_kept (
            owner INTEGER REFERENCES q07_owner(id) ON DELETE RESTRICT
        )",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO q07_owner VALUES (1)")
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO q07_kept VALUES (1)")
        .execute(&db.pool)
        .await
        .unwrap();

    let refused = sqlx::query("DELETE FROM q07_owner WHERE id = 1")
        .execute(&db.pool)
        .await
        .unwrap_err();
    assert!(matches!(
        super::DbError::from(refused),
        super::DbError::ForeignKey(_)
    ));

    sqlx::query(
        "CREATE TRIGGER q07_raise BEFORE DELETE ON q07_kept
         BEGIN SELECT RAISE(ABORT, 'policy refusal'); END",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let raised = sqlx::query("DELETE FROM q07_kept WHERE owner = 1")
        .execute(&db.pool)
        .await
        .unwrap_err();
    assert!(matches!(
        super::DbError::from(raised),
        super::DbError::Db(_)
    ));
}

#[async_std::test]
async fn accounts_upgrade_adds_profiles_and_challenges_over_applied_migrations() {
    let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
    for migration in sqlx::migrate!("./migrations")
        .iter()
        .filter(|migration| migration.version <= 16)
    {
        sqlx::raw_sql(&migration.sql).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO instances(id,name,dir,version,loader,manifest_url,meta_provider) VALUES(1,'old','old','1.21','vanilla','https://example.invalid','prism')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO content_objects(sha256,size_bytes,store_state) VALUES(?,3,'ready')")
        .bind(format!("{:064x}", 1))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../../../migrations/0017_accounts.sql"))
        .execute(&pool)
        .await
        .unwrap();

    // An upgrade may not disturb what an earlier migration already catalogued.
    let name: String = sqlx::query_scalar("SELECT name FROM instances WHERE id=1")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(name, "old");
    let state: String = sqlx::query_scalar("SELECT store_state FROM content_objects")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(state, "ready");

    // The recorded session is a state name and a flag, never a credential.
    sqlx::query("INSERT INTO accounts(id,external_ref,username,uuid,session_state,refresh_credential_present) VALUES(1,'provider-account-42','player',?,'expired',1)")
        .bind("0a1b2c3d-4e5f-4a6b-8c7d-6e5f4a3b2c1d")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO account_challenges(account_id,expires_at) VALUES(1,'2026-01-01 00:00:00')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let recorded: (String, i64) =
        sqlx::query_as("SELECT session_state, refresh_credential_present FROM accounts WHERE id=1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(recorded, ("expired".to_string(), 1));

    let anonymous_default: String = sqlx::query_scalar(
        "INSERT INTO accounts(external_ref,username,uuid) VALUES('fresh','player','0a1b2c3d-4e5f-4a6b-8c7d-6e5f4a3b2c1d') RETURNING session_state",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(anonymous_default, "anonymous");

    // A challenge belongs to its account and goes with it.
    sqlx::query("DELETE FROM accounts WHERE id=1")
        .execute(&pool)
        .await
        .unwrap();
    let challenges: i64 = sqlx::query_scalar("SELECT count(*) FROM account_challenges")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(challenges, 0);
    assert!(
        sqlx::query(
            "INSERT INTO account_challenges(account_id,expires_at) VALUES(9,'2026-01-01 00:00:00')"
        )
        .execute(&pool)
        .await
        .is_err(),
        "a challenge named an account that does not exist"
    );
}

#[async_std::test]
async fn account_columns_refuse_values_outside_their_domain() {
    let db = super::Database::init("sqlite::memory:").await.unwrap();
    let uuid = "0a1b2c3d-4e5f-4a6b-8c7d-6e5f4a3b2c1d";

    sqlx::query("INSERT INTO accounts(external_ref,username,uuid) VALUES('plain','player',?)")
        .bind(uuid)
        .execute(&db.pool)
        .await
        .unwrap();

    let refused = [
        // A uuid is a hyphenated 36-character lowercase hex string, or nothing.
        format!("INSERT INTO accounts(external_ref,username,uuid) VALUES('a','p','{}')", uuid.replace('-', "")),
        format!("INSERT INTO accounts(external_ref,username,uuid) VALUES('b','p','{}')", uuid.to_uppercase()),
        "INSERT INTO accounts(external_ref,username,uuid) VALUES('c','p','0a1b2c3d-4e5f-4a6b-8c7d-6e5f4a3b2c1!')".to_string(),
        "INSERT INTO accounts(external_ref,username,uuid) VALUES('d','p',NULL)".to_string(),
        // A flag is a flag.
        "INSERT INTO accounts(external_ref,username,uuid,banned) VALUES('e','p','0a1b2c3d-4e5f-4a6b-8c7d-6e5f4a3b2c1d',2)".to_string(),
        "INSERT INTO accounts(external_ref,username,uuid,banned) VALUES('f','p','0a1b2c3d-4e5f-4a6b-8c7d-6e5f4a3b2c1d',-1)".to_string(),
        "INSERT INTO accounts(external_ref,username,uuid,refresh_credential_present) VALUES('g','p','0a1b2c3d-4e5f-4a6b-8c7d-6e5f4a3b2c1d',2)".to_string(),
        "INSERT INTO accounts(external_ref,username,uuid,session_state) VALUES('h','p','0a1b2c3d-4e5f-4a6b-8c7d-6e5f4a3b2c1d','signed_in')".to_string(),
        "INSERT INTO accounts(external_ref,username,uuid,session_state) VALUES('i','p','0a1b2c3d-4e5f-4a6b-8c7d-6e5f4a3b2c1d',NULL)".to_string(),
        "UPDATE accounts SET session_state='unknown' WHERE external_ref='plain'".to_string(),
        "UPDATE accounts SET refresh_credential_present=1.5 WHERE external_ref='plain'".to_string(),
    ];
    for statement in &refused {
        assert!(
            sqlx::query(statement).execute(&db.pool).await.is_err(),
            "accepted a value outside its domain: {statement}"
        );
    }

    for state in [
        "anonymous",
        "awaiting_second_factor",
        "authenticated",
        "expired",
        "blocked",
    ] {
        sqlx::query("UPDATE accounts SET session_state = ? WHERE external_ref = 'plain'")
            .bind(state)
            .execute(&db.pool)
            .await
            .unwrap_or_else(|error| panic!("{state} is a session state: {error}"));
    }
    for flag in [0i64, 1] {
        sqlx::query("UPDATE accounts SET banned = ?, refresh_credential_present = ? WHERE external_ref = 'plain'")
            .bind(flag)
            .bind(flag)
            .execute(&db.pool)
            .await
            .unwrap_or_else(|error| panic!("{flag} is a flag: {error}"));
    }
}

/// Every column of the account tables, by name and declared type. Nothing in
/// this set can hold an access or refresh token: the only credential-adjacent
/// columns are an expiry timestamp and an integer flag.
#[async_std::test]
async fn account_tables_have_no_column_able_to_carry_a_credential() {
    let db = super::Database::init("sqlite::memory:").await.unwrap();

    let accounts = column_shapes(&db, "accounts").await;
    let names: Vec<&str> = accounts.iter().map(|(name, _, _)| name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "id",
            "external_ref",
            "username",
            "uuid",
            "role",
            "donate_tier",
            "avatar_url",
            "banned",
            "ban_reason",
            "session_state",
            "access_expires_at",
            "refresh_credential_present",
            "updated_at",
        ]
    );

    let text: Vec<&str> = accounts
        .iter()
        .filter(|(_, declared, _)| declared == "TEXT")
        .map(|(name, _, _)| name.as_str())
        .collect();
    assert_eq!(
        text,
        vec![
            "external_ref",
            "username",
            "uuid",
            "role",
            "donate_tier",
            "avatar_url",
            "ban_reason",
            "session_state",
        ]
    );

    for (name, declared, _) in &accounts {
        if name.contains("credential") || name.contains("token") || name.contains("secret") {
            assert_eq!(declared, "INTEGER", "{name} must be a flag, never a value");
        }
    }
    assert!(accounts
        .iter()
        .any(|(name, declared, _)| name == "access_expires_at" && declared == "DATETIME"));

    let challenges = column_shapes(&db, "account_challenges").await;
    let names: Vec<&str> = challenges
        .iter()
        .map(|(name, _, _)| name.as_str())
        .collect();
    assert_eq!(names, vec!["account_id", "requested_at", "expires_at"]);
}

async fn column_shapes(db: &super::Database, table: &str) -> Vec<(String, String, bool)> {
    let rows: Vec<(i64, String, String, i64, Option<String>, i64)> =
        sqlx::query_as(&format!("PRAGMA table_info({table})"))
            .fetch_all(&db.pool)
            .await
            .unwrap();

    rows.into_iter()
        .map(|(_, name, declared, notnull, _, _)| (name, declared, notnull != 0))
        .collect()
}

/// The build tables arrive as an upgrade over everything already applied, and an
/// upgrade may not disturb what an earlier migration catalogued.
#[async_std::test]
async fn build_upgrade_adds_installations_and_pass_evidence_over_applied_migrations() {
    let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
    for migration in sqlx::migrate!("./migrations")
        .iter()
        .filter(|migration| migration.version <= 17)
    {
        sqlx::raw_sql(&migration.sql).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO instances(id,name,dir,version,loader,manifest_url,meta_provider) VALUES(1,'old','old','1.21','vanilla','https://example.invalid','prism')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO content_objects(sha256,size_bytes,store_state) VALUES(?,3,'ready')")
        .bind(format!("{:064x}", 1))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!(
        "../../../migrations/0018_build_installations.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();

    let name: String = sqlx::query_scalar("SELECT name FROM instances WHERE id=1")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(name, "old");
    let state: String = sqlx::query_scalar("SELECT store_state FROM content_objects")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(state, "ready");

    // An attachment starts with nothing verified, and its cleanup rules are
    // recorded with it: a later pass has to honor what the manifest stated.
    let digest = format!("{:064x}", 7);
    sqlx::query("INSERT INTO build_installations(instance_id,build_key,manifest_revision,manifest_sha256) VALUES(1,'pack-1.21',?,?)")
        .bind(&digest).bind(&digest).execute(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO build_cleanup_rules(build_key,folder,strict) VALUES('pack-1.21','mods',1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO build_cleanup_rules(build_key,folder,strict) VALUES('pack-1.21','coremods',0)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO build_sync_files(build_key,relative_path,sha256,size_bytes) VALUES('pack-1.21','mods/a.jar',?,3)")
        .bind(&digest).execute(&pool).await.unwrap();

    let recorded: (String, i64, i64, Option<String>) = sqlx::query_as(
        "SELECT sync_state, verified_files, verified_bytes, synced_at FROM build_installations",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(recorded, ("missing".to_string(), 0, 0, None));
    let rules: Vec<(String, i64)> =
        sqlx::query_as("SELECT folder, strict FROM build_cleanup_rules ORDER BY folder")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        rules,
        vec![("coremods".to_string(), 0), ("mods".to_string(), 1)]
    );

    // The evidence of a pass goes with the build it was recorded for.
    sqlx::query("DELETE FROM build_installations WHERE instance_id=1")
        .execute(&pool)
        .await
        .unwrap();
    for table in ["build_sync_files", "build_cleanup_rules"] {
        let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0, "{table} outlived the build it described");
    }
}

#[async_std::test]
async fn build_columns_refuse_values_outside_their_domain() {
    let db = super::Database::init("sqlite::memory:").await.unwrap();
    sqlx::query("INSERT INTO instances(id,name,dir,version,loader,manifest_url,meta_provider) VALUES(1,'one','one','1.21','vanilla','https://example.invalid','prism')")
        .execute(&db.pool).await.unwrap();

    let digest = format!("{:064x}", 7);
    sqlx::query("INSERT INTO build_installations(instance_id,build_key,manifest_revision,manifest_sha256) VALUES(1,'pack',?,?)")
        .bind(&digest).bind(&digest).execute(&db.pool).await.unwrap();
    sqlx::query("INSERT INTO build_cleanup_rules(build_key,folder) VALUES('pack','mods')")
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO build_sync_files(build_key,relative_path,sha256,size_bytes) VALUES('pack','mods/a.jar',?,3)")
        .bind(&digest).execute(&db.pool).await.unwrap();

    let refused = [
        // A revision and a document digest are 64 hex digits of the shape core
        // produces, or nothing. (A SQLite GLOB range is case-insensitive, so
        // lowercase is core's rule, not one this column can state.)
        format!("INSERT INTO build_installations(instance_id,build_key,manifest_revision,manifest_sha256) VALUES(2,'a','{}','{}g')", digest, digest),
        format!("INSERT INTO build_installations(instance_id,build_key,manifest_revision,manifest_sha256) VALUES(3,'b','{}','{digest}')", digest.chars().take(63).collect::<String>()),
        format!("INSERT INTO build_installations(instance_id,build_key,manifest_revision,manifest_sha256) VALUES(4,'c','{}','{digest}')", "z".repeat(64)),
        "INSERT INTO build_installations(instance_id,build_key,manifest_revision,manifest_sha256) VALUES(5,'d',NULL,'d')".to_string(),
        // A sync state is one of four names.
        "INSERT INTO build_installations(instance_id,build_key,manifest_revision,manifest_sha256,sync_state) VALUES(6,'e','r','r','done')".to_string(),
        "INSERT INTO build_installations(instance_id,build_key,manifest_revision,manifest_sha256,sync_state) VALUES(7,'f','r','r',NULL)".to_string(),
        "UPDATE build_installations SET sync_state='synced' WHERE build_key='pack'".to_string(),
        // A counts column counts, and a flag is a flag.
        "UPDATE build_installations SET verified_files=-1 WHERE build_key='pack'".to_string(),
        "UPDATE build_installations SET verified_bytes=-3 WHERE build_key='pack'".to_string(),
        "UPDATE build_cleanup_rules SET strict=2 WHERE folder='mods'".to_string(),
        "UPDATE build_cleanup_rules SET strict=-1 WHERE folder='mods'".to_string(),
        // The recorded file set answers to the same digest shape. A SQLite GLOB
        // range is case-insensitive, so an uppercase digest is a hex digest as far
        // as the column is concerned (core's `validate` is what insists on
        // lowercase); a non-hex letter, a short value and a negative size are not.
        format!("INSERT INTO build_sync_files(build_key,relative_path,sha256,size_bytes) VALUES('pack','mods/b.jar','{}',1)", digest.replace("7", "Z")),
        "INSERT INTO build_sync_files(build_key,relative_path,sha256,size_bytes) VALUES('pack','mods/b.jar','short',1)".to_string(),
        "INSERT INTO build_sync_files(build_key,relative_path,sha256,size_bytes) VALUES('pack','mods/b.jar',?,-1)".to_string(),
    ];
    for statement in &refused {
        assert!(
            sqlx::query(statement).execute(&db.pool).await.is_err(),
            "accepted a value outside its domain: {statement}"
        );
    }

    for state in ["missing", "stale", "syncing", "verified"] {
        sqlx::query("UPDATE build_installations SET sync_state = ? WHERE build_key = 'pack'")
            .bind(state)
            .execute(&db.pool)
            .await
            .unwrap_or_else(|error| panic!("{state} is a sync state: {error}"));
    }
    for strict in [0i64, 1] {
        sqlx::query("UPDATE build_cleanup_rules SET strict = ? WHERE folder = 'mods'")
            .bind(strict)
            .execute(&db.pool)
            .await
            .unwrap_or_else(|error| panic!("{strict} is a flag: {error}"));
    }

    let sizes: i64 =
        sqlx::query_scalar("SELECT count(*) FROM build_sync_files WHERE size_bytes >= 0")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(sizes, 1);
}

#[async_std::test]
async fn a_build_installation_restricts_its_instance_and_shares_its_key() {
    let db = super::Database::init("sqlite::memory:").await.unwrap();
    for id in [1i64, 2] {
        sqlx::query("INSERT INTO instances(id,name,dir,version,loader,manifest_url,meta_provider) VALUES(?,?,?,'1.21','vanilla','https://example.invalid','prism')")
            .bind(id)
            .bind(format!("name-{id}"))
            .bind(format!("dir-{id}"))
            .execute(&db.pool).await.unwrap();
    }
    let digest = format!("{:064x}", 7);

    // A registered instance is the only thing an attachment can name.
    let orphan = super::DbError::from(
        sqlx::query("INSERT INTO build_installations(instance_id,build_key,manifest_revision,manifest_sha256) VALUES(99,'orphan',?,?)")
            .bind(&digest).bind(&digest)
            .execute(&db.pool).await
            .unwrap_err(),
    );
    assert!(matches!(orphan, super::DbError::ForeignKey(_)));

    // One authoritative copy per build key: a second instance cannot attach the
    // same build under its own row.
    sqlx::query("INSERT INTO build_installations(instance_id,build_key,manifest_revision,manifest_sha256) VALUES(1,'pack',?,?)")
        .bind(&digest).bind(&digest).execute(&db.pool).await.unwrap();
    let shared = super::DbError::from(
        sqlx::query("INSERT INTO build_installations(instance_id,build_key,manifest_revision,manifest_sha256) VALUES(2,'pack',?,?)")
            .bind(&digest).bind(&digest)
            .execute(&db.pool).await
            .unwrap_err(),
    );
    assert!(matches!(shared, super::DbError::Conflict(_)));

    // An attached instance is not deletable while the attachment stands. A
    // `RESTRICT` refusal is the engine enforcing the FK through an internal
    // trigger (SQLITE_CONSTRAINT_TRIGGER), which core maps back to the typed
    // foreign-key refusal so `unregister` and `deprovision` can tell them apart.
    let refused = sqlx::query("DELETE FROM instances WHERE id=1")
        .execute(&db.pool)
        .await
        .expect_err("an attachment restricts its instance");
    let message = refused
        .as_database_error()
        .map(|error| error.message().to_string())
        .unwrap_or_default();
    assert!(message.contains("FOREIGN KEY"), "{refused:?}");
    assert!(matches!(
        super::DbError::from(refused),
        super::DbError::ForeignKey(_)
    ));
    sqlx::query("DELETE FROM build_installations WHERE instance_id=1")
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM instances WHERE id=1")
        .execute(&db.pool)
        .await
        .unwrap();
}
