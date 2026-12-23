mod api;
mod assets;
mod components;
mod ui;

use std::{
    collections::{HashSet, VecDeque},
    hash::{Hash, Hasher},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Instant,
};

use futures::Stream;
use iced::{widget::row, Length, Subscription, Task};
use iced_luminate::{Element, Luminate, Theme};
use iced_texture_cache::TextureCache;
use sonata_launcher_core::{
    build::{model::SyncState, verify::ManifestVerification},
    data::config::Config,
    operations::message::event::OperationEvent,
    GlobalState,
};

use crate::components::progress_display::{self, Stages};

fn init_logging() {
    let level = std::env::var("PLACEDARMES_LOG")
        .or_else(|_| std::env::var("RUST_LOG"))
        .ok()
        .and_then(|value| match value.trim().to_ascii_lowercase().as_str() {
            "trace" => Some(tracing::Level::TRACE),
            "debug" => Some(tracing::Level::DEBUG),
            "info" => Some(tracing::Level::INFO),
            "warn" => Some(tracing::Level::WARN),
            "error" => Some(tracing::Level::ERROR),
            _ => None,
        })
        .unwrap_or(tracing::Level::INFO);
    let _ = tracing_subscriber::fmt()
        .with_max_level(level)
        .with_writer(std::io::stdout)
        .try_init();
}

fn main() -> iced::Result {
    init_logging();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        "starting Place D'armes launcher"
    );
    let luminate = Luminate::with_theme(Theme::LIGHT);
    let kit = luminate.clone();
    luminate
        .application(
            move || Launcher::new(kit.clone()),
            Launcher::update,
            Launcher::view,
        )
        .title("Place D'armes Launcher")
        .window_size((902.0, 580.0))
        .subscription(Launcher::subscription)
        .run()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Servers,
    Settings,
}

#[derive(Clone)]
pub enum Message {
    Navigate(Page),
    UsernameChanged(String),
    PasswordChanged(String),
    CodeChanged(String),
    Login,
    VerifyCode,
    CoreReady(Result<(Arc<GlobalState>, Result<(), String>), String>),
    LoginFinished(Result<api::LoginResponse, api::ApiError>),
    CodeFinished(Result<api::LoginResponse, api::ApiError>),
    ChallengeStored(Result<i64, String>),
    SessionFinished(
        Result<
            (
                sonata_launcher_core::account::model::AccountProfile,
                Option<String>,
            ),
            String,
        >,
    ),
    SessionRestored(Result<(sonata_launcher_core::account::model::AccountProfile, bool), String>),
    ProfileMetaLoaded(Option<String>),
    ConfigLoaded(Result<api::LauncherConfig, api::ApiError>),
    ServersLoaded(Result<Vec<api::Server>, api::ApiError>),
    InstalledRefreshed(HashSet<String>),
    StatusTick,
    StatusLoaded(String, Result<api::ServerStatus, api::ApiError>),
    SelectServer(String),
    AdjustRam(i32),
    InstallSelected,
    LaunchSelected,
    BuildReady(Result<PreparedInstance, String>),
    SyncFinished(Result<sonata_launcher_core::instance::model::InstanceId, String>),
    LaunchResolved(Result<PreparedInstance, String>),
    LaunchPrepared(Result<PreparedLaunch, String>),
    ProgressTick(Instant),
    LaunchFinished(Result<(), String>),
    CancelBuild,
    SignOut,
    SignedOut(Result<(), String>),
    StopGame,
    ToggleAllowHttp,
    OpenLink(String),
    CoreEvent(sonata_launcher_core::bus::event::CoreEvent),
}

#[derive(Debug, Clone)]
pub struct PreparedInstance {
    pub id: sonata_launcher_core::instance::model::InstanceId,
    pub has_modpack: bool,
    pub server_id: String,
}

#[derive(Clone)]
pub struct PreparedLaunch {
    pub instance: sonata_launcher_core::instance::model::InstanceId,
    pub has_modpack: bool,
    pub identity: sonata_launcher_core::instance::launch::identity::LaunchIdentity,
    pub skin_url: Option<String>,
    pub cape_url: Option<String>,
    pub textures: Vec<(String, u32, u32, Vec<u8>)>,
}

pub struct Launcher {
    pub luminate: Luminate,
    pub page: Page,
    pub api: Arc<api::ApiClient>,
    pub core: Option<Arc<GlobalState>>,
    pub credential_store_unavailable: bool,
    pub allow_http: bool,
    pub logging_in: bool,
    pub signing_out: bool,
    pub username: String,
    pub password: String,
    pub code: String,
    pub pending_user_id: Option<i64>,
    pub profile: Option<sonata_launcher_core::account::model::AccountProfile>,
    pub account_created_at: Option<String>,
    pub config: Option<api::LauncherConfig>,
    pub servers: Vec<api::Server>,
    pub servers_loaded: bool,
    pub installed_servers: HashSet<String>,
    pub notice: String,
    pub selected_server: Option<String>,
    pub launch_server_id: Option<String>,
    pub ram_mb: u32,
    pub preparing_build: bool,
    pub preparation_cancel: Option<Arc<AtomicBool>>,
    pub installing_instance:
        Option<Arc<Mutex<Option<sonata_launcher_core::instance::model::InstanceId>>>>,
    pub syncing: Option<sonata_launcher_core::instance::model::InstanceId>,
    pub stages: Stages,
    pub stage_op_finished: bool,
    pub pending_install_finish: Option<String>,
    pub server_bg_cache: TextureCache,
    pub running_instance: Option<sonata_launcher_core::instance::model::InstanceId>,
    pub launching_instance: Option<sonata_launcher_core::instance::model::InstanceId>,
    pub launch_exited: Option<sonata_launcher_core::instance::model::InstanceId>,
    pub game_logs: VecDeque<String>,
}

#[derive(Clone)]
struct EventSource {
    identity: u8,
    core: Arc<GlobalState>,
}
impl PartialEq for EventSource {
    fn eq(&self, other: &Self) -> bool {
        self.identity == other.identity
    }
}
impl Eq for EventSource {}
impl Hash for EventSource {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.identity.hash(state);
    }
}

fn core_events(source: &EventSource) -> impl Stream<Item = Message> + 'static {
    let receiver = source.core.bus.subscribe();
    futures::stream::unfold(receiver, |mut receiver| async move {
        receiver
            .recv()
            .await
            .ok()
            .map(|event| (Message::CoreEvent(event), receiver))
    })
}

fn parse_address(address: &str) -> Option<(String, u16)> {
    if let Some(rest) = address.strip_prefix('[') {
        let (host, port) = rest.split_once("]:")?;
        host.parse::<std::net::Ipv6Addr>().ok()?;
        return Some((host.to_owned(), parse_port(port)?));
    }
    let (host, port) = address.rsplit_once(':')?;
    if host.contains(':') || !valid_server_host(host) {
        return None;
    }
    Some((host.to_owned(), parse_port(port)?))
}

fn parse_port(value: &str) -> Option<u16> {
    let port = value.parse::<u16>().ok()?;
    (port != 0).then_some(port)
}

fn valid_server_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    if host.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    })
}

fn decode_image(bytes: Vec<u8>) -> Result<(u32, u32, Vec<u8>), api::ApiError> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| api::ApiError::InvalidResponse)?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    limits.max_alloc = Some(16 * 1024 * 1024);
    reader.limits(limits);
    let image = reader
        .decode()
        .map_err(|_| api::ApiError::InvalidResponse)?
        .thumbnail(512, 512)
        .into_rgba8();
    let (width, height) = image.dimensions();
    Ok((width, height, image.into_raw()))
}

fn is_version_older(current: &str, required: &str) -> bool {
    match (
        semver::Version::parse(current),
        semver::Version::parse(required),
    ) {
        (Ok(current), Ok(required)) => current < required,
        _ => false,
    }
}

