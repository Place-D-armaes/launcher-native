use serde::Deserialize;
use std::{collections::HashMap, time::Duration};
use thiserror::Error;

pub mod args;
pub mod arguments;
pub(crate) mod gate;
pub mod identity;
#[cfg(test)]
mod identity_tests;
pub(crate) mod natives;
pub(crate) mod prepare;
pub(crate) mod resolved;
pub(crate) mod servers_dat;
pub mod traits;

/// How much ticket life a launch must still have immediately before spawning.
pub(crate) const SPAWN_MARGIN: Duration = Duration::from_secs(10);

#[derive(Debug, Error)]
pub enum LaunchError {
    #[error(transparent)]
    Arguments(#[from] arguments::ArgumentError),

    #[error("invalid server address: {0:?}")]
    Server(String),

    #[error("launch ticket expired before spawn ({0} s remaining)")]
    TicketExpired(i64),

    #[error("launch ticket expires in {0} s: too little time to spawn the client")]
    TicketTooClose(i64),

    #[error("classpath contains the platform path separator: {0}")]
    ClasspathSeparator(String),

    #[error("classpath is not valid unicode")]
    ClasspathNotUnicode,

    #[error("no java runtime selected")]
    JavaRuntimeMissing,

    #[error("Java {actual} is incompatible with this profile (supported majors: {supported:?}, allow newer: {allow_newer})")]
    IncompatibleJavaVersion {
        actual: u32,
        supported: Vec<u32>,
        allow_newer: bool,
    },

    #[error("Java architecture {actual} is incompatible with host architecture {host}")]
    IncompatibleJavaArchitecture { actual: String, host: &'static str },

    #[error("no version manifest provided")]
    ManifestMissing,

    #[error("failed to spawn java process: {0}")]
    Spawn(#[source] std::io::Error),

    #[error("failed to extract natives: {0}")]
    Natives(#[source] std::io::Error),

    #[error("could not retain runtime libraries: {0}")]
    Retention(#[source] std::io::Error),
}

#[derive(Deserialize, Debug)]
pub struct ClientOptions {
    pub classpath: Vec<String>,
    pub main_class: String,
    pub game_args: HashMap<String, String>,
}
