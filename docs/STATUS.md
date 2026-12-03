# STATUS — журнал автономной разработки

Обновляется координатором. Итоговые решения: `docs/DECISIONS.md`, этапы: `docs/ROADMAP.md`,
контракт API: `docs/API_SPEC.md`, дизайн расширения ядра: `docs/CORE_EXTENSION_DESIGN.md`.

Ворота каждого коммита: `cargo fmt --check`, `cargo check --locked --all-targets`, `cargo test --locked --workspace`.

## Готово

| Коммит | Содержание |
| --- | --- |
| `07ef632` | API-спека проекта и зафиксированные решения |
| `735c071` | Вендоринг ядра (`core/`, upstream `6938d1c`, ветка `feat/content-browser`, включая незакоммиченные правки), workspace, `Cargo.lock`, `SQLX_OFFLINE` |
| `052513f` | Роадмап по этапам |
| `1d4205e` | Карта ядра (`CORE_MAP.md`) + проверенные заметки (`CORE_NOTES.md`) |
| `31a003e` | Дизайн расширения ядра + решения координатора (§I) |
| `3aeb44f` | `utils::secret::SecretString` — значение токена без возможности утечки в `Debug`/`Display`/serde |
| `ff8e26e` | `Downloadable::hash_algorithm()` — SHA-256 в download-слое без изменения SHA-1 поведения существующих объектов |
| `958b3f8` | `account/`: профили, состояния сессии с таблицей легальных переходов, `CredentialVault` + `KeyringVault` (keyring 3.6.3, platform-conditional features) |
| `956b9ee` | шаг §G 4: `AccountService` + `DbAccountStore` + `AccountRegistry` + `AccountEvent`, миграция `0017_accounts.sql`, 6 новых `.sqlx` JSON |
| `2e8b5ae` | шаг §G 5: `account::provider` (порт `IdentityProvider`) + `account/lifecycle.rs` (`RefreshCoordinator`, single-flight, один retry) |

Базовые тесты: 850 unit (lib) + 2 (main) + 6 интеграционных (`cli_bootstrap`, `public_api`) +
33 doctests, 0 падений, 6 `#[ignore]`. Предупреждение `unused import: ffi::OsStr` в
`core/src/utils/files/placement.rs` — из вендоренного бейслайна, не наша правка.

## В работе

- Шаги §G 6+: `build/` (манифест сборки, ревизия, синхронизация, strict-папки), затем
  `LaunchIdentity` в `instance/launch/resolved.rs` и `Arc<dyn LaunchGate>`, затемcompat-тесты
  `tests/public_api.rs` (`compat_*`, отказ после `shutdown()` → `TaskError`).
- Keyring-smoke (`account::vault::vault_tests`, `#[ignore]`): `probe()` отвечает, `store()` на этом
  хосте не отвечает за 20 с (подсказки Secret Service нет) — тест ограничен по времени, не виснет.

## Ключевые решения дизайна (детали — §I в `CORE_EXTENSION_DESIGN.md`)

- В ядро не попадают URL, JSON-имена и DTO проекта: ядро даёт формы (`AccountProfile`, `BuildManifest`,
  `LaunchIdentity`) и механизмы; адаптеры протокола живут в приложении.
- `core/src/build/` (не `modpack/`): `BuildManifest` + `BuildRevision` = SHA-256 канонических байт,
  type-state `VerifiedManifest` (только через `ManifestVerifier`), строгая очистка strict-папок,
  докачка только несовпадающих файлов через существующий `Syncer`.
- Идентичность запуска: `LaunchIdentity` (`offline` / `ticket`) заменяет зашитые
  `auth_player_name="Player"` / `offline_uuid("Player")` в `instance/launch/resolved.rs`;
  `launch(id)` сохраняет оффлайн-семантику; legacy 1.7.10 получает `--server`/`--port`,
  современные манифесты — `${quickPlayMultiplayer}`.
- Managed-сборки = таблица-ассоциация `build_installations` (`ON DELETE RESTRICT`, `build_key UNIQUE`);
  запрет удаления/дублирования enforced через SQLite, ветвлений «типа лаунчера» в ядре нет.
- `Arc<dyn LaunchGate>` (fail closed) делает частично синхронизированную сборку незапускаемой.
- Совместимость с унифицированным лаунчером обеспечивается тестами `tests/public_api.rs`, а не намерениями.

## Окружение (проверено)

- `cargo 1.98.1`, `rustc 1.98.1`, `rustfmt 1.9.0`, `clippy 0.1.98`, `cargo-sqlx` установлен.
- Сеть и crates.io доступны (403 без User-Agent — это не блокировка).
- Keyring реально доступен: `gnome-keyring-daemon --components=secrets`, сессионный dbus, `libsecret-1`.
- Бэкенд `95.31.3.201` из спеки недоступен → интеграционные тесты строятся на моке по `API_SPEC.md`.
- Свободно на разделе: ~19 ГБ.
