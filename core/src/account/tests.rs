use chrono::Utc;
use uuid::Uuid;

use crate::{
    account::{
        error::AccountError,
        model::{
            validate_transition, AccountId, AccountProfile, BanStatus, SessionKind, SessionState,
            SessionUpdate,
        },
    },
    utils::secret::SecretString,
};

const ALL_KINDS: [SessionKind; 5] = [
    SessionKind::Anonymous,
    SessionKind::AwaitingSecondFactor,
    SessionKind::Authenticated,
    SessionKind::Expired,
    SessionKind::Blocked,
];

const ALLOWED: [(SessionKind, SessionKind); 13] = [
    (SessionKind::Anonymous, SessionKind::AwaitingSecondFactor),
    (SessionKind::Anonymous, SessionKind::Authenticated),
    (SessionKind::Anonymous, SessionKind::Blocked),
    (
        SessionKind::AwaitingSecondFactor,
        SessionKind::Authenticated,
    ),
    (SessionKind::AwaitingSecondFactor, SessionKind::Anonymous),
    (SessionKind::AwaitingSecondFactor, SessionKind::Blocked),
    (SessionKind::Authenticated, SessionKind::Expired),
    (SessionKind::Authenticated, SessionKind::Blocked),
    (SessionKind::Authenticated, SessionKind::Anonymous),
    (SessionKind::Expired, SessionKind::Authenticated),
    (SessionKind::Expired, SessionKind::Blocked),
    (SessionKind::Expired, SessionKind::Anonymous),
    (SessionKind::Blocked, SessionKind::Anonymous),
];

const REFUSED: [(SessionKind, SessionKind); 12] = [
    (SessionKind::Anonymous, SessionKind::Anonymous),
    (SessionKind::Anonymous, SessionKind::Expired),
    (
        SessionKind::AwaitingSecondFactor,
        SessionKind::AwaitingSecondFactor,
    ),
    (SessionKind::AwaitingSecondFactor, SessionKind::Expired),
    (SessionKind::Authenticated, SessionKind::Authenticated),
    (
        SessionKind::Authenticated,
        SessionKind::AwaitingSecondFactor,
    ),
    (SessionKind::Expired, SessionKind::Expired),
    (SessionKind::Expired, SessionKind::AwaitingSecondFactor),
    (SessionKind::Blocked, SessionKind::AwaitingSecondFactor),
    (SessionKind::Blocked, SessionKind::Authenticated),
    (SessionKind::Blocked, SessionKind::Expired),
    (SessionKind::Blocked, SessionKind::Blocked),
];

fn profile(id: i64) -> AccountProfile {
    AccountProfile {
        id: AccountId::from(id),
        external_ref: "provider-account-42".into(),
        username: "player".into(),
        uuid: Uuid::nil(),
        role: "member".into(),
        donate_tier: None,
        avatar_url: None,
        ban: BanStatus::NotBanned,
    }
}

#[test]
fn every_allowed_transition_is_accepted() {
    for (from, to) in ALLOWED {
        assert!(
            validate_transition(from, to).is_ok(),
            "{from:?} -> {to:?} must be accepted"
        );
    }
}

#[test]
fn every_refused_transition_is_a_typed_transition_error() {
    for (from, to) in REFUSED {
        let result = validate_transition(from, to);
        let error = match result {
            Err(error) => error,
            Ok(()) => panic!("{from:?} -> {to:?} must be refused"),
        };

        match error {
            AccountError::Transition {
                from: reported_from,
                to: reported_to,
                reason,
            } => {
                assert_eq!(reported_from, from);
                assert_eq!(reported_to, to);
                assert!(!reason.is_empty(), "a refusal must say why");
            }
            other => panic!("refusals are transition errors, got {other:?}"),
        }
    }
}

#[test]
fn the_two_tables_cover_every_pair_exactly_once() {
    let mut pairs = 0;

    for from in ALL_KINDS {
        for to in ALL_KINDS {
            pairs += 1;
            let allowed = ALLOWED.contains(&(from, to));
            let refused = REFUSED.contains(&(from, to));

            assert!(
                allowed ^ refused,
                "{from:?} -> {to:?} is listed twice or never"
            );
            assert_eq!(validate_transition(from, to).is_ok(), allowed);
        }
    }

    assert_eq!(pairs, ALLOWED.len() + REFUSED.len());
}

