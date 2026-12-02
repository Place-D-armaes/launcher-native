# CORE_MAP — `sonata_launcher_core` (vendored `core/`)

Verified against `core/` (identical to `launcher-native/core-refactor` working tree, upstream `6938d1c` + uncommitted `feat/content-browser`). All paths below are relative to `core/`.

## 0. Crate / build facts

| Item | Value |
|---|---|
| Package | `sonata_launcher_core` 0.1.0, edition 2021 |
| Workspace | `core/` is a member of the root workspace (`members = ["core"]`); `core/` alone is a plain package (no `[features]`, no `[[bin]]` gating) |
| Binary | `src/main.rs` — thin CLI (`mod cli;` at root, `src/cli/` is **not** in `lib.rs`); library is the product |
| Toolchain pin | none (no `rust-toolchain.toml`); CI uses `dtolnay/rust-toolchain@stable` |
| `core/.cargo/config.toml` | `[env] SQLX_OFFLINE = "true"`, `[target.x86_64-pc-windows-gnu] runner = "/usr/bin/wine"` |
| LOC | 74 167 across 268 `.rs`; ~19.8k of it is `#[cfg(test)]` code |
| Build check | `cargo check --locked` in workspace root: **PASS** (~11–18 s warm, 59 dead-code warnings). No `DATABASE_URL` needed: `.sqlx/` (24 files) + `SQLX_OFFLINE=true` |
| Key deps | `async-std` (runtime), `sqlx 0.8` sqlite + `runtime-async-std`, `surf`, `async-broadcast`, `ts-rs`, `thiserror`, `getset`, `strum`, `shlex`, `notify`, Landlock/seccomp (`libc`), `windows-sys`/`windows-registry` |

## 1. Public API surface (`src/lib.rs`)

Exports modules: `app`, `bus`, `data`, `instance`, `java`, `maintenance`, `modloader`, `operations`, `utils`, `version`. Root re-exports: `AppError`, `GlobalState`, `Config`, `DbError`. Enforced boundary: 18 `compile_fail` doctests in `src/lib.rs` reject `data::db::Database`, `GlobalState.db/.services/.operations`, `InstanceRegistry`, `JavaRegistry`, `DbInstanceStore`, `content::{storage,install,recovery}`, `init::install`, `launch::resolved`, `modloader::repository`, `files::child`, `download::transfer::{download,place}`, `data::GlobalState` alias, `java.managed.validate` shim.

Construction: **no builder** — plain struct `Config { root_override, dirs: DirOverrides{libraries,assets,instances,java_runtimes,meta,cache_db}, database_url, curseforge_api_key, discover_java_on_startup, meta_provider }` (defaults via `Config::init()`) → `GlobalState::new(config).await -> Result<GlobalState, AppError>`. `GlobalState::bootstrap` (src/app.rs:111) wires everything: `LauncherPaths::resolve` → `LayoutLease::acquire` → `Database::init_owned[_path]` → `init::retention::initialize` → `AssetsData::initialize` → `EventBus::new(1024)` → `OperationRegistry::new(bus)` → `JavaService::with_operations` → `SettingsService` → `InstanceService::new` → `InstanceContentService::initialize` → `VersionCatalog::with_cache` / `ModloaderCatalog::new` / `OptionsService::new` → background workers (`Tasks::spawn`). Shutdown is cooperative: `GlobalState::shutdown().await -> Vec<TaskResult>` (seals admission, cancels, waits; never kills running games).

### `GlobalState` accessor → service map

| Accessor (src/app.rs) | Type | Purpose |
|---|---|---|
| `instances()` | `Arc<InstanceService>` | CRUD, install, launch/kill, settings, mods list |
| `content()` | `Arc<InstanceContentService>` | Modrinth/CurseForge search→plan→install→recovery |
| `java()` | `Arc<JavaService>` (+ `.managed`) | runtime registry, discovery, managed downloads/GC |
| `versions()` | `Arc<VersionCatalog>` | game version index (Prism), cached |
| `modloaders()` | `Arc<ModloaderCatalog>` | loader/component version metadata |
| `options()` | `Arc<OptionsService>` | instance pages: Overview + Settings read/patch |
| `operations()` | `operations::OperationReconciliation` | read-only active+completed operation snapshots |
| `bus.subscribe()` | `Receiver<CoreEvent>` | all progress/status events |
| `cleanup_mode()/set_cleanup_mode()/cleanup_storage()` | `maintenance` | Automatic/Manual GC policy + on-demand collection |
| `add_java()/rediscover_java()/validate_managed_java()` | Java | host-level Java actions |

