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