#[test]
fn a_refused_transition_names_both_states_it_was_asked_for() {
    let error = validate_transition(SessionKind::Blocked, SessionKind::Authenticated)
        .expect_err("a blocked account cannot be authenticated again");

    assert!(matches!(
        error,
        AccountError::Transition {
            from: SessionKind::Blocked,
            to: SessionKind::Authenticated,
            ..
        }
    ));
}

#[test]
fn each_state_reports_its_kind_and_account() {
    let expires_at = Utc::now();
    let account = AccountId::from(7);

    let cases: [(SessionState, SessionKind, Option<AccountId>); 5] = [
        (SessionState::Anonymous, SessionKind::Anonymous, None),
        (
            SessionState::AwaitingSecondFactor {
                account,
                expires_at,
            },
            SessionKind::AwaitingSecondFactor,
            Some(account),
        ),
        (
            SessionState::Authenticated {
                account,
                expires_at,
            },
            SessionKind::Authenticated,
            Some(account),
        ),
        (
            SessionState::Expired { account },
            SessionKind::Expired,
            Some(account),
        ),
        (
            SessionState::Blocked {
                account,
                reason: BanStatus::Banned {
                    reason: Some("provider decision".into()),
                },
            },
            SessionKind::Blocked,
            Some(account),
        ),
    ];

    for (state, kind, named) in cases {
        assert_eq!(state.kind(), kind);
        assert_eq!(state.account(), named);
    }
}

#[test]
fn ban_status_carries_the_provider_reason_verbatim() {
    assert_eq!(BanStatus::default(), BanStatus::NotBanned);
    assert_eq!(
        BanStatus::Banned { reason: None },
        BanStatus::Banned { reason: None }
    );
    assert_ne!(BanStatus::NotBanned, BanStatus::Banned { reason: None });
}

#[test]
fn a_session_update_never_renders_the_tokens_it_carries() {
    const ACCESS: &str = "access-token-value-never-logged";
    const REFRESH: &str = "refresh-token-value-never-logged";

    let update = SessionUpdate {
        profile: profile(7),
        kind: SessionKind::Authenticated,
        access: Some(SecretString::new(ACCESS)),
        access_expires_at: Some(Utc::now()),
        refresh: Some(SecretString::new(REFRESH)),
    };
    let rendered = format!("{update:?}");

    assert!(rendered.contains("<redacted"));
    assert!(!rendered.contains(ACCESS), "the access token was rendered");
    assert!(
        !rendered.contains(REFRESH),
        "the refresh token was rendered"
    );
}

#[test]
fn an_account_id_is_transparently_its_own_number() {
    let account = AccountId::from(42);

    assert_eq!(account.get(), 42);
    assert_eq!(serde_json::to_string(&account).expect("id"), "42");
    assert_eq!(
        serde_json::from_str::<AccountId>("42").expect("id"),
        account
    );
}

/// `AccountService` over an in-memory database and a `MemoryVault`: which
/// session a `SessionUpdate` produces, what it reports on the bus, and which
/// values never leave the process. `capture()` is the process-wide tracing
/// capture the refresh tests share, because a process can only have one default
/// subscriber.
pub(crate) mod live_session {
    use std::{
        path::Path,
        sync::{Arc, Mutex},
        time::Duration,
    };

    use async_broadcast::Receiver;
    use async_trait::async_trait;
    use chrono::{DateTime, Duration as ChronoDuration, Utc};
    use tempfile::tempdir;
    use tracing::{
        field::{Field, Visit},
        Event,
    };
    use tracing_subscriber::{layer::Context, layer::Layer, layer::SubscriberExt, Registry};
    use uuid::Uuid;

    use super::REFUSED;
    use crate::{
        account::{
            error::{AccountError, VaultError, VaultResult},
            event::AccountEvent,
            model::{
                AccountId, AccountProfile, BanStatus, SessionKind, SessionState, SessionUpdate,
            },
            service::AccountService,
            vault::{CredentialKind, CredentialVault, MemoryVault},
        },
        bus::{event::CoreEvent, EventBus},
        data::{db::Database, registry::operation::OperationRegistry},
        utils::secret::SecretString,
    };

    const PLAYER: &str = "provider-account-42";
    const ACCESS: &str = "access-token-value-core-never-stores";
    const REFRESH: &str = "refresh-token-value-the-vault-holds";