## 2. Module responsibilities (one line each)

| Module | Responsibility |
|---|---|
| `app.rs` | Composition root: `GlobalState`, bootstrap order, shutdown, `AppError` |
| `bus/` | `EventBus` (bounded `async-broadcast`, overflow-dropping) + `CoreEvent` aggregator enum |
| `cli/` | bin-only consumer: pure arg parse (`cli/parse.rs`) before bootstrap, `progress.rs` reporter |
| `data/config.rs` | host-supplied `Config`, dir overrides, eventbus capacity |
| `data/db/` | `Database{pool, layout_lease}`, `DbError`, `sqlx::migrate!`, layout binding, `retention.rs` (locked DBs) |
| `data/layout.rs` | `LauncherPaths`: root + libraries/assets/instances/java/meta/cache_db |
| `data/ownership.rs` | `LayoutLease`: lifetime locks per root, `content_store()`, instance dir create/open |
| `data/registry/` | `operation/`: `OperationRegistry`, `OperationHandle`, snapshots, `message/*` DTOs, `subject.rs` (`OperationSubject`) |
| `data/state.rs` | `launcher_state` KV flags (e.g. `JAVA_DISCOVERY_DONE`) |
| `instance/model.rs` | `InstanceId(i64)`, `InstanceRecord`, `NewInstance`, `InstanceMod` |
| `instance/registry.rs` | in-memory+store cache of records, name-conflict mapping |
| `instance/storage.rs` | `trait InstanceStore` + `DbInstanceStore` |
| `instance/service.rs` | orchestrator: create/create_with_loader/install/launch/kill/list/rename/settings/mods |
| `instance/init/` | install pipeline → `InstalledProfile`, workspace, generation/blob GC, retention attach, profile storage |
| `instance/content/` | modpack/mod content: catalog, dependency resolve, journal/staging/install, recovery, retention, watch/index |
| `instance/download/` | manifest fetch/cache, `Syncer`, artifacts, libs, assets (CAS), transfer facade |
| `instance/launch/` | command assembly + spawn + natives + rules/arguments substitution |
| `instance/options/` | GUI page DTOs (`PageView::{Overview,Settings}`), patch services |
| `instance/settings/` | `InstanceSettings`/`GlobalSettings`/`EffectiveSettings`/`SettingsPatch` + store |
| `instance/{activity,running,install_jobs}.rs` | per-instance reservation: install slot, launch slot, `RunPhase`, natives ownership |
| `instance/{scan,mods,event,rules,paths}.rs` | scan DTO events, mods listing via index, `InstanceEvent`, loader rules, instance dirs |
| `java/` | `JavaRuntime`/`NewJavaRuntime`, discovery (linux/mac/windows), policy/select, `JavaService`, `JavaStore`, `managed/` (own-downloaded JDKs: registrar/extract/gc/recovery/process pins) |
| `modloader/` | loaders: `LoaderKind{Vanilla,Fabric,Forge,NeoForge,Quilt,Cleanroom}`, `components`, fabric_quilt/cleanroom metadata, `forge/` (installer+processors+mojmaps), `Repository` (cached metadata fetch), `catalog` |
| `version/` | `VersionSource` providers (`prism`), `VersionCatalog` (disk+memory cache, TTL 6 h, invalidation), `rules.rs` (`RuleContext`, `rules_allow`) |
| `maintenance.rs` | `CleanupMode`, `CleanupDomain`, `MINIMUM_AGE=7d`, `impl GlobalState` GC methods |
| `operations.rs` | re-export facade of read-only operation contracts |
| `utils/` | `cancellation::Cancellation`, `download/*` (http/stream/buffer/sweep/transfer/json), `files/{directory,owned_directory,publish,digest,identity,placement}` held-directory IO, `jobs/supervisor` (`Tasks`), `object_store` (SHA-256 CAS), `maven`, `process*` (group, pin, confinement Landlock/seccomp/Seatbelt/LPAC), `platform` (`HostPlatform`) |

