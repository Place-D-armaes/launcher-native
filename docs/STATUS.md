# STATUS — журнал автономной разработки

Обновляется только координатором (исполнители `docs/` не правят). Решения: `docs/DECISIONS.md`,
этапы: `docs/ROADMAP.md`, контракт API: `docs/API_SPEC.md`, дизайн расширения ядра:
`docs/CORE_EXTENSION_DESIGN.md` (§I обязателен), сборка: `docs/BUILD.md`, карта ядра: `docs/CORE_MAP.md`.

Ворота каждого коммита: `cargo fmt --check`, `cargo check --locked --all-targets`, `cargo test --locked --workspace`.

## Готово

| Коммит | Содержание |
| --- | --- |
| `07ef632` | API-спека проекта и зафиксированные решения |
| `735c071` | Вендоринг ядра (`core/`, upstream `6938d1c`, ветка `feat/content-browser`, включая незакоммиченные правки), workspace, `Cargo.lock`, `SQLX_OFFLINE` |
| `052513f` | Роадмап по этапам |
| `1d4205e` | Карта ядра + проверенные заметки о нём |
| `31a003e` | Дизайн расширения ядра + решения координатора |
| `3aeb44f` | `utils::secret::SecretString` — токен, не отображаемый в `Debug`/`Display`/serde, с `compile_fail`-запретами |
| `ff8e26e` | `Downloadable::hash_algorithm()` — SHA-256 в download-слое при сохранном SHA-1 поведении существующих объектов |
| `958b3f8` | `account/`: модели, таблица легальных переходов сессии, `CredentialVault` + `KeyringVault` + `MemoryVault` |
| `956b9ee` | `AccountService`, `DbAccountStore`, `AccountRegistry`, `AccountEvent`, миграция `0017_accounts.sql`, 6 новых `.sqlx` |
| `2e8b5ae` | `account::provider` (порт `IdentityProvider`) + `RefreshCoordinator` (single-flight, один retry по `Retry-After`) |
| `847b049` | Keyring: идентичность записи `"{kind}:{account}"` в default-коллекции (см. «Что выяснилось») |
| `b45ebc9` | `build/`: `BuildKey`/`BuildPath`/`BuildFile`/`CleanupRule`/`BuildManifest` с `validate()` и `revision()`, канонические байты, `Unverified`/`Ed25519Verifier`, type-state `VerifiedManifest`, `ManifestProvider`, `Config.manifest_verification` |
| `f73572a` | `0018_build_installations.sql` + приватный `DbBuildStore`, 11 новых `.sqlx`-метаданных без шума в существующих |
| `b5313e4` | Компилированный вывод вынесен на scratch-диск, тонкий dev-профиль, `docs/BUILD.md` |
| `47c9f51` | `instance::launch::gate` (`LaunchGate`/`GateRefusal`/`AllowAllGate`) + `InstanceError::LaunchRefused`; гейт спрашивается после `ensure_content_recovered` и до Java retention |
| `0eb4c8d` | `build/cleanup.rs`: strict-очистка папок только через held `Directory`, не следует по ссылкам, щадит `.sonata-*`/`.launcher-content.lock`/staged `.part`, коллизии регистра — отказ |
| `97cdde0` | `BuildService` (`sync`/`sync_status`/`installations`/`deprovision`/`cancel_sync`/`launch_gate`), SHA-256 сверка + докачка через `Syncer`, `BuildEvent`, `BuildSync` subject, стадии `CleanupFiles`/`DownloadBuild`, bootstrap-подключение гейта |
| `f7bd772` | rustfmt по изменениям сборок и гейта |
| `77903e5` | `LaunchIdentity`/`ServerTarget`: тикет в `SecretString`, expiry, авто-вход; `launch_with`, проверки тикета до резервирования и перед spawn; `${quickPlayMultiplayer}` для современных манифестов, `--server/--port` для 1.7.10; compat-тест «default identity = прежний `launch(id)`» |
| `a543c93` | `BuildService::provision`/`launch` без user-инстансов: владение `slugify(build key)`, `DirConflict`, `RequirementChanged`, `ON DELETE RESTRICT → DbError::ForeignKey` (включая SQLite 1811), внешние `tests/build_sync.rs` и расширенный `tests/public_api.rs` |

