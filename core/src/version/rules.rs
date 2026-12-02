use crate::utils::platform::{Arch, HostPlatform, Os};
use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
};
use thiserror::Error;

const MAX_REGEX_PATTERN_BYTES: usize = 256;
const MAX_REGEX_SIZE_BYTES: usize = 64 * 1024;
const MAX_REGEX_CACHE_ENTRIES: usize = 128;

#[derive(Debug, Error)]
pub enum RuleError {
    #[error("invalid rule: {0}")]
    Json(#[from] serde_json::Error),

    #[error("invalid OS version regex: {0}")]
    Regex(#[from] regex::Error),

    #[error("unsupported rule action: {0}")]
    UnsupportedAction(String),
}

type Result<T> = std::result::Result<T, RuleError>;

/// Per-library source marker; Mojang OS rules retain their original semantics.
pub(crate) const PRISM_RULES: &str = "_sonata_prism_rules";

pub struct RuleContext<'a> {
    pub os: &'a str,
    pub arch: &'a str,
    pub os_version: &'a str,
    pub features: HashMap<String, bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    action: String,
    os: Option<RuleOs>,
    features: Option<HashMap<String, bool>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleOs {
    name: Option<String>,
    arch: Option<String>,
    version: Option<String>,
}

impl RuleContext<'static> {
    pub fn host() -> Self {
        let platform = HostPlatform::current();
        Self {
            os: match platform.os {
                Os::MacOs => "osx",
                other => other.name(),
            },
            arch: platform.arch.name(),
            os_version: platform.os_version(),
            features: HashMap::new(),
        }
    }
}

pub(crate) fn prism_classifier(context: &RuleContext<'_>) -> String {
    let arch = match Arch::parse(context.arch) {
        Arch::Aarch64 => "arm64",
        Arch::Arm => "arm32",
        other => other.name(),
    };
    format!("{}-{arch}", context.os)
}

pub(crate) fn prism_os_matches(name: &str, context: &RuleContext<'_>) -> bool {
    name == prism_classifier(context)
        || (matches!(Arch::parse(context.arch), Arch::X86 | Arch::X86_64) && name == context.os)
}

fn compile_version_regex(pattern: &str) -> Result<Regex> {
    if pattern.len() > MAX_REGEX_PATTERN_BYTES {
        return Err(RuleError::Regex(regex::Error::Syntax(
            "OS version regex exceeds maximum length".into(),
        )));
    }
    static CACHE: OnceLock<Mutex<HashMap<String, Regex>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(regex) = guard.get(pattern) {
            return Ok(regex.clone());
        }
    }
    let regex = RegexBuilder::new(pattern)
        .size_limit(MAX_REGEX_SIZE_BYTES)
        .dfa_size_limit(MAX_REGEX_SIZE_BYTES)
        .build()?;
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= MAX_REGEX_CACHE_ENTRIES {
            guard.clear();
        }
        guard.insert(pattern.to_owned(), regex.clone());
    }
    Ok(regex)
}

fn matches_rule(rule: &Rule, context: &RuleContext<'_>, prism: bool) -> Result<bool> {
    if let Some(os) = &rule.os {
        if os.name.as_deref().is_some_and(|name| {
            if prism {
                !prism_os_matches(name, context)
            } else {
                name != context.os
            }
        }) {
            return Ok(false);
        }

        if os
            .arch
            .as_deref()
            .is_some_and(|arch| Arch::parse(arch) != Arch::parse(context.arch))
        {
            return Ok(false);
        }

        if let Some(pattern) = &os.version {
            let regex = compile_version_regex(pattern)?;

            if !regex.is_match(context.os_version) {
                return Ok(false);
            }
        }
    }

    if let Some(features) = &rule.features {
        if !features
            .iter()
            .all(|(key, expected)| context.features.get(key).copied().unwrap_or(false) == *expected)
        {
            return Ok(false);
        }
    }

    Ok(true)
}

pub fn rules_allow(values: &[Value], context: &RuleContext<'_>) -> Result<bool> {
    evaluate(values, context, false)
}

pub(crate) fn prism_rules_allow(values: &[Value], context: &RuleContext<'_>) -> Result<bool> {
    evaluate(values, context, true)
}

fn evaluate(values: &[Value], context: &RuleContext<'_>, prism: bool) -> Result<bool> {
    if values.is_empty() {
        return Ok(true);
    }

    let mut allowed = false;

    for value in values {
        let rule: Rule = serde_json::from_value(value.clone())?;

        let action = match rule.action.as_str() {
            "allow" => true,
            "disallow" => false,
            other => return Err(RuleError::UnsupportedAction(other.into())),
        };

        if matches_rule(&rule, context, prism)? {
            allowed = action;
        }
    }

    Ok(allowed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn install_uses_the_same_host_version_and_aliases_as_launch() {
        let install = crate::instance::download::artifacts::host();
        let launch = RuleContext::host();
        assert_eq!(
            (install.os, install.arch, install.os_version),
            (launch.os, launch.arch, launch.os_version)
        );
        #[cfg(target_os = "linux")]
        if let Ok(release) = std::fs::read_to_string("/proc/sys/kernel/osrelease") {
            assert_eq!(install.os_version, release.trim());
        }

        let x86 = RuleContext {
            arch: "i586",
            ..launch
        };
        assert!(rules_allow(&[json!({"action": "allow", "os": {"arch": "i386"}})], &x86,).unwrap());
    }

    #[test]
    fn malformed_rules_unknown_actions_and_invalid_regex_are_distinct() {
        let context = RuleContext {
            os: "linux",
            arch: "x86_64",
            os_version: "6.12",
            features: HashMap::new(),
        };
        assert!(matches!(
            rules_allow(&[json!({"action": "allow", "unknown": true})], &context),
            Err(RuleError::Json(_))
        ));
        assert!(matches!(
            rules_allow(&[json!({"action": "unknown"})], &context),
            Err(RuleError::UnsupportedAction(action)) if action == "unknown"
        ));
        assert!(matches!(
            rules_allow(
                &[json!({"action": "allow", "os": {"version": "["}})],
                &context
            ),
            Err(RuleError::Regex(_))
        ));
    }
}
