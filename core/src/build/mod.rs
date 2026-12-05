//! Provider-supplied client builds, and what a build says a client directory
//! must contain.
//!
//! A *build* is one complete client a host supplies: a build key, the game
//! version and loader it pins, the Java runtimes it accepts, the exact set of
//! files (path, SHA-256, size) that belong in its client directory, and the
//! folders a sync is allowed to clear. Core models that shape and the mechanism
//! that checks it; the host owns the protocol that produced it.
//!
//! This is not the game manifest. [`crate::instance::download::manifest`]
//! fetches a Minecraft version manifest — launcher-side metadata *about a
//! version*: libraries, assets, main class, arguments — which `instance::init`
//! installs. A [`model::BuildManifest`] is the composition of *a client build*:
//! provider content such as `mods/` and configuration files, the loader and Java
//! the provider requires, and the cleanup rules that make the client directory
//! authoritative. It names a game version (`game_version`) and an
//! [`provider::InstallSource`] points at the manifest that describes it, so the
//! two never substitute for one another.
//!
//! No provider wire shape reaches core: an adapter maps its own DTOs onto these
//! forms, and a signature over a manifest is checked only through a verifier the
//! host explicitly configured ([`verify::ManifestVerification`]).
pub(crate) mod cleanup;
pub mod error;
pub mod event;
pub mod model;
pub mod provider;
pub mod service;
pub(crate) mod storage;
pub(crate) mod sync;
pub mod verify;

#[cfg(test)]
mod cleanup_tests;
#[cfg(test)]
mod provision_tests;
#[cfg(test)]
mod sync_tests;
#[cfg(test)]
mod tests;