## 3. Instance lifecycle end-to-end

1. `InstanceService::create[_with_loader](name, version, LoaderSpec, manifest_url, meta_provider)` → slug dir, validate loader, `InstanceRegistry::create` → `DbInstanceStore::insert` (table `instances`) → publishes `ScanMessage`.
2. RAM/Java/JVM args: `InstanceService::update_settings(id, &SettingsPatch)` → `SettingsService::patch` → `DbInstanceSettingsStore` (tables `instances_settings`, `settings_global`); read back as `EffectiveSettings::resolve(global, instance)` (shlex-parsed, `-`/`@`/`-cp` rejected). GUI variant: `OptionsService::settings/patch_settings` → `PageView`.
3. `InstanceService::install(id)` → `activity.reserve_install` (cancellable slot) → owned worker → `init::install::execute(&InstallRequest, &InstallContext)`, stages from `resolve_install_sequence(loader)`: `FetchManifest` → `DownloadLibs` → (`RunModloaderProcessors` for Forge/NeoForge) → `DownloadAssets` → `VerifyFiles`. Produces `InstalledProfile` (manifest + artifacts + `JavaPolicy` + `libraries_root`) published by `init::storage::publish_verified` → table `instance_installations`.
4. Java binding: `java_service.retain_runtime` + `auto_select_runtime` per `JavaPolicy` (`instances_settings.java_runtime`); `GlobalState::add_java`/`rediscover_java` → `assign_missing_retained`.
5. `InstanceService::launch(id)` → reserve_launch → `settings.effective` → `resolve_java` → `mod_index.before_launch` inventory check → retention attach + `ProcessPin` → `resolved::prepare(profile)` (or `prepare::prepare_command` for legacy vanilla) → `resolved::spawn` → `reservation.commit_with_natives` (`instance/running.rs` reports `RunPhase`, emits `InstanceEvent::{Started,Exited,LaunchFailed}`). `kill(id)` for explicit stop; `cancel_install(id)`.
6. Mods: `InstanceContentService` (plan/start_install/cancel/recovery) writes into the instance `mods/` via CAS publication journal; `InstanceService::{mods,unregister}` refuse while content publication is pending (`ContentRecoveryPending`).

Ownership: `InstanceService` owns lifecycle+operations; `init::install` owns profile generation; `content::service` owns mod publication; `launch::resolved` owns argv+spawn; `LayoutLease`/`ObjectStore` own bytes.

## 4. Download/sync subsystem

- Manifests: `instance/download/manifest.rs` (`fetch_manifest`, `fetch_and_cache_manifest`, `load_or_fetch`, `asset_index_id`), cached by full-URL SHA-256 key in `meta/` (`utils/download/metadata_cache.rs`). Provider = Prism (`meta.prismlauncher.org/v1`); Mojang `MetaProvider` variant exists but `source()` returns `ProviderUnsupported`. Loaded manifests are also normalized by `modloader/components.rs` (Prism component index) and `version/provider/java_majors`.
- Representation: `artifacts::Wanted { path, url, sha1, classpath, native }` from `artifacts::parse(manifest, maven_files)` with rule evaluation (`version/rules.rs`); libs via `download/libs::LibInfo` (+ `libs/parse/prism.rs`); assets via `assets::AssetInfo` from the asset index (`assets/parse.rs`, `assets/index.rs`).
- Verification: downloads hash **SHA-1** inline while streaming (`utils/download/stream.rs`, `Download::fetch_to` compares `Sha1` of temp bytes before rename). CAS/object store and content use **SHA-256** (+ records sha1/sha512, `content_objects`); MD5 only for `offline_uuid`. Cache hits re-verify file bytes (`transfer::check_file`), DB rows are never trusted alone.
- Scheduling: `download/sync.rs::Syncer` (`DEFAULT_CONCURRENT_TASKS=100`, `DEFAULT_BUFFERS_SIZE=16KiB`, `MAX_ATTEMPTS=3`, `RETRY_BACKOFF=500ms`, exponential backoff + `Retry-After` ≤120 s) with `FuturesUnordered` + queue; `SyncStore<T>`/`SyncBatch<T>` dedupe/cache lookup and registration; per-attempt `Cancellation`.
- Resumability/cancellation: no partial-file resume; each attempt writes `.<name>.<uuid>.part` and atomically renames after digest check; stale `.part` swept at startup (`utils/download/sweep.rs`, 1 h) and at content/GC pass. `utils::cancellation::Cancellation` is the single token; cancellation aborts before commit and removes only own staging.
- Progress: `OperationHandle::{start_stage_determinable,update_stage,skip_stage,complete_stage,output,finish}` reported per stage; per-file targets `ProcessTarget::file(name, FileStatus::{Downloading,Downloaded,FailedToDownload})`.

