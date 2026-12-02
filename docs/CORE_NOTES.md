# Проверенные факты о вендоренном ядре

Записано координатором после прямого чтения `core/`. Serve как отправную точку для дизайнеров
и исполнителей; уточняющие детали ищет субагент в `docs/CORE_MAP.md`.

## Публичная поверхность

- `core/src/lib.rs`: экспортуются только `app`, `bus`, `data`, `instance`, `java`, `maintenance`,
  `modloader`, `operations`, `utils`, `version`. Закреплено `compile_fail` doc-тестами: БД, реестры
  операций, `InstanceRegistry`, `JavaRegistry`, stores (`DbInstanceStore`, `DbJavaStore`),
  `content::{storage,install,recovery}`, `init::install`, `launch::resolved`, `modloader::repository`,
  path-based файловые хелперы и `utils::download::transfer::{download,place}` — всё приватно.
- `GlobalState` (`core/src/app.rs`): публичные поля `bus`, `config`, `paths`; приватные `db`,
  `operations`, `cleanup_lock`, `services`. Публичные акцессоры: `content()`, `java()`, `versions()`,
  `instances()`, `modloaders()`, `options()`, `operations()`; методы `new(Config)`, `add_java`,
  `rediscover_java`, `validate_managed_java`, `shutdown()`.
- `LauncherServices` (приватная структура в `app.rs`): `content`, `java`, `versions`, `instances`,
  `modloaders`, `options`. Это точка, куда добавляются новые сервисы ядра.
- `Config` (`core/src/data/config.rs`) — единственный вход `GlobalState::new`.

## Модель экземпляра и запуск

- `InstanceRecord` (`instance/model.rs`): `id`, `name`, `dir`, `version`, `loader`, `loader_version`,
  `manifest_url`, `meta_provider`. `NewInstance` — создание.
- Точка запуска для GUI: `core.instances().launch(id)` (`instance/service.rs:481`), состояние
  процессов — `core.instances().running()` и `instance::running::RunPhase`.
- Сборка команды: `instance/launch/resolved.rs` (`pub(crate) mod resolved`), `LaunchCommand`
  (`java`, `game_dir`, `args`, приватные `natives`, `runtime_pins`), `prepare(rec, settings, java, paths, profile)`.
- Плейсхолдеры аргументов: `instance/launch/args.rs::ArgType`
  (`Username, Version, GameDir, AssetsDir, AssetIndex, AuthUuid, AccessToken, ClientId, XUid,
  UserProperties, UserType, VersionType`) → `${auth_uuid}`, `${auth_access_token}`, `--uuid`, `--accessToken`.
- **Авторизации в ядре нет**: `resolved.rs:248-250` подставляет `auth_uuid = offline_uuid("Player")`
  — имя игрока жёстко зашито, `ArgType::AccessToken` нигде не используется (проверено grep'ом по `ArgType::`).
  `args::offline_uuid(username)` — MD5 от `OfflinePlayer:<name>` (legacy-формат UUID).
- Вывод процесса/фазы: `instance/running.rs`, `instance/event.rs`, шины `bus::EventBus`
  и `data::registry::operation` (`OperationRegistry`, `operations()` → `OperationReconciliation`).

## Существующие трейты-швы (полный список по grep `pub trait`)

| Трейт | Файл |
| --- | --- |
| `InstanceStore` | `instance/storage.rs:14` |
| `InstanceSettingsStore` | `instance/settings/storage.rs:15` |
| `OptionsStore` | `instance/options/storage.rs:11` |
| `JavaStore` | `java/storage.rs:18` |
| `RuntimeRegistrar` | `java/managed/registrar.rs:9` |
| `VersionSource` | `version/provider/mod.rs:92` |
| `Downloadable` | `utils/download/mod.rs:129` |
| `SyncBatch<T>`, `SyncStore<T>` | `instance/download/sync.rs:58,68` |

Каталоги контента (`instance/content/catalog/{modrinth,curseforge}`) — реализации HTTP-провайдеров
внутри ядра: образец того, как в ядре уже живут протокольные адаптеры, но они относятся к
унифицированному лаунчеру и в specialize-путь тянуться не должны.

## Сеть и файлы

- Сетевой слой ядра: `utils/download` (`http`, `transfer`, `stream`, `metadata_cache`, `sweep`),
  клиент `surf` + `async-std`. `utils/download::transfer::{download,place}` приватны: снаружи только
  через сервисы ядра.
- Файловая модель: `utils::files::directory::Directory` (держит директорию, а не путь),
  `utils::files::owned_directory`, `utils::object_store::ObjectStore` (CAS-блибы),
  `data::layout::LauncherPaths`, `data::ownership::LayoutLease` (эксклюзивная блокировка layout).
- Проверки целостности: `utils::files::digest.rs` (sha1/md5/sha256 — уточнить),
  `instance/download/manifest.rs`, `instance/download/artifacts`.

## БД и миграции

- `sqlx` 0.8 sqlite, runtime async-std; оффлайн-режим через закоммиченные `.sqlx/` метаданные,
  `SQLX_OFFLINE=true` выставлен в `core/.cargo/config.toml`.
- Миграции `core/migrations/0001_init.sql … 0016_legacy_detach_intents.sql`; новая подсистема
  добавляет следующую миграцию (`0017_…`) и тесты в `core/src/data/db/tests.rs`.
- `Database::init_owned(...)` привязан к `LayoutLease`: несколько лаунчеров на один layout не допускаются.

## Как GUI-потребитель использует ядро (образец `launcher-native/gui`)

- `src/bridge/`: `core.instances().list()`, `.install()`, `.launch(id)`, `.running()`,
  `core.options()`, `core.java()`, `core.content()`, подписки на события и `core.operations()`.
- Ядро живёт на async-std, GUI (iced 0.14 с tokio-фичей) общается каналами `async-channel`.

## Тесты

- Инлайн `mod tests`, отдельные `*_tests.rs` и `tests/`, `tests/public_api.rs` (границы публичной
  API и lifetime-локи), `tests/cli_bootstrap.rs`; doc-тесты-запреты в `lib.rs`.
- `httpmock` — dev-зависимость (уже доступна), `tempfile` — обычная зависимость для ФС-фикстур.
- Базовый прогон в новом репозитории: `cargo test --locked --workspace` зелёный.

## Largest files (LOC)

`instance/content/api_tests.rs` 1945, `utils/files/directory.rs` 1545,
`instance/content/service.rs` 1397, `instance/content/resolve/graph.rs` 1358,
`instance/init/tests.rs` 1186, `modloader/forge/install.rs` 1160,
`instance/launch/resolved.rs` 1079, `java/managed/tests.rs` 1078,
`instance/content/retention/tests.rs` 993, `utils/object_store.rs` 914.

## Что нужно расширить (постановка для дизайнера)

1. Идентичность и учётные данные игрока проекта (session/profile, хранилище refresh-токена, TTL/refresh).
2. Манифест сборки проекта + механизм синхронизации с strict-очисткой и SHA-256 сверкой.
3. Инъекция идентификатора и одноразового билета в `LaunchCommand` вместо `offline_uuid("Player")`,
   включая `--server`/`--port` (1.7.10 не понимает quickPlay-плейсхолдеры).
4. Managed-сборки проекта как экземпляры, которые нельзя создать/импортировать пользователю,
   без ветвления «типа лаунчера» внутри ядра.