    struct Session {
        service: Arc<AccountService>,
        vault: Arc<MemoryVault>,
        db: Arc<Database>,
        events: Receiver<CoreEvent>,
    }

    impl Session {
        /// Closing the pool is what makes a file-backed session indistinguishable
        /// from a launcher process that has ended.
        async fn close(self) {
            self.db.pool.close().await;
        }
    }

    fn session_with(db: Arc<Database>, vault: Arc<MemoryVault>) -> Session {
        let bus = EventBus::new(64);
        let service = Arc::new(AccountService::new(
            Arc::clone(&db),
            bus.clone(),
            Arc::new(OperationRegistry::new(bus.clone())),
            vault.clone(),
            // No identity provider: these sessions are renewed by the host, if
            // at all.
            None,
        ));

        Session {
            service,
            vault,
            db,
            events: bus.subscribe(),
        }
    }

    async fn session() -> Session {
        let db = Arc::new(
            Database::init("sqlite::memory:")
                .await
                .expect("test database"),
        );
        session_with(db, Arc::new(MemoryVault::default()))
    }

    async fn session_at(path: &Path) -> Session {
        let db = Arc::new(Database::init_path(path).await.expect("test database"));
        session_with(db, Arc::new(MemoryVault::default()))
    }

    /// A vault that refuses to store anything, standing in for a credential
    /// store a host cannot reach.
    struct RefusingVault;

    #[async_trait]
    impl CredentialVault for RefusingVault {
        async fn store(
            &self,
            account: AccountId,
            _kind: CredentialKind,
            _value: &SecretString,
        ) -> VaultResult<()> {
            Err(VaultError::Denied { account })
        }

        async fn load(
            &self,
            _account: AccountId,
            _kind: CredentialKind,
        ) -> VaultResult<Option<SecretString>> {
            Ok(None)
        }

        async fn clear(&self, _account: AccountId, _kind: CredentialKind) -> VaultResult<()> {
            Ok(())
        }

        async fn probe(&self) -> VaultResult<()> {
            Ok(())
        }
    }

    /// A vault with no platform backend behind it.
    struct NoBackendVault;

    #[async_trait]
    impl CredentialVault for NoBackendVault {
        async fn store(
            &self,
            _account: AccountId,
            _kind: CredentialKind,
            _value: &SecretString,
        ) -> VaultResult<()> {
            Err(VaultError::NoBackend {
                backend: "secret-service",
            })
        }

        async fn load(
            &self,
            _account: AccountId,
            _kind: CredentialKind,
        ) -> VaultResult<Option<SecretString>> {
            Err(VaultError::NoBackend {
                backend: "secret-service",
            })
        }

        async fn clear(&self, _account: AccountId, _kind: CredentialKind) -> VaultResult<()> {
            Err(VaultError::NoBackend {
                backend: "secret-service",
            })
        }

        async fn probe(&self) -> VaultResult<()> {
            Err(VaultError::NoBackend {
                backend: "secret-service",
            })
        }
    }

    fn profile(external_ref: &str) -> AccountProfile {
        AccountProfile {
            id: AccountId::from(0),
            external_ref: external_ref.to_string(),
            username: "player".to_string(),
            uuid: Uuid::parse_str("6f1e2d3c-4b5a-4978-8a7b-6c5d4e3f2a1b").expect("fixture uuid"),
            role: "member".to_string(),
            donate_tier: Some("premium".to_string()),
            avatar_url: Some("https://avatar.invalid/player".to_string()),
            ban: BanStatus::NotBanned,
        }
    }

    fn expiry() -> DateTime<Utc> {
        Utc::now() + ChronoDuration::seconds(600)
    }

    fn update(external_ref: &str, kind: SessionKind) -> SessionUpdate {
        SessionUpdate {
            profile: profile(external_ref),
            kind,
            access: None,
            access_expires_at: None,
            refresh: None,
        }
    }

    fn sign_in(external_ref: &str) -> SessionUpdate {
        SessionUpdate {
            profile: profile(external_ref),
            kind: SessionKind::Authenticated,
            access: Some(SecretString::new(ACCESS)),
            access_expires_at: Some(expiry()),
            refresh: Some(SecretString::new(REFRESH)),
        }
    }