### Content subsystem boundary (`instance/content/`)

Provider-agnostic **mod/content lifecycle inside one instance**, not a generic downloader: catalog adapters (search/details/exact release, request budget 512) → installed-aware dependency solver (`resolve/graph.rs` 1358 LOC, `resolve/catalog_plan.rs`) → plan preview (`api.rs::InstallPreview`, `PlanIssue`) → CAS admission + `content_operations` lease (`preparing` → `publishing` → `completed`) → staging (`staging.rs`, private `.sonata-content-*` outside `mods`) → journal (`journal.rs`, versioned `PublishedFile`, `Placement::{External,Copy,Hardlink,Reflink}`) → forward recovery (`recovery.rs`, `pending_recovery`/`retry_recovery`/`abandon_recovery`) → retention/GC (`retention.rs`, 7-day gate via `utils::object_store::collection`). Bytes live in the shared `utils::object_store::ObjectStore` CAS (SHA-256, root from `LayoutLease`). Out of scope: assets/libraries CAS (own roots), loader metadata (`modloader/`), power-loss durability (contract is process-crash only).

## 5. Existing extension traits/seams (path → purpose)

| Path | Type | Purpose |
|---|---|---|
| `src/version/provider/mod.rs:92` | `trait VersionSource { id, base_url, index_url, parse_index }` | pluggable game-version metadata provider (only `prism.rs` implements; `MetaProvider` enum is closed → new provider needs an enum arm) |
| `src/version/catalog.rs` | `VersionCatalog::{new,with_cache,refresh_from,list_from,resolve_from,set_default_provider,invalidate_all}` | provider-parameterized catalog — a project manifest source can be added here |
| `src/instance/storage.rs:14` | `trait InstanceStore` (+`DbInstanceStore`) | instance persistence swap point |
| `src/instance/settings/storage.rs:15` | `trait InstanceSettingsStore` | settings persistence swap point |
| `src/instance/options/storage.rs:11` | `trait OptionsStore` | overview/tags/export persistence |
| `src/java/storage.rs:18` | `trait JavaStore` (+`DbJavaStore`) | runtime persistence |
| `src/java/managed/registrar.rs:9` | `trait RuntimeRegistrar` | decouples managed-Java machinery from `JavaService` (best existing inversion example) |
| `src/instance/download/sync.rs:58,68` | `trait SyncBatch<T>` / `trait SyncStore<T>` | generic download-scheduling + cache bookkeeping — seam for a project's own file API/prebuilt pack |
| `src/utils/download/mod.rs:129` | `trait Downloadable { get_name, get_hash, get_url, expected_size, cache_key }` | any new file source plugs into `Syncer`/`Download` |
| `src/instance/content/catalog/mod.rs` | `ContentCatalog` struct dispatching `Provider::{Modrinth,CurseForge}` adapters (`modrinth::Modrinth`, `curseforge::CurseForge`, `catalog/types.rs` DTOs, `catalog/cache.rs`) | provider adapters exist but dispatch is a hardcoded `match` + closed `content::model::Provider` enum — the main (not-yet-trait) seam for a project catalog |
| `src/modloader/repository.rs` / `catalog.rs` | `Repository::{pinned,bytes,json}`, `ModloaderCatalog::versions`, `ComponentIndex` | metadata sources for loaders (cache dir + optional sha256 pins) |
| `src/utils/object_store/mod` | `ObjectStore::{new,child_of,path_for,import_file,access,maintenance,sweep_staging}` | shared CAS usable by a new subsystem |
| `src/data/registry/operation/subject.rs` | `OperationSubject::{InstanceInstall{..},..}` | typed correlation for GUI reconciliation (extend for new domains) |