fn open_link(value: &str) -> Result<(), ()> {
    let url = surf::Url::parse(value).map_err(|_| ())?;
    if !matches!(url.scheme(), "https" | "http")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(());
    }
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut c = std::process::Command::new("explorer.exe");
        c.arg(url.as_str());
        c
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut c = std::process::Command::new("open");
        c.arg(url.as_str());
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url.as_str());
        c
    };
    command.spawn().map(|_| ()).map_err(|_| ())
}

fn fallback_java_majors(mc_version: &str) -> Vec<u32> {
    let trimmed = mc_version.trim();
    if let Some((major, _)) = trimmed.split_once('.') {
        if let Ok(calver) = major.parse::<u32>() {
            if calver >= 26 {
                return vec![25];
            }
        }
    }
    if trimmed.starts_with("1.21") || trimmed.starts_with("1.20.5") || trimmed.starts_with("1.20.6")
    {
        vec![21]
    } else if trimmed.starts_with("1.18")
        || trimmed.starts_with("1.19")
        || trimmed.starts_with("1.20")
    {
        vec![17]
    } else if trimmed.starts_with("1.17") {
        vec![16]
    } else if trimmed.starts_with("1.") {
        vec![8]
    } else {
        vec![21, 17, 8]
    }
}

async fn ensure_java(
    core: &GlobalState,
    majors: &[u32],
    cancel: &AtomicBool,
) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Подготовка отменена".to_owned());
    }
    if majors.is_empty() {
        return Err("Не удалось определить требуемую версию Java".to_owned());
    }
    let majors_label = majors
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    tracing::info!(majors = %majors_label, "ensuring Java runtime");
    let java = core.java();
    java.ensure_discovered().await.map_err(|error| {
        tracing::error!(majors = %majors_label, error = %error, "Java discovery failed");
        "Не удалось обнаружить установленную Java".to_owned()
    })?;
    if java
        .list_all()
        .await
        .map_err(|error| {
            tracing::error!(majors = %majors_label, error = %error, "failed listing Java runtimes");
            "Не удалось прочитать список Java".to_owned()
        })?
        .iter()
        .any(|runtime| majors.contains(&runtime.major))
    {
        tracing::info!(majors = %majors_label, "suitable Java runtime already registered");
        return Ok(());
    }
    let managed = java.managed.clone();
    tracing::info!(majors = %majors_label, "fetching managed Java catalog");
    let packages = managed.catalog(false).await.map_err(|error| {
        tracing::error!(majors = %majors_label, error = ?error, "failed to fetch managed Java catalog");
        "Не удалось получить каталог Java".to_owned()
    })?;
    let package = majors
        .iter()
        .find_map(|&major| {
            packages
                .iter()
                .find(|package| package.major == major)
                .cloned()
        })
        .ok_or_else(|| {
            tracing::error!(majors = %majors_label, "no matching managed Java package in catalog");
            format!("Не найден поддерживаемый пакет Java ({majors_label})")
        })?;
    let major = package.major;
    tracing::info!(major, package_id = %package.id, "starting managed Java installation");
    let id = managed
        .start_install(&package.id)
        .await
        .map_err(|error| {
            tracing::error!(major, package_id = %package.id, error = ?error, "failed starting managed Java install");
            format!("Не удалось начать установку Java {major}")
        })?;
    for _ in 0..600 {
        if cancel.load(Ordering::Acquire) {
            tracing::info!(major, %id, "cancelling managed Java installation");
            let _ = managed.cancel(id).await;
            return Err("Установка Java отменена".to_owned());
        }
        let snapshot = managed.installation(id).await.map_err(|error| {
            tracing::error!(major, %id, error = ?error, "failed polling managed Java status");
            format!("Не удалось проверить установку Java {major}")
        })?;
        match snapshot.stage {
            sonata_launcher_core::java::managed::model::ManagedJavaStage::Ready => {
                tracing::info!(major, %id, "managed Java runtime is ready");
                core.instances().assign_missing().await;
                return Ok(());
            }
            sonata_launcher_core::java::managed::model::ManagedJavaStage::AwaitingValidation => {
                tracing::info!(major, %id, "validating managed Java runtime");
                java.validate_managed(id).await.map_err(|error| {
                    tracing::error!(major, %id, error = ?error, "managed Java validation failed");
                    format!("Не удалось проверить Java {major}")
                })?;
                core.instances().assign_missing().await;
                tracing::info!(major, %id, "managed Java runtime validated");
                return Ok(());
            }
            sonata_launcher_core::java::managed::model::ManagedJavaStage::Failed => {
                tracing::error!(major, %id, "managed Java installation entered Failed stage");
                return Err(format!("Не удалось проверить Java {major}"));
            }
            sonata_launcher_core::java::managed::model::ManagedJavaStage::Cancelled => {
                tracing::info!(major, %id, "managed Java installation cancelled");
                return Err(format!("Установка Java {major} отменена"));
            }
            _ => async_std::task::sleep(std::time::Duration::from_secs(1)).await,
        }
    }
    tracing::error!(major, %id, "timed out waiting for managed Java installation");
    Err(format!("Истекло время установки Java {major}"))
}

async fn prefetch_texture(
    api: Arc<api::ApiClient>,
    url: String,
) -> Option<(String, u32, u32, Vec<u8>)> {
    if url.len() > 2048 {
        return None;
    }
    let bytes = api.fetch_image(&url).await.ok()?;
    let (width, height, rgba) = async_std::task::spawn_blocking(move || decode_image(bytes))
        .await
        .ok()?;
    Some((url, width, height, rgba))
}

async fn collect_installed_servers(
    core: Arc<GlobalState>,
    servers: Vec<api::Server>,
) -> HashSet<String> {
    let mut installed = HashSet::new();
    let builds = core.builds().installations().await.unwrap_or_default();
    let instances = core.instances().list().await.unwrap_or_default();

    for server in servers {
        let has_modpack = !server.modpack_id.trim().is_empty();
        if has_modpack {
            if builds.iter().any(|item| {
                item.build.as_str() == server.modpack_id && item.state == SyncState::Verified
            }) {
                installed.insert(server.id);
            }
        } else {
            let expected_name = format!("server:{}", server.id);
            let loader_kind = if server.loader.trim().is_empty() {
                Some(sonata_launcher_core::modloader::model::LoaderKind::Vanilla)
            } else {
                api::parse_loader_kind(&server.loader)
            };
            let loader_version =
                (!server.loader_version.trim().is_empty()).then(|| server.loader_version.clone());
            if let Some(loader_kind) = loader_kind {
                if instances.iter().any(|record| {
                    record.name == expected_name
                        && record.version == server.mc_version
                        && record.loader == loader_kind
                        && record.loader_version == loader_version
                        && !builds.iter().any(|b| b.instance == record.id)
                }) {
                    installed.insert(server.id);
                }
            }
        }
    }
    installed
}

impl Launcher {
    fn refresh_installed_task(&self) -> Task<Message> {
        let Some(core) = self.core.clone() else {
            return Task::none();
        };
        if self.servers.is_empty() {
            return Task::none();
        }
        let servers = self.servers.clone();
        Task::perform(
            collect_installed_servers(core, servers),
            Message::InstalledRefreshed,
        )
    }

    fn apply_server_ram(&mut self, id: &str) {
        if let Some(server) = self.servers.iter().find(|server| server.id == id) {
            if let Some(limits) = self.config.as_ref().map(|config| &config.ram_limits) {
                if server.min_ram_mb > limits.max_mb {
                    self.notice =
                        "Для этого сервера требуется больше RAM, чем разрешено конфигурацией."
                            .to_owned();
                } else {
                    self.ram_mb = server
                        .recommended_ram_mb
                        .max(server.min_ram_mb)
                        .max(limits.min_mb)
                        .min(limits.max_mb);
                }
            }
        }
    }

