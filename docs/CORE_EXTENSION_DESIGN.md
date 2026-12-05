# CORE_EXTENSION_DESIGN — core-side extension for a specialized launcher

Design only; no source changed. Verified against `core/` (upstream `6938d1c` + `feat/content-browser`), `docs/API_SPEC.md`, `docs/DECISIONS.md`, `docs/CORE_MAP.md`. Notation: new types derive `Debug, Clone` (`Copy`/`Eq` where noted); errors are `thiserror` enums; async traits are `#[async_trait::async_trait] …: Send + Sync`; `DbResult<T>`/`AccountResult<T>`/`BuildResult<T>` = `std::result::Result<T, XError>`.

## 0. Ground rules
1. **No protocol in core.** No URL path, JSON field name, `status: "Успех"`, or `/api/launcher/modpacks/:id/manifest` shape anywhere in `core/`. Core gains **forms** (`AccountProfile`, `BuildManifest`, `LaunchIdentity`) and **mechanisms** (session state machine, credential vault, manifest verifier, sync engine, identity injection); the app crate implements the `IdentityProvider` / `ManifestProvider` / `ManifestVerifier` adapters.
2. **Naming is not borrowed from the project API.** `modpack/` is rejected: the word comes from the project's URL segment and already means catalog-sourced content inside `instance/content/`. The domain is a provider-supplied complete client build → `core/src/build/`. `account/` keeps the name CORE_MAP §8 gives it.
3. **Reuse, no rewrites.** `instance/download/sync.rs`, `utils/download`, `utils/object_store`, `utils/files/directory`, `instance/init`, `java/`, `modloader/` stay as-is; only `instance/launch/resolved.rs` and `utils/download/mod.rs` receive a non-additive edit, each justified below.
4. **Inversion pattern** = `java/managed/registrar.rs::RuntimeRegistrar`: a narrow `pub(crate)` trait defined by the owning subsystem and implemented by the other side. **Back-compat is a test**, not a promise (§F).
5. **Verified facts this design leans on.** No exhaustive `match` on `OperationStage`, `OperationSubject` or `CoreEvent` exists in `core/src`/`core/tests` (`cli/progress.rs:83` is `let … else`) → new arms are compile-safe; `instance/content/index.rs:56` returns early when `!has_registered_mods`, so a build-synced `mods/` (no `instance_content` rows) never enters the inventory path and `ModIndex::before_launch` stays a no-op; `utils/download/stream.rs:198` is already `Stream::copy<D: Digest>` and only `utils/download/mod.rs:233` hardcodes `Sha1` (§B.5); `InstanceRecord`, `NewInstance` and `instance/storage.rs` are **untouched** → no `.sqlx` churn and no consumer breakage.

---

## A. `core/src/account/`

### A.1 `core/src/utils/secret.rs` — new, on the leaf layer so `account`, `instance::launch` and hosts share it with no upward edge
```rust
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);
impl SecretString {
    pub fn new(value: impl Into<String>) -> Self;
    /// The only accessor: transmit it, never log it.
    pub fn expose(&self) -> &str;
    pub fn is_empty(&self) -> bool;  pub fn len(&self) -> usize;
}
impl std::fmt::Debug for SecretString {}   impl Drop for SecretString {}   // Debug renders "SecretString(<redacted {len} bytes>)"; Drop is a best-effort zeroize, documented as such
```
Absent on purpose: `Display`, `Serialize`/`Deserialize`, `Hash`, `Deref`, `AsRef<str>`, `From<SecretString> for String`. Tracing fields carry `len`, never the value.

### A.2 Vault — `account/vault.rs`
```rust
pub enum CredentialKind { RefreshToken }
pub type VaultResult<T> = Result<T, VaultError>;
pub enum VaultError {
    #[error("no system credential store is available on this host ({backend})")] NoBackend { backend: &'static str },
    #[error("stored credential for account {account} is corrupt")] Corrupt { account: AccountId },
    #[error("credential store access denied for account {account}")] Denied { account: AccountId },
    #[error(transparent)] Io(#[from] std::io::Error),
}
pub trait CredentialVault {
    async fn store(&self, account: AccountId, kind: CredentialKind, value: &SecretString) -> VaultResult<()>;
    async fn load(&self, account: AccountId, kind: CredentialKind) -> VaultResult<Option<SecretString>>;
    async fn clear(&self, account: AccountId, kind: CredentialKind) -> VaultResult<()>;
    /// Reported by `AccountService::vault_status()`; never used to pick a fallback.
    async fn probe(&self) -> VaultResult<()>;
}
pub struct KeyringVault { service: String }   // "sonata.launcher.account"; pub(crate) fn open(service_id: &str)
#[doc(hidden)] #[derive(Default)] pub struct MemoryVault { /* HashMap<(AccountId, CredentialKind), SecretString> */ }   // fixture, tests only
```
`KeyringVault` wraps `keyring::Entry::new(&service, &account.get().to_string())`; keyring 3.6 is blocking so every call runs inside `task::spawn_blocking`; `keyring::Error::NoEntry → Ok(None)`, an absent platform backend → `NoBackend { backend }` (`"secret-service" | "windows-credential" | "keychain"`), surfaced as `AccountError::Vault(NoBackend)` from every credential-touching method. Core has **no** file/plaintext vault type, so there is nothing to silently fall back to; `MemoryVault` is a fixture the host injects through `Config`.

