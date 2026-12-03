//! Accounts, sessions, and where a credential is kept.
//!
//! Core models *what* a session is — a profile, a session kind, a state
//! machine — and never the protocol that produced it. A host resolves
//! login, second factor, or refresh on its own side and hands core one
//! `SessionUpdate`. The refresh token goes to the OS credential store; the
//! access token lives only in this process.
pub mod error;
pub mod event;
pub mod model;
pub(crate) mod registry;
pub mod service;
pub(crate) mod storage;
pub mod vault;

#[cfg(test)]
mod tests;