    fn complete_install(&mut self, server_id: String) -> Task<Message> {
        self.preparing_build = false;
        self.preparation_cancel = None;
        self.installing_instance = None;
        self.syncing = None;
        self.pending_install_finish = None;
        self.installed_servers.insert(server_id);
        self.launch_server_id = None;
        self.notice.clear();
        self.refresh_installed_task()
    }

    fn validate_launch_preconditions(&mut self) -> Option<(api::Server, Arc<GlobalState>)> {
        if self.signing_out
            || self.preparing_build
            || self.syncing.is_some()
            || self.launching_instance.is_some()
        {
            return None;
        }
        if self.running_instance.is_some() {
            self.notice = "Сначала остановите уже запущенную игру.".to_owned();
            return None;
        }
        let Some(config) = self.config.as_ref() else {
            self.notice = "Не удалось загрузить конфигурацию лаунчера.".to_owned();
            return None;
        };
        if is_version_older(env!("CARGO_PKG_VERSION"), &config.min_supported_version) {
            self.page = Page::Settings;
            self.notice =
                "Эта версия лаунчера больше не поддерживается. Установите обновление.".to_owned();
            return None;
        }
        if self.profile.is_none() {
            self.notice = "Сначала войдите в аккаунт.".to_owned();
            return None;
        }
        let Some(server) = self
            .selected_server
            .as_ref()
            .and_then(|id| self.servers.iter().find(|server| &server.id == id))
            .cloned()
        else {
            self.notice = "Сначала выберите сервер.".to_owned();
            return None;
        };
        if self.profile.as_ref().is_some_and(|p| {
            matches!(
                p.ban,
                sonata_launcher_core::account::model::BanStatus::Banned { .. }
            )
        }) {
            self.notice = "Запуск недоступен: аккаунт заблокирован.".to_owned();
            return None;
        }
        if self.ram_mb < server.min_ram_mb {
            self.notice = format!(
                "Для сервера требуется не менее {} МБ RAM.",
                server.min_ram_mb
            );
            return None;
        }
        let Some(core) = self.core.clone() else {
            self.notice = "Ядро лаунчера ещё запускается.".to_owned();
            return None;
        };
        Some((server, core))
    }

    fn prepare_launch_task(
        &mut self,
        instance: sonata_launcher_core::instance::model::InstanceId,
        has_modpack: bool,
    ) -> Task<Message> {
        self.launching_instance = Some(instance);
        self.launch_exited = None;
        let Some(core) = self.core.clone() else {
            self.launching_instance = None;
            self.launch_server_id = None;
            return Task::none();
        };
        let Some(server) = self
            .launch_server_id
            .as_ref()
            .and_then(|id| self.servers.iter().find(|server| &server.id == id))
            .cloned()
        else {
            self.launching_instance = None;
            self.launch_server_id = None;
            self.notice = "Выбранный сервер больше недоступен.".to_owned();
            return Task::none();
        };
        let Some(profile) = self.profile.as_ref() else {
            self.launching_instance = None;
            self.launch_server_id = None;
            self.notice = "Сначала войдите в аккаунт.".to_owned();
            return Task::none();
        };
        let expected_username = profile.username.clone();
        let expected_uuid = profile.uuid;
        let api = self.api.clone();
        self.notice = "Получаем одноразовый билет…".to_owned();
        Task::perform(
            async move {
                let grant = core.accounts().access().await.map_err(|error| {
                    tracing::warn!(error = %error, "failed obtaining account access token for game session");
                    "Сессия истекла. Войдите снова.".to_owned()
                })?;
                let ticket = api
                    .game_session(&server.id, grant.token.expose())
                    .await
                    .map_err(|error| {
                        tracing::error!(server_id = %server.id, error = %error, "game_session API call failed");
                        "Не удалось создать игровую сессию".to_owned()
                    })?;
                let ticket_deadline =
                    std::time::Instant::now() + std::time::Duration::from_secs(ticket.expires_in);
                if ticket.uuid != expected_uuid
                    || !ticket.username.eq_ignore_ascii_case(&expected_username)
                {
                    tracing::error!(%instance, "game session identity mismatch");
                    return Err("Игровая сессия не соответствует текущему аккаунту".to_owned());
                }
                let (host, port) = parse_address(&ticket.address).ok_or_else(|| {
                    tracing::error!(address = %ticket.address, "invalid server address from game session");
                    "Сервер вернул некорректный адрес".to_owned()
                })?;
                let target =
                    sonata_launcher_core::instance::launch::identity::ServerTarget::new(host, port)
                        .map_err(|error| {
                            tracing::error!(error = %error, "failed constructing ServerTarget");
                            "Некорректный адрес сервера".to_owned()
                        })?
                        .with_name(server.name.clone());
                tracing::info!(
                    %instance,
                    server_address = %target.address(),
                    expires_in = ticket.expires_in,
                    "received game session ticket"
                );
                let skin_url = ticket.skin_url;
                let cape_url = ticket.cape_url;
                let textures = if ticket.expires_in > 10 {
                    futures::future::join_all(
                        [skin_url.clone(), cape_url.clone()]
                            .into_iter()
                            .flatten()
                            .map(|url| {
                                async_std::future::timeout(
                                    std::time::Duration::from_secs(5),
                                    prefetch_texture(api.clone(), url),
                                )
                            }),
                    )
                    .await
                    .into_iter()
                    .filter_map(Result::ok)
                    .flatten()
                    .collect()
                } else {
                    Vec::new()
                };
                let remaining_ttl =
                    ticket_deadline.saturating_duration_since(std::time::Instant::now());
                if remaining_ttl.is_zero() {
                    return Err("Срок действия игрового билета истёк до запуска".to_owned());
                }
                let identity =
                    sonata_launcher_core::instance::launch::identity::LaunchIdentity::ticket(
                        ticket.username,
                        ticket.uuid,
                        sonata_launcher_core::utils::secret::SecretString::new(ticket.ticket),
                        remaining_ttl,
                        Some(target),
                    );
                Ok(PreparedLaunch {
                    instance,
                    has_modpack,
                    identity,
                    skin_url,
                    cape_url,
                    textures,
                })
            },
            Message::LaunchPrepared,
        )
    }

