//! SQL for provider profiles and the session state a process recorded for them.
//!
//! A row says two things: what a provider's profile looks like, and which state
//! the last session in this launcher was in. It is never a claim of an
//! authenticated session — live state belongs to [`AccountRegistry`], and a
//! token never reaches SQLite: `access_expires_at` is expiry metadata and
//! `refresh_credential_present` is a flag whose credential lives in the vault.
//!
//! `last_profile` is deliberately the most recent profile that still has a
//! session recorded: a profile whose session was signed out is not a session to
//! restore.
use std::sync::Arc;

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::{
    account::model::{AccountId, AccountProfile, BanStatus, SessionKind},
    data::db::{Database, DbError, Result as DbResult},
};

pub(crate) struct DbAccountStore {
    db: Arc<Database>,
}

#[derive(Debug)]
// `id` arrives nullable: SQLite's query planner reports a primary key through
// `ORDER BY ... LIMIT 1` that way. A row without one is not a profile.
struct AccountRow {
    id: Option<i64>,
    external_ref: String,
    username: String,
    uuid: String,
    role: String,
    donate_tier: Option<String>,
    avatar_url: Option<String>,
    banned: i64,
    ban_reason: Option<String>,
}

fn state_name(state: SessionKind) -> &'static str {
    match state {
        SessionKind::Anonymous => "anonymous",
        SessionKind::AwaitingSecondFactor => "awaiting_second_factor",
        SessionKind::Authenticated => "authenticated",
        SessionKind::Expired => "expired",
        SessionKind::Blocked => "blocked",
    }
}

impl DbAccountStore {
    pub(crate) fn new(db: Arc<Database>) -> Self {
        Self { db }
    }

