//! Accounts, sessions, and where a credential is kept.
//!
//! Core models *what* a session is — a profile, a session kind, a state
//! machine — and never the protocol that produced it. A host resolves
//! login, second factor, or refresh on its own side and hands core one
//! `SessionUpdate`. The refresh token goes to the OS credential store; the
//! access token lives only in this process.
//!
//! Storage, the registry, the service, and the refresh coordinator belong to
//! the following steps: this module owns forms and mechanisms only.
pub mod error;
pub mod model;
pub mod vault;

#[cfg(test)]
mod tests;
