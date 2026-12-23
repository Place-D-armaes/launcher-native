use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use async_std::io::ReadExt;
use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sonata_launcher_core::{
    account::{
        model::{AccountId, AccountProfile, BanStatus, SessionKind, SessionUpdate},
        provider::{IdentityProvider, ProviderError},
    },
    build::{
        model::{
            BuildFile, BuildKey, BuildManifest, BuildPath, BuildTotals, CleanupRule,
            JavaRequirement, LoaderRequirement, ManifestSignature,
        },
        provider::{InstallSource, ManifestProvider},
    },
    modloader::model::LoaderKind,
    utils::secret::SecretString,
    version::provider::MetaProvider,
};

const DEFAULT_API: &str = "https://placedarmes.online";
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const MAX_JSON_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_SERVER_COUNT: usize = 100;
const MAX_EVENT_COUNT: usize = 50;

fn truncate_text(value: &mut String, max_chars: usize) {
    if let Some((boundary, _)) = value.char_indices().nth(max_chars) {
        value.truncate(boundary);
    }
}

pub fn prism_manifest_url(mc_version: &str) -> Result<String, ApiError> {
    if !validate_identifier(mc_version, 64) {
        return Err(ApiError::InvalidResponse);
    }
    Ok(format!(
        "https://meta.prismlauncher.org/v1/net.minecraft/{mc_version}.json"
    ))
}

pub fn parse_loader_kind(loader: &str) -> Option<LoaderKind> {
    match loader.trim().to_ascii_lowercase().as_str() {
        "forge" => Some(LoaderKind::Forge),
        "fabric" => Some(LoaderKind::Fabric),
        "quilt" => Some(LoaderKind::Quilt),
        "neoforge" => Some(LoaderKind::NeoForge),
        "cleanroom" => Some(LoaderKind::Cleanroom),
        "vanilla" => Some(LoaderKind::Vanilla),
        _ => None,
    }
}

pub fn parse_java_majors(value: &str) -> Vec<u32> {
    value
        .split(',')
        .filter_map(|part| part.trim().parse::<u32>().ok())
        .filter(|major| *major > 0)
        .collect()
}

fn validate_identifier(value: &str, max_len: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn deserialize_string_or_number<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    match Option::<serde_json::Value>::deserialize(deserializer)? {
        None | Some(serde_json::Value::Null) => Ok(String::new()),
        Some(serde_json::Value::String(s)) => Ok(s),
        Some(serde_json::Value::Number(n)) => Ok(n.to_string()),
        Some(other) => Err(serde::de::Error::custom(format!(
            "expected string, number, or null, got {other}"
        ))),
    }
}

fn parse_list_value<T: for<'de> Deserialize<'de>>(
    value: &serde_json::Value,
    keys: &[&str],
) -> Result<Vec<T>, ApiError> {
    let list = if value.is_array() {
        value
    } else {
        keys.iter().find_map(|key| value.get(*key)).ok_or_else(|| {
            tracing::warn!(?keys, "API list response missing expected array key");
            ApiError::InvalidResponse
        })?
    };
    serde_json::from_value(list.clone()).map_err(|error| {
        tracing::warn!(error = %error, "failed to deserialize API list item");
        ApiError::InvalidResponse
    })
}

fn parse_prism_java_majors(manifest: &serde_json::Value) -> Vec<u32> {
    let prism = manifest
        .get("compatibleJavaMajors")
        .and_then(|value| value.as_array())
        .map(|majors| {
            majors
                .iter()
                .filter_map(|major| major.as_u64())
                .filter_map(|major| u32::try_from(major).ok())
                .collect::<Vec<_>>()
        })
        .filter(|majors| !majors.is_empty());

    let mojang = || {
        manifest
            .get("javaVersion")
            .and_then(|java| java.get("majorVersion"))
            .and_then(|major| major.as_u64())
            .and_then(|major| u32::try_from(major).ok())
            .map(|major| vec![major])
    };

    prism.or_else(mojang).unwrap_or_default()
}

fn valid_credential(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 8192
        && !value
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
}

fn describe_token_field(
    object: Option<&serde_json::Map<String, serde_json::Value>>,
    key: &str,
) -> String {
    let Some(map) = object else {
        return "not-an-object".to_owned();
    };
    match map.get(key) {
        None => "missing".to_owned(),
        Some(serde_json::Value::Null) => "null".to_owned(),
        Some(serde_json::Value::String(value)) => format!(
            "string(len={}, empty={}, ws={}, ctrl={})",
            value.len(),
            value.is_empty(),
            value.chars().any(char::is_whitespace),
            value.chars().any(char::is_control),
        ),
        Some(other) => {
            let kind = match other {
                serde_json::Value::Bool(_) => "bool",
                serde_json::Value::Number(_) => "number",
                serde_json::Value::Array(_) => "array",
                serde_json::Value::Object(_) => "object",
                serde_json::Value::Null | serde_json::Value::String(_) => unreachable!(),
            };
            format!("non-string({kind})")
        }
    }
}