### A.3 Profile + session state — `account/model.rs`, `account/error.rs`
The app maps `GET /api/me` (`user.id`, `username`, `uuid`, `role`, `donateTier`, `avatar`, `isBanned`, `banReason`) onto these forms; core never sees those names. `#[serde(transparent)] #[sqlx(transparent)] pub struct AccountId(i64)` with `pub fn get(self) -> i64`. `AccountProfile { pub id: AccountId, pub external_ref: String, pub username: String, pub uuid: uuid::Uuid, pub role: String, pub donate_tier: Option<String>, pub avatar_url: Option<String>, pub ban: BanStatus }` — `external_ref` is an opaque provider account reference, `role`/`donate_tier` are opaque strings core only displays. `SessionUpdate { pub profile: AccountProfile, pub kind: SessionKind, pub access: Option<SecretString>, pub access_expires_at: Option<DateTime<Utc>>, pub refresh: Option<SecretString> }` is the one form a host uses to hand a resolved login/2FA/refresh outcome to core: nothing about HTTP, `userId` or `code` reaches core, and `refresh` goes to the vault, never to SQLite.
```rust
pub enum BanStatus { #[default] NotBanned, Banned { reason: Option<String> } }   // opaque role/tier strings stay Strings
pub enum SessionKind { Anonymous, AwaitingSecondFactor, Authenticated, Expired, Blocked }
pub struct AccessGrant { pub token: SecretString, pub expires_at: DateTime<Utc> }
pub enum SessionState {   // SessionState::kind() -> SessionKind
    Anonymous, AwaitingSecondFactor { account: AccountId, expires_at: DateTime<Utc> },
    Authenticated { account: AccountId, expires_at: DateTime<Utc> }, Expired { account: AccountId },
    Blocked { account: AccountId, reason: BanStatus },
}
pub enum AccountError {
    #[error("illegal session transition {from:?} -> {to:?}: {reason}")] Transition { from: SessionKind, to: SessionKind, reason: &'static str },
    #[error("session update names account {expected}, current session is {found:?}")] AccountMismatch { expected: AccountId, found: Option<AccountId> },
    #[error("no stored refresh credential for account {0}")] NoRefreshCredential(AccountId),
    #[error(transparent)] Vault(#[from] VaultError),  #[error(transparent)] Provider(#[from] ProviderError),  #[error(transparent)] Db(#[from] crate::data::db::DbError),  #[error(transparent)] Task(#[from] crate::operations::TaskError),
}
pub type AccountResult<T> = Result<T, AccountError>;
```
Allowed transitions (everything else → `AccountError::Transition`): `Anonymous → AwaitingSecondFactor|Authenticated|Blocked`; `AwaitingSecondFactor → Authenticated|Anonymous|Blocked`; `Authenticated → Expired|Blocked|Anonymous`; `Expired → Authenticated|Blocked|Anonymous`; `Blocked → Anonymous` only.

### A.4 Service — `account/service.rs` + `pub(crate) registry.rs`, `pub(crate) storage.rs`
Private `DbAccountStore` (mirrors `instance/storage.rs`) implements `upsert_profile(&AccountProfile, SessionKind, Option<DateTime<Utc>>, refresh_present: bool) -> DbResult<AccountId>`, `last_profile()`, `profile_by_external_ref(&str)`, `clear_session(AccountId)`. `AccountRegistry` = `Mutex<SessionState>` + last profile + `Option<AccessGrant>`, private exactly like `instance/registry.rs`.
```rust
pub struct AccountService { /* db, registry, vault, store, bus, operations: all private */ }
impl AccountService {
    pub(crate) fn new(db: Arc<Database>, bus: EventBus, operations: Arc<OperationRegistry>, vault: Arc<dyn CredentialVault>) -> Self; // never touches keyring or network
    // live state only: core never claims Authenticated from DB rows alone; a stored credential with no live access token restores `Expired`, never `Authenticated`.
    pub async fn state(&self) -> SessionState;   pub fn profile(&self) -> Option<AccountProfile>;
    pub async fn restore(&self) -> AccountResult<Option<AccountProfile>>;   pub async fn vault_status(&self) -> AccountResult<()>;
    pub async fn adopt(&self, update: SessionUpdate) -> AccountResult<SessionState>;
    pub async fn begin_second_factor(&self, profile: &AccountProfile, ttl: Duration) -> AccountResult<()>;
    pub async fn access(&self) -> AccountResult<AccessGrant>;   pub async fn sign_out(&self) -> AccountResult<()>; // clears access + vault entry
}
```

### A.5 Refresh coordinator — `account/provider.rs`, `pub(crate) account/lifecycle.rs`, `account/event.rs`
```rust
pub enum ProviderError {
    #[error("credential rejected by the identity service")] CredentialRejected,
    #[error("identity service unavailable, retry after {0:?}")] TemporarilyUnavailable(Duration),
    #[error("identity provider transport failure: {0}")] Transport(String),
}
pub trait IdentityProvider {
    /// Host owns the wire protocol; core supplies the stored refresh credential. An expired or revoked credential must map to `CredentialRejected`, never to a transport string.
    async fn refresh(&self, refresh: &SecretString) -> Result<SessionUpdate, ProviderError>; }
// pub(crate) struct RefreshCoordinator; const REFRESH_MARGIN: Duration = Duration::from_secs(30);
// pub(crate) enum RefreshReason { MarginExpired, HostRequested, ProviderRetried }
impl RefreshCoordinator { /* Single-flight: concurrent access() calls await one refresh worker. */
    async fn acquire(&self, reason: RefreshReason) -> AccountResult<AccessGrant>; }
// account/event.rs: bus::CoreEvent::Account(AccountEvent) with From<AccountEvent>
pub enum AccountEvent {
    SignedIn { account: AccountId }, Expired { account: AccountId }, SignedOut { account: AccountId },
    SecondFactorRequired { account: AccountId, expires_at: DateTime<Utc> }, TokenRefreshed { account: AccountId, expires_at: DateTime<Utc> },
    RefreshFailed { account: AccountId, kind: AccountEventKind }, Blocked { account: AccountId, reason: BanStatus },  // kind: Expired | Unavailable | Rejected
    CredentialStoreUnavailable { backend: &'static str },
}
```
The worker is admitted by `operations.tasks.spawn("account token refresh", Some(cancel))`, so `GlobalState::shutdown()` already seals and awaits it. Outcomes: success → `Authenticated` + rotated `vault.store` + `TokenRefreshed`; `TemporarilyUnavailable(d)` → one retry after `d`, then `Expired` + `RefreshFailed`; `CredentialRejected` → `Expired`, access cleared, refresh kept until sign-out.

### A.6 `core/migrations/0017_accounts.sql` (sketch; append-only, `0001..0016` untouched)
`accounts(id INTEGER PRIMARY KEY AUTOINCREMENT, external_ref TEXT NOT NULL UNIQUE, username TEXT NOT NULL, uuid TEXT NOT NULL, role TEXT NOT NULL DEFAULT '', donate_tier TEXT, avatar_url TEXT, banned INTEGER NOT NULL DEFAULT 0, ban_reason TEXT, session_state TEXT NOT NULL DEFAULT 'anonymous', access_expires_at DATETIME, refresh_credential_present INTEGER NOT NULL DEFAULT 0, updated_at DATETIME DEFAULT (datetime('now')))`; `account_challenges(account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE, requested_at DATETIME DEFAULT (datetime('now')), expires_at DATETIME NOT NULL)`. CHECKs: `length(uuid) = 36 AND uuid NOT GLOB '*[^0-9a-f-]*'`; `banned IN (0,1)`; `session_state IN ('anonymous','awaiting_second_factor','authenticated','expired','blocked')`; `refresh_credential_present IN (0,1)`. The access token lives in the process and the refresh token in the OS keyring: **no column here can hold either** — `access_expires_at` is expiry metadata only.

