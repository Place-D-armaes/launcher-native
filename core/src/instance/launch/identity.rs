//! Who is launching, and with what session.
//!
//! The launcher core owns the *shape* of an identity, not how a host obtains
//! one. `LaunchIdentity::default()` is exactly the offline `Player` launch the
//! unified launcher has always produced; a project launcher supplies a ticket,
//! the account's UUID, an expiry and, optionally, the server to join. The access
//! ticket is a [`SecretString`]: it reaches argv and nothing else.
//!
//! Expiry lives here rather than in the service so the two checks that matter —
//! before reserving an instance and immediately before spawning — read the same
//! clock and compare the same instant. Core never refreshes a ticket and never
//! retries a spawn; those are host decisions after `InstanceEvent::LaunchFailed`.

use std::{collections::HashMap, fmt, time::Duration};

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::{
    instance::launch::{args::offline_uuid, LaunchError},
    utils::secret::SecretString,
    version::rules::RuleContext,
};

/// The server a game session asks the client to join.
#[derive(Clone, PartialEq, Eq)]
pub struct ServerTarget {
    host: String,
    port: u16,
    name: Option<String>,
}

impl ServerTarget {
    /// A host a client can be told to connect to: non-empty, and free of
    /// whitespace and control characters that would split or hide an argument.
    pub fn new(host: impl Into<String>, port: u16) -> Result<Self, LaunchError> {
        let host = host.into();
        if host.is_empty()
            || host
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
        {
            return Err(LaunchError::Server(host));
        }
        Ok(Self {
            host,
            port,
            name: None,
        })
    }

    /// Attaches a display name used when registering the server in `servers.dat`.
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        let name = name.into();
        let trimmed = name.trim();
        if !trimmed.is_empty() && !trimmed.chars().any(char::is_control) {
            self.name = Some(trimmed.to_owned());
        }
        self
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// `host:port`, with brackets around an IPv6 literal.
    pub fn address(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

impl fmt::Debug for ServerTarget {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ServerTarget")
            .field("host", &self.host)
            .field("port", &self.port)
            .finish()
    }
}

/// A player's identity for one launch.
#[derive(Clone)]
pub struct LaunchIdentity {
    username: String,
    uuid: Uuid,
    access: Option<SecretString>,
    server: Option<ServerTarget>,
    expires_at: Option<DateTime<Utc>>,
}

impl LaunchIdentity {
    /// The identity today's launcher already assembles: the name `Player`, the
    /// offline UUID derived from it, no ticket and no expiry.
    pub fn offline(username: impl Into<String>) -> Self {
        let username = username.into();
        let uuid = Uuid::parse_str(&offline_uuid(&username))
            .expect("the offline UUID is formatted as a hyphenated UUID");
        Self {
            username,
            uuid,
            access: None,
            server: None,
            expires_at: None,
        }
    }

    /// A project session. `ttl` is measured from now; the ticket is never
    /// rendered, stored plaintext or compared outside argv assembly.
    pub fn ticket(
        username: impl Into<String>,
        uuid: Uuid,
        access: SecretString,
        ttl: Duration,
        server: Option<ServerTarget>,
    ) -> Self {
        let expires_at = chrono::Duration::from_std(ttl)
            .ok()
            .and_then(|ttl| Utc::now().checked_add_signed(ttl));
        Self {
            username: username.into(),
            uuid,
            access: Some(access),
            server,
            expires_at,
        }
    }

    pub fn username(&self) -> &str {
        &self.username
    }

    pub fn uuid(&self) -> Uuid {
        self.uuid
    }

    pub(crate) fn access_secret(&self) -> Option<&SecretString> {
        self.access.as_ref()
    }

    pub fn server(&self) -> Option<&ServerTarget> {
        self.server.as_ref()
    }

    /// Whether the session ticket is past its expiry. An identity without an
    /// expiry — the offline default — never expires.
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        self.expires_at.is_some_and(|expires_at| now >= expires_at)
    }

    /// Time left before expiry, or `None` when no expiry was stated. An expired
    /// ticket answers `None` here; use [`Self::remaining_seconds`] when the
    /// negative value itself is the diagnostic.
    pub fn remaining(&self, now: DateTime<Utc>) -> Option<Duration> {
        self.remaining_seconds(now)
            .and_then(|seconds| u64::try_from(seconds).ok())
            .map(Duration::from_secs)
    }

    pub(crate) fn remaining_seconds(&self, now: DateTime<Utc>) -> Option<i64> {
        self.expires_at
            .map(|expires_at| (expires_at - now).num_seconds())
    }

    pub(crate) fn expires_at(&self) -> Option<DateTime<Utc>> {
        self.expires_at
    }

    /// Fills the placeholders `prepare_command` owns. Quick-play variables are
    /// the manifest's business and are set there, where the manifest
    /// generation is known.
    pub(crate) fn apply(
        &self,
        variables: &mut HashMap<String, String>,
        _context: &mut RuleContext<'_>,
    ) -> Result<(), LaunchError> {
        let access = self
            .access
            .as_ref()
            .map(SecretString::expose)
            .unwrap_or_default();
        variables.insert("auth_player_name".into(), self.username.clone());
        variables.insert("auth_uuid".into(), self.uuid.hyphenated().to_string());
        variables.insert("auth_access_token".into(), access.to_string());
        variables.insert("auth_session".into(), access.to_string());
        Ok(())
    }
}

impl Default for LaunchIdentity {
    fn default() -> Self {
        Self::offline("Player")
    }
}

impl fmt::Debug for LaunchIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LaunchIdentity")
            .field("username", &self.username)
            .field("uuid", &self.uuid)
            .field(
                "access",
                &self.access.as_ref().map(|_| "<redacted>").unwrap_or("none"),
            )
            .field("server", &self.server)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}