    /// Every account event the bus has carried so far, oldest first.
    fn reported(session: &mut Session) -> Vec<AccountEvent> {
        let mut events = Vec::new();

        loop {
            match session.events.try_recv() {
                Ok(CoreEvent::Account(event)) => events.push(event),
                Ok(other) => panic!("the account subsystem published {other:?}"),
                Err(_) => break,
            }
        }

        events
    }

    fn account_of(state: &SessionState) -> AccountId {
        state.account().expect("a session naming an account")
    }

    /// Every value the account tables hold, as text. No credential has any
    /// business appearing in any of it.
    async fn cells(db: &Database) -> Vec<String> {
        let accounts: Vec<(
            String,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
            Option<String>,
        )> = sqlx::query_as(
            r#"
                SELECT external_ref, username, uuid, role, donate_tier, avatar_url, ban_reason,
                       session_state, CAST(access_expires_at AS TEXT)
                FROM accounts
            "#,
        )
        .fetch_all(&db.pool)
        .await
        .expect("account rows");

        let challenges: Vec<(String, String, String)> = sqlx::query_as(
            r#"
                SELECT CAST(account_id AS TEXT), CAST(requested_at AS TEXT), CAST(expires_at AS TEXT)
                FROM account_challenges
            "#,
        )
        .fetch_all(&db.pool)
        .await
        .expect("challenge rows");

        accounts
            .into_iter()
            .flat_map(|row| {
                let (external_ref, username, uuid, role, tier, avatar, ban, state, expires) = row;
                [
                    Some(external_ref),
                    Some(username),
                    Some(uuid),
                    Some(role),
                    tier,
                    avatar,
                    ban,
                    Some(state),
                    expires,
                ]
            })
            .flatten()
            .chain(
                challenges
                    .into_iter()
                    .flat_map(|(account, requested, expires)| [account, requested, expires]),
            )
            .collect()
    }

    fn assert_no_credential(values: &[String]) {
        for value in values {
            assert!(!value.contains(ACCESS), "a row carried the access token");
            assert!(!value.contains(REFRESH), "a row carried the refresh token");
        }
    }

    async fn reach(session: &mut Session, kind: SessionKind) {
        match kind {
            SessionKind::Anonymous => {}
            SessionKind::AwaitingSecondFactor => {
                session
                    .service
                    .adopt(update(PLAYER, kind))
                    .await
                    .expect("a second-factor challenge");
            }
            SessionKind::Authenticated => {
                session
                    .service
                    .adopt(sign_in(PLAYER))
                    .await
                    .expect("an authenticated session");
            }
            SessionKind::Expired => {
                session
                    .service
                    .adopt(sign_in(PLAYER))
                    .await
                    .expect("an authenticated session");
                session
                    .service
                    .adopt(update(PLAYER, kind))
                    .await
                    .expect("an expiry");
            }
            SessionKind::Blocked => {
                session
                    .service
                    .adopt(update(PLAYER, kind))
                    .await
                    .expect("a block");
            }
        }

        reported(session);
    }

    #[async_std::test]
    async fn an_adopted_session_holds_its_access_token_and_reports_signed_in() {
        let mut session = session().await;

        let state = session
            .service
            .adopt(sign_in(PLAYER))
            .await
            .expect("a session");
        let (account, expires_at) = match state {
            SessionState::Authenticated {
                account,
                expires_at,
            } => (account, expires_at),
            other => panic!("an adopted sign-in is authenticated: {other:?}"),
        };
        assert!(expires_at > Utc::now());
        assert_eq!(
            reported(&mut session),
            vec![AccountEvent::SignedIn { account }]
        );

        let grant = session.service.access().await.expect("a live token");
        assert_eq!(grant.token, SecretString::new(ACCESS));
        assert_eq!(grant.expires_at, expires_at);

        let stored = session
            .vault
            .load(account, CredentialKind::RefreshToken)
            .await
            .expect("vault read")
            .expect("a stored refresh credential");
        assert_eq!(stored.expose(), REFRESH);

        let rows = cells(&session.db).await;
        assert_no_credential(&rows);
        assert!(rows.iter().any(|value| value == PLAYER));
        assert!(rows.iter().any(|value| value == "authenticated"));
    }

