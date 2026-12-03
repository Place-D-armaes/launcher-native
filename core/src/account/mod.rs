//! Accounts, sessions, and where a credential is kept.
//!
//! Core models *what* a session is — a profile, a session kind, a state
//! machine — and never the protocol that produced it. A host resolves login and
//! second factor on its own side and hands core one `SessionUpdate`; when core
//! renews an access token itself it does so through the identity provider that
//! host configured. The refresh credential goes to the OS credential store; the
//! access token lives only in this process.
pub mod error;
pub mod event;
pub(crate) mod lifecycle;
pub mod model;
pub mod provider;
pub(crate) mod registry;
pub mod service;
pub(crate) mod storage;
pub mod vault;

#[cfg(test)]
mod tests;