## Текущее состояние ворот

908 lib-тестов (6 `#[ignore]`) + 2 (bin) + 2 `build_sync` + 1 `cli_bootstrap` + 10 `public_api` + 38 doctests, 0 падений.
Известные шумы, не наши: предупреждение `unused import: ffi::OsStr` в
`core/src/utils/files/placement.rs` (вендоренный бейслайн) и 2–3 флэка в
`utils::files::concurrency_observation` (падают и на чистом checkout).

## В работе

- Шаги §G 8–10 закрыты: сборка, гейт, `LaunchIdentity`, `provision` и внешний контракт проверены.
  `provision` создаёт инстанс и привязку, но не запускает сетевой `install`: хост устанавливает
  игровую обвязку через `instances().install(id)`, затем зовёт `sync`; так половина установки
  не выглядит как готовая сборка.
- Следующее: приложение `app/` на Iced 0.14 + Luminate (логин/2FA, новости, серверы, RAM, прогресс
  установки, запуск) и mock-бэкенд по `API_SPEC.md`; затем реальный API-адаптер проекта.

## Что выяснилось по пути

- **Keyring (требование «refreshToken только в защищённом хранилище ОС»).** На Secret Service
  keyring-*target* — имя **коллекции**, а не поле учётной записи: запись с target `refresh-token`
  вызывала `CreateCollection` → gnome-keyring поднимал GUI-промпт пароля новой ключницы и не отвечал
  никогда (доказательство: `dbus-monitor` — `CreateCollection` → `BeginPrompting`; замеры 35–95 мс на
  default-коллекции против бесконечного ожидания на именованной). Теперь идентичность записи —
  `"{kind}:{account}"` в default-коллекции; это заодно корректно разделяет аккаунты на Windows, где
  target был бы единственной идентичностью. Живой round-trip подтверждён (`-- --ignored`, 0.25 с).
  Бэкенд `sync-secret-service` отклонён: он тянет C-зависимость `libdbus-sys` и ведёт себя идентично.
- **Диск.** Раздел с репозиторием был заполнен до 99 % (1.6 ГБ свободно), `target/` вырос до 17 ГБ.
  Вывод переведён в `/tmp/opencode/target` (`build.target-dir`), dev-профиль — `line-tables-only`,
  `incremental = false`: 2.0 ГБ вместо 17 ГБ, полная пересборка с тестами ~55 с. Свободно на `/` — 18 ГБ.
- **Ed25519.** Единственная новая крипто-зависимость — `ed25519-dalek 2.2.0`
  (`default-features = false, features = ["std"]`); дерево pure-Rust, `ring`/`openssl`/`libdbus-sys`
  в нём отсутствует.
- **sqlx.** Новые compile-time макросы требуют `cargo sqlx prepare --workspace` на чистой БД в
  `/tmp/opencode`; существующие метаданные остаются байт-идентичными.
- **Manifest-shape.** `manifest_sha256` в хранении состояния — digest исходного документа, который ядро
  вывести из нормализованной модели не может, поэтому его передаёт вызывающий (приложение, у которого
  есть исходные байты ответа). Ядро хранит и свой `manifest_document_sha256` для сверки.

## Правила для исполнителей (субагентов)

- `docs/` правит только координатор.
- `git add` только явными путями; коммиты без подписей и без метастрок; сообщения выдаёт координатор.
- Не переопределять `CARGO_TARGET_DIR` и не запускать `cargo clean` (конфиг уже настроен).
- Флэки `concurrency_observation` не «чинить» без отдельной задачи.