## 6. Auth / accounts: **absent**

Search of `src/` for `auth|account|token|session|offline|mojang|microsoft|skin|cape|yggdrasil|uuid generation` finds **no account, authentication, session, skin/cape, Mojang/Microsoft, or login code**. Only artifacts of the launch placeholder layer (`ArgType::{AuthUuid,AccessToken,ClientId,XUid,UserProperties,UserType}` in `instance/launch/args.rs`) and `offline_uuid`. `uuid::Uuid` usage is unrelated (operation IDs, staging keys, CAS path keys). No keyring/credential storage; `Config` is the only credential channel and it carries just `curseforge_api_key` (`README`/handoff: "core never reads credentials from process environment during bootstrap"; CLI reads `CURSEFORGE_API_KEY`/`DATABASE_URL` from env).

Where player identity comes from today — hardcoded, `src/instance/launch/resolved.rs:248-289`:
`auth_player_name = "Player"`, `auth_uuid = offline_uuid("Player")` (MD5 of `OfflinePlayer:{name}`, version/variant bits fixed, `args.rs:88`), `auth_access_token = ""`, `auth_session = ""`, `clientid = ""`, `auth_xuid = ""`, `user_properties = "{}"`, `user_type = "legacy"`, `version_type = "release"`, `launcher_name = "Sonata"`. There is no user profile model, no per-instance player name, no skin/cape handling. `ArgType::get_default_value` (unused fallbacks, incl. `"Melicta"`) is dead code: `ArgType` has zero call sites outside `args.rs`.

## 7. Launch argument assembly

- `src/instance/launch/resolved.rs` — the single real pipeline: `prepare()` (installed profile) and `prepare_legacy()` (vanilla/legacy, synthesizes an `InstalledProfile`) both funnel into `prepare_command()` (line 150), which builds `LaunchCommand { java, game_dir, args, natives, runtime_pins }`; `spawn()` (line 434) runs `async_std::process::Command::new(java).current_dir(game_dir).args(args)` after stripping `CURSEFORGE_API_KEY`, `DATABASE_URL`, `SONATA_MC_HOME`, `JAVA_TOOL_OPTIONS`, `_JAVA_OPTIONS`, `JDK_JAVA_OPTIONS`, `CLASSPATH`, `LD_PRELOAD`, `DYLD_INSERT_LIBRARIES`.
- `src/instance/launch/prepare.rs` — legacy input fetch only (`linked_libs_at` + cached manifest) → `resolved::prepare_legacy`. `src/instance/launch/arguments.rs` — `${placeholder}` substitution (`substitute`) and rule-aware flattening of manifest `arguments/jvm|game` (`flatten`); unknown placeholder ⇒ `ArgumentError::UnknownPlaceholder`. `src/instance/launch/args.rs` — `ArgType` placeholder/manifest-key table (unused) + `offline_uuid`. `src/instance/launch/traits.rs` — `+traits` (`FirstThreadOnMacOS` ⇒ `-XstartOnFirstThread`). `natives.rs` — `.sonata-natives` scratch + ownership; `resolved.rs::adapt_forge_ignore_list`, `is_dangerous_jvm_flag`, `is_valid_logging_arg` guard the argv.
- argv order: `-Xms/-Xmx` → manifest JVM args (`-cp` injected if absent) → `-Djava.library.path` → user `settings.jvm_args` → startup traits → logging `-Dlog4j…` → main class → flattened game args.
- `--accessToken` / `--uuid`: only as manifest-driven placeholders `${auth_access_token}` / `${auth_uuid}` resolved from the hardcoded map above. `--server` / `--quickPlayMultiplayer` / `--quickPlayPath` / `--quickPlaySingleplayer`: **not handled at all** — they are not in the variables map, so a modern manifest containing them fails with `UnknownPlaceholder`; nothing injects a server address today (only `game_directory`, `assets_root`, `assets_index_name`, `game_assets`, `library_directory`, `natives_directory`, `classpath`, `classpath_separator`, `launcher_name`, `launcher_version`, `version_name`, `version_type`, `path`).
- How a launcher injects a custom token today: it cannot, without editing `resolved.rs` (the `variables` HashMap is private to `prepare_command`, `launch/` internals are `pub(crate)`). Nearest legal lever today: `InstanceSettings::jvm_args` (JVM-level only, validated to start with `-`).

