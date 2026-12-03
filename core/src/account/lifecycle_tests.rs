use std::{
    collections::VecDeque,
    sync::{Arc, Mutex as BlockingMutex},
    time::Duration,
};

use async_broadcast::Receiver;
use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use uuid::Uuid;

use super::*;
use crate::{
    account::{
        error::{VaultError, VaultResult},
        model::{BanStatus, SessionUpdate},
        service::AccountService,
        tests::live_session::capture,
        vault::{CredentialVault, MemoryVault},
    },
    bus::event::CoreEvent,
    data::db::Database,
    utils::secret::SecretString,
};

const PLAYER: &str = "provider-account-42";
const ACCESS: &str = "access-token-value-core-never-stores";
const RENEWED: &str = "renewed-access-token-core-holds-in-memory-only";
const REFRESH: &str = "refresh-token-value-the-vault-holds";
const ROTATED: &str = "rotated-refresh-token-the-provider-handed-over";

/// An access token that is still valid, but already inside the margin core
/// renews within.
fn stale() -> DateTime<Utc> {
    Utc::now() + ChronoDuration::seconds(10)
}

/// A token whose expiry is far enough away that core keeps handing it out.
fn comfortable() -> DateTime<Utc> {
    Utc::now() + ChronoDuration::seconds(600)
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

fn sign_in(expires_at: DateTime<Utc>) -> SessionUpdate {
    SessionUpdate {
        profile: profile(PLAYER),
        kind: SessionKind::Authenticated,
        access: Some(SecretString::new(ACCESS)),
        access_expires_at: Some(expires_at),
        refresh: Some(SecretString::new(REFRESH)),
    }
}

/// What a healthy identity service answers: a new token, its expiry, and a
/// rotated credential where the service rotated one.
fn answer(
    expires_at: DateTime<Utc>,
    rotated: Option<&str>,
) -> Result<SessionUpdate, ProviderError> {
    Ok(SessionUpdate {
        profile: profile(PLAYER),
        kind: SessionKind::Authenticated,
        access: Some(SecretString::new(RENEWED)),
        access_expires_at: Some(expires_at),
        refresh: rotated.map(SecretString::new),
    })
}

fn deferred(delay: Duration) -> Result<SessionUpdate, ProviderError> {
    Err(ProviderError::TemporarilyUnavailable(delay))
}

/// A provider that answers from a queue and remembers what core traded in.
struct Provider {
    answers: BlockingMutex<VecDeque<Result<SessionUpdate, ProviderError>>>,
    asked: BlockingMutex<Vec<String>>,
    /// Set when a test needs a renewal that is really still running.
    slow: bool,
}

impl Provider {
    fn new(answers: Vec<Result<SessionUpdate, ProviderError>>) -> Arc<Self> {
        Arc::new(Self {
            answers: BlockingMutex::new(answers.into()),
            asked: BlockingMutex::new(Vec::new()),
            slow: false,
        })
    }

    fn slow(mut self: Arc<Self>) -> Arc<Self> {
        Arc::get_mut(&mut self).expect("no other holder").slow = true;

        self
    }

    fn calls(&self) -> usize {
        self.asked.lock().expect("provider lock").len()
    }

    /// The credentials core traded in, as text a test can compare.
    fn traded(&self) -> Vec<String> {
        self.asked.lock().expect("provider lock").clone()
    }
}

#[async_trait]
impl IdentityProvider for Provider {
    async fn refresh(&self, refresh: &SecretString) -> Result<SessionUpdate, ProviderError> {
        self.asked
            .lock()
            .expect("provider lock")
            .push(refresh.expose().to_string());
        if self.slow {
            async_std::task::sleep(Duration::from_millis(60)).await;
        }

        self.answers
            .lock()
            .expect("provider lock")
            .pop_front()
            .unwrap_or_else(|| {
                Err(ProviderError::Transport(
                    "the fixture ran out of answers".into(),
                ))
            })
    }
}

/// A provider that answers only when the test lets it, so a renewal is still in
/// flight while the rest of the session moves.
struct HeldProvider {
    entered: async_channel::Sender<()>,
    release: async_channel::Receiver<()>,
    reply: SessionUpdate,
    asked: BlockingMutex<usize>,
}

impl HeldProvider {
    fn calls(&self) -> usize {
        *self.asked.lock().expect("provider lock")
    }
}

#[async_trait]
impl IdentityProvider for HeldProvider {
    async fn refresh(&self, _refresh: &SecretString) -> Result<SessionUpdate, ProviderError> {
        *self.asked.lock().expect("provider lock") += 1;
        let _ = self.entered.send(()).await;
        let _ = self.release.recv().await;

        Ok(self.reply.clone())
    }
}

/// A credential store that takes the first credential and refuses the next one.
struct SecondRefusal {
    store: MemoryVault,
    stores: BlockingMutex<usize>,
}

#[async_trait]
impl CredentialVault for SecondRefusal {
    async fn store(
        &self,
        account: AccountId,
        kind: CredentialKind,
        value: &SecretString,
    ) -> VaultResult<()> {
        // The lock is not held across the await: a credential call runs inside a
        // worker that has to move between threads.
        let refused = {
            let mut stores = self.stores.lock().expect("vault lock");
            *stores += 1;

            *stores > 1
        };
        if refused {
            return Err(VaultError::Denied { account });
        }

        self.store.store(account, kind, value).await
    }

    async fn load(
        &self,
        account: AccountId,
        kind: CredentialKind,
    ) -> VaultResult<Option<SecretString>> {
        self.store.load(account, kind).await
    }

    async fn clear(&self, account: AccountId, kind: CredentialKind) -> VaultResult<()> {
        self.store.clear(account, kind).await
    }

    async fn probe(&self) -> VaultResult<()> {
        self.store.probe().await
    }
}

struct Session {
    service: Arc<AccountService>,
    vault: Option<Arc<MemoryVault>>,
    db: Arc<Database>,
    operations: Arc<OperationRegistry>,
    events: Receiver<CoreEvent>,
}

impl Session {
    /// The fixture vault, for a session built with one: reading a credential
    /// back is how these tests check what core stored.
    fn vault(&self) -> Arc<MemoryVault> {
        self.vault.clone().expect("the fixture vault")
    }

    async fn close(self) {
        self.db.pool.close().await;
    }
}

async fn session_backed(
    vault: Arc<dyn CredentialVault>,
    provider: Option<Arc<dyn IdentityProvider>>,
) -> Session {
    let db = Arc::new(
        Database::init("sqlite::memory:")
            .await
            .expect("test database"),
    );
    let bus = EventBus::new(64);
    let operations = Arc::new(OperationRegistry::new(bus.clone()));
    let service = Arc::new(AccountService::new(
        Arc::clone(&db),
        bus.clone(),
        Arc::clone(&operations),
        vault,
        provider,
    ));

    Session {
        service,
        vault: None,
        db,
        operations,
        events: bus.subscribe(),
    }
}

async fn session_with(provider: Option<Arc<dyn IdentityProvider>>) -> Session {
    let vault = Arc::new(MemoryVault::default());
    let mut session = session_backed(vault.clone(), provider).await;
    session.vault = Some(vault);

    session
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

/// What the account row says about a session: its state and whether core has a
/// credential for it.
async fn recorded(db: &Database, account: AccountId) -> (String, i64) {
    sqlx::query_as("SELECT session_state, refresh_credential_present FROM accounts WHERE id = ?")
        .bind(account.get())
        .fetch_one(&db.pool)
        .await
        .expect("account row")
}

/// Every value the account tables hold, as text. A credential has no business
/// appearing in any of it, renewed session or not.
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
        .collect()
}

async fn assert_no_credential(db: &Database) {
    for value in cells(db).await {
        assert!(!value.contains(ACCESS), "a row carried an access token");
        assert!(!value.contains(RENEWED), "a row carried a renewed token");
        assert!(
            !value.contains(REFRESH),
            "a row carried a refresh credential"
        );
        assert!(
            !value.contains(ROTATED),
            "a row carried a rotated credential"
        );
    }
}

#[async_std::test]
async fn a_token_inside_its_margin_is_renewed_before_it_is_handed_over() {
    let provider = Provider::new(vec![answer(comfortable(), Some(ROTATED))]);
    let mut session = session_with(Some(provider.clone())).await;

    let state = session
        .service
        .adopt(sign_in(stale()))
        .await
        .expect("a session with a token about to be over");
    let account = account_of(&state);

    let grant = session.service.access().await.expect("a renewed token");
    assert_eq!(grant.token, SecretString::new(RENEWED));
    assert!(grant.expires_at > Utc::now() + ChronoDuration::seconds(30));
    assert_eq!(provider.calls(), 1, "one stale token, one provider call");
    assert_eq!(provider.traded(), vec![REFRESH.to_string()]);

    assert_eq!(
        reported(&mut session),
        vec![
            AccountEvent::SignedIn { account },
            AccountEvent::TokenRefreshed {
                account,
                expires_at: grant.expires_at,
            },
        ]
    );
    assert_eq!(
        session.service.state().await,
        SessionState::Authenticated {
            account,
            expires_at: grant.expires_at,
        }
    );

    // The rotated credential is what core holds for the next renewal, and the
    // record moved with it.
    let stored = session
        .vault()
        .load(account, CredentialKind::RefreshToken)
        .await
        .expect("vault read")
        .expect("the rotated credential");
    assert_eq!(stored.expose(), ROTATED);
    assert_eq!(recorded(&session.db, account).await.0, "authenticated");

    assert_no_credential(&session.db).await;
    session.close().await;
}

#[async_std::test]
async fn two_calls_for_one_token_wait_for_the_same_renewal() {
    let provider = Provider::new(vec![answer(comfortable(), None)]).slow();
    let mut session = session_with(Some(provider.clone())).await;

    let state = session
        .service
        .adopt(sign_in(stale()))
        .await
        .expect("a session with a token about to be over");
    let account = account_of(&state);

    let service = Arc::clone(&session.service);
    let (first, second) = futures::join!(service.access(), service.access());
    let first = first.expect("the caller that started the renewal");
    let second = second.expect("the caller that waited for it");

    assert_eq!(first.token, SecretString::new(RENEWED));
    assert_eq!(first.token, second.token);
    assert_eq!(first.expires_at, second.expires_at);
    assert_eq!(provider.calls(), 1, "one renewal, not one per caller");
    assert_eq!(
        provider.traded(),
        vec![REFRESH.to_string()],
        "the same credential was traded in twice"
    );
    assert_eq!(
        reported(&mut session),
        vec![
            AccountEvent::SignedIn { account },
            AccountEvent::TokenRefreshed {
                account,
                expires_at: first.expires_at,
            },
        ]
    );
}

#[async_std::test]
async fn a_deferred_refresh_is_retried_once_and_the_session_survives() {
    let provider = Provider::new(vec![
        deferred(Duration::from_millis(20)),
        answer(comfortable(), None),
    ]);
    let mut session = session_with(Some(provider.clone())).await;

    let state = session
        .service
        .adopt(sign_in(stale()))
        .await
        .expect("a session");
    let account = account_of(&state);

    let grant = session
        .service
        .access()
        .await
        .expect("the one retry core is allowed");
    assert_eq!(grant.token, SecretString::new(RENEWED));
    assert_eq!(provider.calls(), 2, "one deferral, one retry");

    // A deferral that was retried is not a failure: the session never left
    // `Authenticated` and the bus says nothing but the renewal.
    assert_eq!(
        reported(&mut session),
        vec![
            AccountEvent::SignedIn { account },
            AccountEvent::TokenRefreshed {
                account,
                expires_at: grant.expires_at,
            },
        ]
    );
    assert!(matches!(
        session.service.state().await,
        SessionState::Authenticated { .. }
    ));
}

#[async_std::test]
async fn a_service_that_keeps_deferring_ends_the_session_as_expired() {
    let provider = Provider::new(vec![
        deferred(Duration::from_millis(10)),
        deferred(Duration::from_millis(10)),
        Err(ProviderError::CredentialRejected),
    ]);
    let mut session = session_with(Some(provider.clone())).await;

    let state = session
        .service
        .adopt(sign_in(stale()))
        .await
        .expect("a session");
    let account = account_of(&state);

    let error = session
        .service
        .access()
        .await
        .expect_err("the retry produced no token either");
    assert!(
        matches!(
            error,
            AccountError::Provider(ProviderError::TemporarilyUnavailable(_))
        ),
        "the refusal was {error}"
    );
    assert_eq!(provider.calls(), 2, "core retries once, not forever");

    assert_eq!(
        session.service.state().await,
        SessionState::Expired { account }
    );
    assert_eq!(
        reported(&mut session),
        vec![
            AccountEvent::SignedIn { account },
            AccountEvent::Expired { account },
            AccountEvent::RefreshFailed {
                account,
                kind: AccountEventKind::Unavailable,
            },
        ]
    );

    // The session is over; the credential is not. Only a host signing out takes
    // it, so a host that reaches the identity service again may try once more.
    session
        .vault()
        .load(account, CredentialKind::RefreshToken)
        .await
        .expect("vault read")
        .expect("a failed refresh kept the credential it had");
    let (state, credential) = recorded(&session.db, account).await;
    assert_eq!(state, "expired");
    assert_eq!(
        credential, 1,
        "the record lost a credential core still holds"
    );
    assert_no_credential(&session.db).await;

    let error = session
        .service
        .access()
        .await
        .expect_err("an expired session may be renewed again");
    assert!(
        matches!(
            error,
            AccountError::Provider(ProviderError::CredentialRejected)
        ),
        "the refusal was {error}"
    );
    // The retry says what it did, without reporting the same expiry twice.
    assert_eq!(
        reported(&mut session),
        vec![AccountEvent::RefreshFailed {
            account,
            kind: AccountEventKind::Rejected,
        }]
    );
    assert_eq!(
        session.service.state().await,
        SessionState::Expired { account }
    );
}

#[async_std::test]
async fn a_rejected_credential_expires_the_session_without_a_retry() {
    let provider = Provider::new(vec![Err(ProviderError::CredentialRejected)]);
    let mut session = session_with(Some(provider.clone())).await;

    let state = session
        .service
        .adopt(sign_in(stale()))
        .await
        .expect("a session");
    let account = account_of(&state);

    let error = session
        .service
        .access()
        .await
        .expect_err("the identity service refused the credential");
    assert!(
        matches!(
            error,
            AccountError::Provider(ProviderError::CredentialRejected)
        ),
        "the refusal was {error}"
    );
    assert_eq!(provider.calls(), 1, "a refusal is not retried");

    assert_eq!(
        session.service.state().await,
        SessionState::Expired { account }
    );
    assert_eq!(
        reported(&mut session),
        vec![
            AccountEvent::SignedIn { account },
            AccountEvent::Expired { account },
            AccountEvent::RefreshFailed {
                account,
                kind: AccountEventKind::Rejected,
            },
        ]
    );
    session
        .vault()
        .load(account, CredentialKind::RefreshToken)
        .await
        .expect("vault read")
        .expect("a refused credential is kept until the host signs out");
    assert_eq!(recorded(&session.db, account).await.1, 1);
    assert_no_credential(&session.db).await;
}

#[async_std::test]
async fn a_provider_answer_that_is_not_a_usable_session_is_refused() {
    let not_a_session = Ok(SessionUpdate {
        profile: profile(PLAYER),
        kind: SessionKind::Expired,
        access: Some(SecretString::new(RENEWED)),
        access_expires_at: Some(comfortable()),
        refresh: None,
    });
    let no_token = Ok(SessionUpdate {
        profile: profile(PLAYER),
        kind: SessionKind::Authenticated,
        access: None,
        access_expires_at: Some(comfortable()),
        refresh: None,
    });
    // A token that was already over is the credential's own failure, however the
    // service packaged it.
    let already_over = answer(Utc::now() - ChronoDuration::seconds(60), None);
    let expected = [
        AccountEventKind::Unavailable,
        AccountEventKind::Unavailable,
        AccountEventKind::Rejected,
    ];

    for (index, reply) in [not_a_session, no_token, already_over]
        .into_iter()
        .enumerate()
    {
        let provider = Provider::new(vec![reply]);
        let mut session = session_with(Some(provider.clone())).await;
        let state = session
            .service
            .adopt(sign_in(stale()))
            .await
            .expect("a session");
        let account = account_of(&state);

        let error = session
            .service
            .access()
            .await
            .expect_err("an unusable answer is not a renewed session");
        let kind = match error {
            AccountError::Provider(ProviderError::Transport(reason)) => {
                assert!(
                    !reason.contains(RENEWED) && !reason.contains(REFRESH),
                    "the refusal repeated a credential: {reason}"
                );

                AccountEventKind::Unavailable
            }
            AccountError::Provider(ProviderError::CredentialRejected) => AccountEventKind::Rejected,
            other => panic!("a provider answer is refused as a provider failure: {other}"),
        };
        assert_eq!(kind, expected[index], "answer {index}");

        assert_eq!(
            session.service.state().await,
            SessionState::Expired { account }
        );
        let events = reported(&mut session);
        assert_eq!(
            events,
            vec![
                AccountEvent::SignedIn { account },
                AccountEvent::Expired { account },
                AccountEvent::RefreshFailed {
                    account,
                    kind: expected[index],
                },
            ],
            "answer {index} reached the bus as {events:?}"
        );
        assert_eq!(provider.calls(), 1, "answer {index} was retried");
    }
}

#[async_std::test]
async fn a_provider_answer_for_another_account_is_refused_and_never_recorded() {
    let provider = Provider::new(vec![Ok(SessionUpdate {
        profile: profile("someone-elses-account"),
        kind: SessionKind::Authenticated,
        access: Some(SecretString::new(RENEWED)),
        access_expires_at: Some(comfortable()),
        refresh: Some(SecretString::new(ROTATED)),
    })]);
    let mut session = session_with(Some(provider.clone())).await;

    let state = session
        .service
        .adopt(sign_in(stale()))
        .await
        .expect("a session");
    let account = account_of(&state);

    let error = session
        .service
        .access()
        .await
        .expect_err("core does not follow a provider to another account");
    assert!(
        matches!(error, AccountError::Provider(ProviderError::Transport(_))),
        "the refusal was {error}"
    );

    let known: Vec<String> = sqlx::query_scalar("SELECT external_ref FROM accounts")
        .fetch_all(&session.db.pool)
        .await
        .expect("account rows");
    assert_eq!(
        known,
        vec![PLAYER.to_string()],
        "another account was recorded"
    );
    assert_eq!(
        session.service.state().await,
        SessionState::Expired { account }
    );
    assert_eq!(
        reported(&mut session),
        vec![
            AccountEvent::SignedIn { account },
            AccountEvent::Expired { account },
            AccountEvent::RefreshFailed {
                account,
                kind: AccountEventKind::Unavailable,
            },
        ]
    );
    assert_no_credential(&session.db).await;
}

#[async_std::test]
async fn a_token_that_arrives_after_a_sign_out_claims_no_session() {
    let (entered_tx, entered) = async_channel::bounded(1);
    let (release_tx, release) = async_channel::bounded(1);
    let provider = Arc::new(HeldProvider {
        entered: entered_tx,
        release,
        reply: match answer(comfortable(), Some(ROTATED)) {
            Ok(reply) => reply,
            Err(error) => panic!("a fixture answer cannot fail: {error}"),
        },
        asked: BlockingMutex::new(0),
    });
    let mut session = session_with(Some(provider.clone())).await;

    let state = session
        .service
        .adopt(sign_in(stale()))
        .await
        .expect("a session");
    let account = account_of(&state);

    let service = Arc::clone(&session.service);
    let renewal = async_std::task::spawn(async move { service.access().await });
    entered.recv().await.expect("the provider was asked");

    session.service.sign_out().await.expect("sign out");
    release_tx.send(()).await.expect("release the provider");

    let error = renewal
        .await
        .expect_err("a token for a session that is gone claims nothing");
    assert!(
        matches!(error, AccountError::AccountMismatch { expected, found: None }
            if expected == account),
        "the refusal was {error}"
    );

    assert_eq!(session.service.state().await, SessionState::Anonymous);
    assert_eq!(
        reported(&mut session),
        vec![
            AccountEvent::SignedIn { account },
            AccountEvent::SignedOut { account },
        ],
        "a late token claimed a session"
    );
    assert!(
        session
            .vault()
            .load(account, CredentialKind::RefreshToken)
            .await
            .expect("vault read")
            .is_none(),
        "a sign-out left a credential behind"
    );
    assert_no_credential(&session.db).await;
}

#[async_std::test]
async fn a_credential_the_vault_refuses_to_rotate_ends_the_session_expired() {
    let vault = Arc::new(SecondRefusal {
        store: MemoryVault::default(),
        stores: BlockingMutex::new(0),
    });
    let provider = Provider::new(vec![answer(comfortable(), Some(ROTATED))]);
    let mut session = session_backed(vault, Some(provider.clone())).await;

    let state = session
        .service
        .adopt(sign_in(stale()))
        .await
        .expect("a session");
    let account = account_of(&state);

    let error = session
        .service
        .access()
        .await
        .expect_err("a session core cannot renew is not one core holds");
    assert!(
        matches!(error, AccountError::Vault(VaultError::Denied { .. })),
        "the refusal was {error}"
    );

    assert_eq!(
        session.service.state().await,
        SessionState::Expired { account }
    );
    assert_eq!(
        reported(&mut session),
        vec![
            AccountEvent::SignedIn { account },
            AccountEvent::Expired { account },
        ],
        "a rotation that never landed was reported as a renewed session"
    );
    assert_no_credential(&session.db).await;
    session.close().await;
}

#[async_std::test]
async fn shutdown_waits_for_the_renewal_it_started() {
    let (entered_tx, entered) = async_channel::bounded(1);
    let (release_tx, release) = async_channel::bounded(1);
    let provider = Arc::new(HeldProvider {
        entered: entered_tx,
        release,
        reply: match answer(stale(), None) {
            Ok(reply) => reply,
            Err(error) => panic!("a fixture answer cannot fail: {error}"),
        },
        asked: BlockingMutex::new(0),
    });
    let session = session_with(Some(provider.clone())).await;

    session
        .service
        .adopt(sign_in(stale()))
        .await
        .expect("a session");

    let service = Arc::clone(&session.service);
    let pending = async_std::task::spawn(async move { service.access().await });
    entered.recv().await.expect("the provider was asked");

    let tasks = session.operations.tasks.clone();
    let mut shutdown = Box::pin(tasks.shutdown());
    assert!(
        futures::poll!(&mut shutdown).is_pending(),
        "shutdown walked past a renewal that was still running"
    );

    release_tx.send(()).await.expect("release the provider");
    let results = shutdown.await;
    let worker = results
        .iter()
        .find(|result| result.name == "account token refresh")
        .expect("shutdown did not await the token refresh");
    assert!(worker.error.is_none(), "{worker:?}");

    let grant = pending
        .await
        .expect("the renewal answered the caller that asked for it");
    assert_eq!(grant.token, SecretString::new(RENEWED));

    // Admission is sealed: the same call now reports the shutdown instead of
    // starting work shutdown has already promised to wait for.
    let error = session
        .service
        .access()
        .await
        .expect_err("no renewal is admitted after shutdown");
    assert!(
        matches!(error, AccountError::Task(TaskError::ShuttingDown)),
        "the refusal was {error}"
    );
    assert_eq!(provider.calls(), 1, "shutdown asked the provider again");
}

#[async_std::test]
async fn a_host_that_renews_on_its_own_side_keeps_the_token_it_was_given() {
    let mut session = session_with(None).await;
    let expires_at = stale();

    let state = session
        .service
        .adopt(sign_in(expires_at))
        .await
        .expect("a session with a token inside the margin");
    let account = account_of(&state);

    // No provider: core has nothing to ask, so a token it cannot renew is still
    // the session's own until that token is over.
    let grant = session
        .service
        .access()
        .await
        .expect("the host's own token");
    assert_eq!(grant.token, SecretString::new(ACCESS));
    assert_eq!(grant.expires_at, expires_at);
    assert_eq!(
        session.service.state().await,
        SessionState::Authenticated {
            account,
            expires_at,
        }
    );
    assert_eq!(
        reported(&mut session),
        vec![AccountEvent::SignedIn { account }]
    );

    // A token that is over with nothing to renew it with is an expired session.
    session
        .service
        .adopt(SessionUpdate {
            profile: profile(PLAYER),
            kind: SessionKind::Expired,
            access: None,
            access_expires_at: None,
            refresh: None,
        })
        .await
        .expect("an expiry the host reported");
    assert_eq!(
        reported(&mut session),
        vec![AccountEvent::Expired { account }],
        "the host's expiry was not reported once"
    );

    let error = session
        .service
        .access()
        .await
        .expect_err("nothing here can mint a token");
    assert!(
        matches!(error, AccountError::Transition { from, reason, .. }
            if from == SessionKind::Expired
                && reason == "this session holds no live access token"),
        "the refusal was {error}"
    );
    assert!(
        reported(&mut session).is_empty(),
        "an expiry was reported a second time"
    );
}

#[async_std::test]
async fn a_renewal_logs_accounts_and_lengths_never_credentials() {
    // The process-wide capture from `account::tests`: the renewal worker runs on
    // a task this test does not poll, and a thread-local subscriber would see
    // only the half of the renewal that this thread waits on.
    let capture = capture();
    let started = capture.fields().len();

    let provider = Provider::new(vec![answer(comfortable(), Some(ROTATED))]);
    let session = session_with(Some(provider)).await;
    session
        .service
        .adopt(sign_in(stale()))
        .await
        .expect("a session with a token about to be over");
    session
        .service
        .access()
        .await
        .expect("a renewed token and a rotated credential");
    session.close().await;

    let refusing = Provider::new(vec![Err(ProviderError::CredentialRejected)]);
    let session = session_with(Some(refusing)).await;
    session
        .service
        .adopt(sign_in(stale()))
        .await
        .expect("a session");
    session
        .service
        .access()
        .await
        .expect_err("a credential the identity service refused");

    let fields = capture.fields();
    let fields = &fields[started..];
    assert!(
        fields.iter().any(|field| field.starts_with("account=")),
        "a renewal logged nothing about itself: {fields:?}"
    );
    assert!(
        fields
            .iter()
            .any(|field| field.starts_with("credential_len=")),
        "a stored credential was not reported by length: {fields:?}"
    );

    for field in fields {
        for secret in [ACCESS, RENEWED, REFRESH, ROTATED] {
            assert!(
                !field.contains(secret),
                "a tracing field carried a credential: {field}"
            );
        }
    }
}