    #[async_std::test]
    async fn adopt_refuses_every_pair_the_session_machine_forbids() {
        for (from, to) in REFUSED {
            let mut session = session().await;
            reach(&mut session, from).await;
            let before = cells(&session.db).await;

            let error = session
                .service
                .adopt(update(PLAYER, to))
                .await
                .expect_err(&format!("{from:?} -> {to:?} is not a transition"));
            assert!(
                matches!(error, AccountError::Transition { from: source, to: target, .. }
                    if source == from && target == to),
                "{from:?} -> {to:?} reported {error}"
            );
            assert_eq!(session.service.state().await.kind(), from);
            assert!(
                reported(&mut session).is_empty(),
                "{from:?} -> {to:?} moved a session"
            );
            assert_eq!(
                cells(&session.db).await,
                before,
                "{from:?} -> {to:?} wrote a row"
            );
        }
    }

    #[async_std::test]
    async fn an_update_naming_another_account_is_refused_before_anything_is_written() {
        let mut session = session().await;

        let state = session
            .service
            .adopt(sign_in(PLAYER))
            .await
            .expect("a session");
        let account = account_of(&state);
        reported(&mut session);

        let other = SessionUpdate {
            profile: AccountProfile {
                id: AccountId::from(777),
                ..profile("another-provider-account")
            },
            kind: SessionKind::Blocked,
            access: None,
            access_expires_at: None,
            refresh: None,
        };
        let error = session
            .service
            .adopt(other.clone())
            .await
            .expect_err("one session cannot switch accounts");
        assert!(
            matches!(error, AccountError::AccountMismatch { expected, found }
                if expected == AccountId::from(777) && found == Some(account)),
            "the refusal was {error}"
        );

        assert_eq!(session.service.state().await, state);
        assert_eq!(
            session.service.profile().expect("a profile").external_ref,
            PLAYER
        );
        assert!(reported(&mut session).is_empty());
        let unknown: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM accounts WHERE external_ref = 'another-provider-account'",
        )
        .fetch_one(&session.db.pool)
        .await
        .expect("row count");
        assert_eq!(unknown, 0, "a refused account was written anyway");
        assert_no_credential(&cells(&session.db).await);