## 8. DB layer

- `sqlx 0.8` sqlite, `runtime-async-std`, `SqlitePool`; **307** `sqlx::query*` call sites, of which 24 are compile-time macros (`query!`/`query_as!`/`query_scalar!` in `data/state.rs`, `instance/{storage,options/storage,settings/storage}.rs`) ⇒ offline metadata checked in `.sqlx/` (24 JSON), `SQLX_OFFLINE=true` in `core/.cargo/config.toml`.
- Migrations: `sqlx::migrate!("./migrations")` baked at compile time; 16 files `migrations/0001_init.sql … 0016_legacy_detach_intents.sql`. Tables: `libraries`, `assets`, `java_runtimes`, `instances`, `instances_overview`, `instances_settings`, `settings_global`, `instances_libraries`, `launcher_state`, `instance_installations`, `content_objects`, `content_metadata`, `content_provider_files`, `instance_content`, `content_operations`, `content_object_leases`, `instance_library_placements`, `retention_identity`, `legacy_detach_intents`. Handoff rule: never edit applied 0001–0008; add forward migrations + upgrade fixtures.
- Coupling: **mandatory, not optional** — `GlobalState::bootstrap` always opens a DB (`Config.database_url` or `paths.cache_db()`) and binds it to the layout via `launcher_state('database_layout_v1')` (`DbError::LayoutConflict` on a foreign root). Services take `Arc<Database>`; `Database{pool, layout_lease}`.
- New subsystem (accounts) convention to follow: new module `src/account/{mod,model,error,service,storage,registry}.rs` mirroring `java/` (vertical slice), `trait AccountStore` + `DbAccountStore`, new `migrations/00xx_accounts.sql` (append-only), secrets never logged/serialized, `DbError` mapping for unique/FK (`DbError::Conflict`/`ForeignKey`), registration through a service (registries stay `pub(crate)`), operations via `OperationRegistry` + `OperationSubject` arm.

## 9. Error handling & event bus to the GUI

- `CoreEvent` (`bus/event.rs`) = `Operation(OperationMessage) | Option(OptionUpdateMessage) | Scan(ScanMessage) | Instance(InstanceEvent) | Java(JavaEvent)`, each payload owned by its slice with `From<_>` impls. `EventBus::publish` is lossy-nonblocking (`try_broadcast`, overflow evicts oldest, capacity 1024); consumers `subscribe()`.
- Progress/status: `data/registry/operation/message/` — `OperationMessage{operation_id, OperationEvent::{Start(stages), Update, Finish(outcome)}`, `OperationStage` (FetchManifest, DownloadLibs, DownloadAssets, VerifyFiles, RunModloaderProcessors, ScanInstances, DownloadContent, PublishContent, InstallJava, ValidateJava), `StageStatus`, `StageSnapshot`, `StageResult/StageError`, `Progress::{Determinable{current,total},Indeterminable}`, `ProgressUnit`, `LifeCycle`, `Outcome::{Completed,Failed,Cancelled}`, `ProcessTarget::{File,Dir}` + `FileStatus`/`DirStatus`, `output.rs` (`ProcessorOutput`), `process.rs`.
- GUI pattern (documented + enforced by `tests/public_api.rs`): subscribe first → `core.operations()` reconciliation (active + bounded completed ring, TTL 1 h) → fresh `operations()` on each signal; pruned terminal = "result unavailable", not success. `JobId = OperationId` = session id; durable domain ids are UUIDs (content/managed) and never get a session id.
- Errors: per-slice `thiserror` enums (`AppError`, `DbError`, `InstanceError` incl. `InitError`/`ManifestError`/`LaunchError`/`ContentError`/`ContentInitError`, `JavaError`, `ManagedJavaErrorKind`, `MaintenanceError`, `TaskError`), typed causes preserved (no string-only causes), `Shutdown`/`Task(ShuttingDown)` after `shutdown()`; `ts-rs` on some DTOs for a TS consumer.

