//! A credential value that carries its length but never its bytes.
//!
//! Core receives tokens from a host and hands them back for transmission.
//! Every such value is a `SecretString`, so no log line, error text, or
//! debug dump can render it: tracing fields report `len()`, and the only
//! way to reach the bytes is [`SecretString::expose`], which is meant for
//! the transport that needs them.
//!
//! Deliberately absent: `Display`, `Serialize`/`Deserialize`, `Hash`,
//! `Deref`, `AsRef<str>`, and `From<SecretString> for String`.
//!
//! ```rust
//! let secret = sonata_launcher_core::utils::secret::SecretString::new("hunter2");
//! assert!(!format!("{secret:?}").contains("hunter2"));
//! assert_eq!(secret.len(), 7);
//! assert!(!secret.is_empty());
//! assert!(secret.expose() == "hunter2");
//! ```
//!
//! No `Display`, so a secret cannot be interpolated into a message:
//! ```compile_fail
//! let secret = sonata_launcher_core::utils::secret::SecretString::new("hunter2");
//! let rendered = format!("{secret}");
//! let _ = rendered;
//! ```
//! No `From<SecretString> for String`:
//! ```compile_fail
//! let secret = sonata_launcher_core::utils::secret::SecretString::new("hunter2");
//! let _: String = secret.into();
//! ```
//! No `AsRef<str>`:
//! ```compile_fail
//! fn borrow<T: AsRef<str>>(value: T) -> usize {
//!     value.as_ref().len();
//!     0
//! }
//!
//! fn bypass(secret: sonata_launcher_core::utils::secret::SecretString) {
//!     borrow(secret);
//! }
//! ```
//! No `Deref`:
//! ```compile_fail
//! fn bypass(secret: sonata_launcher_core::utils::secret::SecretString) {
//!     let text: &str = &secret;
//!     let _ = text.len();
//! }
//! ```
//! No `Serialize`:
//! ```compile_fail
//! fn bypass(secret: &sonata_launcher_core::utils::secret::SecretString) {
//!     let _ = serde_json::to_string(secret);
//! }
//! ```
//! No `Deserialize`:
//! ```compile_fail
//! fn bypass() {
//!     let _ = serde_json::from_str::<sonata_launcher_core::utils::secret::SecretString>("\"hunter2\"");
//! }
//! ```
use std::fmt::{self, Debug, Formatter};

/// A value that must be transmitted or dropped, never observed.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The only accessor: transmit it, never log it.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Safe to log: it describes the value without carrying it.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Debug for SecretString {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        write!(formatter, "SecretString(<redacted {} bytes>)", self.len())
    }
}

impl Drop for SecretString {
    /// Overwrites the bytes this value owns.
    ///
    /// This is best-effort, not a guarantee: a clone, the allocator, or the
    /// platform may hold copies of the same bytes elsewhere, and a compiler
    /// free to reorder the write to dead memory may skip it. What it does
    /// buy is that this allocation stops holding a readable credential.
    fn drop(&mut self) {
        scrub(&mut self.0);
    }
}

fn scrub(value: &mut String) {
    // SAFETY: `as_mut_vec` exposes the backing bytes of a `String`, and no
    // reallocation happens while the slice lives. NUL bytes are valid UTF-8,
    // so the `String` invariant the destructor relies on is preserved.
    let bytes = unsafe { value.as_mut_vec() };
    bytes.fill(0);
}

#[cfg(test)]
mod tests {
    use super::{scrub, SecretString};
    use std::fmt::Debug;
    use std::sync::{Arc, Mutex};
    use tracing::{
        field::{Field, Visit},
        Event, Subscriber,
    };
    use tracing_subscriber::{layer::Context, layer::Layer, layer::SubscriberExt, registry};

    const TOKEN: &str = "credential-value-that-must-not-travel";

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<String>>>);

    impl Capture {
        fn fields(&self) -> Vec<String> {
            self.0.lock().expect("capture lock").clone()
        }
    }

    impl<S: Subscriber> Layer<S> for Capture {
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

                fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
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

    #[test]
    fn debug_renders_a_redacted_form() {
        let secret = SecretString::new(TOKEN);
        let rendered = format!("{secret:?}");

        assert_eq!(
            rendered,
            format!("SecretString(<redacted {} bytes>)", TOKEN.len())
        );
        assert!(!rendered.contains(TOKEN));
    }

    #[test]
    fn empty_and_length_accessors_describe_the_value() {
        assert!(SecretString::new("").is_empty());
        assert_eq!(SecretString::new("").len(), 0);

        let secret = SecretString::new(TOKEN);
        assert!(!secret.is_empty());
        assert_eq!(secret.len(), TOKEN.len());
        assert!(secret.expose() == TOKEN, "expose() must return the value");
    }

    #[test]
    fn equality_and_clone_keep_the_value_without_rendering_it() {
        let secret = SecretString::new(TOKEN);

        assert_eq!(secret, secret.clone());
        assert_ne!(secret, SecretString::new("another"));
        assert_eq!(format!("{:?}", secret.clone()), format!("{secret:?}"));
    }

    #[test]
    fn drop_scrubs_the_bytes_this_value_owns() {
        let mut value = String::from(TOKEN);
        let length = value.len();

        scrub(&mut value);

        assert_eq!(value.len(), length);
        assert!(value.bytes().all(|byte| byte == 0));
    }

    #[test]
    fn tracing_fields_carry_length_and_never_the_value() {
        let capture = Capture::default();
        let secret = SecretString::new(TOKEN);

        tracing::subscriber::with_default(registry().with(capture.clone()), || {
            tracing::info!(credential_len = secret.len(), "storing credential");
            tracing::debug!(credential = ?secret, "credential is in scope");
        });

        let fields = capture.fields();
        assert!(fields
            .iter()
            .any(|field| field == &format!("credential_len={}", TOKEN.len())));
        assert!(fields
            .iter()
            .any(|field| field
                == &format!("credential=SecretString(<redacted {} bytes>)", TOKEN.len())));
        for field in &fields {
            assert!(!field.contains(TOKEN), "a tracing field carried the secret");
        }
    }
}