        // The refusal is about a live session. With no session running, another
        // account is simply the next one, under core's own ID.
        session.service.sign_out().await.expect("sign out");
        let state = session
            .service
            .adopt(other)
            .await
            .expect("a session with no account running");
        let account = account_of(&state);
        assert_eq!(
            state,
            SessionState::Blocked {
                account,
                reason: BanStatus::Banned { reason: None },
            }
        );
        assert_ne!(account, AccountId::from(777));
    }

    #[async_std::test]
    async fn an_authenticated_session_needs_the_access_token_and_its_expiry() {
        let mut session = session().await;

        let missing_token = SessionUpdate {
            access: None,
            ..sign_in(PLAYER)
        };
        let error = session
            .service
            .adopt(missing_token)
            .await
            .expect_err("no token, no authenticated session");
        assert!(
            matches!(error, AccountError::Transition { reason, .. }
                if reason == "an authenticated session needs the access token and its expiry"),
            "the refusal was {error}"
        );

        let missing_expiry = SessionUpdate {
            access_expires_at: None,
            ..sign_in(PLAYER)
        };
        session
            .service
            .adopt(missing_expiry)
            .await
            .expect_err("no expiry, no authenticated session");

        assert_eq!(session.service.state().await, SessionState::Anonymous);
        assert!(reported(&mut session).is_empty());
        assert!(cells(&session.db).await.is_empty());
        assert!(session
            .vault
            .load(AccountId::from(1), CredentialKind::RefreshToken)
            .await
            .expect("vault read")
            .is_none());
    }

    #[async_std::test]
    async fn a_recorded_session_restores_as_expired_and_never_authenticated() {
        let directory = tempdir().expect("tempdir");
        let path = directory.path().join("cache.db");

        let first = session_at(&path).await;
        let state = first
            .service
            .adopt(sign_in(PLAYER))
            .await
            .expect("a session");
        let account = account_of(&state);
        first.close().await;

        // A new process has the rows and nothing else: no access token, and a
        // credential store of its own that holds nothing yet.
        let mut restored = session_at(&path).await;
        let profile = restored
            .service
            .restore()
            .await
            .expect("restore")
            .expect("a recorded profile");
        assert_eq!(profile.id, account);
        assert_eq!(profile.external_ref, PLAYER);
        assert_eq!(
            restored.service.state().await,
            SessionState::Expired { account }
        );
        assert_eq!(
            reported(&mut restored),
            vec![AccountEvent::Expired { account }]
        );

        let error = restored
            .service
            .access()
            .await
            .expect_err("a restored session holds no access token");
        assert!(
            matches!(error, AccountError::Transition { from, to: SessionKind::Authenticated, reason }
                if from == SessionKind::Expired
                    && reason == "this session holds no live access token"),
            "the refusal was {error}"
        );
        assert_eq!(
            restored.service.state().await,
            SessionState::Expired { account }
        );
        assert!(
            reported(&mut restored).is_empty(),
            "an expired session was reported a second time"
        );
        assert!(
            restored
                .vault
                .load(account, CredentialKind::RefreshToken)
                .await
                .expect("vault read")
                .is_none(),
            "restore pulled a credential into memory"
        );
    }

    #[async_std::test]
    async fn signing_out_clears_the_live_token_the_record_and_the_credential() {
        let directory = tempdir().expect("tempdir");
        let path = directory.path().join("cache.db");

        let mut session = session_at(&path).await;
        let account = account_of(
            &session
                .service
                .adopt(sign_in(PLAYER))
                .await
                .expect("a session"),
        );
        session
            .vault
            .load(account, CredentialKind::RefreshToken)
            .await
            .expect("vault read")
            .expect("a stored credential");

        session.service.sign_out().await.expect("sign out");

        assert_eq!(
            reported(&mut session),
            vec![
                AccountEvent::SignedIn { account },
                AccountEvent::SignedOut { account },
            ]
        );
        assert_eq!(session.service.state().await, SessionState::Anonymous);
        assert!(
            session.service.profile().is_some(),
            "a profile outlives its session"
        );
        session
            .service
            .access()
            .await
            .expect_err("there is no session to take a token from");
        assert!(
            session
                .vault
                .load(account, CredentialKind::RefreshToken)
                .await
                .expect("vault read")
                .is_none(),
            "sign-out left a refresh credential behind"
        );

        let recorded: (String, i64, Option<String>) = sqlx::query_as(
            "SELECT session_state, refresh_credential_present, CAST(access_expires_at AS TEXT) FROM accounts WHERE id = ?",
        )
        .bind(account.get())
        .fetch_one(&session.db.pool)
        .await
        .expect("account row");
        assert_eq!(recorded, ("anonymous".to_string(), 0, None));
        assert_no_credential(&cells(&session.db).await);
        session.close().await;

        assert!(
            session_at(&path)
                .await
                .service
                .restore()
                .await
                .expect("restore")
                .is_none(),
            "a signed-out profile came back as a session"
        );
    }

    #[async_std::test]
    async fn a_blocked_session_reports_the_block_and_has_no_access_token() {
        let mut session = session().await;
        let reason = BanStatus::Banned {
            reason: Some("the provider blocked this account".to_string()),
        };
        let blocked = SessionUpdate {
            profile: AccountProfile {
                ban: reason.clone(),
                ..profile(PLAYER)
            },
            kind: SessionKind::Blocked,
            access: None,
            access_expires_at: None,
            refresh: None,
        };

        let state = session.service.adopt(blocked).await.expect("a block");
        let account = account_of(&state);
        assert_eq!(
            state,
            SessionState::Blocked {
                account,
                reason: reason.clone()
            }
        );
        assert_eq!(
            reported(&mut session),
            vec![AccountEvent::Blocked {
                account,
                reason: reason.clone()
            }]
        );

        let error = session
            .service
            .access()
            .await
            .expect_err("a blocked account has no token");
        assert!(
            matches!(error, AccountError::Transition { from, to, reason }
                if from == SessionKind::Blocked
                    && to == SessionKind::Authenticated
                    && reason == "a blocked account has no access token"),
            "the refusal was {error}"
        );

        let rows = cells(&session.db).await;
        assert!(rows
            .iter()
            .any(|value| value == "the provider blocked this account"));
        assert!(rows.iter().any(|value| value == "blocked"));
        assert_no_credential(&rows);
    }

    #[async_std::test]
    async fn a_second_factor_challenge_records_a_deadline_and_no_credential() {
        let mut session = session().await;

        session
            .service
            .begin_second_factor(&profile(PLAYER), Duration::from_secs(120))
            .await
            .expect("a challenge");
        let events = reported(&mut session);
        let (account, deadline) = match events.as_slice() {
            [AccountEvent::SecondFactorRequired {
                account,
                expires_at,
            }] => (*account, *expires_at),
            other => panic!("one challenge, one event: {other:?}"),
        };
        assert!(deadline > Utc::now());
        assert_eq!(
            session.service.state().await,
            SessionState::AwaitingSecondFactor {
                account,
                expires_at: deadline,
            }
        );

        let error = session
            .service
            .access()
            .await
            .expect_err("the second factor is outstanding");
        assert!(
            matches!(error, AccountError::Transition { reason, .. }
                if reason == "the second factor is still outstanding"),
            "the refusal was {error}"
        );

        let challenge: (i64, DateTime<Utc>) = sqlx::query_as(
            "SELECT account_id, expires_at FROM account_challenges WHERE account_id = ?",
        )
        .bind(account.get())
        .fetch_one(&session.db.pool)
        .await
        .expect("challenge row");
        assert_eq!(challenge.0, account.get());
        assert!(challenge.1 > Utc::now());
        assert!(
            session
                .vault
                .load(account, CredentialKind::RefreshToken)
                .await
                .expect("vault read")
                .is_none(),
            "a challenge is not a credential"
        );
        assert_no_credential(&cells(&session.db).await);

        let state = session
            .service
            .adopt(sign_in(PLAYER))
            .await
            .expect("the challenge resolved");
        assert_eq!(state.kind(), SessionKind::Authenticated);
        let outstanding: i64 = sqlx::query_scalar("SELECT count(*) FROM account_challenges")
            .fetch_one(&session.db.pool)
            .await
            .expect("challenge count");
        assert_eq!(outstanding, 0, "a resolved challenge stayed outstanding");
    }

    #[async_std::test]
    async fn a_credential_the_vault_refuses_is_a_session_core_never_adopts() {
        let db = Arc::new(
            Database::init("sqlite::memory:")
                .await
                .expect("test database"),
        );
        let bus = EventBus::new(64);
        let service = AccountService::new(
            Arc::clone(&db),
            bus.clone(),
            Arc::new(OperationRegistry::new(bus.clone())),
            Arc::new(RefusingVault),
            None,
        );
        let mut events = bus.subscribe();

        let error = service
            .adopt(sign_in(PLAYER))
            .await
            .expect_err("a session core cannot renew");
        assert!(
            matches!(error, AccountError::Vault(VaultError::Denied { .. })),
            "the refusal was {error}"
        );

        assert_eq!(service.state().await, SessionState::Anonymous);
        assert!(service.profile().is_none());
        assert!(
            events.try_recv().is_err(),
            "nothing was claimed, so nothing was reported"
        );

        let recorded: (i64, String, i64) = sqlx::query_as(
            "SELECT count(*), max(session_state), max(refresh_credential_present) FROM accounts",
        )
        .fetch_one(&db.pool)
        .await
        .expect("account row");
        assert_eq!(recorded.1, "anonymous", "a refused session stayed recorded");
        assert_eq!(recorded.2, 0, "a refused credential was still flagged");
        assert_no_credential(&cells(&db).await);
    }

    #[async_std::test]
    async fn vault_status_names_the_backend_a_host_cannot_reach() {
        let db = Arc::new(
            Database::init("sqlite::memory:")
                .await
                .expect("test database"),
        );
        let bus = EventBus::new(64);
        let service = AccountService::new(
            Arc::clone(&db),
            bus.clone(),
            Arc::new(OperationRegistry::new(bus.clone())),
            Arc::new(NoBackendVault),
            None,
        );
        let mut events = bus.subscribe();

        let error = service.vault_status().await.expect_err("no backend");
        assert!(
            matches!(error, AccountError::Vault(VaultError::NoBackend { backend })
                if backend == "secret-service"),
            "the refusal was {error}"
        );
        let event = events.try_recv().expect("an event");
        assert!(
            matches!(
                event,
                CoreEvent::Account(AccountEvent::CredentialStoreUnavailable {
                    backend: "secret-service"
                })
            ),
            "the bus carried {event:?}"
        );
        assert!(events.try_recv().is_err(), "one refusal, one event");

        let mut reachable = session().await;
        reachable
            .service
            .vault_status()
            .await
            .expect("a reachable credential store");
        assert!(
            reported(&mut reachable).is_empty(),
            "a reachable store has nothing to report"
        );
    }

    #[async_std::test]
    async fn the_account_id_core_uses_is_the_one_the_database_answers_with() {
        let mut session = session().await;
        let claimed = SessionUpdate {
            profile: AccountProfile {
                id: AccountId::from(999_999),
                ..profile(PLAYER)
            },
            kind: SessionKind::Authenticated,
            access: Some(SecretString::new(ACCESS)),
            access_expires_at: Some(expiry()),
            refresh: Some(SecretString::new(REFRESH)),
        };

        let state = session.service.adopt(claimed).await.expect("a session");
        let account = account_of(&state);
        assert_ne!(account, AccountId::from(999_999));
        assert_eq!(session.service.profile().expect("a profile").id, account);
        session
            .vault
            .load(account, CredentialKind::RefreshToken)
            .await
            .expect("vault read")
            .expect("a credential under core's own ID");

        // A host that re-files the same profile under another ID still lands on
        // the account this database knows.
        let refiled = SessionUpdate {
            profile: AccountProfile {
                id: AccountId::from(5),
                ..profile(PLAYER)
            },
            ..update(PLAYER, SessionKind::Expired)
        };
        let state = session.service.adopt(refiled).await.expect("an expiry");
        assert_eq!(state, SessionState::Expired { account });
        assert_eq!(
            reported(&mut session),
            vec![
                AccountEvent::SignedIn { account },
                AccountEvent::Expired { account },
            ]
        );
    }

    #[derive(Clone, Default)]
    pub(crate) struct Capture(Arc<Mutex<Vec<String>>>);

    impl Capture {
        pub(crate) fn fields(&self) -> Vec<String> {
            self.0.lock().expect("capture lock").clone()
        }
    }

    impl<S: tracing::Subscriber> Layer<S> for Capture {
        fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
            struct Collect(Vec<String>);

            impl Visit for Collect {
                fn record_str(&mut self, field: &Field, value: &str) {
                    self.0.push(format!("{}={value}", field.name()));
                }

                fn record_u64(&mut self, field: &Field, value: u64) {
                    self.0.push(format!("{}={value}", field.name()));
                }

                fn record_i64(&mut self, field: &Field, value: i64) {
                    self.0.push(format!("{}={value}", field.name()));
                }

                fn record_f64(&mut self, field: &Field, value: f64) {
                    self.0.push(format!("{}={value}", field.name()));
                }

                fn record_bool(&mut self, field: &Field, value: bool) {
                    self.0.push(format!("{}={value}", field.name()));
                }

                fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                    self.0.push(format!("{}={value:?}", field.name()));
                }
            }

            let mut collected = Collect(Vec::new());
            event.record(&mut collected);
            self.0
                .lock()
                .expect("capture lock")
                .append(&mut collected.0);
        }
    }

    /// The capture is installed as the process default, once. A session's work
    /// crosses threads, and a tracing default installed for one thread sees only
    /// the half of the session that thread polls.
    static CAPTURE: std::sync::OnceLock<Capture> = std::sync::OnceLock::new();

    pub(crate) fn capture() -> Capture {
        CAPTURE
            .get_or_init(|| {
                let capture = Capture::default();
                tracing::subscriber::set_global_default(Registry::default().with(capture.clone()))
                    .expect("another subscriber already owns the process default");
                capture
            })
            .clone()
    }

    #[async_std::test]
    async fn no_credential_reaches_a_logged_field() {
        let capture = capture();

        let session = session().await;
        let account = account_of(
            &session
                .service
                .adopt(sign_in(PLAYER))
                .await
                .expect("a session"),
        );
        session.service.access().await.expect("a live token");
        session.service.sign_out().await.expect("sign out");

        let fields = capture.fields();
        assert!(
            fields
                .iter()
                .any(|field| field == &format!("account={account}")),
            "the session logged nothing about itself: {fields:?}"
        );
        assert!(
            fields
                .iter()
                .any(|field| field == &format!("credential_len={}", REFRESH.len())),
            "a stored credential was not reported by length: {fields:?}"
        );
        for field in &fields {
            assert!(
                !field.contains(ACCESS) && !field.contains(REFRESH),
                "a tracing field carried a credential: {field}"
            );
        }
    }
}