## 10. Test conventions

- 121 files contain `#[cfg(test)]` inline modules; big suites are separate `tests.rs`/`*_tests.rs` files under the module (`instance/init/tests.rs`, `instance/content/{api_tests,tests,legacy_tests,installed_tests,crash_tests,admission_tests}.rs`, `java/managed/tests{/,/*}.rs`, `modloader/forge/*_tests.rs`, `utils/download/{tests,transfer/tests}.rs`).
- `httpmock 0.7` is the network fixture (10 files: `instance/init/tests.rs`, `download/{sync,assets/storage,artifacts}/tests`, `content/catalog/mod.rs`, `utils/download/*`, plus `with_test_endpoints` in `content/catalog/mod.rs` and `Repository`/prism base-url injection); loopback allowed, `!cfg!(test)` disables HTTPS-enforcement in tests.
- Isolated fixtures: `tempfile` + `Config { root_override, discover_java_on_startup: false, ..Config::init() }`; subprocess tests re-exec the test binary with an env sentinel (`SONATA_TEST_FOREIGN_ROOT_BOOTSTRAP`, `SONATA_TEST_CONTROLLED_CHILD`) for crash/lock/ownership boundaries; `content/install/checkpoints::wait` test-only crash checkpoints; `#[cfg(test)] mod` helpers (`InstanceContentService::new`, `ContentStaging::create`).
- `tests/public_api.rs` = positive external-consumer contract (5 tests: ownership/lease after drop, foreign-root `LayoutConflict`, coincident roots, shutdown admission on mutators, facade+reports+shutdown flow). `tests/cli_bootstrap.rs` = CLI parse-before-bootstrap contract. `src/lib.rs` = 18 negative `compile_fail` doctests. Gates: `cargo fmt --check`, `cargo check --locked --offline --all-targets`, `cargo test --locked`, `cargo build`, `cargo clippy --all-targets`; current counts in `core/docs/TASKS.md`: 755 lib + 2 CLI + 1 bootstrap + 5 public API + 22 doctests = 785 passed, 5 ignored (Linux); Windows GNU compile/link only.

## 11. Docs intent (core/docs + upstream local_docs) — condensed

- `local_docs/TARGET_STRUCTURE.md`: two cargo features (`server` for tide/HTTP-WS transport) in one codebase; **vertical slices** modelled on `java/` (`model/error/service/storage/registry`); domain emits typed events, serialization only in `server/`; `CoreEvent` is a thin aggregator, payloads owned by slices; YAGNI placement (`data/registry/operation`); dependency arrows must point down (`utils`/`data` leaf, `instance`→`data+utils`, `bus`→payload owners); `main.rs` thin bin, no domain logic; explicit rename table (`Task<'a>`→`OperationSnapshot`, `GlobalDataState`→`GlobalState`, `InstanceDataRow`→`InstanceRecord`, endpoint→`server`); rule: if a **second** progress emitter appears, promote `data/registry/operation/` to a top-level `operation/`.
- `docs/agent-handoff.md` §6.3 consumer boundary: `GlobalState`/`AppError` are the only roots; consumers use `instances()/content()/java()/options()/versions()/modloaders()`; raw pool, mutable registries, low-level install/recovery/storage/process APIs are private; bus-subscribe-before-reconcile; cooperative shutdown, games stopped explicitly; CLI parses before any DB/root side effects.
- Handoff §6.1: durability contract is **process-crash only**, not power-loss; add-only install with `preparing → publishing → completed` journal + leases; recovery replays only `publishing`; corrupt CAS never overwritten; unknown ownership fails closed.
- Handoff §6.2: all four byte domains share `utils::object_store` + real SHA-256 identity; aliases/URLs are hints, not proof; Mojang SHA-1/virtual placements are not collected.
- `docs/TASKS.md` (73 items A/B/D/Q/S/L/P/PLATFORM): consolidated download transports, one `Cancellation`, one launch pipeline, one rule evaluator, one settings event pair, one object-store identity contract, owned `Tasks` supervision/shutdown, typed causes, internal API boundary, GC with age+process gates, process confinement for external installers (Landlock+seccomp on Linux, Seatbelt on macOS, LPAC AppContainer on Windows).
- Still open per docs: F02 processor isolation `BLOCKED`-→sandbox work, F21 regression, native Windows/macOS runtime validation, CurseForge-with-key live path, GUI manual checks; B02/B06/D08/S05/S06 remain `PARTIAL` (historical/unknown data deliberately preserved).
- Upstream audit explicitly anticipated a **non-Minecraft specialized launcher** (`MetaProvider::Mojang` stub, `ExportType::{Sonata,MultiMC,Modrinth}`, `meta_provider` stored per instance) — but nothing for accounts exists.
- `docs/next-gen-change-review.md`, `docs/launcher-core-remediation.md`, `docs/platform-verification.md`, `docs/manual-verification-plan.md`, `core/docs/gui-migration/01..05-*.patch` = evidence + GUI migration snapshots (patches apply to a GUI snapshot, not to `core/`).