fn redacted_url(value: &str) -> String {
    let Ok(mut url) = surf::Url::parse(value) else {
        return "<invalid URL>".to_owned();
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    url.into()
}

fn transport_err(method: &str, url: &str, error: surf::Error) -> ApiError {
    tracing::error!(
        method,
        url = %redacted_url(url),
        error = %error,
        details = ?error,
        "API HTTP transport failed"
    );
    ApiError::Transport
}

fn http_status_err(method: &str, url: &str, status: u16, body: &str) -> ApiError {
    tracing::warn!(
        method,
        url = %redacted_url(url),
        status,
        body = %body,
        "API returned non-success HTTP status"
    );
    ApiError::Http(status)
}

async fn read_error_body(mut response: surf::Response) -> String {
    let body = response.take_body();
    let mut reader = body.into_reader().take(4096);
    let mut bytes = Vec::new();
    if reader.read_to_end(&mut bytes).await.is_err() || bytes.is_empty() {
        return String::new();
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn redact_sensitive_json(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, val) in map.iter_mut() {
                if matches!(
                    key.as_str(),
                    "token" | "accessToken" | "refreshToken" | "sessionTicket" | "password"
                ) {
                    *val = serde_json::Value::String("<redacted>".to_owned());
                } else {
                    redact_sensitive_json(val);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                redact_sensitive_json(item);
            }
        }
        _ => {}
    }
}

fn format_body_for_log(bytes: &[u8]) -> String {
    if let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(bytes) {
        redact_sensitive_json(&mut value);
        let mut rendered = value.to_string();
        if rendered.len() > 4096 {
            truncate_text(&mut rendered, 4096);
            rendered.push_str("…<truncated>");
        }
        return rendered;
    }
    let mut text = String::from_utf8_lossy(bytes).into_owned();
    if text.len() > 4096 {
        truncate_text(&mut text, 4096);
        text.push_str("…<truncated>");
    }
    text
}

async fn response_json<T: for<'de> Deserialize<'de>>(
    method: &str,
    url: &str,
    mut response: surf::Response,
) -> Result<T, ApiError> {
    let safe_url = redacted_url(url);
    let status: u16 = response.status().into();
    if response
        .header("content-length")
        .and_then(|values| values.get(0))
        .and_then(|value| value.as_str().parse::<usize>().ok())
        .is_some_and(|length| length > MAX_JSON_RESPONSE_BYTES)
    {
        tracing::warn!(method, url = %safe_url, status, "API response exceeded Content-Length limit");
        return Err(ApiError::InvalidResponse);
    }
    let body = response.take_body();
    let mut reader = body.into_reader().take(MAX_JSON_RESPONSE_BYTES as u64 + 1);
    let mut bytes = Vec::new();
    if let Err(error) = reader.read_to_end(&mut bytes).await {
        tracing::warn!(method, url = %safe_url, status, error = %error, "failed reading API response body");
        return Err(ApiError::InvalidResponse);
    }
    if bytes.is_empty() || bytes.len() > MAX_JSON_RESPONSE_BYTES {
        tracing::warn!(
            method,
            url = %safe_url,
            status,
            bytes = bytes.len(),
            "API response body empty or exceeded size limit"
        );
        return Err(ApiError::InvalidResponse);
    }
    let body_preview = format_body_for_log(&bytes);
    tracing::info!(
        method,
        url = %safe_url,
        status,
        body = %body_preview,
        "API response body"
    );
    serde_json::from_slice(&bytes).map_err(|error| {
        tracing::warn!(
            method,
            url = %safe_url,
            status,
            bytes = bytes.len(),
            error = %error,
            "failed to decode API JSON response"
        );
        ApiError::InvalidResponse
    })
}

#[derive(Debug, Clone)]
pub struct ApiClient {
    base: String,
    http: surf::Client,
    allow_http: Arc<AtomicBool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LauncherConfig {
    #[serde(rename = "projectName")]
    pub project_name: String,
    #[serde(
        rename = "latestLauncherVersion",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub latest_launcher_version: String,
    #[serde(
        rename = "minSupportedVersion",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub min_supported_version: String,
    #[serde(
        rename = "downloadUrls",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub download_urls: DownloadUrls,
    #[serde(
        rename = "ramLimits",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub ram_limits: RamLimits,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub links: Links,
}
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct DownloadUrls {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub windows: String,
    #[serde(rename = "macLinux", deserialize_with = "deserialize_null_default")]
    pub mac_linux: String,
}
#[derive(Debug, Clone, Deserialize)]
pub struct RamLimits {
    #[serde(rename = "minMb")]
    pub min_mb: u32,
    #[serde(rename = "maxMb")]
    pub max_mb: u32,
    #[serde(rename = "defaultMb")]
    pub default_mb: u32,
    #[serde(rename = "stepMb")]
    pub step_mb: u32,
}
impl Default for RamLimits {
    fn default() -> Self {
        Self {
            min_mb: 2048,
            max_mb: 16384,
            default_mb: 4096,
            step_mb: 512,
        }
    }
}
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Links {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub site: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub register: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub discord: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub telegram: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Server {
    pub id: String,
    pub name: String,
    #[serde(
        rename = "shortDescription",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub short_description: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub description: String,
    #[serde(
        rename = "mcVersion",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub mc_version: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub loader: String,
    #[serde(
        rename = "loaderVersion",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub loader_version: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub address: String,
    #[serde(rename = "coverUrl", default)]
    pub cover_url: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub mods: Vec<ServerMod>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub port: u16,
    #[serde(
        rename = "modpackId",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub modpack_id: String,
    #[serde(
        rename = "recommendedRamMb",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub recommended_ram_mb: u32,
    #[serde(
        rename = "minRamMb",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub min_ram_mb: u32,
    #[serde(
        rename = "javaVersion",
        default,
        deserialize_with = "deserialize_string_or_number"
    )]
    pub java_version: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub status: String,
    #[serde(
        rename = "onlinePlayers",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub online_players: u32,
    #[serde(
        rename = "maxPlayers",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub max_players: u32,
    #[serde(rename = "pingMs", default)]
    pub ping_ms: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ServerMod {
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub description: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ServerStatus {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub status: String,
    #[serde(
        rename = "onlinePlayers",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub online_players: u32,
    #[serde(
        rename = "maxPlayers",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub max_players: u32,
    #[serde(rename = "pingMs", default)]
    pub ping_ms: Option<u32>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct NewsItem {
    pub title: String,
    #[serde(
        default,
        alias = "shortDescription",
        deserialize_with = "deserialize_null_default"
    )]
    pub description: String,
    #[serde(rename = "mediaUrl", default)]
    pub media_url: Option<String>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct EventItem {
    pub title: String,
    #[serde(
        default,
        alias = "shortDescription",
        deserialize_with = "deserialize_null_default"
    )]
    pub description: String,
}

#[derive(Deserialize)]
struct ManifestDto {
    #[serde(rename = "modpackId")]
    modpack_id: String,
    #[serde(rename = "mcVersion")]
    mc_version: String,
    loader: String,
    #[serde(rename = "loaderVersion")]
    loader_version: String,
    java: JavaDto,
    #[serde(rename = "cleanupRules")]
    cleanup: Vec<CleanupDto>,
    #[serde(rename = "totalFiles")]
    total_files: u64,
    #[serde(rename = "totalSizeBytes")]
    total_bytes: u64,
    files: Vec<FileDto>,
    #[serde(rename = "generatedAt")]
    generated_at: DateTime<Utc>,
    signature: Option<String>,
}
#[derive(Deserialize)]
struct JavaDto {
    #[serde(
        rename = "requiredVersion",
        default,
        deserialize_with = "deserialize_string_or_number"
    )]
    version: String,
}
#[derive(Deserialize)]
struct CleanupDto {
    folder: String,
    strict: bool,
}
#[derive(Deserialize)]
struct FileDto {
    path: String,
    size: u64,
    sha256: String,
    #[serde(rename = "downloadUrl")]
    url: String,
}
#[derive(Deserialize)]
pub struct GameSession {
    #[serde(rename = "sessionTicket")]
    pub ticket: String,
    pub username: String,
    pub uuid: uuid::Uuid,
    #[serde(rename = "serverAddress")]
    pub address: String,
    #[serde(rename = "skinUrl", default)]
    pub skin_url: Option<String>,
    #[serde(rename = "capeUrl", default)]
    pub cape_url: Option<String>,
    #[serde(rename = "expiresIn")]
    pub expires_in: u64,
}
#[derive(Serialize)]
struct ServerBody<'a> {
    #[serde(rename = "serverId")]
    server_id: &'a str,
}