---

## B. `core/src/build/` — provider-supplied client build + sync engine

### B.1 Forms — `build/model.rs`, `build/error.rs`
- `#[derive(Serialize, Deserialize)] pub struct BuildKey(String)` — `[A-Za-z0-9._-]{1,64}`, opaque to core; `pub struct BuildPath(String)` — relative only, rejects absolute paths, `..`, `\`, control chars, empty segments and drive letters; case-fold collisions are detected by the sync pass.
- `BuildFile { pub path: BuildPath, pub sha256: String, pub size: u64, pub url: String }`, `CleanupRule { pub folder: BuildPath, pub strict: bool }`, `BuildTotals { pub files: u64, pub bytes: u64 }`, `ManifestSignature { pub hex: String }` (Ed25519 hex; the only encoding in v1).
- `LoaderRequirement { pub kind: crate::modloader::model::LoaderKind, pub version: String }`; `JavaRequirement { pub majors: Vec<u32>, pub allow_newer: bool }` with `pub fn policy(&self) -> crate::java::policy::JavaPolicy` (1:1 with `JavaPolicy`); `#[derive(Copy, Hash)] pub struct BuildRevision(pub String)` = `sha256(canonical_bytes(..))`, hex(64).
```rust
pub struct BuildManifest {
    pub build: BuildKey, pub game_version: String, pub loader: LoaderRequirement, pub java: JavaRequirement,
    pub files: Vec<BuildFile>, pub cleanup: Vec<CleanupRule>, pub totals: BuildTotals, pub generated_at: DateTime<Utc>, pub signature: Option<ManifestSignature>,
}
impl BuildManifest {
    /// Unskippable structural validation the adapter cannot bypass: digest shape, duplicate or colliding paths,
    /// totals mismatch, empty file list, invalid loader/version pair.
    pub fn validate(&self) -> BuildResult<()>;   pub fn revision(&self) -> BuildRevision; }
// BuildError: VerifierNotConfigured, RequirementChanged { instance, expected, found }, DirConflict { instance },
// Verify(VerifyError), Sync(String), NotFound(BuildKey), #[from] DbError, #[from] TaskError
```

### B.2 Verification — `build/verify.rs` (explicit choice only)
```rust
pub enum ManifestVerification { Unverified, Ed25519 { public_key_hex: String } }   // data carried by Config
pub enum VerifyError {
    #[error("manifest signature is invalid for build {build}")] Invalid { build: BuildKey },
    #[error("manifest carries no signature")] SignatureMissing { build: BuildKey },
    #[error("configured public key is invalid: {0}")] Key(String),
}
pub trait ManifestVerifier { async fn verify(&self, manifest: &BuildManifest) -> Result<VerifiedManifest, VerifyError>; }
pub struct Unverified;   pub struct Ed25519Verifier { public_key: [u8; 32] }   // Unverified is always Ok; Ed25519Verifier::from_hex(&str) -> Result<Self, VerifyError>
pub struct VerifiedManifest(BuildManifest);   // type-state: only a ManifestVerifier makes one; ::manifest() -> &BuildManifest
pub(crate) fn canonical_bytes(manifest: &BuildManifest) -> Vec<u8>;  // fixed field order; files sorted by path
// bytes, sha256+size only; URLs excluded; generated_at as RFC3339 UTC; no whitespace variance
```
`Config.manifest_verification: Option<ManifestVerification>`; `None` (what `Config::init()` keeps) fails every build entry point with `BuildError::VerifierNotConfigured`, so `Unverified` is always an explicit host act, never a silent default.

### B.3 Provider port — `build/provider.rs`
```rust
pub trait ManifestProvider {
    /// Core performs no manifest request: the adapter fetches, maps its own DTOs, and returns a normalized
    /// BuildManifest (signature included). `install_source` says where the game/loader plumbing (libraries,
    /// assets, processors) comes from and feeds the existing NewInstance::{manifest_url, meta_provider} pair.
    async fn manifest(&self, build: &BuildKey) -> Result<BuildManifest, ProviderError>;   async fn install_source(&self, manifest: &BuildManifest) -> Result<InstallSource, ProviderError>;
}
pub struct InstallSource { pub meta_provider: crate::version::provider::MetaProvider, pub manifest_url: String }
pub struct StaticManifestProvider(pub BuildManifest);   // hosts/tests that already hold a manifest
```