## 12. Top 10 files by LOC + quality signals

| LOC | File |
|---|---|
| 1945 | `src/instance/content/api_tests.rs` |
| 1545 | `src/utils/files/directory.rs` |
| 1397 | `src/instance/content/service.rs` |
| 1358 | `src/instance/content/resolve/graph.rs` |
| 1186 | `src/instance/init/tests.rs` |
| 1160 | `src/modloader/forge/install.rs` |
| 1079 | `src/instance/launch/resolved.rs` |
| 1078 | `src/java/managed/tests.rs` |
| 993 | `src/instance/content/retention/tests.rs` |
| 914 | `src/utils/object_store.rs` |

Module size: `instance` 33.9k, `utils` 16.9k, `java` 11.4k, `modloader` 6.9k, `data` 2.0k, `version` 1.4k, root 0.8k, `cli` 0.6k, `bus` 0.13k.

Signals:
- **God-module candidates:** `instance/` (34k LOC, 5 sub-trees incl. a full `content/` subsystem); `InstanceContentService` (1397 LOC, 12 fields incl. `plans`, `jobs`, `mod_index`, `Tasks`, `db`, `store` — orchestrator + state machine + registry); `InstanceService` (885 LOC: CRUD + install + launch + Java policy + settings + mods + retention); `resolved.rs` (assembly + validation + native extraction + spawn + Forge argv adaptation); `files/directory.rs` (1545 LOC capability dump: open/child/relative/create/cleanup/publish).
- **Duplicated/parallel abstractions:** launch has three files for one job (`resolved.rs` installed path + `prepare.rs` legacy path + `arguments.rs`, with `prepare_legacy` re-synthesizing an `InstalledProfile`); `ArgType` is a dead placeholder model duplicating the live `variables` map; download has 4 byte pipelines (`artifacts`, `libs`, `assets`, `java/managed/transfer`) sharing `Syncer` but each with its own error type and store; `content/store/{mod,storage,legacy}.rs` facade re-exports `utils::object_store`; settings vs options overlap (`SettingsService`+`InstanceSettings` vs `OptionsService`+`PageView::Settings`, `SettingsPatch` re-exported); `ModloaderCatalog` is re-created per install inside `InstanceService::install_inner` although `GlobalState` already owns one; `MetaProvider`/`Provider`/`ExportType`/`CatalogSource` are separate closed enums for provider identity.
- **Cycles (intra-crate, all compile):** `bus::event` → `instance::{event,scan,options}` + `data::registry::operation`, while `data::registry::operation` → `bus` and `operation::subject` → `instance::model`; `instance::service` ⇄ `instance::content::service` (content service takes `Arc<InstanceService>`, then borrows its registry/activity/tasks); `maintenance.rs` is `impl GlobalState` living outside `app.rs`. Direction is legal but blocks splitting `bus`/`data` into separate crates.
- **API friction for a specialized launcher:** no trait for mod/content providers (hardcoded `match Provider`); `MetaProvider` closed; `launch` internals `pub(crate)` (no way to inject identity/args); `Database` required (no in-memory/optional mode); `LayoutLease` is process-exclusive per root (one launcher process per data root).