    /// Writes the profile and the session core currently holds for it, and
    /// answers with the account ID this database uses for that profile. The ID
    /// a host put in `AccountProfile` is never the one core keys a session, a
    /// vault entry, or a challenge by.
    ///
    /// `refresh_credential_present` records that the vault holds a refresh
    /// credential for this account, so a session that carries no new credential
    /// keeps the flag the vault already earned; only `clear_session` drops it.
    pub(crate) async fn upsert_profile(
        &self,
        profile: &AccountProfile,
        state: SessionKind,
        access_expires_at: Option<DateTime<Utc>>,
        refresh_present: bool,
    ) -> DbResult<AccountId> {
        let (banned, ban_reason) = match &profile.ban {
            BanStatus::NotBanned => (0i64, None),
            BanStatus::Banned { reason } => (1i64, reason.clone()),
        };
        let uuid = profile.uuid.hyphenated().to_string();
        let state_name = state_name(state);
        let stored_flag = i64::from(refresh_present);

        let mut tx = self.db.pool.begin().await?;
        let account = sqlx::query!(
            r#"
                INSERT INTO accounts (
                    external_ref, username, uuid, role, donate_tier, avatar_url,
                    banned, ban_reason, session_state, access_expires_at,
                    refresh_credential_present
                )
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(external_ref) DO UPDATE SET
                    username = excluded.username,
                    uuid = excluded.uuid,
                    role = excluded.role,
                    donate_tier = excluded.donate_tier,
                    avatar_url = excluded.avatar_url,
                    banned = excluded.banned,
                    ban_reason = excluded.ban_reason,
                    session_state = excluded.session_state,
                    access_expires_at = excluded.access_expires_at,
                    refresh_credential_present = CASE
                        WHEN excluded.refresh_credential_present = 1 THEN 1
                        ELSE accounts.refresh_credential_present
                    END,
                    updated_at = datetime('now')
                RETURNING id
            "#,
            profile.external_ref,
            profile.username,
            uuid,
            profile.role,
            profile.donate_tier,
            profile.avatar_url,
            banned,
            ban_reason,
            state_name,
            access_expires_at,
            stored_flag
        )
        .fetch_one(&mut *tx)
        .await?
        .id;

        // `account_challenges` is exactly the set of outstanding challenges: a
        // new challenge replaces the one it follows, and any other session state
        // resolves whatever challenge this account had.
        if state == SessionKind::AwaitingSecondFactor {
            let deadline = access_expires_at.unwrap_or_else(Utc::now);
            sqlx::query!(
                r#"
                    INSERT INTO account_challenges (account_id, expires_at)
                    VALUES (?, ?)
                    ON CONFLICT(account_id) DO UPDATE SET
                        requested_at = datetime('now'),
                        expires_at = excluded.expires_at
                "#,
                account,
                deadline
            )
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query!(
                "DELETE FROM account_challenges WHERE account_id = ?",
                account
            )
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;

        Ok(AccountId::from(account))
    }

    pub(crate) async fn last_profile(&self) -> DbResult<Option<AccountProfile>> {
        let row = sqlx::query_as!(
            AccountRow,
            r#"
                SELECT id, external_ref, username, uuid, role, donate_tier, avatar_url,
                    banned, ban_reason
                FROM accounts
                WHERE session_state <> 'anonymous'
                ORDER BY updated_at DESC, id DESC
                LIMIT 1
            "#
        )
        .fetch_optional(&self.db.pool)
        .await?;

        row.map(profile_from_row).transpose()
    }

    pub(crate) async fn profile_by_external_ref(
        &self,
        external_ref: &str,
    ) -> DbResult<Option<AccountProfile>> {
        let row = sqlx::query_as!(
            AccountRow,
            r#"
                SELECT id, external_ref, username, uuid, role, donate_tier, avatar_url,
                    banned, ban_reason
                FROM accounts
                WHERE external_ref = ?
            "#,
            external_ref
        )
        .fetch_optional(&self.db.pool)
        .await?;

        row.map(profile_from_row).transpose()
    }

    /// Forgets the session, the challenge, and the fact that a credential was
    /// stored. The profile row stays: it is what the provider said about the
    /// account, not something a sign-out revokes.
    pub(crate) async fn clear_session(&self, account: AccountId) -> DbResult<()> {
        let account_id = account.get();
        let mut tx = self.db.pool.begin().await?;
        sqlx::query!(
            r#"
                UPDATE accounts
                SET session_state = 'anonymous', access_expires_at = NULL,
                    refresh_credential_present = 0, updated_at = datetime('now')
                WHERE id = ?
            "#,
            account_id
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            "DELETE FROM account_challenges WHERE account_id = ?",
            account_id
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        Ok(())
    }
}

fn profile_from_row(row: AccountRow) -> DbResult<AccountProfile> {
    let (Some(id), Ok(uuid)) = (row.id, Uuid::parse_str(&row.uuid)) else {
        return Err(DbError::ResultCorrupted);
    };

    Ok(AccountProfile {
        id: AccountId::from(id),
        external_ref: row.external_ref,
        username: row.username,
        uuid,
        role: row.role,
        donate_tier: row.donate_tier,
        avatar_url: row.avatar_url,
        ban: match row.banned {
            0 => BanStatus::NotBanned,
            _ => BanStatus::Banned {
                reason: row.ban_reason,
            },
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(external_ref: &str) -> AccountProfile {
        AccountProfile {
            id: AccountId::from(0),
            external_ref: external_ref.to_string(),
            username: "player".to_string(),
            uuid: Uuid::parse_str("6f1e2d3c-4b5a-4978-8a7b-6c5d4e3f2a1b").expect("fixture uuid"),
            role: "member".to_string(),
            donate_tier: None,
            avatar_url: None,
            ban: BanStatus::NotBanned,
        }
    }

    #[async_std::test]
    async fn one_row_per_external_ref_carries_the_core_account_id() {
        let db = Arc::new(
            Database::init("sqlite::memory:")
                .await
                .expect("test database"),
        );
        let store = DbAccountStore::new(Arc::clone(&db));
        let mut first = profile("provider-account-42");
        first.id = AccountId::from(999_999);

        let account = store
            .upsert_profile(&first, SessionKind::Expired, None, false)
            .await
            .expect("profile row");
        let mut renamed = first.clone();
        renamed.username = "renamed".to_string();
        let again = store
            .upsert_profile(&renamed, SessionKind::Expired, None, false)
            .await
            .expect("profile update");

        assert_eq!(account, again);
        let stored = store
            .profile_by_external_ref("provider-account-42")
            .await
            .expect("profile read")
            .expect("one row per external_ref");
        assert_eq!(stored.id, account);
        assert_eq!(stored.uuid, first.uuid);
        assert_eq!(stored.username, "renamed");
    }

    #[async_std::test]
    async fn a_stored_credential_flag_survives_a_session_that_carries_none() {
        let db = Arc::new(
            Database::init("sqlite::memory:")
                .await
                .expect("test database"),
        );
        let store = DbAccountStore::new(Arc::clone(&db));
        let profile = profile("flagged");

        let account = store
            .upsert_profile(&profile, SessionKind::Authenticated, Some(Utc::now()), true)
            .await
            .expect("credential-bearing session");
        store
            .upsert_profile(&profile, SessionKind::Expired, None, false)
            .await
            .expect("session without a new credential");
        let present: i64 =
            sqlx::query_scalar("SELECT refresh_credential_present FROM accounts WHERE id = ?")
                .bind(account.get())
                .fetch_one(&db.pool)
                .await
                .expect("flag row");
        assert_eq!(present, 1);

        store.clear_session(account).await.expect("clear");
        let cleared: i64 =
            sqlx::query_scalar("SELECT refresh_credential_present FROM accounts WHERE id = ?")
                .bind(account.get())
                .fetch_one(&db.pool)
                .await
                .expect("flag row");
        assert_eq!(cleared, 0);
    }

    #[async_std::test]
    async fn only_a_profile_with_a_recorded_session_is_restorable() {
        let db = Arc::new(
            Database::init("sqlite::memory:")
                .await
                .expect("test database"),
        );
        let store = DbAccountStore::new(Arc::clone(&db));

        assert!(store.last_profile().await.expect("empty table").is_none());
        let signed_out = profile("signed-out");
        let account = store
            .upsert_profile(
                &signed_out,
                SessionKind::Authenticated,
                Some(Utc::now()),
                false,
            )
            .await
            .expect("profile row");
        store.clear_session(account).await.expect("clear");
        assert!(store.last_profile().await.expect("signed out").is_none());

        let kept = profile("kept");
        store
            .upsert_profile(&kept, SessionKind::Expired, None, true)
            .await
            .expect("profile row");
        let last = store
            .last_profile()
            .await
            .expect("restorable")
            .expect("one row");
        assert_eq!(last.external_ref, "kept");
    }

    #[async_std::test]
    async fn a_challenge_is_one_deadline_per_account_and_follows_the_account() {
        let db = Arc::new(
            Database::init("sqlite::memory:")
                .await
                .expect("test database"),
        );
        let store = DbAccountStore::new(Arc::clone(&db));
        let profile = profile("challenged");
        let deadline = Utc::now();

        let account = store
            .upsert_profile(
                &profile,
                SessionKind::AwaitingSecondFactor,
                Some(deadline),
                false,
            )
            .await
            .expect("challenge row");
        let stored: i64 =
            sqlx::query_scalar("SELECT count(*) FROM account_challenges WHERE account_id = ?")
                .bind(account.get())
                .fetch_one(&db.pool)
                .await
                .expect("challenge row");
        assert_eq!(stored, 1);

        store.clear_session(account).await.expect("clear");
        let gone: i64 = sqlx::query_scalar("SELECT count(*) FROM account_challenges")
            .fetch_one(&db.pool)
            .await
            .expect("challenge count");
        assert_eq!(gone, 0);
    }

    #[async_std::test]
    async fn any_other_session_state_resolves_an_outstanding_challenge() {
        let db = Arc::new(
            Database::init("sqlite::memory:")
                .await
                .expect("test database"),
        );
        let store = DbAccountStore::new(Arc::clone(&db));
        let profile = profile("resolving");

        let account = store
            .upsert_profile(
                &profile,
                SessionKind::AwaitingSecondFactor,
                Some(Utc::now()),
                false,
            )
            .await
            .expect("challenge row");
        assert_eq!(
            outstanding(&db, account).await,
            1,
            "the challenge was not recorded"
        );

        store
            .upsert_profile(&profile, SessionKind::Authenticated, Some(Utc::now()), true)
            .await
            .expect("resolved session");
        assert_eq!(
            outstanding(&db, account).await,
            0,
            "a sign-in left the challenge outstanding"
        );
    }

    async fn outstanding(db: &Database, account: AccountId) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM account_challenges WHERE account_id = ?")
            .bind(account.get())
            .fetch_one(&db.pool)
            .await
            .expect("challenge count")
    }
}