#[derive(Clone, Deserialize)]
pub struct LoginResponse {
    pub status: String,
    #[serde(rename = "userId")]
    pub user_id: Option<i64>,
    #[serde(rename = "accessToken", alias = "token")]
    pub access_token: Option<String>,
    #[serde(rename = "refreshToken")]
    pub refresh_token: Option<String>,
    #[serde(rename = "expiresIn", default)]
    pub expires_in: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub message: String,
}
#[derive(Debug, Clone, Deserialize)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub uuid: uuid::Uuid,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub role: String,
    #[serde(rename = "donateTier")]
    pub donate_tier: Option<String>,
    pub avatar: Option<String>,
    #[serde(
        rename = "isBanned",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub is_banned: bool,
    #[serde(rename = "banReason")]
    pub ban_reason: Option<String>,
    #[serde(
        rename = "createdAt",
        alias = "created_at",
        alias = "registeredAt",
        alias = "registered_at",
        default
    )]
    pub created_at: Option<String>,
}

pub fn format_registration_date(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.format("%d.%m.%Y").to_string());
    }
    if let Some(date_part) = trimmed.split('T').next() {
        if let Ok(date) = chrono::NaiveDate::parse_from_str(date_part, "%Y-%m-%d") {
            return Some(date.format("%d.%m.%Y").to_string());
        }
        if let Ok(date) = chrono::NaiveDate::parse_from_str(date_part, "%d.%m.%Y") {
            return Some(date.format("%d.%m.%Y").to_string());
        }
    }
    None
}
#[derive(Debug, Clone, Deserialize)]
struct Me {
    authenticated: bool,
    user: User,
}
#[derive(Serialize)]
struct LoginBody<'a> {
    username: &'a str,
    password: &'a str,
}
#[derive(Serialize)]
struct TwoFactorBody<'a> {
    #[serde(rename = "userId")]
    user_id: i64,
    code: &'a str,
}
#[derive(Serialize)]
struct RefreshBody<'a> {
    #[serde(rename = "refreshToken")]
    refresh_token: &'a str,
}
#[derive(Deserialize)]
struct RefreshResponse {
    #[serde(rename = "accessToken", alias = "token")]
    access_token: String,
    #[serde(rename = "refreshToken")]
    refresh_token: Option<String>,
    #[serde(rename = "expiresIn", default)]
    expires_in: Option<i64>,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum ApiError {
    #[error("API request failed ({0})")]
    Http(u16),
    #[error("API is unavailable")]
    Transport,
    #[error("Для передачи пароля и токенов требуется HTTPS (разрешите HTTP в Настройках или используйте SONATA_TEST_ALLOW_LOCAL_HTTP=1 для локального mock)")]
    InsecureTransport,
    #[error("API returned an invalid response")]
    InvalidResponse,
}

impl ApiClient {
    pub fn new(base: Option<String>) -> Self {
        let base = base.unwrap_or_else(|| {
            std::env::var("PLACEDARMES_API_BASE").unwrap_or_else(|_| DEFAULT_API.to_owned())
        });
        let http = surf::Config::new()
            .set_timeout(Some(REQUEST_TIMEOUT))
            .try_into()
            .expect("fixed Surf timeout configuration is valid");
        Self {
            base: base.trim_end_matches('/').to_owned(),
            http,
            allow_http: Arc::new(AtomicBool::new(false)),
        }
    }
    pub fn set_allow_http(&self, allow: bool) {
        self.allow_http.store(allow, Ordering::Release);
    }
    pub fn allow_http(&self) -> bool {
        self.allow_http.load(Ordering::Acquire)
    }
    fn http_permitted(&self, url: &surf::Url) -> Result<(), ApiError> {
        if !url.username().is_empty() || url.password().is_some() {
            return Err(ApiError::InvalidResponse);
        }
        if url.scheme() == "https" {
            return Ok(());
        }
        if url.scheme() != "http" {
            return Err(ApiError::InsecureTransport);
        }
        if self.allow_http() {
            return Ok(());
        }
        let loopback = match url.host_str() {
            Some("localhost") => true,
            Some(host) => host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback()),
            None => false,
        };
        if loopback && std::env::var("SONATA_TEST_ALLOW_LOCAL_HTTP").as_deref() == Ok("1") {
            Ok(())
        } else {
            Err(ApiError::InsecureTransport)
        }
    }
    pub async fn fetch_image(&self, value: &str) -> Result<Vec<u8>, ApiError> {
        let url = surf::Url::parse(value).map_err(|_| ApiError::InvalidResponse)?;
        self.http_permitted(&url)?;
        let safe_url = redacted_url(url.as_str());
        tracing::debug!(url = %safe_url, "fetching remote image");
        let mut response = self
            .http
            .get(url)
            .await
            .map_err(|error| transport_err("GET", &safe_url, error))?;
        if !response.status().is_success() {
            let status: u16 = response.status().into();
            let err_body = read_error_body(response).await;
            return Err(http_status_err("GET", &safe_url, status, &err_body));
        }
        if response
            .header("content-length")
            .and_then(|values| values.get(0))
            .and_then(|value| value.as_str().parse::<usize>().ok())
            .is_some_and(|length| length > 8 * 1024 * 1024)
        {
            return Err(ApiError::InvalidResponse);
        }
        let body = response.take_body();
        let mut reader = body.into_reader().take(8 * 1024 * 1024 + 1);
        let mut bytes = Vec::new();
        reader
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| ApiError::InvalidResponse)?;
        if bytes.is_empty() || bytes.len() > 8 * 1024 * 1024 {
            return Err(ApiError::InvalidResponse);
        }
        Ok(bytes)
    }
    pub fn base_url(&self) -> &str {
        &self.base
    }
    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }
    fn check_sensitive_transport(&self) -> Result<(), ApiError> {
        let url = surf::Url::parse(&self.base).map_err(|_| ApiError::InvalidResponse)?;
        self.http_permitted(&url)
    }
    fn segment_url(
        &self,
        prefix: &str,
        segment: &str,
        suffix: Option<&str>,
    ) -> Result<String, ApiError> {
        let mut url = surf::Url::parse(&self.url(prefix)).map_err(|_| ApiError::InvalidResponse)?;
        {
            let mut path = url
                .path_segments_mut()
                .map_err(|_| ApiError::InvalidResponse)?;
            path.pop_if_empty().push(segment);
            if let Some(suffix) = suffix {
                path.push(suffix);
            }
        }
        Ok(url.into())
    }
    async fn get_list<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        keys: &[&str],
    ) -> Result<Vec<T>, ApiError> {
        let value: serde_json::Value = self.get(path, None).await?;
        parse_list_value(&value, keys)
    }
    async fn get<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        token: Option<&str>,
    ) -> Result<T, ApiError> {
        let full_url = self.url(path);
        tracing::info!(method = "GET", url = %redacted_url(&full_url), "sending API request");
        let mut req = self.http.get(&full_url);
        if let Some(token) = token {
            req = req.header("Authorization", format!("Bearer {token}"));
        }
        let res = req
            .await
            .map_err(|error| transport_err("GET", &full_url, error))?;
        let status: u16 = res.status().into();
        if !res.status().is_success() {
            let err_body = read_error_body(res).await;
            return Err(http_status_err("GET", &full_url, status, &err_body));
        }
        response_json("GET", &full_url, res).await
    }
    async fn post<B: Serialize, T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, ApiError> {
        let full_url = self.url(path);
        tracing::info!(method = "POST", url = %redacted_url(&full_url), "sending API request");
        let res = self
            .http
            .post(&full_url)
            .body_json(body)
            .map_err(|error| {
                tracing::error!(method = "POST", url = %redacted_url(&full_url), error = %error, "failed serializing API request body");
                ApiError::InvalidResponse
            })?
            .await
            .map_err(|error| transport_err("POST", &full_url, error))?;
        let status: u16 = res.status().into();
        if !res.status().is_success() {
            let err_body = read_error_body(res).await;
            return Err(http_status_err("POST", &full_url, status, &err_body));
        }
        response_json("POST", &full_url, res).await
    }
    async fn post_login_step<B: Serialize>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<LoginResponse, ApiError> {
        let full_url = self.url(path);
        let safe_url = redacted_url(&full_url);
        tracing::debug!(method = "POST", url = %safe_url, "sending auth API request");
        let res = self
            .http
            .post(&full_url)
            .body_json(body)
            .map_err(|error| {
                tracing::error!(method = "POST", url = %safe_url, error = %error, "failed serializing auth request body");
                ApiError::InvalidResponse
            })?
            .await
            .map_err(|error| transport_err("POST", &full_url, error))?;
        let status: u16 = res.status().into();
        if !res.status().is_success() {
            let err_body = read_error_body(res).await;
            return Err(http_status_err("POST", &full_url, status, &err_body));
        }
        let has_set_cookie = res.header("set-cookie").is_some();
        let value: serde_json::Value = response_json("POST", &full_url, res).await?;
        let object = value.as_object();
        let keys: Vec<&str> = object
            .map(|map| map.keys().map(String::as_str).collect())
            .unwrap_or_default();
        let auth_status = object
            .and_then(|map| map.get("status"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("<non-string>");
        let has_user_id = object.is_some_and(|map| map.contains_key("userId"));
        let access_token_state = describe_token_field(object, "accessToken");
        let token_state = describe_token_field(object, "token");
        let refresh_token_state = describe_token_field(object, "refreshToken");
        tracing::info!(
            path,
            http_status = status,
            has_set_cookie,
            ?keys,
            auth_status,
            has_user_id,
            access_token_state,
            token_state,
            refresh_token_state,
            "received auth API response"
        );
        serde_json::from_value(value).map_err(|error| {
            tracing::warn!(path, error = %error, "failed decoding LoginResponse from auth JSON");
            ApiError::InvalidResponse
        })
    }
    pub async fn login(&self, username: &str, password: &str) -> Result<LoginResponse, ApiError> {
        tracing::info!(
            url = %redacted_url(&self.url("/api/login")),
            username,
            allow_http = self.allow_http(),
            "starting login request"
        );
        self.check_sensitive_transport().map_err(|error| {
            tracing::warn!(url = %redacted_url(&self.base), error = %error, "login blocked by transport policy");
            error
        })?;
        self.post_login_step("/api/login", &LoginBody { username, password })
            .await
    }
    pub async fn verify_2fa(
        &self,
        user_id: i64,
        code: &SecretString,
    ) -> Result<LoginResponse, ApiError> {
        tracing::info!(
            url = %redacted_url(&self.url("/api/login/2fa-verify")),
            user_id,
            allow_http = self.allow_http(),
            "starting 2FA verification request"
        );
        self.check_sensitive_transport().map_err(|error| {
            tracing::warn!(url = %redacted_url(&self.base), error = %error, "2FA blocked by transport policy");
            error
        })?;
        self.post_login_step(
            "/api/login/2fa-verify",
            &TwoFactorBody {
                user_id,
                code: code.expose(),
            },
        )
        .await
    }
    pub async fn complete_login_with_created_at(
        &self,
        response: LoginResponse,
    ) -> Result<(SessionUpdate, Option<String>), ApiError> {
        let Some(access) = response.access_token else {
            tracing::warn!(
                status = %response.status,
                has_user_id = response.user_id.is_some(),
                "complete_login rejected: missing or null accessToken"
            );
            return Err(ApiError::InvalidResponse);
        };
        let Some(refresh) = response.refresh_token else {
            tracing::warn!(
                status = %response.status,
                access_len = access.len(),
                "complete_login rejected: missing or null refreshToken"
            );
            return Err(ApiError::InvalidResponse);
        };
        if !valid_credential(&access) {
            tracing::warn!(
                len = access.len(),
                empty = access.is_empty(),
                has_whitespace = access.chars().any(char::is_whitespace),
                has_control = access.chars().any(char::is_control),
                "complete_login rejected: accessToken failed credential validation"
            );
            return Err(ApiError::InvalidResponse);
        }
        if !valid_credential(&refresh) {
            tracing::warn!(
                len = refresh.len(),
                empty = refresh.is_empty(),
                has_whitespace = refresh.chars().any(char::is_whitespace),
                has_control = refresh.chars().any(char::is_control),
                "complete_login rejected: refreshToken failed credential validation"
            );
            return Err(ApiError::InvalidResponse);
        }
        let expires_in = response.expires_in;
        let user = self.me(&access).await?;
        let created_at = user
            .created_at
            .as_deref()
            .and_then(format_registration_date);
        Ok((
            Self::session_update(user, access, Some(refresh), expires_in),
            created_at,
        ))
    }
    pub async fn me(&self, access: &str) -> Result<User, ApiError> {
        self.check_sensitive_transport()?;
        tracing::info!(url = %redacted_url(&self.url("/api/me")), "fetching current player profile");
        let data: Me = self.get("/api/me", Some(access)).await?;
        if !data.authenticated {
            tracing::warn!("GET /api/me returned authenticated=false");
            return Err(ApiError::Http(401));
        }
        tracing::info!(
            user_id = data.user.id,
            username = %data.user.username,
            role = %data.user.role,
            is_banned = data.user.is_banned,
            "loaded /api/me profile"
        );
        Ok(data.user)
    }
    pub async fn launcher_config(&self) -> Result<LauncherConfig, ApiError> {
        let mut config: LauncherConfig = self.get("/api/launcher/config", None).await?;
        let latest = semver::Version::parse(&config.latest_launcher_version)
            .map_err(|_| ApiError::InvalidResponse)?;
        let minimum = semver::Version::parse(&config.min_supported_version)
            .map_err(|_| ApiError::InvalidResponse)?;
        if minimum > latest {
            return Err(ApiError::InvalidResponse);
        }
        let limits = &mut config.ram_limits;
        if limits.min_mb == 0 || limits.min_mb > limits.max_mb || limits.max_mb > 262_144 {
            return Err(ApiError::InvalidResponse);
        }
        limits.step_mb = limits.step_mb.max(1);
        limits.default_mb = limits.default_mb.clamp(limits.min_mb, limits.max_mb);
        Ok(config)
    }
    pub async fn servers(&self) -> Result<Vec<Server>, ApiError> {
        let servers: Vec<Server> = self.get_list("/api/launcher/servers", &["servers"]).await?;
        let validated = validate_servers(servers)?;
        tracing::info!(count = validated.len(), "validated servers from API");
        Ok(validated)
    }
    pub async fn prism_java_majors(&self, mc_version: &str) -> Result<Vec<u32>, ApiError> {
        let url = prism_manifest_url(mc_version)?;
        tracing::debug!(mc_version, url = %url, "fetching Prism Minecraft metadata for Java majors");
        let res = self
            .http
            .get(&url)
            .await
            .map_err(|error| transport_err("GET", &url, error))?;
        let status: u16 = res.status().into();
        if !res.status().is_success() {
            let err_body = read_error_body(res).await;
            return Err(http_status_err("GET", &url, status, &err_body));
        }
        let manifest: serde_json::Value = response_json("GET", &url, res).await?;
        Ok(parse_prism_java_majors(&manifest))
    }
    pub async fn news(&self) -> Result<Vec<NewsItem>, ApiError> {
        let mut items: Vec<NewsItem> = self
            .get_list("/api/launcher/news", &["news", "slider"])
            .await?;
        items.truncate(5);
        for item in &mut items {
            truncate_text(&mut item.title, 200);
            truncate_text(&mut item.description, 3000);
            if item.media_url.as_ref().is_some_and(|url| url.len() > 2048) {
                item.media_url = None;
            }
        }
        Ok(items)
    }
    pub async fn events(&self) -> Result<Vec<EventItem>, ApiError> {
        let mut items: Vec<EventItem> = self.get_list("/api/launcher/events", &["events"]).await?;
        items.truncate(MAX_EVENT_COUNT);
        for item in &mut items {
            truncate_text(&mut item.title, 200);
            truncate_text(&mut item.description, 3000);
        }
        Ok(items)
    }
    pub async fn server_status(&self, id: &str) -> Result<ServerStatus, ApiError> {
        let url = self.segment_url("/api/launcher/servers", id, Some("status"))?;
        let res = self
            .http
            .get(&url)
            .await
            .map_err(|error| transport_err("GET", &url, error))?;
        if !res.status().is_success() {
            let status: u16 = res.status().into();
            let err_body = read_error_body(res).await;
            return Err(http_status_err("GET", &url, status, &err_body));
        }
        response_json("GET", &url, res).await
    }
    pub async fn game_session(&self, id: &str, access: &str) -> Result<GameSession, ApiError> {
        self.check_sensitive_transport()?;
        let body = ServerBody { server_id: id };
        let url = self.url("/api/launcher/game-session");
        tracing::info!(server_id = id, url = %redacted_url(&url), "requesting game session ticket");
        let response = self
            .http
            .post(&url)
            .header("Authorization", format!("Bearer {access}"))
            .body_json(&body)
            .map_err(|_| ApiError::InvalidResponse)?
            .await
            .map_err(|error| transport_err("POST", &url, error))?;
        if !response.status().is_success() {
            let status: u16 = response.status().into();
            let err_body = read_error_body(response).await;
            return Err(http_status_err("POST", &url, status, &err_body));
        }
        let session: GameSession = response_json("POST", &url, response).await?;
        if session.ticket.trim().is_empty()
            || session.ticket.len() > 4096
            || session.ticket.chars().any(char::is_whitespace)
            || session.ticket.chars().any(char::is_control)
            || session.username.trim().is_empty()
            || session.username.len() > 64
            || session.username.chars().any(char::is_whitespace)
            || session.address.trim().is_empty()
            || session.address.len() > 300
            || session.address.chars().any(char::is_control)
            || !(1..=600).contains(&session.expires_in)
        {
            return Err(ApiError::InvalidResponse);
        }
        Ok(session)
    }
    pub async fn logout(&self, access: &str) -> Result<(), ApiError> {
        self.check_sensitive_transport()?;
        let url = self.url("/api/logout");
        tracing::info!(url = %redacted_url(&url), "sending logout request");
        let response = self
            .http
            .post(&url)
            .header("Authorization", format!("Bearer {access}"))
            .await
            .map_err(|error| transport_err("POST", &url, error))?;
        if response.status().is_success() {
            Ok(())
        } else {
            let status: u16 = response.status().into();
            let err_body = read_error_body(response).await;
            Err(http_status_err("POST", &url, status, &err_body))
        }
    }
    async fn fetch_manifest(&self, id: &str) -> Result<BuildManifest, ApiError> {
        let url = self.segment_url("/api/launcher/modpacks", id, Some("manifest"))?;
        tracing::info!(modpack_id = id, url = %redacted_url(&url), "fetching build manifest");
        let response = self
            .http
            .get(&url)
            .await
            .map_err(|error| transport_err("GET", &url, error))?;
        if !response.status().is_success() {
            let status: u16 = response.status().into();
            let err_body = read_error_body(response).await;
            return Err(http_status_err("GET", &url, status, &err_body));
        }
        let dto: ManifestDto = response_json("GET", &url, response).await?;
        let kind = parse_loader_kind(&dto.loader).ok_or(ApiError::InvalidResponse)?;
        let majors = parse_java_majors(&dto.java.version);
        let manifest = BuildManifest {
            build: BuildKey::new(dto.modpack_id).map_err(|_| ApiError::InvalidResponse)?,
            game_version: dto.mc_version,
            loader: LoaderRequirement {
                kind,
                version: dto.loader_version,
            },
            java: JavaRequirement {
                majors: if majors.is_empty() { vec![8] } else { majors },
                allow_newer: false,
            },
            files: dto
                .files
                .into_iter()
                .map(|file| {
                    Ok(BuildFile {
                        path: BuildPath::new(file.path).map_err(|_| ApiError::InvalidResponse)?,
                        sha256: file.sha256,
                        size: file.size,
                        url: file.url,
                    })
                })
                .collect::<Result<_, ApiError>>()?,
            cleanup: dto
                .cleanup
                .into_iter()
                .map(|rule| {
                    Ok(CleanupRule {
                        folder: BuildPath::new(rule.folder)
                            .map_err(|_| ApiError::InvalidResponse)?,
                        strict: rule.strict,
                    })
                })
                .collect::<Result<_, ApiError>>()?,
            totals: BuildTotals {
                files: dto.total_files,
                bytes: dto.total_bytes,
            },
            generated_at: dto.generated_at,
            signature: dto.signature.map(|hex| ManifestSignature { hex }),
        };
        manifest.validate().map_err(|error| {
            tracing::warn!(modpack_id = id, error = %error, "build manifest failed validation");
            ApiError::InvalidResponse
        })?;
        tracing::info!(
            modpack_id = %manifest.build,
            game_version = %manifest.game_version,
            loader = %manifest.loader.kind,
            loader_version = %manifest.loader.version,
            files = manifest.totals.files,
            bytes = manifest.totals.bytes,
            "validated build manifest"
        );
        Ok(manifest)
    }
    pub fn profile(user: User) -> AccountProfile {
        AccountProfile {
            id: AccountId::from(user.id),
            external_ref: user.id.to_string(),
            username: user.username,
            uuid: user.uuid,
            role: user.role,
            donate_tier: user.donate_tier,
            avatar_url: user.avatar,
            ban: if user.is_banned {
                BanStatus::Banned {
                    reason: user.ban_reason,
                }
            } else {
                BanStatus::NotBanned
            },
        }
    }
    fn session_update(
        user: User,
        access: String,
        refresh: Option<String>,
        expires_in: Option<i64>,
    ) -> SessionUpdate {
        let profile = Self::profile(user);
        let kind = if matches!(&profile.ban, BanStatus::Banned { .. }) {
            SessionKind::Blocked
        } else {
            SessionKind::Authenticated
        };
        SessionUpdate {
            profile,
            kind,
            access_expires_at: Some(token_expiry_or(&access, expires_in)),
            access: Some(SecretString::new(access)),
            refresh: refresh.map(SecretString::new),
        }
    }
}

#[async_trait]
impl IdentityProvider for ApiClient {
    async fn refresh(&self, refresh: &SecretString) -> Result<SessionUpdate, ProviderError> {
        tracing::info!(url = %redacted_url(&self.url("/api/refresh")), "refreshing access token");
        self.check_sensitive_transport().map_err(provider_error)?;
        let answer: RefreshResponse = self
            .post(
                "/api/refresh",
                &RefreshBody {
                    refresh_token: refresh.expose(),
                },
            )
            .await
            .map_err(provider_error)?;
        if !valid_credential(&answer.access_token)
            || answer
                .refresh_token
                .as_deref()
                .is_some_and(|token| !valid_credential(token))
        {
            tracing::warn!(
                access_valid = valid_credential(&answer.access_token),
                has_refresh = answer.refresh_token.is_some(),
                "refresh rejected: token failed credential validation"
            );
            return Err(provider_error(ApiError::InvalidResponse));
        }
        let user = self
            .me(&answer.access_token)
            .await
            .map_err(provider_error)?;
        Ok(Self::session_update(
            user,
            answer.access_token,
            answer.refresh_token,
            answer.expires_in,
        ))
    }
}

#[async_trait]
impl ManifestProvider for ApiClient {
    async fn manifest(&self, build: &BuildKey) -> Result<BuildManifest, ProviderError> {
        self.fetch_manifest(build.as_str())
            .await
            .map_err(provider_error)
    }
    async fn install_source(
        &self,
        manifest: &BuildManifest,
    ) -> Result<InstallSource, ProviderError> {
        let manifest_url = prism_manifest_url(&manifest.game_version).map_err(|_| {
            ProviderError::Transport("unsupported Minecraft version identifier".to_owned())
        })?;
        Ok(InstallSource {
            meta_provider: MetaProvider::Prism,
            manifest_url,
        })
    }
}

fn validate_servers(mut servers: Vec<Server>) -> Result<Vec<Server>, ApiError> {
    servers.truncate(MAX_SERVER_COUNT);
    let mut seen = std::collections::HashSet::with_capacity(servers.len());
    for server in &mut servers {
        if !validate_identifier(&server.id, 128) {
            tracing::warn!(server_id = %server.id, "rejecting servers payload: invalid server.id");
            return Err(ApiError::InvalidResponse);
        }
        if server.name.trim().is_empty() {
            tracing::warn!(server_id = %server.id, "rejecting servers payload: empty server.name");
            return Err(ApiError::InvalidResponse);
        }
        if !server.address.trim().is_empty()
            && (server.address.len() > 300 || server.address.chars().any(char::is_control))
        {
            tracing::warn!(server_id = %server.id, "rejecting servers payload: invalid server.address");
            return Err(ApiError::InvalidResponse);
        }
        if !seen.insert(server.id.clone()) {
            tracing::warn!(server_id = %server.id, "rejecting servers payload: duplicate server.id");
            return Err(ApiError::InvalidResponse);
        }
        if !server.modpack_id.is_empty() && BuildKey::new(server.modpack_id.clone()).is_err() {
            tracing::warn!(
                server_id = %server.id,
                modpack_id = %server.modpack_id,
                "rejecting servers payload: invalid modpackId"
            );
            return Err(ApiError::InvalidResponse);
        }
        truncate_text(&mut server.name, 200);
        truncate_text(&mut server.short_description, 1000);
        truncate_text(&mut server.description, 4000);
        truncate_text(&mut server.mc_version, 64);
        truncate_text(&mut server.loader, 64);
        truncate_text(&mut server.loader_version, 128);
        truncate_text(&mut server.java_version, 32);
        truncate_text(&mut server.status, 64);
        if server
            .cover_url
            .as_ref()
            .is_some_and(|url| url.len() > 2048)
        {
            server.cover_url = None;
        }
        server.mods.truncate(100);
        for game_mod in &mut server.mods {
            truncate_text(&mut game_mod.name, 200);
            truncate_text(&mut game_mod.description, 1000);
        }
    }
    Ok(servers)
}

fn provider_error(error: ApiError) -> ProviderError {
    match error {
        ApiError::Http(401) => ProviderError::CredentialRejected,
        ApiError::Transport => {
            ProviderError::TemporarilyUnavailable(std::time::Duration::from_secs(15))
        }
        error => ProviderError::Transport(error.to_string()),
    }
}
fn token_expiry_or(token: &str, expires_in_secs: Option<i64>) -> DateTime<Utc> {
    use base64::Engine;
    token
        .split('.')
        .nth(1)
        .and_then(|payload| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(payload)
                .ok()
        })
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|value| value.get("exp").and_then(serde_json::Value::as_i64))
        .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
        .or_else(|| {
            expires_in_secs
                .filter(|&seconds| seconds > 0)
                .map(|seconds| Utc::now() + Duration::seconds(seconds.min(86_400)))
        })
        .unwrap_or_else(|| Utc::now() + Duration::minutes(10))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_http_toggle_defaults_off_and_controls_remote_http() {
        let client = ApiClient::new(Some("http://95.31.3.201".to_owned()));
        assert!(!client.allow_http());
        assert!(matches!(
            client.check_sensitive_transport(),
            Err(ApiError::InsecureTransport)
        ));
        let image_url = surf::Url::parse("http://95.31.3.201/uploads/avatar.webp").unwrap();
        assert!(matches!(
            client.http_permitted(&image_url),
            Err(ApiError::InsecureTransport)
        ));

        client.set_allow_http(true);
        assert!(client.allow_http());
        assert!(client.check_sensitive_transport().is_ok());
        assert!(client.http_permitted(&image_url).is_ok());

        let with_userinfo = surf::Url::parse("http://user:pass@95.31.3.201/avatar.webp").unwrap();
        assert!(matches!(
            client.http_permitted(&with_userinfo),
            Err(ApiError::InvalidResponse)
        ));

        client.set_allow_http(false);
        assert!(matches!(
            client.check_sensitive_transport(),
            Err(ApiError::InsecureTransport)
        ));
    }

    #[test]
    fn servers_accepts_live_null_fields_and_missing_address_port() {
        #[derive(Deserialize)]
        struct Response {
            servers: Vec<Server>,
        }
        let payload = r#"{
            "servers": [{
                "id": "vanilla",
                "name": "Ванилла",
                "mcVersion": "26.3",
                "modpackId": null,
                "loader": null,
                "loaderVersion": null,
                "javaVersion": null,
                "recommendedRamMb": 4096,
                "description": "",
                "serverId": "vanilla",
                "status": "ONLINE",
                "onlinePlayers": 0,
                "maxPlayers": 500,
                "pingMs": 232,
                "checkedAt": "2026-12-19T14:01:34.533Z"
            }]
        }"#;
        let parsed: Response = serde_json::from_str(payload).unwrap();
        let servers = validate_servers(parsed.servers).unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].id, "vanilla");
        assert_eq!(servers[0].mc_version, "26.3");
        assert_eq!(servers[0].modpack_id, "");
        assert_eq!(servers[0].loader, "");
        assert_eq!(servers[0].java_version, "");
        assert_eq!(servers[0].address, "");
        assert_eq!(servers[0].port, 0);
    }

    #[test]
    fn news_accepts_live_slider_and_legacy_news_payloads() {
        let slider: serde_json::Value = serde_json::from_str(
            r#"{"success":true,"slider":[{"title":"Новость","shortDescription":null,"mediaUrl":null}]}"#,
        )
        .unwrap();
        let slider_items: Vec<NewsItem> = parse_list_value(&slider, &["news", "slider"]).unwrap();
        assert_eq!(slider_items.len(), 1);
        assert_eq!(slider_items[0].title, "Новость");
        assert_eq!(slider_items[0].description, "");

        let legacy: serde_json::Value =
            serde_json::from_str(r#"{"news":[{"title":"Update","description":"Notes"}]}"#).unwrap();
        let legacy_items: Vec<NewsItem> = parse_list_value(&legacy, &["news", "slider"]).unwrap();
        assert_eq!(legacy_items.len(), 1);
        assert_eq!(legacy_items[0].description, "Notes");
    }

    #[test]
    fn prism_java_majors_parses_prism_and_mojang_layouts() {
        let prism = serde_json::json!({ "compatibleJavaMajors": [25, 21] });
        assert_eq!(parse_prism_java_majors(&prism), vec![25, 21]);

        let mojang = serde_json::json!({ "javaVersion": { "majorVersion": 17 } });
        assert_eq!(parse_prism_java_majors(&mojang), vec![17]);
    }

    #[test]
    fn login_and_refresh_accept_live_token_and_legacy_access_token() {
        let live_login = r#"{
            "status": "Успех",
            "token": "header.payload.sig",
            "refreshToken": "0123456789abcdef",
            "expiresIn": 900,
            "message": "Вход выполнен"
        }"#;
        let parsed_live: LoginResponse = serde_json::from_str(live_login).unwrap();
        assert_eq!(parsed_live.status, "Успех");
        assert_eq!(
            parsed_live.access_token.as_deref(),
            Some("header.payload.sig")
        );
        assert_eq!(
            parsed_live.refresh_token.as_deref(),
            Some("0123456789abcdef")
        );
        assert_eq!(parsed_live.expires_in, Some(900));

        let legacy_login = r#"{
            "status": "Успех",
            "accessToken": "legacy.jwt",
            "refreshToken": "legacy-ref"
        }"#;
        let parsed_legacy: LoginResponse = serde_json::from_str(legacy_login).unwrap();
        assert_eq!(parsed_legacy.access_token.as_deref(), Some("legacy.jwt"));

        let live_refresh: RefreshResponse =
            serde_json::from_str(r#"{"token":"new.jwt","refreshToken":"new.ref","expiresIn":600}"#)
                .unwrap();
        assert_eq!(live_refresh.access_token, "new.jwt");
        assert_eq!(live_refresh.refresh_token.as_deref(), Some("new.ref"));
        assert_eq!(live_refresh.expires_in, Some(600));
    }

    #[test]
    fn user_created_at_parses_optional_iso_and_formats_dd_mm_yyyy() {
        let with_date: User = serde_json::from_str(
            r#"{
                "id": 1,
                "username": "Melicta",
                "uuid": "00000000-0000-0000-0000-000000000000",
                "role": "Manager",
                "createdAt": "2026-12-04T10:15:30Z"
            }"#,
        )
        .unwrap();
        assert_eq!(
            with_date
                .created_at
                .as_deref()
                .and_then(format_registration_date)
                .as_deref(),
            Some("04.12.2026")
        );

        let without_date: User = serde_json::from_str(
            r#"{
                "id": 2,
                "username": "Player",
                "uuid": "00000000-0000-0000-0000-000000000000"
            }"#,
        )
        .unwrap();
        assert_eq!(without_date.created_at, None);
    }

    #[test]
    fn servers_accepts_integer_and_null_java_version() {
        let payload: serde_json::Value = serde_json::from_str(
            r#"{
                "servers": [
                    {
                        "checkedAt": "2026-12-19T15:11:08.338Z",
                        "description": "NeoForge 26.1.2 - Place d’armes",
                        "id": "modded",
                        "javaVersion": 25,
                        "loader": "neoforge",
                        "loaderVersion": "26.1.2.130",
                        "maxPlayers": 12,
                        "mcVersion": "26.1.2",
                        "modpackId": "pda-neoforge-26-1-2-20261219",
                        "name": "Модовый сервер",
                        "onlinePlayers": 2,
                        "pingMs": 25,
                        "recommendedRamMb": 8192,
                        "serverId": "modded",
                        "status": "ONLINE"
                    },
                    {
                        "checkedAt": "2026-12-19T15:11:08.338Z",
                        "description": "",
                        "id": "vanilla",
                        "javaVersion": null,
                        "loader": null,
                        "loaderVersion": null,
                        "maxPlayers": 500,
                        "mcVersion": "26.3",
                        "modpackId": null,
                        "name": "Ванилла",
                        "onlinePlayers": 0,
                        "pingMs": 24,
                        "recommendedRamMb": 4096,
                        "serverId": "vanilla",
                        "status": "ONLINE"
                    }
                ]
            }"#,
        )
        .unwrap();
        let parsed: Vec<Server> = parse_list_value(&payload, &["servers"]).unwrap();
        let servers = validate_servers(parsed).unwrap();
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[0].id, "modded");
        assert_eq!(servers[0].java_version, "25");
        assert_eq!(servers[1].id, "vanilla");
        assert_eq!(servers[1].java_version, "");
    }
}