### B.4 Engine — `build/service.rs`, `pub(crate) sync.rs`, `pub(crate) cleanup.rs`, `pub(crate) storage.rs`
```rust
pub enum SyncState { Missing, Stale, Syncing, Verified }
pub struct BuildInstallation { pub instance: InstanceId, pub build: BuildKey, pub revision: BuildRevision, pub state: SyncState,
    pub verified_files: u64, pub verified_bytes: u64, pub synced_at: Option<DateTime<Utc>> }
#[derive(Default)] pub struct SyncReport { pub revision: BuildRevision, pub removed_files: usize, pub already_verified: usize, pub downloaded: usize, pub bytes: u64 }
pub struct SyncStatus { pub state: SyncState, pub revision: Option<BuildRevision>, pub current_revision: Option<BuildRevision> }
pub trait BuildStore {   // pub(crate) struct DbBuildStore
    async fn attach(&self, instance: InstanceId, manifest: &BuildManifest) -> DbResult<()>;
    async fn installation(&self, instance: InstanceId) -> DbResult<Option<BuildInstallation>>;   async fn list(&self) -> DbResult<Vec<BuildInstallation>>;
    async fn begin_sync(&self, instance: InstanceId, revision: &BuildRevision, manifest_sha256: &str) -> DbResult<()>;
    async fn record_verified(&self, build: &BuildKey, files: &[VerifiedFile]) -> DbResult<()>;   async fn mark_stale(&self, instance: InstanceId) -> DbResult<()>;   async fn detach(&self, instance: InstanceId) -> DbResult<()>;  // one tx, state='verified'
}
impl BuildService {
    pub async fn installations(&self) -> BuildResult<Vec<BuildInstallation>>;   pub async fn installation(&self, instance: InstanceId) -> BuildResult<Option<BuildInstallation>>;
    pub async fn provision(self: &Arc<Self>, provider: &dyn ManifestProvider, build: &BuildKey) -> BuildResult<BuildInstallation>;
    pub async fn deprovision(&self, instance: InstanceId) -> BuildResult<()>;   pub fn cancel_sync(&self, instance: InstanceId);
    pub async fn sync(self: &Arc<Self>, instance: InstanceId, provider: &dyn ManifestProvider) -> BuildResult<SyncReport>;
    pub async fn sync_status(&self, instance: InstanceId, provider: &dyn ManifestProvider) -> BuildResult<SyncStatus>;
    pub async fn launch(self: &Arc<Self>, instance: InstanceId, identity: &LaunchIdentity) -> crate::instance::Result<()>;
    pub(crate) fn launch_gate(self: &Arc<Self>) -> Arc<dyn crate::instance::launch::gate::LaunchGate>;
}
```
Phases, inside one admitted worker (`operations.tasks.spawn("build sync", Some(cancel))` + `operations.begin_for("build.sync", stages, OperationSubject::BuildSync { instance })`); per-instance exclusivity reuses `instance::install_jobs::InstallJobs` (`pub(crate)`):
1. `FetchManifest` — `provider.manifest` → `verifier.verify` → `validate()` → revision.
2. `begin_sync` — `sync_state='syncing'` + `manifest_sha256`; a crash leaves `syncing`, which is never treated as `verified`.
3. `CleanupFiles` — per `strict` rule, held-directory access only (`LayoutLease::open_instance_directory` → `Directory::open_relative` → `entry_names()`), `unlink()` every entry the manifest does not declare; only `EntryKind::Regular` is removed and `EntryKind::Link` is refused (`entry_kind`, `require_regular_or_missing`), never followed; core markers (`.sonata-*`, `.*.part`) are untouched because partials belong to `utils::download::sweep::PartialOwner` and the startup sweep; progress is counters on the stage (no new `FileStatus`).
4. `VerifyFiles` — `Directory::open_entry_file` + `FileObservation::read` + `files::sha256_open_file` + `observation.verify(directory, name, file)`, i.e. the TOCTOU discipline of `resolved.rs:202-207` → Verified / Mismatched / Missing; a case-fold collision inside a strict folder fails the whole pass.
5. `DownloadBuild` — only Mismatched|Missing, through the existing scheduler (§B.4 adapter below).
6. Commit — `record_verified` in one SQL transaction (verified set, revision, totals, `sync_state='verified'`) → `BuildEvent::SyncCompleted`; `cancel.check()` first → rollback + `mark_stale` + removal of own staging only. The contract stays process-crash durable, not power-loss durable.
```rust
// core/src/build/sync.rs — crate-private Downloadable adapter for BuildFile
pub(crate) struct DownloadTarget { name: String, sha256: String, url: String, relative: PathBuf }
impl Downloadable for DownloadTarget {
    fn get_name(&self) -> &String;  fn get_url(&self) -> &String;  fn get_hash(&self) -> &String { &self.sha256 }
    fn expected_size(&self) -> Option<u64>;   fn cache_key(&self) -> String { self.sha256.clone() }
    fn hash_algorithm(&self) -> HashAlgorithm { HashAlgorithm::Sha256 }        // §B.5
}
syncer.run_with_cancellation(targets, |t| Destination::Within(client_root.clone(), t.relative.clone()), &BuildSyncStore::new(db.clone(), build.clone()), &op, OperationStage::DownloadBuild, cancel).await?;
```
`SyncStore::cached()` deliberately returns the empty set: identity is proven by hashing bytes, DB rows are never trusted alone (core's existing rule). `begin_batch()` yields a `SyncBatch<DownloadTarget>` whose `on_downloaded` inserts `build_sync_files` rows and `finish` commits them. Per-file atomicity is already the transfer layer's (`.<name>.<uuid>.part` in the destination directory → digest check → `Partial::publish` rename), so a torn file never appears in `mods/`. CAS: v1 keeps **one authoritative copy** in the client directory; seeding `utils::object_store` is deferred because cross-build byte sharing needs leases (`content_object_leases`-style) plus a retention root (H5). Partial sync is unlaunchable: `SyncState::{Missing, Stale, Syncing}` or a revision mismatch ⇒ `InstanceError::LaunchRefused` (§C.3).

### B.5 The one download-layer seam (an edit, not a rewrite)
`utils/download/mod.rs:233` computes `Sha1` inline and compares it to `Downloadable::get_hash()`; `Stream::copy<D: Digest>` is already generic and `sha2` is already a dependency:
```rust
pub enum HashAlgorithm { Sha1, Sha256 }
pub trait Downloadable {   // existing methods unchanged; the default reproduces today's behaviour for Wanted, LibInfo, AssetInfo and managed Java packages
    fn hash_algorithm(&self) -> HashAlgorithm { HashAlgorithm::Sha1 } }
// fetch_to: match object.hash_algorithm() { Sha1 => Stream::copy::<Sha1>, Sha256 => Stream::copy::<Sha256> }
```
`utils/download/transfer` (SHA-1-only `validate_hash`) and `files::matches_open_file` (SHA-1) are not used by the build path.

### B.6 `core/migrations/0018_build_installations.sql` (sketch)
`build_installations(instance_id INTEGER PRIMARY KEY REFERENCES instances(id) ON DELETE RESTRICT, build_key TEXT NOT NULL UNIQUE, manifest_revision TEXT NOT NULL, manifest_sha256 TEXT NOT NULL, sync_state TEXT NOT NULL DEFAULT 'missing', verified_files INTEGER NOT NULL DEFAULT 0, verified_bytes INTEGER NOT NULL DEFAULT 0, synced_at DATETIME, created_at/updated_at DATETIME DEFAULT (datetime('now')))`; `build_sync_files(build_key TEXT NOT NULL REFERENCES build_installations(build_key) ON DELETE CASCADE, relative_path TEXT NOT NULL, sha256 TEXT NOT NULL, size_bytes INTEGER NOT NULL, verified_at DATETIME NOT NULL DEFAULT (datetime('now')), PRIMARY KEY (build_key, relative_path))`; `build_cleanup_rules(build_key TEXT NOT NULL REFERENCES build_installations(build_key) ON DELETE CASCADE, folder TEXT NOT NULL, strict INTEGER NOT NULL DEFAULT 1, PRIMARY KEY (build_key, folder))`. CHECKs: each digest column `length(x) = 64 AND x NOT GLOB '*[^0-9a-f]*'`; `sync_state IN ('missing','stale','syncing','verified')`; `strict IN (0,1)`.

---

## C. Launch identity

### C.1 `core/src/instance/launch/identity.rs` (new `pub mod identity;`)
```rust
#[derive(Clone)] pub struct LaunchIdentity {   // `access` is the opaque session ticket, Debug-redacted
    username: String, uuid: uuid::Uuid, access: Option<SecretString>, server: Option<ServerTarget>, expires_at: Option<DateTime<Utc>> }
pub struct ServerTarget { host: String, port: u16 }   // host validated: no whitespace or control chars
impl ServerTarget { pub fn new(host: impl Into<String>, port: u16) -> Result<Self, LaunchError>;   pub fn address(&self) -> String; }
impl LaunchIdentity {
    /// uuid = args::offline_uuid(username): today's identity, unchanged.
    pub fn offline(username: impl Into<String>) -> Self;
    pub fn ticket(username: impl Into<String>, uuid: uuid::Uuid, access: SecretString, ttl: Duration, server: Option<ServerTarget>) -> Self;
    pub fn username(&self) -> &str;  pub fn uuid(&self) -> uuid::Uuid;  pub fn server(&self) -> Option<&ServerTarget>;
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool;  pub fn remaining(&self, now: DateTime<Utc>) -> Option<Duration>;
    pub(crate) fn apply(&self, variables: &mut HashMap<String, String>, context: &mut crate::version::rules::RuleContext<'_>) -> Result<(), LaunchError>;
}
impl Default for LaunchIdentity { fn default() -> Self { Self::offline("Player") } }
impl std::fmt::Debug for LaunchIdentity {}   // username, uuid, server, expiry; access: "<redacted>"
```
`apply()` fills only keys `prepare_command` already owns — `auth_player_name`, `auth_uuid` (`uuid.hyphenated().to_string()`), `auth_access_token`, `auth_session` (1.7.10 manifests use `${auth_session}`); `user_properties`, `user_type`, `version_type`, `launcher_name`, `launcher_version` stay as today, so `LaunchIdentity::default()` reproduces the map of `resolved.rs:248-289` byte-for-byte.

### C.2 Signature changes + auto-join on both manifest generations (`RuleContext` fields are public → `version/rules.rs` unedited)
```rust
// core/src/instance/launch/resolved.rs, visibility as today
pub async fn prepare(rec: &InstanceRecord, settings: &EffectiveSettings, java: &JavaRuntime, paths: &LauncherPaths,
    profile: InstalledProfile, identity: &LaunchIdentity) -> Result<LaunchCommand>;
pub(super) async fn prepare_legacy(/* … */ identity: &LaunchIdentity) -> Result<LaunchCommand>;
async fn prepare_command(/* … */ legacy: bool, identity: &LaunchIdentity) -> Result<LaunchCommand>;
// identity.apply(&mut variables, &mut context)? replaces the hardcoded rows 249-251; instance/launch/prepare.rs::prepare_command
// (pub(crate)) gains the same parameter and forwards it.
// modern manifests (manifest.get("arguments").is_some()): variables quickPlayMultiplayer = target.address(),
// quickPlaySingleplayer = "", quickPlayPath = ""; context.features.insert("is_quick_play_multiplayer", true)
// -> the manifest's own rule-gated ${quickPlayMultiplayer} resolves instead of ArgumentError::UnknownPlaceholder.
// legacy manifests (minecraftArguments, 1.7.10 + LaunchWrapper): appended after the flattened game args, and
if !modern_arguments { if let Some(target) = identity.server.as_ref() { if !args.iter().any(|arg| arg == "--server") {
    args.extend([String::from("--server"), target.host.clone(), String::from("--port"), target.port.to_string()]); } } }
```
`identity.server == None` inserts nothing → unified-launcher argv is unchanged; `--accessToken`/`--uuid` need no new mechanism because 1.7.10 manifests already carry `${auth_access_token}`/`${auth_uuid}`.

### C.3 Entry points, gate, failure modes
```rust
// core/src/instance/service.rs
pub async fn launch(&self, id: InstanceId) -> Result<()>;   pub async fn launch_with(&self, id: InstanceId, identity: &LaunchIdentity) -> Result<()>;   // launch()'s signature is unchanged
// launch(id) { self.launch_with(id, &LaunchIdentity::default()).await }
// core/src/instance/launch/mod.rs (additive variants); const SPAWN_MARGIN: Duration = Duration::from_secs(10);
#[error("launch ticket expired before spawn ({0} s remaining)")] TicketExpired(i64),
#[error("launch ticket expires in {0} s: too little time to spawn the client")] TicketTooClose(i64),
// core/src/instance/error.rs (additive)
#[error("instance {id} is not safe to launch: {reason}")] LaunchRefused { id: InstanceId, reason: String },
// core/src/instance/launch/gate.rs (pub(crate) mod gate;) — mirrors RuntimeRegistrar, no instance->build edge
pub(crate) struct GateRefusal { pub reason: String }
pub(crate) trait LaunchGate { /* consulted with the launch reservation held; must fail closed */
    async fn allow(&self, instance: InstanceId) -> Option<GateRefusal>; }
pub(crate) struct AllowAllGate;   // wired when no build service exists
// InstanceService gains `gate: Arc<dyn LaunchGate>` (its new() is pub(crate) -> not a public break); in launch_with,
// after ensure_content_recovered(id) and before Java retention:
if let Some(refusal) = self.gate.allow(id).await { return Err(InstanceError::LaunchRefused { id, reason: refusal.reason }); }
```
Expiry is checked twice — before `activity.reserve_launch` (no reservation churn) and immediately before `resolved::spawn` — both as `InstanceError::Launch(TicketExpired|TicketTooClose)`. Core never re-requests a ticket (single-use) and never respawns: it publishes the existing `InstanceEvent::LaunchFailed(id)` and a retry is an app decision (`POST game-session` again); expiry after spawn is a server-side rejection → `InstanceEvent::Exited { id, code }`. Skin/cape URLs stay entirely in the app (Luminate texture cache); core models nothing. `BuildService::launch_gate()` refuses unless `SyncState::Verified` **and** the stored `manifest_revision` equals the last revision reported through `sync_status` — no network call in the launch path.

---

## D. Managed project builds vs user instances
**Minimal representation: an association table, no new `InstanceKind`.** `instances`, `instances_settings`, `instances_overview` and `instance_installations` are reused unchanged; `InstanceRecord`/`NewInstance` gain no field. "Kind" is the existence of a `build_installations` row, visible only through `BuildService`.
```rust
// BuildService::provision — reuses the existing pipeline end to end
let manifest = provider.manifest(build).await?;
let verified = self.verifier.verify(&manifest).await?;                 // validate() inside
let source = provider.install_source(&manifest).await?;                // MetaProvider + manifest_url
let loader = LoaderSpec { kind: manifest.loader.kind, version: Some(manifest.loader.version.clone()) };
let instance = self.instances.create_with_loader(display_name, manifest.game_version.clone(), loader, source.manifest_url.clone(), source.meta_provider.to_string()).await?;
self.store.attach(&instance, &manifest).await?;   // build_installations + build_cleanup_rules
// The host then calls instances().install(id) for libraries/assets/processors (java
// auto-select via manifest.java.policy()) and sync() to reconcile client files.
// Provision stops at the association: a half-finished network install must not
// look like a provisioned build.
```
Update = `sync()` again (re-verify + delta); if `game_version` or `loader` changed, `provision` returns `BuildError::RequirementChanged { instance, expected, found }` and the host must `deprovision` + `provision` — no silent mutation of an installed profile, consistent with `resolved.rs:79-86`. Prevention without any `if launcher_kind == …` branch: (1) core has no launcher-kind concept at all, only two entry-point families — `InstanceService::{create, create_with_loader}` (which the host calls for user instances) and `BuildService::provision` (for builds), so a specialized launcher that never calls the first has no user-creation path; (2) `build_installations.instance_id REFERENCES instances(id) ON DELETE RESTRICT` makes `InstanceService::unregister(id)` on a managed build fail typed as `InstanceError::DB(DbError::ForeignKey(..))` — only `deprovision` removes a build, enforced by SQLite rather than Rust branching (precedent: the `0015` triggers); (3) `build_installations.build_key UNIQUE` plus an `InstanceStore::exists_by_dir` pre-check mean a managed build owns `slugify(build_key)` (`instance/service.rs:141`), so a user instance can neither claim it nor duplicate it → `BuildError::DirConflict { instance }`; (4) no import/export/clone surface is added and `options()`/`ExportType` are untouched. Invariant (tested, not branched): a build instance is not a content host — `strict` cleanup is authoritative per `API_SPEC.md` §3, so a mod installed through `InstanceContentService` into a build directory is deleted by the next sync.

---

## E. `GlobalState` wiring (`core/src/app.rs`)
```rust
struct LauncherServices {
    content: Arc<InstanceContentService>, java: Arc<JavaService>, versions: Arc<VersionCatalog>,
    instances: Arc<InstanceService>, modloaders: Arc<ModloaderCatalog>, options: Arc<OptionsService>,
    accounts: Arc<crate::account::service::AccountService>,   builds: Arc<crate::build::service::BuildService>,   // new
}
// bootstrap: after `settings`, BEFORE `instance_service`, so the gate can be injected.
let vault: Arc<dyn CredentialVault> = config.credential_vault.clone().unwrap_or_else(|| Arc::new(KeyringVault::open("sonata.launcher.account")));
let accounts = Arc::new(AccountService::new(db.clone(), bus.clone(), operations.clone(), vault));
let verifier: Arc<dyn ManifestVerifier> = match config.manifest_verification.as_ref() {
    Some(ManifestVerification::Unverified) => Arc::new(Unverified),
    Some(ManifestVerification::Ed25519 { public_key_hex }) => Arc::new(Ed25519Verifier::from_hex(public_key_hex)?),
    None => Arc::new(VerifierRefused), };                  // None -> typed error at every build entry point
let builds = Arc::new(BuildService::new(db.clone(), paths.clone(), bus.clone(), operations.clone(), lease.clone(), verifier));
let instance_service = Arc::new(InstanceService::new(db.clone(), settings.clone(), java_service.clone(), operations.clone(),
    paths.clone(), bus.clone(), builds.clone().launch_gate()));   // new arg
// core/src/data/config.rs (additive; Config::init() keeps today's values):
//   pub credential_vault: Option<Arc<dyn crate::account::vault::CredentialVault>>, pub manifest_verification: Option<crate::build::verify::ManifestVerification>
//   // None = OS keyring default / build sync refused respectively. Still private: db, operations, services, cleanup_lock,
//   AccountRegistry, DbAccountStore, DbBuildStore, build::{sync,cleanup,storage}, account::lifecycle, instance::launch::gate.
//   New accessors: pub fn accounts(&self) -> Arc<AccountService>, pub fn builds(&self) -> Arc<BuildService>
```
No new shutdown logic is needed: both workers are `operations.tasks` children, so `GlobalState::shutdown()` seals and awaits them. New `compile_fail` doctests (added to the 18 in `lib.rs`): importing `account::storage::DbAccountStore`, `account::registry::AccountRegistry`, `account::lifecycle::RefreshCoordinator`, `build::{storage,sync,cleanup}`, `instance::launch::gate`; `&core.services.builds` from outside; `print!("{secret}")`; `let _: String = secret.into()` — all must fail. Plus a passing doctest in `utils/secret.rs` (`assert!(!format!("{:?}", s).contains(…))`) and inline tests that no secret substring appears in `tracing` output or in any row of `accounts`.

---

## F. Test plan

| File | Covers |
|---|---|
| `src/utils/secret.rs` (inline) | Debug redaction, no `Display`/`From`, drop-scrub, `len` exposed |
| `src/utils/download/tests.rs` (extend) | `hash_algorithm()` default keeps SHA-1 for `Wanted`/`LibInfo`/`AssetInfo`; SHA-256 `Downloadable` vs httpmock bytes; tampered bytes → `ChecksumMismatch` |
| `src/account/tests.rs` + `src/account/vault_tests.rs` | every legal transition; every illegal one → `AccountError::Transition`; account mismatch; `Blocked` blocks `access()`; `MemoryVault` round-trip; absent backend → `NoBackend`; filesystem stays empty (no plaintext file) |
| `src/account/lifecycle_tests.rs` | margin refresh, single-flight (2 `access()` → 1 provider call), retry on `TemporarilyUnavailable`, `CredentialRejected` → `Expired`, `AccountEvent` order on the bus |
| `src/data/db/tests.rs` (extend) | `0017`/`0018` upgrades over `migrate!() <= 16`, CHECK constraints, `ON DELETE RESTRICT` refusal, no secret-shaped column |
| `src/build/tests.rs` | `validate` (digest shape, totals, duplicate + case-collision, invalid loader/version), `canonical_bytes` stability (key order/URL changes do not move the revision), `Unverified` vs `Ed25519Verifier` fixed-key + tamper vectors, `Config: None` → `VerifierNotConfigured` |
| `src/build/cleanup_tests.rs` | foreign `mods/evil.jar` removed; `coremods/`, `scripts/` and non-strict folders untouched; symlink refused not followed; `.sonata-natives`/`.part` untouched |
| `src/build/sync_tests.rs` | httpmock file server: missing fetched, mismatched re-downloaded, verified untouched, `SyncReport` counters, cancel mid-sync → no partials + `state='stale'`, restart with a `syncing` row forces full re-verify |
| `src/build/provision_tests.rs` | provision → instance + settings/overview + `build_installations`; `unregister` → `ForeignKey`; duplicate key → `DirConflict`; `RequirementChanged` |
| `src/instance/launch/identity_tests.rs` | default identity reproduces today's argv byte-for-byte (`auth_player_name="Player"`, `auth_uuid=offline_uuid("Player")`, empty token); ticket fills `--accessToken`/`--uuid`/`--session`; modern manifest uses `${quickPlayMultiplayer}`; legacy appends `--server`/`--port`; no server → argv unchanged; expiry → `TicketExpired`/`TicketTooClose`; gate refusal → `LaunchRefused`; `Debug(LaunchIdentity)` contains no ticket |
| `tests/build_sync.rs` | external-consumer end-to-end (the adapter holding the `API_SPEC` shapes lives in the test): manifest → strict cleanup (planted `.jar` deleted) → SHA-256 mismatch (re-download) → `launch_with` succeeds; a stale build is refused |
| `tests/public_api.rs` (extend) | back-compat contract, below |

`tests/public_api.rs` additions (the unified-launcher contract): `compat_accessor_types_stable` (`let _: fn(&GlobalState) -> Arc<InstanceService> = GlobalState::instances;` for `instances`/`content`/`java`/`versions`/`modloaders`/`options`, plus `operations()`); `compat_instance_record_has_no_new_fields` (destructure `InstanceRecord`/`NewInstance` with exactly today's fields); `compat_launch_stays_offline_default` (`create` + `launch(id)` on an uninstalled instance → `NotInstalled`, identical for `launch_with(id, &LaunchIdentity::default())`); `compat_enum_extension_is_safe` (`_ => ()` compiles on `OperationStage`/`OperationSubject`/`CoreEvent`, new arms `OperationSubject::BuildSync { instance }` and `CoreEvent::Account(..)` are nameable, `OperationSubject` is still `Copy`); `compat_config_update_pattern` (`Config { root_override, discover_java_on_startup: false, ..Config::init() }`); `compat_shutdown_refuses_new_mutators` (after `shutdown()`, `builds().sync(..)` and `accounts().adopt(..)` fail with `TaskError::ShuttingDown`-carrying errors).

Deps (`core/Cargo.toml` and `Cargo.lock` in the same commit, because builds run `--locked`): `keyring = "3.6.3"`, `ed25519-dalek = { version = "2", default-features = false, features = ["std"] }`. `httpmock`, `tempfile` and `sha2` already exist; no new HTTP client and no second async runtime (adapters reuse `surf` + async-std through `utils/download`). New `sqlx::query!` macros in `account/storage.rs` and `build/storage.rs` require regenerating `.sqlx/` (`cargo sqlx prepare --workspace`, scratch DB under `/tmp/opencode`, `SQLX_OFFLINE` unchanged) **in the same commit as the migration**; where regeneration is unavailable, use runtime `sqlx::query_as` for those two stores instead of committing macros without metadata.

---

## G. Implementation order (one focused commit each)

| # | Commit | Creates / edits |
|---|---|---|
| 1 | `feat(utils): add redacted secret value type` | `src/utils/{secret,mod}.rs`, `src/lib.rs` |
| 2 | `feat(download): let a downloadable declare its digest algorithm` | `src/utils/download/{mod,tests}.rs` |
| 3 | `feat(account): model profiles, session states, credential vault` | `src/account/{mod,error,model,vault}.rs`, `src/account/{tests,vault_tests}.rs`, `Cargo.toml`, `Cargo.lock` |
| 4 | `feat(account): persist profiles and publish session events` | `src/account/{storage,registry,service,event}.rs`, `migrations/0017_accounts.sql`, `src/bus/event.rs`, `src/app.rs`, `src/lib.rs`, `.sqlx/*`, `src/data/db/tests.rs`, `src/account/tests.rs` |
| 5 | `feat(account): coordinate access-token refresh through a host provider` | `src/account/{provider,lifecycle}.rs`, `src/account/lifecycle_tests.rs`, `src/app.rs` |
| 6 | `feat(build): model provider-supplied client builds` | `src/build/{mod,model,error,verify,provider}.rs`, `src/build/tests.rs`, `src/data/config.rs`, `Cargo.toml`, `Cargo.lock` |
| 7 | `feat(build): persist build installations and sync state` | `src/build/storage.rs`, `migrations/0018_build_installations.sql`, `src/data/db/tests.rs`, `.sqlx/*` |
| 8 | `feat(build): reconcile a build with strict cleanup and SHA-256 verification` | `src/build/{service,sync,cleanup}.rs`, `src/build/{sync_tests,cleanup_tests}.rs`, `src/instance/launch/{gate,mod}.rs`, `src/instance/{service,error}.rs`, `src/data/registry/operation/{subject.rs,message/stage.rs}`, `src/app.rs`, `src/bus/event.rs`, `src/lib.rs` |
| 9 | `feat(instance): carry a launch identity into command assembly` | `src/instance/launch/{identity,mod,resolved,prepare}.rs`, `src/instance/service.rs`, `src/instance/launch/identity_tests.rs`, `tests/public_api.rs` |
| 10 | `feat(build): provision managed builds without user-instance semantics` | `src/build/service.rs`, `src/build/provision_tests.rs`, `tests/{public_api,build_sync}.rs` |

Each step passes `cargo fmt --check`, `cargo check --locked --all-targets` and `cargo test --locked` on its own; steps 4 and 7 commit regenerated `.sqlx/` metadata together with the migration.

### Coupling audit
- New arrows: `build → {instance, utils, data}`, `account → {data, utils}`, `instance::launch → utils::secret`. **No** `instance → build` and **no** `account → instance`; the only cross-domain injection is `Arc<dyn LaunchGate>` (trait defined inside `instance::launch`, implemented by `build`) — the `RuntimeRegistrar` shape.
- `instance::service ⇄ instance::content::service` is not extended: `build/` never imports `instance::content`, and `BuildService` receives `Arc<InstanceService>`, never `InstanceContentService`. `bus ⇄ data/registry/operation ⇄ instance` is not extended either: `bus` gains payload arms only (`From<AccountEvent>`, `From<BuildEvent>`), which is the pattern it already uses, and both payloads are owned by their subsystem and depend downward only.
- `data/registry/operation/` additions stay minimal: **one** subject arm `BuildSync { instance: InstanceId }` (`InstanceId: Copy` keeps the enum `Copy`); **two** stage variants, `CleanupFiles` (a destructive phase must be visible before hashing) and `DownloadBuild` (a network phase distinct from `DownloadLibs`, which means Maven artifacts). `FetchManifest` and `VerifyFiles` are reused; a `VerifyBuild` variant would buy nothing. No account subject (a token refresh is not a staged job: it reports through `AccountEvent` only). No new `FileStatus`/`DirStatus` variants — cleanup reports counters.

---

## H. Open decisions for the coordinator
1. **Manifest canonical form + signature.** Recommend Ed25519 over `canonical_bytes` (fixed field order, files sorted by path bytes, URLs excluded, `generated_at` as RFC3339 UTC), key carried by `Config`. Tradeoff: `API_SPEC.md` leaves the `signature` algorithm unspecified — if the project's signer canonicalizes differently, verification is decorative unless the signer adopts `canonical_bytes` or publishes its rule.
2. **Module name.** Recommend `core/src/build/` + `BuildManifest`/`BuildService`, not `modpack/`. Tradeoff: `build` collides in vocabulary with `instance/download/manifest.rs` (the *game* manifest) and must be documented against it.
3. **Managed-build representation.** Recommend the association table, no `InstanceKind` field on `InstanceRecord`. Tradeoff: kind is visible only through `BuildService::installations()`, so a host wanting one mixed list joins two sources.
4. **Launch gate placement.** Recommend the core-side `Arc<dyn LaunchGate>` consulted by `launch_with` (fails closed even if the app forgets). Tradeoff: one extra `pub(crate)` trait plus a bootstrap argument, versus simply trusting `BuildService::launch`.
5. **Byte sharing with the CAS.** Recommend v1 = one authoritative copy per client directory, `ObjectStore` seeding deferred. Tradeoff: no cross-build dedup, so two servers sharing a modpack download it once per directory.
6. **Keyring absence.** Recommend lazy typed failure (`vault_status()` plus per-method `AccountError::Vault(NoBackend)`), never a bootstrap failure. Tradeoff: the app must call `vault_status()` at startup to present the message instead of receiving it from `GlobalState::new`.

## I. Решения координатора (обязательны к исполнению)

1. **Принято как предложено.** Ed25519 по `canonical_bytes`. Публичный ключ проекта ещё не предоставлен,
   поэтому приложение обязано выбирать `ManifestVerification` явно: либо `Ed25519 { public_key_hex }` из
   конфигурации приложения, либо `Unverified` с видимым в UI предупреждением «подпись манифеста не проверяется».
   `Config.manifest_verification = None` остаётся отказом (`VerifierNotConfigured`). Молчаливого `Unverified` нет.
2. **Принято как предложено.** `core/src/build/`. В шапке `build/mod.rs` зафиксировать различие с игровым
   манифестом (`instance::download::manifest`): `BuildManifest` — состав клиентской сборки, а не метаданные
   версии Minecraft.
3. **Принято как предложено.** Таблица-ассоциация, `InstanceRecord` не трогается. Смешанный список
   «инстансы + сборки» — ответственность приложения.
4. **Принято как предложено.** `Arc<dyn LaunchGate>`, отказ по умолчанию (fail closed).
5. **Принято как предложено.** v1: одна авторитетная копия в директории клиента, сид в `ObjectStore` отложен;
   ограничение (нет кросс-сборковой дедупликации байтов) зафиксировать комментарием в `build/sync.rs`.
6. **Принято как предложено.** Ленивый отказ по keyring; приложение обязано вызвать `accounts().vault_status()`
   при старте и показать `CredentialStoreUnavailable` в UI, а не прятать его.

### Дополнительные обязательные ограничения

7. **`.sqlx` metadata.** Новые stores используют compile-time макросы `sqlx::query!`/`query_as!` как остальное
   ядро; метаданные перегенерировать `cargo sqlx prepare --workspace` на чистой sqlite-БД в `/tmp/opencode`,
   в том же коммите, что и миграция. Если перегенерация невозможна — коммит не делать, а сообщить координатору;
   переход на runtime-запросы допускается только по явному решению координатора.
8. **Миграции только append.** `0001..0016` не редактируются. Проверка апгрейда поверх уже применённых
   миграций — в `src/data/db/tests.rs`.
9. **Совместимость.** Ни один шаг не меняет существующие публичные сигнатуры, кроме явно перечисленных
   (`InstanceService::launch_with`, новые акцессоры `accounts()`/`builds()`, новые поля `Config`).
   `tests/public_api.rs` дополняется до того, как следующий шаг считается завершённым.
10. **Секреты.** `SecretString` — единственный носитель токенов в ядре. Запрещено: токен в `tracing`,
    в текстах ошибок, в именах файлов, в логах URL, в БД. `sessionTicket` живёт только в `LaunchIdentity`.