    fn new(luminate: Luminate) -> (Self, Task<Message>) {
        let api = Arc::new(api::ApiClient::new(None));
        tracing::info!(api_base = %api.base_url(), "initializing launcher state and core");
        let startup_api = api.clone();
        let startup = Task::perform(
            async move {
                let mut config = Config::init();
                config.root_override =
                    std::env::var_os("PLACEDARMES_HOME").map(std::path::PathBuf::from);
                config.manifest_verification = Some(ManifestVerification::Unverified);
                config.identity_provider = Some(startup_api.clone());
                let core = GlobalState::new(config).await.map_err(|error| {
                    tracing::error!(error = %error, "GlobalState bootstrap failed");
                    "Не удалось запустить ядро лаунчера".to_owned()
                })?;
                let core = Arc::new(core);
                let vault = core.accounts().vault_status().await.map_err(|error| {
                    tracing::warn!(error = %error, "credential vault unavailable");
                    "Системное хранилище учётных данных недоступно".to_owned()
                });
                Ok((core, vault))
            },
            Message::CoreReady,
        );
        (
            Self {
                luminate,
                page: Page::Servers,
                api,
                core: None,
                credential_store_unavailable: false,
                allow_http: false,
                logging_in: false,
                signing_out: false,
                username: String::new(),
                password: String::new(),
                code: String::new(),
                pending_user_id: None,
                profile: None,
                account_created_at: None,
                config: None,
                servers: Vec::new(),
                servers_loaded: false,
                installed_servers: HashSet::new(),
                notice: String::new(),
                selected_server: None,
                launch_server_id: None,
                ram_mb: 4096,
                preparing_build: false,
                preparation_cancel: None,
                installing_instance: None,
                syncing: None,
                stages: Stages::default(),
                stage_op_finished: false,
                pending_install_finish: None,
                server_bg_cache: TextureCache::new(),
                running_instance: None,
                launching_instance: None,
                launch_exited: None,
                game_logs: VecDeque::new(),
            },
            startup,
        )
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Navigate(page) => self.page = page,
            Message::UsernameChanged(value) => self.username = value,
            Message::PasswordChanged(value) => self.password = value,
            Message::CodeChanged(value) => self.code = value,
            Message::SelectServer(id) => {
                self.page = Page::Servers;
                if !self.preparing_build && self.syncing.is_none() {
                    self.selected_server = Some(id.clone());
                    self.apply_server_ram(&id);
                }
            }
            Message::AdjustRam(direction) => {
                if let Some(limits) = self.config.as_ref().map(|config| &config.ram_limits) {
                    let delta = limits.step_mb.max(1) as i32 * direction;
                    let server_min = self
                        .selected_server
                        .as_ref()
                        .and_then(|id| self.servers.iter().find(|server| &server.id == id))
                        .map_or(0, |server| server.min_ram_mb);
                    let minimum = limits.min_mb.max(server_min);
                    if minimum > limits.max_mb {
                        self.notice =
                            "Для выбранного сервера конфигурация не позволяет выделить достаточно RAM."
                                .to_owned();
                    } else {
                        self.ram_mb = (self.ram_mb as i32 + delta)
                            .clamp(minimum as i32, limits.max_mb as i32)
                            as u32;
                    }
                }
            }
            Message::StatusTick => {
                if let (Some(core), Some(instance)) = (&self.core, self.running_instance) {
                    if !core
                        .instances()
                        .running()
                        .iter()
                        .any(|(id, _)| *id == instance)
                    {
                        self.running_instance = None;
                    }
                }
                if self.profile.is_some() && self.page == Page::Servers {
                    if let Some(id) = self.selected_server.clone() {
                        let api = self.api.clone();
                        return Task::perform(
                            async move {
                                let result = api.server_status(&id).await;
                                (id, result)
                            },
                            |(id, result)| Message::StatusLoaded(id, result),
                        );
                    }
                }
            }
            Message::StatusLoaded(id, Ok(status)) => {
                tracing::debug!(
                    server_id = %id,
                    status = %status.status,
                    online = status.online_players,
                    max = status.max_players,
                    ping_ms = ?status.ping_ms,
                    "updated server status"
                );
                if let Some(server) = self.servers.iter_mut().find(|server| server.id == id) {
                    server.status = status.status;
                    server.online_players = status.online_players;
                    server.max_players = status.max_players;
                    server.ping_ms = status.ping_ms;
                }
            }
            Message::StatusLoaded(id, Err(error)) => {
                tracing::warn!(server_id = %id, error = %error, "failed polling server status");
            }
            Message::CancelBuild => {
                if let (Some(core), Some(instance)) = (&self.core, self.syncing) {
                    tracing::info!(%instance, "cancelling build sync");
                    core.builds().cancel_sync(instance);
                    self.stages.cancel();
                    self.notice = "Отменяем синхронизацию…".to_owned();
                } else if self.preparing_build {
                    tracing::info!("cancelling build preparation");
                    if let Some(cancel) = &self.preparation_cancel {
                        cancel.store(true, Ordering::Release);
                    }
                    if let (Some(core), Some(shared)) = (&self.core, &self.installing_instance) {
                        let instance = *shared
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let Some(instance) = instance {
                            core.instances().cancel_install(instance);
                        }
                    }
                    self.stages.cancel();
                    self.notice = "Отменяем подготовку сборки…".to_owned();
                }
            }
            Message::ProgressTick(_now) => {
                // Triggers periodic view redraws so ProgressDisplay elapsed timers stay live.
            }
            Message::SignOut => {
                if self.signing_out
                    || self.preparing_build
                    || self.syncing.is_some()
                    || self.launching_instance.is_some()
                {
                    self.notice = "Дождитесь завершения подготовки запуска.".to_owned();
                    return Task::none();
                }
                if let Some(core) = self.core.clone() {
                    tracing::info!("signing out of account");
                    self.signing_out = true;
                    let api = self.api.clone();
                    return Task::perform(
                        async move {
                            if let Ok(grant) = core.accounts().access().await {
                                if let Err(error) = api.logout(grant.token.expose()).await {
                                    tracing::warn!(error = %error, "remote logout failed; proceeding with local sign-out");
                                }
                            }
                            core.accounts().sign_out().await.map_err(|error| {
                                tracing::error!(error = %error, "local account sign_out failed");
                                "Не удалось очистить системное хранилище учётных данных".to_owned()
                            })
                        },
                        Message::SignedOut,
                    );
                }
            }
            Message::SignedOut(result) => {
                tracing::info!(ok = result.is_ok(), "sign out finished");
                self.signing_out = false;
                self.profile = None;
                self.account_created_at = None;
                self.page = Page::Servers;
                self.stages = Stages::default();
                self.stage_op_finished = false;
                self.game_logs.clear();
                if result.is_err() {
                    self.credential_store_unavailable = true;
                }
                self.notice = result.err().unwrap_or_default();
            }
            Message::StopGame => {
                if let (Some(core), Some(instance)) = (&self.core, self.running_instance) {
                    tracing::info!(%instance, "stopping running game instance");
                    if let Err(error) = core.instances().kill(instance) {
                        tracing::error!(%instance, error = %error, "failed to stop game instance");
                    } else {
                        self.notice = "Останавливаем игру…".to_owned();
                    }
                }
            }
            Message::ToggleAllowHttp => {
                self.allow_http = !self.allow_http;
                tracing::warn!(
                    allow_http = self.allow_http,
                    "toggled plain HTTP transport setting"
                );
                self.api.set_allow_http(self.allow_http);
                if let Some(core) = &self.core {
                    core.builds().set_allow_http(self.allow_http);
                }
                if self.allow_http {
                    self.notice =
                        "Разрешены подключения по небезопасному HTTP (включая вход и сборку)."
                            .to_owned();
                } else {
                    self.notice = "Небезопасный HTTP отключён; требуется HTTPS.".to_owned();
                }
            }
            Message::OpenLink(url) => {
                if open_link(&url).is_err() {
                    self.notice = "Не удалось открыть ссылку.".to_owned();
                }
            }
            Message::CoreEvent(event) => match event {
                sonata_launcher_core::bus::event::CoreEvent::Instance(
                    sonata_launcher_core::instance::event::InstanceEvent::PreparingStart(id),
                ) => {
                    tracing::info!(%id, "instance preparing start");
                }
                sonata_launcher_core::bus::event::CoreEvent::Instance(
                    sonata_launcher_core::instance::event::InstanceEvent::Started { id, pid },
                ) => {
                    tracing::info!(%id, pid, "instance started");
                    if self.launching_instance == Some(id) {
                        self.running_instance = Some(id);
                    }
                }
                sonata_launcher_core::bus::event::CoreEvent::Instance(
                    sonata_launcher_core::instance::event::InstanceEvent::LaunchFailed(id),
                ) => {
                    tracing::error!(%id, "instance launch failed");
                    if self.launching_instance == Some(id) {
                        self.launching_instance = None;
                        self.launch_server_id = None;
                        self.launch_exited = None;
                        self.notice = "Игра не запустилась.".to_owned();
                    }
                }
                sonata_launcher_core::bus::event::CoreEvent::Instance(
                    sonata_launcher_core::instance::event::InstanceEvent::Exited { id, code },
                ) => {
                    tracing::info!(%id, ?code, "instance exited");
                    if self.launching_instance == Some(id) || self.running_instance == Some(id) {
                        if self.launching_instance == Some(id) {
                            self.launch_exited = Some(id);
                        }
                        if self.running_instance == Some(id) {
                            self.running_instance = None;
                        }
                        self.notice = format!(
                            "Игра завершилась (код {}).",
                            code.map_or_else(|| "нет".to_owned(), |value| value.to_string())
                        );
                    }
                }
                sonata_launcher_core::bus::event::CoreEvent::Instance(
                    sonata_launcher_core::instance::event::InstanceEvent::Output {
                        id,
                        stream,
                        line,
                    },
                ) => {
                    let label = match stream {
                        sonata_launcher_core::instance::event::ProcessStream::Stdout => "OUT",
                        sonata_launcher_core::instance::event::ProcessStream::Stderr => "ERR",
                    };
                    tracing::info!(%id, stream = label, "{line}");
                    if self.launching_instance == Some(id) || self.running_instance == Some(id) {
                        self.game_logs.push_back(format!("[{label}] {line}"));
                        while self.game_logs.len() > 250 {
                            self.game_logs.pop_front();
                        }
                    }
                }
                sonata_launcher_core::bus::event::CoreEvent::Account(
                    sonata_launcher_core::account::event::AccountEvent::CredentialStoreUnavailable {
                        backend,
                    },
                ) => {
                    tracing::error!(backend, "credential store unavailable");
                    self.credential_store_unavailable = true;
                    self.notice = "Системное хранилище учётных данных недоступно.".to_owned();
                }
                sonata_launcher_core::bus::event::CoreEvent::Account(
                    sonata_launcher_core::account::event::AccountEvent::Blocked { account, .. },
                ) => {
                    tracing::warn!(account = account.get(), "account blocked");
                    if let Some(profile) =
                        self.core.as_ref().and_then(|core| core.accounts().profile())
                    {
                        self.profile = Some(profile);
                    }
                    self.notice = "Вход ограничен: аккаунт заблокирован.".to_owned();
                }
                sonata_launcher_core::bus::event::CoreEvent::Account(
                    sonata_launcher_core::account::event::AccountEvent::Expired { account },
                ) => {
                    tracing::warn!(account = account.get(), "account session expired");
                    self.notice = "Сессия истекла. Выйдите из аккаунта и войдите снова.".to_owned();
                }
                sonata_launcher_core::bus::event::CoreEvent::Account(event) => {
                    tracing::info!(?event, "account event");
                }
                sonata_launcher_core::bus::event::CoreEvent::Build(event) => {
                    tracing::info!(?event, "build event");
                }
                sonata_launcher_core::bus::event::CoreEvent::Java(event) => {
                    tracing::info!(?event, "java event");
                }
                sonata_launcher_core::bus::event::CoreEvent::Operation(message) => {
                    tracing::debug!(?message, "core operation event");
                    if self.preparing_build || self.syncing.is_some() {
                        self.stages.apply(&message, Instant::now());
                        if matches!(message.data, OperationEvent::Finish(_))
                            && self.stages.operation_id() == Some(message.operation_id)
                            && !self.stages.is_awaiting_tail()
                        {
                            self.stage_op_finished = true;
                            if let Some(server_id) = self.pending_install_finish.take() {
                                return self.complete_install(server_id);
                            }
                        }
                    }
                }
                sonata_launcher_core::bus::event::CoreEvent::Option(message) => {
                    tracing::debug!(?message, "instance option event");
                }
                sonata_launcher_core::bus::event::CoreEvent::Scan(message) => {
                    tracing::debug!(?message, "instance scan event");
                }
                sonata_launcher_core::bus::event::CoreEvent::Instance(event) => {
                    tracing::debug!(?event, "instance event");
                }
            },
            Message::InstallSelected => {
                let Some((server, core)) = self.validate_launch_preconditions() else {
                    return Task::none();
                };
                tracing::info!(
                    server_id = %server.id,
                    modpack_id = %server.modpack_id,
                    java_version = %server.java_version,
                    ram_mb = self.ram_mb,
                    "starting server install pipeline"
                );
                self.launch_server_id = Some(server.id.clone());
                self.stages = Stages::default();
                if !server.modpack_id.trim().is_empty() {
                    use sonata_launcher_core::operations::message::stage::OperationStage;
                    self.stages.set_tail(&[
                        OperationStage::FetchManifest,
                        OperationStage::CleanupFiles,
                        OperationStage::VerifyFiles,
                        OperationStage::DownloadBuild,
                    ]);
                }
                self.stage_op_finished = false;
                self.pending_install_finish = None;
                self.notice.clear();
                let preparation_cancel = Arc::new(AtomicBool::new(false));
                let installing_instance = Arc::new(Mutex::new(None));
                self.preparation_cancel = Some(preparation_cancel.clone());
                self.installing_instance = Some(installing_instance.clone());
                let api = self.api.clone();
                let provider: Arc<dyn sonata_launcher_core::build::provider::ManifestProvider> =
                    self.api.clone();
                let ram_mb = self.ram_mb;
                self.preparing_build = true;
                return Task::perform(
                    async move {
                        let mut java_majors = api::parse_java_majors(&server.java_version);
                        if java_majors.is_empty() && !server.mc_version.trim().is_empty() {
                            java_majors = match api.prism_java_majors(&server.mc_version).await {
                                Ok(majors) if !majors.is_empty() => {
                                    tracing::info!(
                                        mc_version = %server.mc_version,
                                        ?majors,
                                        "resolved Java majors from Prism metadata"
                                    );
                                    majors
                                }
                                Ok(_) => fallback_java_majors(&server.mc_version),
                                Err(error) => {
                                    tracing::warn!(
                                        mc_version = %server.mc_version,
                                        error = %error,
                                        "failed resolving Java majors from Prism metadata; using fallback"
                                    );
                                    fallback_java_majors(&server.mc_version)
                                }
                            };
                        }
                        if java_majors.is_empty() {
                            java_majors = fallback_java_majors(&server.mc_version);
                        }
                        ensure_java(&core, &java_majors, &preparation_cancel).await?;
                        if preparation_cancel.load(Ordering::Acquire) {
                            return Err("Подготовка отменена".to_owned());
                        }
                        let has_modpack = !server.modpack_id.trim().is_empty();
                        let instance = if has_modpack {
                            let build = sonata_launcher_core::build::model::BuildKey::new(
                                server.modpack_id.clone(),
                            )
                            .map_err(|error| {
                                tracing::error!(error = %error, "invalid build key");
                                "Некорректный идентификатор сборки".to_owned()
                            })?;
                            tracing::info!(build = %build, "provisioning build instance");
                            let builds = core.builds();
                            let installation = builds
                                .provision(provider.as_ref(), &build)
                                .await
                                .map_err(|error| {
                                    tracing::error!(build = %build, error = %error, "build provision failed");
                                    "Не удалось подготовить сборку".to_owned()
                                })?;
                            tracing::info!(
                                instance = %installation.instance,
                                build = %installation.build,
                                "build provisioned"
                            );
                            installation.instance
                        } else {
                            if server.mc_version.trim().is_empty() {
                                return Err("На сервере не указана версия Minecraft".to_owned());
                            }
                            let manifest_url = api::prism_manifest_url(&server.mc_version)
                                .map_err(|_| "Некорректная версия Minecraft".to_owned())?;
                            let loader_kind = if server.loader.trim().is_empty() {
                                sonata_launcher_core::modloader::model::LoaderKind::Vanilla
                            } else {
                                api::parse_loader_kind(&server.loader).ok_or_else(|| {
                                    tracing::error!(loader = %server.loader, "unsupported server loader");
                                    "Неподдерживаемый загрузчик модов".to_owned()
                                })?
                            };
                            let loader_version = (!server.loader_version.trim().is_empty())
                                .then(|| server.loader_version.clone());
                            let loader_spec =
                                sonata_launcher_core::modloader::model::LoaderSpec {
                                    kind: loader_kind,
                                    version: loader_version,
                                };
                            let instance_name = format!("server:{}", server.id);
                            let instances = core.instances();
                            let builds = core.builds();
                            let existing_records = instances.list().await.map_err(|error| {
                                tracing::error!(error = %error, "failed listing launcher instances");
                                "Не удалось прочитать список игровых клиентов".to_owned()
                            })?;
                            let mut matched = None;
                            for record in existing_records {
                                if record.name == instance_name
                                    && record.version == server.mc_version
                                    && record.loader == loader_spec.kind
                                    && record.loader_version == loader_spec.version
                                    && builds.installation(record.id).await.ok().flatten().is_none()
                                {
                                    matched = Some(record.id);
                                    break;
                                }
                            }
                            match matched {
                                Some(id) => {
                                    tracing::info!(
                                        instance = %id,
                                        server_id = %server.id,
                                        mc_version = %server.mc_version,
                                        "reusing unmanaged server instance"
                                    );
                                    id
                                }
                                None => {
                                    tracing::info!(
                                        server_id = %server.id,
                                        mc_version = %server.mc_version,
                                        loader = ?loader_spec.kind,
                                        "creating unmanaged server instance"
                                    );
                                    let record = instances
                                        .create_with_loader(
                                            instance_name,
                                            server.mc_version.clone(),
                                            loader_spec,
                                            manifest_url,
                                            "prism".to_owned(),
                                        )
                                        .await
                                        .map_err(|error| {
                                            tracing::error!(
                                                server_id = %server.id,
                                                error = %error,
                                                "failed creating unmanaged server instance"
                                            );
                                            "Не удалось создать игровой клиент".to_owned()
                                        })?;
                                    record.id
                                }
                            }
                        };
                        if preparation_cancel.load(Ordering::Acquire) {
                            return Err("Подготовка отменена".to_owned());
                        }
                        let patch = sonata_launcher_core::instance::settings::SettingsPatch {
                            memory_min: Some(Some((ram_mb / 2) as i64)),
                            memory_max: Some(Some(ram_mb as i64)),
                            ..Default::default()
                        };
                        core.instances()
                            .update_settings(instance, &patch)
                            .await
                            .map_err(|error| {
                                tracing::error!(instance = %instance, error = %error, "failed updating instance RAM settings");
                                "Не удалось сохранить лимит памяти".to_owned()
                            })?;
                        if preparation_cancel.load(Ordering::Acquire) {
                            return Err("Подготовка отменена".to_owned());
                        }
                        *installing_instance
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(instance);
                        let install_done = Arc::new(AtomicBool::new(false));
                        let watcher_done = install_done.clone();
                        let watcher_cancel = preparation_cancel.clone();
                        let watcher_core = core.clone();
                        let watcher = async move {
                            while !watcher_done.load(Ordering::Acquire) {
                                if watcher_cancel.load(Ordering::Acquire) {
                                    watcher_core.instances().cancel_install(instance);
                                }
                                async_std::task::sleep(std::time::Duration::from_millis(50)).await;
                            }
                        };
                        tracing::info!(%instance, "starting Minecraft and modloader installation");
                        let install_future = async {
                            let result = core.instances().install(instance).await;
                            install_done.store(true, Ordering::Release);
                            result
                        };
                        let (install, ()) = futures::future::join(install_future, watcher).await;
                        *installing_instance
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                        if let Err(error) = install {
                            tracing::error!(%instance, error = %error, "instance install failed");
                            return Err(if preparation_cancel.load(Ordering::Acquire) {
                                "Установка Minecraft отменена".to_owned()
                            } else {
                                "Не удалось установить Minecraft и загрузчик".to_owned()
                            });
                        }
                        if preparation_cancel.load(Ordering::Acquire) {
                            return Err("Установка Minecraft отменена".to_owned());
                        }
                        tracing::info!(%instance, "Minecraft and modloader installation complete");
                        Ok(PreparedInstance {
                            id: instance,
                            has_modpack,
                            server_id: server.id,
                        })
                    },
                    Message::BuildReady,
                );
            }
            Message::LaunchSelected => {
                let Some((server, core)) = self.validate_launch_preconditions() else {
                    return Task::none();
                };
                self.launch_server_id = Some(server.id.clone());
                self.game_logs.clear();
                self.notice.clear();
                let ram_mb = self.ram_mb;
                return Task::perform(
                    async move {
                        let has_modpack = !server.modpack_id.trim().is_empty();
                        let instance = if has_modpack {
                            let builds = core.builds().installations().await.map_err(|error| {
                                tracing::error!(error = %error, "failed listing build installations");
                                "Не удалось проверить установленную сборку".to_owned()
                            })?;
                            builds
                                .into_iter()
                                .find(|item| {
                                    item.build.as_str() == server.modpack_id
                                        && item.state == SyncState::Verified
                                })
                                .map(|item| item.instance)
                                .ok_or_else(|| {
                                    "Сборка ещё не установлена или требует проверки.".to_owned()
                                })?
                        } else {
                            let instance_name = format!("server:{}", server.id);
                            let loader_kind = if server.loader.trim().is_empty() {
                                sonata_launcher_core::modloader::model::LoaderKind::Vanilla
                            } else {
                                api::parse_loader_kind(&server.loader)
                                    .ok_or_else(|| "Неподдерживаемый загрузчик модов".to_owned())?
                            };
                            let loader_version = (!server.loader_version.trim().is_empty())
                                .then(|| server.loader_version.clone());
                            let records = core.instances().list().await.map_err(|error| {
                                tracing::error!(error = %error, "failed listing launcher instances");
                                "Не удалось прочитать список игровых клиентов".to_owned()
                            })?;
                            records
                                .into_iter()
                                .find(|record| {
                                    record.name == instance_name
                                        && record.version == server.mc_version
                                        && record.loader == loader_kind
                                        && record.loader_version == loader_version
                                })
                                .map(|record| record.id)
                                .ok_or_else(|| "Клиент ещё не установлен.".to_owned())?
                        };
                        let patch = sonata_launcher_core::instance::settings::SettingsPatch {
                            memory_min: Some(Some((ram_mb / 2) as i64)),
                            memory_max: Some(Some(ram_mb as i64)),
                            ..Default::default()
                        };
                        core.instances()
                            .update_settings(instance, &patch)
                            .await
                            .map_err(|error| {
                                tracing::error!(instance = %instance, error = %error, "failed updating instance RAM settings");
                                "Не удалось сохранить лимит памяти".to_owned()
                            })?;
                        Ok(PreparedInstance {
                            id: instance,
                            has_modpack,
                            server_id: server.id,
                        })
                    },
                    Message::LaunchResolved,
                );
            }
            Message::LaunchResolved(Ok(prepared)) => {
                return self.prepare_launch_task(prepared.id, prepared.has_modpack);
            }
            Message::LaunchResolved(Err(error)) => {
                self.launch_server_id = None;
                self.notice = error;
                return self.refresh_installed_task();
            }
            Message::BuildReady(Ok(prepared)) => {
                self.preparation_cancel = None;
                self.installing_instance = None;
                if !prepared.has_modpack {
                    tracing::info!(
                        instance = %prepared.id,
                        server_id = %prepared.server_id,
                        "unmanaged instance installed"
                    );
                    if self.stage_op_finished || self.stages.operation_id().is_none() {
                        return self.complete_install(prepared.server_id);
                    }
                    self.pending_install_finish = Some(prepared.server_id);
                    return Task::none();
                }
                self.preparing_build = false;
                let instance = prepared.id;
                tracing::info!(%instance, "starting build file synchronization");
                self.syncing = Some(instance);
                self.stage_op_finished = false;
                let core = self.core.clone().expect("core exists after provisioning");
                let provider: Arc<dyn sonata_launcher_core::build::provider::ManifestProvider> =
                    self.api.clone();
                return Task::perform(
                    async move {
                        let report = core
                            .builds()
                            .sync(instance, provider.as_ref())
                            .await
                            .map_err(|error| {
                                tracing::error!(%instance, error = %error, "build sync failed");
                                "Не удалось синхронизировать файлы сборки".to_owned()
                            })?;
                        tracing::info!(
                            %instance,
                            revision = %report.revision,
                            removed_files = report.removed_files,
                            already_verified = report.already_verified,
                            downloaded = report.downloaded,
                            bytes = report.bytes,
                            "build sync complete"
                        );
                        Ok(instance)
                    },
                    Message::SyncFinished,
                );
            }
            Message::SyncFinished(Ok(instance)) => {
                tracing::info!(%instance, "build synced and ready to play");
                if self.stage_op_finished || self.stages.operation_id().is_none() {
                    if let Some(server_id) = self.launch_server_id.take() {
                        return self.complete_install(server_id);
                    }
                    self.preparing_build = false;
                    self.syncing = None;
                    self.notice.clear();
                    return self.refresh_installed_task();
                }
                self.pending_install_finish = self.launch_server_id.clone();
            }
            Message::LaunchPrepared(Ok(prepared)) => {
                let identity_matches = self.profile.as_ref().is_some_and(|profile| {
                    profile.uuid == prepared.identity.uuid()
                        && profile
                            .username
                            .eq_ignore_ascii_case(prepared.identity.username())
                });
                if !identity_matches {
                    self.launching_instance = None;
                    self.launch_server_id = None;
                    self.launch_exited = None;
                    self.notice =
                        "Аккаунт изменился до запуска; запросите новую сессию.".to_owned();
                    return Task::none();
                }
                let Some(core) = self.core.clone() else {
                    self.launching_instance = None;
                    self.launch_server_id = None;
                    self.notice = "Ядро лаунчера недоступно.".to_owned();
                    return Task::none();
                };
                tracing::info!(
                    instance = %prepared.instance,
                    has_modpack = prepared.has_modpack,
                    "spawning game process"
                );
                self.notice = "Запускаем игру…".to_owned();
                return Task::perform(
                    async move {
                        let result = if prepared.has_modpack {
                            core.builds()
                                .launch(prepared.instance, &prepared.identity)
                                .await
                        } else {
                            core.instances()
                                .launch_with(prepared.instance, &prepared.identity)
                                .await
                        };
                        result.map_err(|error| {
                            tracing::error!(instance = %prepared.instance, error = %error, "game launch failed");
                            "Не удалось запустить игру".to_owned()
                        })
                    },
                    Message::LaunchFinished,
                );
            }
            Message::LaunchPrepared(Err(error)) => {
                tracing::error!(error = %error, "launch preparation failed");
                self.launching_instance = None;
                self.launch_server_id = None;
                self.launch_exited = None;
                self.notice = error;
            }
            Message::SyncFinished(Err(error)) => {
                tracing::error!(error = %error, "build sync failed");
                self.preparing_build = false;
                self.syncing = None;
                self.pending_install_finish = None;
                self.launch_server_id = None;
                self.notice = error;
                return self.refresh_installed_task();
            }
            Message::BuildReady(Err(error)) => {
                tracing::error!(error = %error, "build preparation failed");
                self.preparing_build = false;
                self.preparation_cancel = None;
                self.installing_instance = None;
                self.pending_install_finish = None;
                self.launch_server_id = None;
                self.notice = error;
                return self.refresh_installed_task();
            }
            Message::LaunchFinished(Ok(())) => {
                self.launch_server_id = None;
                let instance = self.launching_instance.take();
                if self.launch_exited == instance && instance.is_some() {
                    tracing::info!(?instance, "game already exited before launch task resolved");
                    self.launch_exited = None;
                    self.running_instance = None;
                } else {
                    tracing::info!(?instance, "game launch task completed");
                    self.running_instance = instance;
                    self.notice.clear();
                }
            }
            Message::LaunchFinished(Err(error)) => {
                tracing::error!(error = %error, "game launch failed");
                self.launch_server_id = None;
                if self.launch_exited == self.launching_instance {
                    self.launch_exited = None;
                }
                self.launching_instance = None;
                self.notice = error;
            }
            Message::Login => {
                if self.credential_store_unavailable {
                    tracing::warn!("login blocked: credential store unavailable");
                    self.notice =
                        "Вход недоступен: системное хранилище учётных данных не работает."
                            .to_owned();
                    return Task::none();
                }
                if self.logging_in {
                    return Task::none();
                }
                let api = self.api.clone();
                let username = self.username.clone();
                tracing::info!(
                    username = %username,
                    api_base = %api.base_url(),
                    allow_http = self.allow_http,
                    "submitting login"
                );
                let password = sonata_launcher_core::utils::secret::SecretString::new(
                    std::mem::take(&mut self.password),
                );
                self.logging_in = true;
                self.notice = "Выполняется вход…".to_owned();
                return Task::perform(
                    async move { api.login(&username, password.expose()).await },
                    Message::LoginFinished,
                );
            }
            Message::VerifyCode => {
                if self.credential_store_unavailable {
                    tracing::warn!("2FA verify blocked: credential store unavailable");
                    self.notice =
                        "Вход недоступен: системное хранилище учётных данных не работает."
                            .to_owned();
                    return Task::none();
                }
                if self.logging_in {
                    return Task::none();
                }
                if let Some(user_id) = self.pending_user_id {
                    tracing::info!(user_id, "submitting 2FA verification code");
                    let api = self.api.clone();
                    let code = sonata_launcher_core::utils::secret::SecretString::new(
                        std::mem::take(&mut self.code),
                    );
                    self.logging_in = true;
                    self.notice = "Проверяем код…".to_owned();
                    return Task::perform(
                        async move { api.verify_2fa(user_id, &code).await },
                        Message::CodeFinished,
                    );
                }
            }
            Message::CoreReady(result) => match result {
                Ok((core, vault)) => {
                    tracing::info!(vault_available = vault.is_ok(), "core initialized");
                    core.builds().set_allow_http(self.allow_http);
                    self.core = Some(core.clone());
                    let vault_available = vault.is_ok();
                    if let Err(message) = vault {
                        self.credential_store_unavailable = true;
                        self.notice = message;
                    } else {
                        self.notice.clear();
                    }
                    let api = self.api.clone();
                    return Task::batch([
                        Task::perform(
                            async move { api.launcher_config().await },
                            Message::ConfigLoaded,
                        ),
                        {
                            let api = self.api.clone();
                            Task::perform(
                                async move { api.servers().await },
                                Message::ServersLoaded,
                            )
                        },
                        if vault_available {
                            Task::perform(
                                async move {
                                    let accounts = core.accounts();
                                    match accounts.restore().await {
                                        Ok(Some(_)) => {
                                            let access_available = accounts.access().await.is_ok();
                                            let profile = accounts
                                                .profile()
                                                .ok_or_else(|| "Профиль не найден".to_owned())?;
                                            Ok((profile, access_available))
                                        }
                                        Ok(None) => Err("".to_owned()),
                                        Err(_) => Err("Не удалось восстановить сессию".to_owned()),
                                    }
                                },
                                Message::SessionRestored,
                            )
                        } else {
                            Task::none()
                        },
                    ]);
                }
                Err(error) => {
                    tracing::error!(error = %error, "core startup failed");
                    self.notice = error;
                }
            },
            Message::LoginFinished(result) | Message::CodeFinished(result) => {
                self.logging_in = false;
                match result {
                    Ok(response) if response.status == "2FA_REQUIRED" => {
                        tracing::info!(user_id = ?response.user_id, "login requires 2FA");
                        let Some(user_id) = response.user_id else {
                            self.notice = "Сервер не вернул идентификатор 2FA.".to_owned();
                            return Task::none();
                        };
                        let Some(core) = self.core.clone() else {
                            self.notice = "Ядро лаунчера ещё запускается.".to_owned();
                            return Task::none();
                        };
                        let username = self.username.clone();
                        self.notice = response.message;
                        return Task::perform(
                            async move {
                                let profile =
                                    sonata_launcher_core::account::model::AccountProfile {
                                        id: sonata_launcher_core::account::model::AccountId::from(
                                            user_id,
                                        ),
                                        external_ref: user_id.to_string(),
                                        username,
                                        uuid: uuid::Uuid::nil(),
                                        role: String::new(),
                                        donate_tier: None,
                                        avatar_url: None,
                                        ban: sonata_launcher_core::account::model::BanStatus::NotBanned,
                                    };
                                core.accounts()
                                    .begin_second_factor(
                                        &profile,
                                        std::time::Duration::from_secs(300),
                                    )
                                    .await
                                    .map_err(|error| {
                                        tracing::error!(user_id, error = %error, "begin_second_factor failed");
                                        "Не удалось сохранить состояние подтверждения 2FA"
                                            .to_owned()
                                    })?;
                                Ok(user_id)
                            },
                            Message::ChallengeStored,
                        );
                    }
                    Ok(response) if response.status == "Успех" => {
                        tracing::info!("login accepted by backend; fetching /api/me and adopting session");
                        let api = self.api.clone();
                        let Some(core) = self.core.clone() else {
                            self.notice = "Ядро лаунчера ещё запускается.".to_owned();
                            return Task::none();
                        };
                        self.logging_in = true;
                        self.notice = "Проверяем профиль…".to_owned();
                        return Task::perform(
                            async move {
                                let (update, created_at) = api
                                    .complete_login_with_created_at(response)
                                    .await
                                    .map_err(|e| {
                                        tracing::error!(error = %e, "complete_login failed");
                                        e.to_string()
                                    })?;
                                let accounts = core.accounts();
                                accounts.adopt(update).await.map_err(|error| {
                                    tracing::error!(error = %error, "account adopt failed");
                                    "Не удалось сохранить сессию. Проверьте системное хранилище учётных данных.".to_owned()
                                })?;
                                let profile = accounts
                                    .profile()
                                    .ok_or_else(|| "Профиль не найден".to_owned())?;
                                Ok((profile, created_at))
                            },
                            Message::SessionFinished,
                        );
                    }
                    Ok(response) => {
                        tracing::warn!(status = %response.status, "login returned unknown status");
                        self.notice = "Сервер отклонил вход: неизвестный статус.".to_owned();
                    }
                    Err(error) => {
                        tracing::error!(error = %error, "login/2FA request failed");
                        self.notice = error.to_string();
                    }
                }
            }
            Message::ChallengeStored(Ok(user_id)) => {
                tracing::info!(user_id, "2FA challenge stored");
                self.pending_user_id = Some(user_id);
            }
            Message::ChallengeStored(Err(error)) => {
                tracing::error!(error = %error, "failed storing 2FA challenge");
                self.notice = error;
            }
            Message::SessionFinished(result) => {
                self.logging_in = false;
                match result {
                    Ok((profile, created_at)) => {
                        tracing::info!(
                            username = %profile.username,
                            role = %profile.role,
                            banned = matches!(&profile.ban, sonata_launcher_core::account::model::BanStatus::Banned { .. }),
                            "session authenticated"
                        );
                        self.profile = Some(profile);
                        self.account_created_at = created_at;
                        self.pending_user_id = None;
                        self.notice.clear();
                        return self.refresh_installed_task();
                    }
                    Err(error) if !error.is_empty() => {
                        tracing::error!(error = %error, "session adoption failed");
                        self.notice = error;
                    }
                    Err(_) => {}
                }
            }
            Message::SessionRestored(result) => match result {
                Ok((profile, access_available)) => {
                    let blocked = matches!(
                        &profile.ban,
                        sonata_launcher_core::account::model::BanStatus::Banned { .. }
                    );
                    tracing::info!(
                        username = %profile.username,
                        access_available,
                        blocked,
                        "restored persisted account session"
                    );
                    self.profile = Some(profile);
                    self.notice = if blocked {
                        "Аккаунт заблокирован. Запуск игры недоступен.".to_owned()
                    } else if access_available {
                        String::new()
                    } else {
                        "Сохранённая сессия истекла. Выйдите и войдите снова.".to_owned()
                    };
                    let meta_task = if access_available {
                        if let Some(core) = self.core.clone() {
                            let api = self.api.clone();
                            Task::perform(
                                async move {
                                    let grant = core.accounts().access().await.ok()?;
                                    let user = api.me(grant.token.expose()).await.ok()?;
                                    user.created_at
                                        .as_deref()
                                        .and_then(api::format_registration_date)
                                },
                                Message::ProfileMetaLoaded,
                            )
                        } else {
                            Task::none()
                        }
                    } else {
                        Task::none()
                    };
                    return Task::batch([meta_task, self.refresh_installed_task()]);
                }
                Err(error) if !error.is_empty() => {
                    tracing::warn!(error = %error, "failed restoring session");
                    self.notice = error;
                }
                Err(_) => tracing::debug!("no previous session to restore"),
            },
            Message::ProfileMetaLoaded(created_at) => {
                if created_at.is_some() {
                    self.account_created_at = created_at;
                }
            }
            Message::ConfigLoaded(Ok(config)) => {
                tracing::info!(
                    project = %config.project_name,
                    latest_version = %config.latest_launcher_version,
                    min_supported_version = %config.min_supported_version,
                    ram_min = config.ram_limits.min_mb,
                    ram_max = config.ram_limits.max_mb,
                    ram_default = config.ram_limits.default_mb,
                    "loaded launcher config"
                );
                self.ram_mb = config.ram_limits.default_mb;
                self.config = Some(config);
                if let Some(id) = self.selected_server.clone() {
                    self.apply_server_ram(&id);
                }
            }
            Message::ServersLoaded(Ok(servers)) => {
                tracing::info!(count = servers.len(), "loaded server catalog");
                self.servers_loaded = true;
                self.servers = servers;
                if self.selected_server.is_none() {
                    if let Some(first_id) = self.servers.first().map(|s| s.id.clone()) {
                        self.selected_server = Some(first_id.clone());
                        self.apply_server_ram(&first_id);
                    }
                }
                return self.refresh_installed_task();
            }
            Message::InstalledRefreshed(installed) => {
                self.installed_servers = installed;
            }
            Message::ConfigLoaded(Err(error)) => {
                tracing::error!(error = %error, "failed loading launcher config");
                self.notice = "Не удалось загрузить данные проекта.".to_owned();
            }
            Message::ServersLoaded(Err(error)) => {
                tracing::error!(error = %error, "failed loading servers catalog");
                self.servers_loaded = true;
                self.notice = "Не удалось загрузить данные проекта.".to_owned();
            }
        }
        Task::none()
    }

    fn subscription(&self) -> Subscription<Message> {
        let mut subscriptions = vec![
            iced::time::every(std::time::Duration::from_secs(30)).map(|_| Message::StatusTick)
        ];
        if self.preparing_build || self.syncing.is_some() {
            subscriptions.push(progress_display::ticks().map(Message::ProgressTick));
        }
        if let Some(core) = &self.core {
            subscriptions.push(Subscription::run_with(
                EventSource {
                    identity: 0,
                    core: core.clone(),
                },
                core_events,
            ));
        }
        Subscription::batch(subscriptions)
    }

    fn view(&self) -> Element<'_, Message> {
        if self.profile.is_none() {
            return ui::login::view(self);
        }

        let main_area = match self.page {
            Page::Servers => ui::servers::view(self),
            Page::Settings => ui::settings::view(self),
        };

        row![ui::sidebar::view(self), main_area]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }
}
