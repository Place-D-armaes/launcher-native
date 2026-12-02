# Верификация и исправления Launcher Core

## Платформенная доводка, 27 ноября 2026: Darwin identity

**PLATFORM-01 — FIXED / PLATFORM VALIDATION PENDING.** Инвариант:
наблюдение записи каталога и открытого файла должно давать одну identity.
В `utils/files/identity.rs` преобразование Darwin `dev_t` согласовано с
`std::os::unix::fs::MetadataExt::dev()`; больше не используется другое
кодирование device number для `stat`.

`stat_identity_agrees_with_metadata_for_the_same_open_file` и
`stat_identity_preserves_native_device_number_encoding` прошли на Linux:
2 passed, 0 failed. Протокол `/tmp/platform-identity-linux.log`.
Нативный macOS с APFS ожидается. Кодировка менялась в `4cbe2b7`, после
пользовательской ревизии `3c9cb27`, поэтому этот фикс не объявляется
объяснением исходного Verify Files. Общие статусы B01/F02 не закрыты.

### PLATFORM-02: архитектура библиотек Prism

**FIXED / PLATFORM VALIDATION PENDING.** Компоненты Prism сохраняют источник
правил на уровне библиотеки. Evaluator учитывает точный OS/architecture
classifier и ограничивает bare-OS fallback архитектурами x86/x86_64.
Для библиотек Mojang и установщика сохраняются generic OS rules. Native maps
сначала выбирают точный classifier. Legacy Forge-компонент из Prism использует
тот же source adapter; библиотеки из ZIP установщика остаются generic.

Fixture `src/instance/download/artifacts/fixtures/prism-26.3-platforms.json`
содержит сокращённые публичные компоненты
[Minecraft 26.3](https://meta.prismlauncher.org/v1/net.minecraft/26.3.json) и
[LWJGL 3.4.3](https://meta.prismlauncher.org/v1/org.lwjgl3/3.4.3.json).
Нормативная семантика classifier сверена с
[Prism RuntimeContext](https://github.com/PrismLauncher/PrismLauncher/blob/develop/launcher/RuntimeContext.h).
Исходные SHA-256: Minecraft
`15ae68f90c71cbb296a4df14f67277335689f9501d4cf009b27985550fdfbef4`,
LWJGL `31a32eb166c34c0f4244b2747f6867fc5fff98a2a3e22177be1f57590c78cabb`.

`prism_26_3_selects_platform_libraries_before_and_after_profile_serialization`
проверяет macOS Intel/ARM, Windows Intel/ARM и Linux Intel в Linux-процессе.
С прежним generic evaluator (отключена аннотация Prism) тест провалился;
после исправления прошёл. Дополнительные регрессии проверяют native maps,
generic Mojang и смешивание официального/installer loader metadata.
Artifact suite: 11 passed, 0 failed; логи
`/tmp/platform-prism-rules-before.log` и `/tmp/platform-artifact-matrix-linux.log`.

Это выбор библиотек, а не нативное исполнение. Полные установки 26.3 и
первоначальный пользовательский Verify Files требуют своих протоколов.
Исторические профили без source marker не переинтерпретируются автоматически;
переустановка получает исправленные библиотеки.

Исходный HEAD `bc1945d8cf4d0234f1f0d77ab3ab1ea6939bb40c`. Источник гипотез — `/tmp/launcher-core-readonly.vnN6DeRh/launcher-core-audit.md`. Локальные протоколы проверки — `/tmp/launcher-remediation.pj8qXHOL`.

До изменений Git показал ветку `refactor/all-audit-findings`, две изменённые tracked-записи `.cargo/config.toml` и `Cargo.lock`, untracked `not-a-database-url` и пустой staged diff. Исходные SHA-256 всех tracked-файлов, отдельные хеши трёх пользовательских файлов и исходный diff сохранены в каталоге протоколов.

## Исходная проверка

Linux x86-64, Rust 1.98.1. Штатный runner использовал `--locked --offline` и отдельные временные каталоги. `fmt`, `check --all-targets`, `build` и `clippy --all-targets` прошли. Первый `test` под sandbox дал 16 ошибок локального bind. В прогоне с разрешённым 127.0.0.1 прошли 620 библиотечных тестов, 2 CLI, 2 интеграционных и 18 doctests. Один тест обнаружения установленной Java остался ignored. Python runner прошёл 8 тестов. Windows GNU прошёл `check`, линковку тестов и `build`. Нативного выполнения на Windows и macOS не было.

## Журнал

| ID | Группа | Вердикт | Состояние |
|---|---:|---|---|
| F01 | 1 | CONFIRMED | FIXED / VERIFIED |
| F09 | 1 | CONFIRMED | FIXED / VERIFIED |
| F22 | 1 | CONFIRMED | FIXED / PLATFORM VALIDATION PENDING |
| F06 | 2 | CONFIRMED | FIXED / VERIFIED |
| F13 | 2 | CONFIRMED | FIXED / VERIFIED |
| F15 | 2 | CONFIRMED | FIXED / PLATFORM VALIDATION PENDING |
| F20 | 2 | CONFIRMED | FIXED / VERIFIED |
| F23 | 2 | CONFIRMED | FIXED / VERIFIED |
| F02 | 3 | CONFIRMED | FIXED / PLATFORM VALIDATION PENDING |
| F03 | 3 | CONFIRMED | FIXED / VERIFIED |
| F04 | 3 | CONFIRMED | FIXED / PLATFORM VALIDATION PENDING |
| F07 | 3 | CONFIRMED | FIXED / PLATFORM VALIDATION PENDING |
| F14 | 3 | PARTIALLY CONFIRMED | FIXED / PLATFORM VALIDATION PENDING |
| F05 | 4 | CONFIRMED | FIXED / VERIFIED |
| F08 | 4 | CONFIRMED | FIXED / VERIFIED |
| F17 | 4 | CONFIRMED | FIXED / VERIFIED |
| F19 | 4 | CONFIRMED | FIXED / VERIFIED |
| F10 | 5 | CONFIRMED | FIXED / VERIFIED |
| F11 | 5 | PARTIALLY CONFIRMED | FIXED / VERIFIED |
| F12 | 5 | CONFIRMED | FIXED / PLATFORM VALIDATION PENDING |
| F16 | 5 | PARTIALLY CONFIRMED | FIXED / VERIFIED |
| F18 | 5 | PARTIALLY CONFIRMED | FIXED / VERIFIED |
| F21 | 5 | CONFIRMED | FIXED / PLATFORM VALIDATION PENDING |

Из 23 находок подтверждено 19, частично подтверждено 4. Вердикты FALSE POSITIVE,
OBSOLETE и NOT VERIFIED не присваивались. Состояние и вердикт отражают разные
результаты проверки. Для F11, F16 и F18 состояние относится к подтверждённой части.

## Группа 1. Asset index и managed Java

- **F01 — CONFIRMED, `d9131ac`.** До изменений реальный `init::install::execute` вернул профиль, `launch::resolved::prepare` передал ID, затем чтение `indexes/<id>.json` вернуло `NotFound`. В `download/assets/index.rs` добавлены проверка длины и SHA-1 сырых байтов, отдельный URL-кэш под `meta/asset-indexes` и атомарная публикация по игровому ID без перезаписи. `init/install.rs` публикует индекс после проверки артефактов и до записи профиля. Новый профиль проверяет опубликованный индекс при подготовке. Конфликт ID и байтов требует разрешения оператором, текущий индекс сохраняется. Исторические профили без признака верификации продолжают читаться. Контракт legacy-проекций `virtual` и `resources` остался отдельным релизным ограничением. `asset_index_install_publication_matches_prepared_game_id_after_restart` проверяет новый файловый SQLite после переоткрытия и отклонение ошибок SHA-1, размера и конфликта ID.
- **F09 — CONFIRMED, `d9131ac`.** До изменений ответ с двумя `objects` завершил установку успешно. Установка и GC используют один декодер первичного JSON; проверяются дубли корневых полей, имён объектов и полей в объекте. `asset_index_install_rejects_duplicate_keys_before_persistence` доказывает отказ до записи профиля и индекса. Несовместимая будущая схема отклоняется с диагностикой. GC по-прежнему консервативно удерживает старые неоднозначные индексы.
- **F22 — CONFIRMED по Windows semantics, `b33ceed`.** `java/paths.rs` кодирует компоненты через `/`. Записи операции и маркеры home, регистрация, SQL upgrade и retention учитывают один формат. Исторический Windows operation path допускается при совпадении с собственной generation. Тесты `nested_managed_home_uses_portable_paths_through_publication_and_recovery` и `managed_sql_encodes_nested_native_paths_as_portable_relative_paths` прошли на Linux и слинкованы для Windows GNU. Требуется native Windows, включая проверку регистрации JRE с реальным исполняемым файлом и Windows-исторической SQLite. Linux не трактует обратную косую черту как разделитель.

Прогон `group1-linux-retry` прошёл полностью. 624 библиотечных, 2 CLI, 2 интеграционных и 18 doctests, один ignored. Первый групповой прогон выявил конфликт маршрутов в HTTP-фикстуре F09. Фикстура получила раздельные URL, assertions остались прежними. Логи `assets-before.log`, `group1-linux-retry`, `group1-clippy.log` и `group1-windows-gnu` доступны в каталоге протоколов.

## Группа 2. Владение и shutdown

- **F06, F13, F15, F23 — CONFIRMED.** Четыре новых теста `ownership_*` через публичный API упали на исходном поведении и прошли после изменения. При F06 дочерний процесс открывал ту же SQLite через `dirs.cache_db`, пока родитель удерживал её через `database_url`. Постоянная привязка к layout и lifetime locks добавлены в `data/ownership.rs`, `data/db/mod.rs` и bootstrap. Старый файл SQLite получает привязку при первом успешном открытии новой версией. Автоматический перенос существующего layout между путями требует отдельной гарантии происхождения данных.
- **F20 — CONFIRMED.** В `bootstrap-before-retry.log` зафиксирован успешный повторный захват store lock после drop bootstrap в точке FS success → SQL completion. В `bootstrap-after.log` тот же тест подтверждает сохранение staging, блокировки и завершение SQL. Owned startup и отдельные recovery workers удерживают guards до завершения.

Коммит группы `a8265a6`. В `group2-linux` прошли 625 библиотечных, 2 CLI, 6 интеграционных и 18 doctests. `group2-windows-gnu` подтвердил компиляцию и линковку. Clippy завершился с предупреждениями.

- **F13.** `InstanceService`, `OptionsService` и `JavaService` используют общий admission. Java auto-select после публикации профиля выдаёт отдельную диагностику. `ownership_shutdown_rejects_instance_and_options_mutators` проверяет create, rename, settings, unregister и сохранение строки. Вызовы управления уже допущенными операциями по-прежнему могут послать сигнал остановки.
- **F15.** `LayoutLease` захватывает общую launcher/instances блокировку один раз при совпадении каталога. `ownership_coincident_launcher_and_instance_roots_open_once` прошёл на Linux. Нужен native NTFS/APFS с алиасами.
- **F23.** DB-backed сервисы удерживают полномочие layout через общий `Database`. Game watcher сохраняет lease до завершения обработки процесса. `ownership_exported_instance_service_keeps_lifetime_locks` подтверждает недоступность повторного bootstrap до освобождения экспортированного сервиса.

## Группа 3. CAS и файловая идентичность

- **F02 — CONFIRMED, частичное исправление `8795203`.** Добавлена проверка границ путей assets и Forge. Linux-регрессия `initialization_refuses_an_assets_objects_directory_redirect` прошла. Windows-фикстура слинкована. Общая гарантия при конкурентных изменениях дерева требует операций от удерживаемого каталога на каждой целевой ОС.
- **F03 — CONFIRMED, `5d2cd98`.** `modified_cas_bytes_are_never_published_under_the_registered_digest` меняет подконтрольный источнику файл после его исходной проверки и до копирования. До исправления SQL зарегистрировала старый digest для других байтов. `content/install.rs` проверяет digest и размер при staging, проверяет SHA-256 перед rename и освобождает preparation при отказе. Кооперативные процессы блокируются admission. Подмена файлов внешним writer после последней проверки остаётся областью F02.
- **F04 — CONFIRMED, `43761e9`.** `legacy.rs` отделяет неизвестную identity от несовпадения и повторно проверяет физическую identity перед заменой. Linux-регрессии `unknown_candidate_identity_defers_even_when_one_legacy_alias_is_identified` и `absent_cas_cannot_prove_ownership_of_a_recorded_path` прошли. Нужна нативная проверка Win32 file ID и sharing. Копирование сохраняет обычные permissions. Сохранение ACL и xattrs остаётся неподтверждённым.
- **F07 — CONFIRMED.** `sql_failure_after_isolation_preserves_bytes_cas_and_original_binding` подтверждает FS success → SQL failure. Для восстановления требуется долговременное подтверждение опубликованной копии. Решение описано в продолжении ниже.
- **F14 — PARTIALLY CONFIRMED.** SQL сравнивал точное представление пути, тогда как эквивалентность зависит от тома. Для неоднозначных исторических записей добавлен безопасный отказ. Нативные проверки NTFS и APFS остаются открытыми.

Протоколы `group3-before-retry.log`, `group3-focused-retry.log`, `group3-linux`, `group3-windows-gnu` и `group3-clippy.log`. На Linux прошли 628 библиотечных, 2 CLI, 6 интеграционных и 18 doctests, один ignored. Windows GNU подтвердил компиляцию и линковку.

## Группа 4. План и текущее состояние

- **F05, F08, F17, F19 — CONFIRMED.** Все четыре теста в `group4-before.log` получили заявленные сбои на исходных реализациях. В `group4-focused-retry.log` прошли 19 проверок. F05 добавляет упорядоченный fingerprint SQL-фактов и типизированное устаревание preview после adoption. F08 сопоставляет exact bindings до relocation и оставляет конкурирующие привязки неподтверждёнными. F17 потребляет preview под тем же mutex после admission. F19 использует условный SQL UPDATE и отправляет событие только после фактического изменения. Файлы `content/storage.rs`, `content/service.rs`, `instance/service.rs` и `instance/settings`.

Коммиты `75d80ee` (F05, F08, F17) и `eb1a2bb` (F19). Тесты `sql_only_adoption_invalidates_a_second_preview_without_touching_file_bytes`, `exact_binding_reserves_a_file_against_another_historical_seed`, `a_busy_instance_keeps_its_previously_built_preview_for_one_retry` и `java_auto_selection_preserves_a_manual_choice_made_before_update`. Полный Linux-прогон прошёл с 632 библиотечными тестами. Windows GNU подтвердил компиляцию и линковку.

## Группа 5. Надёжность и ограничения ресурсов

- **F10 — CONFIRMED, `2002dc6`.** Recovery и retention в `java/managed` получили общий строгий декодер. Тест `duplicate_managed_record_keys_defer_recovery_and_collection` прошёл после исходного отказа проверки. Запись сохраняется и появляется в диагностике, сборка откладывается.
- **F11 — PARTIALLY CONFIRMED, первое исправление `7accf62`.** В метаданных проверяется схема URL, сохраняются типизированные транспортные ошибки, диагностический URL ограничен. Политика источников и перенаправлений описана в продолжении ниже.
- **F12 — CONFIRMED, `7accf62` и `d6d3fd9`.** `metadata_cache` ограничивает чтение с диска. Cleanroom ограничивает размер метаданных пакета и совокупных patches. ZIP-распаковка ограничивает фактические байты, managed Java также ограничивает число записей. `forge` пишет объединённый лог до 32 МиБ и продолжает читать вывод после исчерпания лимита. Прошли `oversized_cached_metadata_is_refused_before_it_reaches_the_repository_caller`, `zip_entry_budget_is_enforced_before_creating_outputs`, `processor_log_limit_drains_output_without_blocking_child_completion` и `the_platform_pipe_finishes_and_keeps_one_truncation_notice`. Последний тест ожидает нативного Windows/macOS прогона.
- **F16 — PARTIALLY CONFIRMED, `75d80ee` и `37020a0`.** Обратный индекс digest устраняет повторный обход архива для каждой записи planner reconciliation. `object_store/collection.rs` считает SHA-1 и SHA-256, используемые retention. Прежние тесты корней и replay прошли. Задержки на больших деревьях и продолжительность удержания SQLite locks не измерялись. Объём одного прохода GC и повторные обходы legacy migration открыты для измерений.
- **F18 — PARTIALLY CONFIRMED, `7accf62`.** Типизированные причины сохранены на границах metadata HTTP, legacy launch и ZIP. `malformed_zip_preserves_the_archive_parser_cause` и тесты HTTP ошибок прошли. Остаточные предупреждения и совместимость опубликованных Rust-конструкторов требуют отдельного разбора перед удалением legacy helpers.
- **F21 — CONFIRMED, `d6d3fd9`.** `process_pin` фиксирует завершённый отказ, когда известно, что подготовка не создала процесса. Для неопределённого состояния сохраняется retention. Тесты `missing_game_executable_releases_all_pre_spawn_pins` и `a_later_marker_failure_releases_earlier_pins_and_retains_unknown_markers` прошли. Тесты неизвестного результата и дочернего процесса продолжают проходить. Нативная проверка Windows остаётся открытой.

## Итоговые проверки

| Среда | Проверки | Результат |
|---|---|---|
| Linux x86-64 | `fmt --check`, `check --locked --offline --all-targets`, `test --locked --offline`, `build --locked --offline` | PASS. 641 библиотечный тест, 2 CLI, 6 интеграционных, 18 doctests. Всего 667 passed, 0 failed, 1 ignored. |
| Linux x86-64 | `clippy --locked --offline --all-targets` | PASS с предупреждениями. Cargo отметил будущую несовместимость `proc-macro-error2`. |
| Python | `test_verify_platform.py` | 8 passed. |
| Windows x86-64 GNU | `fmt`, all-target check, `test --no-run`, build | PASS компиляции и линковки. Нативный runtime ожидает проверки. |
| Windows MSVC | Целевой Rust установлен. Итоговый прогон использовал GNU | Отдельный MSVC runtime и toolchain вне доказанного покрытия. |
| macOS | Native runner, Rust target и Apple SDK отсутствуют | Компиляция и runtime ожидают целевой среды. |

Логи `final-linux`, `final-windows-gnu`, `final-clippy.log` и `final-runner-tests.log`
сохранены в каталоге протоколов. В исходном sandbox-прогоне локальные HTTP
фикстуры упирались в ограничения среды. Последующие прогоны использовали
разрешённый loopback. Ошибка маршрутов в fixture F09 и промежуточный прогон с
нулём выбранных тестов исключены из доказательств. В итоговом прогоне flaky
сбоев не наблюдалось. Замеры повторяемости под нагрузкой не проводились.

## Сохранность и готовность к релизу

Тесты подтверждают сохранность файлов в проверенных сценариях отказа
переустановки, изменения CAS, неоднозначного legacy ownership и recovery.
Проверены SQLite restart, кросс-процессный отказ несовместимого bootstrap,
согласованность provenance и сохранение ручного выбора Java. Игровая JVM,
GUI, аварийное отключение питания и сетевые тома вне данного покрытия.

**Подключение к реальным пользовательским данным пока заблокировано.**
До релиза остаются полная гарантия границ файловых путей F02 и нативная
валидация исправлений, включая F07 и F14. На время проверки операции записи и GC на исторических
данных следует ограничить изолированными копиями. Обязательны нативные
Windows и macOS проверки, включая Windows managed Java, а также чистый
install → prepare → launch с отдельными тестовыми roots.

`.cargo/config.toml`, `Cargo.lock` и `not-a-database-url` сохранили исходные
контрольные суммы. Изменение `Cargo.toml` добавляет только Win32 Pipes feature.
Проверки выполнялись на временных SQLite и файловых деревьях. Коммиты локальные.

## Продолжение по F02, F07, F11 и F14

- **F02 — частичное исправление.** `files::directory` добавляет операции от удерживаемого каталога. Публикация и recovery контента используют корень, открытый при bootstrap, а CAS удаляет объекты и записи через удерживаемый каталог. `directory_publication_declines_a_changed_destination` прошёл на Linux. Остаются файловые вызовы вне этого контракта, включая части staging, распаковку и внешние установщики. Полная гарантия для них требует отдельного контракта владения и нативной проверки.
- **F07 — исправление, нативная валидация ожидается.** Миграция SQLite 0016 хранит намерение до файлового шага. Повторное открытие продолжает регистрацию только после подтверждения физической идентичности и содержимого собственной копии. `legacy_reopens_the_intent_and_recovers_only_the_published_file` проверяет повтор после сбоя SQLite и сохранение последующей пользовательской правки. При неопределённости намерение и файл остаются на месте.
- **F11 — подтверждённая часть исправлена.** Публичные каталоги провайдеров и каталог managed Java требуют HTTPS. HTTP сохраняется для явно переданного URL зеркала. Переход на HTTPS и перенаправление в пределах того же HTTP-origin допускаются. Сетевой клиент каталогов с ключами продолжает использовать прямые запросы. `redirects_follow_the_rules_for_https_and_configured_mirrors` и `url_policy_rejects_embedded_credentials_before_client_initialization` прошли.
- **F14 — исправление с консервативной стратегией, нативная валидация ожидается.** Эквивалентные исторические пути повторно используют существующую запись. Публикация и reconciliation откладывают неоднозначную привязку. Автоматического объединения исторических строк нет. `publication_reuses_the_binding_for_an_equivalent_historical_path` прошёл на Linux. Тест фактической эквивалентности имён для Windows и macOS ожидает нативного запуска.

Коммиты продолжения `64287b4` для F11 и `5a0b0ed` для файловой группы.
Намерение F07 создаётся для операций новой версии. Исторические операции,
завершившие файловый шаг до внедрения журнала, по-прежнему требуют
доказательства принадлежности копии.

Итоговый Linux-прогон продолжения прошёл с 672 тестами и одним ignored.
Форматирование, all-target check и сборка прошли. Clippy завершился с
предупреждениями. Windows GNU прошёл проверку, линковку тестов и сборку.
Нативные Windows и macOS остаются открытыми. В целевом прогоне прошли
24 проверки, а Python runner прошёл 8. Протоколы сохранены в
`/tmp/launcher-followup.ODRMTUVJ`. Контрольные суммы трёх ранее изменённых
пользовательских файлов совпали.

## F02. Повторная проверка файловых операций

Вердикт `CONFIRMED`. Статус `BLOCKED` для полного закрытия. Временные
каталоги и файлы CAS и контента создаются от удерживаемых каталогов.
Публикация CAS и игровых asset indexes использует тот же файловый
контракт. Forge получает проверенный каталог инстанса, а ядро
удерживает каталоги объявленных Maven-выходов на время работы процессора.

Распаковка ZIP модлоадеров сохраняет прежний файл до полной записи новой
копии. Распаковка ZIP и TAR managed Java создаёт выходные файлы от
удерживаемого каталога. TAR сохраняет режим обычных файлов и внутренние
ссылки поддерживаемого вида. Повторные имена файлов и ссылки с перенаправленным
родительским каталогом назначения отклоняются. Проверки выполнялись на
временных деревьях.

- `merging_archives_replaces_the_directory_entry_without_changing_linked_bytes`
  и `archive_extraction_declines_a_linked_output_directory` падали до
  изменений на проверках сохранности данных. Для второй проверки также
  подготовлена Windows-фикстура junction.
- `tar_extraction_preserves_relative_links_inside_a_runtime` проверяет
  относительную ссылку и идентичность hardlink после распаковки.
- `scratch_cleanup_preserves_a_replacement_directory` проверяет, что
  очистка оставляет каталог с неподтверждённым владением на месте.

Основные изменения и регрессии находятся в локальном коммите `2ed59d1`.
В контрольной группе прошли шесть целевых тестов, включая отмену импорта CAS.
Запуск из ограниченной песочницы показал отказ loopback-фикстур. Полный
Linux-прогон с доступом к loopback прошёл с 676 тестами и одним `ignored`.
Форматирование, all-target check и сборка прошли. Clippy завершился с
предупреждениями. Windows GNU проверен сборкой и линковкой тестов.
Python runner прошёл восемь тестов. Протоколы находятся в
`/tmp/launcher-f02.VFGbLLJA`. Исходные контрольные суммы `.cargo/config.toml`,
`Cargo.lock` и `not-a-database-url` совпали.

До полного закрытия остаются загрузка в файловый staging и отдельные
операции размещения библиотек и assets, публикация каталога managed Java,
рекурсивная очистка и граница полномочий внешнего Forge-процессора. Для
первых операций нужен сквозной контракт удержания каталогов до конца
записи или удаления. Для запуска Forge нужен поддерживаемый контракт
изоляции с сохранением совместимости установщиков. Нативные проверки
Windows и macOS обязательны перед изменением статуса.

## F02. Загрузки, размещение и публикация Java

Коммит `661d26b` закрепляет каталоги назначения на время загрузки
и публикации бинарных файлов. Основной путь установки передаёт открытые
каталоги Maven, assets и контента. Временные записи загрузчика сохраняют
прежний формат маркеров владения. Восстановление из CAS и запись URL-индекса
выполняются в удерживаемых каталогах. Скопированные библиотеки сохраняют
старый файл до успешного завершения записи. Перед чтением скачанных файлов
ядро проверяет, что это обычные файлы в выбранном каталоге.

- `copy_replace_refuses_a_redirected_destination_directory` воспроизвела
  изменение контрольного файла на исходной реализации и прошла после
  исправления. Для Windows подготовлена фикстура junction.
- `download_declines_a_cached_file_in_a_redirected_directory` проверяет путь
  повторного использования файла с совпадающим digest. `staged_download_declines_a_changed_destination`
  проверяет состояние назначения после отказа публикации.

Коммит `25c0feb` привязывает создание scratch и запись маркеров managed Java
к открытым каталогам.
Публикация поколения использует перенос в свободное имя. При отсутствии
поддержки такого переноса установка возвращает ошибку с сохранением
назначения. Windows использует перенос каталога в пределах одного тома.
[Контракт `MoveFileExW`](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-movefileexw).

- `publication_preserves_a_replacement_generation_with_or_without_cancellation`
  проверяет, что изменившееся назначение остаётся на месте и не принимается
  за опубликованный runtime.
- `retention_preserves_a_replaced_partial_even_with_a_dead_owner` проверяет
  сохранность файла и маркера при изменении записи во время очистки.

Linux прошёл 681 тест, форматирование, all-target check и сборку. Один тест
помечен `ignored`. Clippy завершился с предупреждениями. Тесты выполнялись
на временных каталогах и SQLite. Windows GNU прошёл кросс-сборку и
линковку тестов. Python runner прошёл восемь тестов. Протоколы в
`/tmp/launcher-f02-placement.hKavwjmS`. Контрольные суммы
`.cargo/config.toml`, `Cargo.lock` и `not-a-database-url` совпали.

`BLOCKED` сохраняется для полного закрытия. Остаются рекурсивная очистка
поколений и scratch при конкурентных изменениях, отдельные старые адаптеры
и файлы метаданных с путями, а также граница полномочий процесса Forge.
Исторические маркеры частичных загрузок сохраняют прежний формат PID.
Очистка повторно проверяет идентичность открытой записи перед удалением.
Постоянной связи старого маркера с конкретным файлом этот формат не хранит.
Нативные Windows и macOS требуются для проверки файловых гарантий и
совместимости установщиков.

## F02. Очистка, карантин и метаданные

Основная группа изменений находится в `f3cf319`.

Запись метаданных использует временный файл и публикацию от удерживаемого
родителя. Кэши игровых манифестов и модлоадеров удерживают каталог и при
чтении, и при загрузке новой версии. Явно заданный корень метаданных может
оставаться ссылкой. Фикстура проверяет чтение действующего кэша через такой
override. Лог Forge публикуется отдельным файлом, поэтому старая hardlink
копия сохраняет байты.

Очистка scratch, каталогов natives, рабочих каталогов и карантинов
поколений выполняет удаления от открытого родителя. Перед переносом в
карантин и восстановлением проверяется ожидаемая запись каталога. Карантин
публикуется в свободное имя. Записи владения сохраняются до завершения
очистки дерева. Сборщик CAS сверяет дайджест с байтами открытого файла и
проверяет идентичность записи перед удалением.

- `metadata_write_refuses_a_redirected_parent` и
  `abandoned_scratch_cleanup_preserves_a_replacement` воспроизвели дефекты
  на исходной реализации на временных деревьях.
- `processor_logging_preserves_the_previous_file_when_linked` проверяет
  сохранность исходных байтов при штатном запуске тестового процессора.
- `unconfirmed_exit_retains_scratch_after_the_last_clone_is_dropped`
  проверяет сохранность natives при неизвестном результате процесса.

В `9350c7e` восстановление контента и копирование при миграции hardlinks используют
временные файлы, созданные от открытых каталогов. Маркеры процесса,
блокировки лаунчера и CAS, кэш списка версий, реестр Cleanroom и записи
операций managed Java проходят через тот же механизм. Сохранён формат
записей и маркеров. `marker_publication_declines_a_replacement_pin_directory`
проверяет отказ записи после смены каталога маркера.

Первый полный прогон дополнительной группы выявил смену префикса recovery.
Прежний префикс сохранён. Сборщик может убрать новые recovery-каталоги с
подтверждённым завершившимся владельцем. Исторические каталоги без маркера
сохраняются. `bootstrap_recovery_owns_lifetime_locks_and_finishes_sql_after_caller_drop`
прошёл в целевом и полном повторных прогонах без изменений теста.

На Linux прошли 687 тестов, один `ignored`. Форматирование, проверка всех
целей и сборка прошли. Clippy завершился с предупреждениями. Windows GNU прошёл
кросс-сборку и линковку тестов. Python runner прошёл восемь тестов. Протоколы
находятся в `/tmp/launcher-f02-ownership.eiaWRK6o`. Исходные контрольные суммы
`.cargo/config.toml`, `Cargo.lock` и `not-a-database-url` совпали.

**F02 остаётся `BLOCKED` по полному контракту аудита.** Повторная проверка
идентичности и сама файловая операция выполняются отдельными вызовами ОС.
Гарантия удержания родителя в проверенных путях опирается на владение
рабочим деревом и согласованную работу участников. Forge запускает
процессоры с правами лаунчера. Для изоляции нужен поддерживаемый механизм
ограничения внешнего процесса на всех целевых ОС и проверка штатных
установщиков. Нативные Windows и macOS пока недоступны.

## F02 и B01. Рабочее пространство процессоров и оставшиеся пути (21.11.2026)

Базовая точка: `689ef11`, чистое дерево. Сверка с handoff: путь репозитория,
SHA `.cargo/config.toml` и отсутствие `not-a-database-url` отличаются от
`docs/agent-handoff.md`. Пользователь утвердил текущее дерево как базу.
`Cargo.lock` = `45a050b1…2a3` до и после работы. Python runner удалён в
`382ce7d`, поэтому runner не выполнялся. Windows GNU по решению пользователя
не проверялся. Toolchain: rustc 1.99.1 через nix-shell, crates загружены
один раз `cargo fetch --locked`, дальше всё запускалось `--locked --offline`.
Базовый прогон совпал с handoff: 687 passed, 1 ignored.

**F02, коммит `6bc4b9a`.** Решение пользователя: сначала рабочее пространство,
ограничение средствами ОС — позже.

- Инвариант: процессор установщика не получает каталог игры инстанса и не
  наследует окружение лаунчера.
- Компонент: `modloader/forge/install.rs` и `processor.rs`,
  `instance/init/install.rs`.
- Исправление: `ROOT` указывает на приватный каталог внутри рабочего каталога
  установщика. Этот каталог создаётся от открытого дескриптора. Создание
  каталога инстанса перед finalize, которое было только у Forge, удалено:
  каталог по-прежнему создаётся при запуске. Окружение процесса очищается.
  Остаются только переменные локали на Unix (нужны для путей не в ASCII у
  старых JVM) и `SystemRoot`/`SystemDrive`/`windir` на Windows.
  `TMPDIR`/`TMP`/`TEMP` и `java.io.tmpdir` указывают на приватный `tmp`.
- Проверка: `processors_receive_a_private_root_inside_the_installer_work_directory`,
  `processor_environment_is_not_inherited_and_temporary_files_stay_private`.
  Linux: 691 passed, 0 failed, 1 ignored. fmt, check `--all-targets`, build и
  clippy прошли, clippy выдаёт предупреждения.
- Ограничения: процессор работает с правами лаунчера. Файловая система, сеть
  и потомки процесса средствами ОС не ограничены. Фактические пути записи
  в аргументах процессора не сверяются с объявленными outputs. Проверяются
  только объявленные outputs: по SHA-1 и по нахождению в Maven-каталоге
  поколения. Ранее загруженные библиотеки поколения повторно проверяются
  по SHA-1 при запуске. Native Windows/macOS не выполнялись.
  **Статус F02: `BLOCKED`** — нужен механизм ограничения процесса на каждой
  ОС и проверка штатных установщиков.

**B01, коммит `a8b3c97`.** Инвентаризация вызовов `files::child`: 66 мест в
production-коде. Два из них — явная запись по пути, 15 смешанных.

- Исправление: сброс кэша версий удаляет файлы от открытого каталога без
  следования ссылкам. Каталог операций managed Java создаётся от
  удерживаемого корня `.managed`.
- Проверка: `force_invalidation_preserves_files_behind_a_redirected_provider_directory`
  до изменения падала, после — прошла.
  `recovery_declines_a_redirected_operations_directory_without_touching_its_target`
  проходит и до изменения: более ранний шаг уже отказывает. Это контрактный
  тест, а не доказательство исправления.
- Остаётся: `ObjectStore` (`access_file`, `lock_exclusive`, `root_key`)
  создаёт корень по пути и намеренно следует через алиасы настроенного
  корня. Каталог игры и natives при запуске создаются по пути
  (`launch/resolved.rs`, `launch/natives.rs`), игра пишет в этот каталог
  сама. Другие места: `create_dir_all` в `assets/index.rs`,
  `assets/mod.rs`, `manifest.rs`, `archive.rs`, `forge/mod.rs` и
  `version/cache.rs`, а также ветка без lease в `ownership.rs`.
  Полное закрытие требует передать корневые дескрипторы из bootstrap во
  все эти места и решить судьбу алиасов настроенного корня.
  **Статус B01 без изменений**: обычный путь исправлен, конкурентное окно
  открыто.

Ручные и нативные проверки: `docs/manual-verification-plan.md`.

## B01. Открытые корни и удерживаемые каталоги (21.11.2026, продолжение)

Решение пользователя: алиасы настроенных корней сохраняются. Контракт:
настроенный корень (root override, `dirs.*`) может быть ссылкой и
разрешается один раз. Всё, что лаунчер создаёт под ним, открывается
покомпонентно от удерживаемого дескриптора без следования ссылкам.

- **`95c924b`** — `ObjectStore::beneath`/`child_of`: content store, asset
  CAS, managed Java (`.managed`, `.managed/bytes`, блокировки операций),
  runtime blobs. Корень хранилища открывается от якоря, очистка staging
  идёт от удерживаемого каталога. Регрессия
  `subpath_store_follows_a_configured_alias_but_not_a_redirected_owned_component`
  падает при прежнем разрешении по пути и проходит после исправления.
  Существующие тесты на алиасы проходят без изменений.
- **`ce88044`** — `Directory::open_beneath`/`open_child_of`. Через них
  создаются каталог инстанса и natives при запуске, при этом natives
  распаковываются в удерживаемый каталог. Тем же путём идут: ветка
  `ensure_instance_directory` без lease, кэш каталога версий и
  Maven-каталог поколения. Регрессии:
  - `prepare_declines_a_redirected_instance_directory_without_writing_through_it`
    падает с прежним созданием natives по пути;
  - `open_beneath_follows_the_configured_anchor_but_not_owned_components`.
- **`a3233fe`** — загрузка и распаковка установщиков Forge/NeoForge и
  Cleanroom, перенос встроенных библиотек и рабочий каталог процессора
  идут через удерживаемые каталоги `work` и `maven` поколения. Регрессия
  `installer_preparation_refuses_a_replaced_work_directory`: замена пути
  отклоняется, подложенный каталог не изменяется. Против прежнего кода
  тест не запускался, потому что изменился API контекста.

Linux: 695 passed, 0 failed, 1 ignored. fmt, check `--all-targets`, build и
clippy прошли, число предупреждений равно базовому. `Cargo.lock` не изменился.

**Статус B01 без изменений.** Остаются вызовы `Directory::ensure_path` с
путём. Такой вызов следует через существующие промежуточные компоненты и
отказывает только на последнем:

- `utils/download/destination.rs` (`Destination::Path`);
- `utils/process_pin.rs`, `utils/process.rs`, `utils/files/mod.rs`
  (запись файла по пути);
- `instance/download/artifacts/mod.rs`, `assets/storage.rs`;
- `instance/init/generation_gc.rs`, `java/managed/extract.rs`;
- `modloader/cleanroom/releases.rs`, `modloader/repository.rs`,
  `modloader/forge/output.rs`;
- `utils/files/placement.rs`, `instance/content/staging.rs`.

Для каждого места нужно передать якорь или удерживаемый каталог. На Windows
(`not(unix)`) операции `Directory` по-прежнему выполняются по пути. Нативная
проверка Windows и macOS не выполнялась.

### B01. Закрепления процессов и оставшиеся вызовы (`f325c67`)

- `ProcessPin::create_in` создаёт закрепление в удерживаемом каталоге
  ресурса. Если каталог больше не находится по своему пути, создание
  отклоняется. Так работают: managed Java (каталог хранилища), runtime при
  запуске (каталог runtime store) и процессоры Forge (поколение установки
  передаётся через `FinalizeRequest`). Регрессия
  `pins_refuse_a_resource_whose_ancestor_was_replaced` падает с прежним
  закреплением по пути и проходит после исправления.
- Через `open_child_of` теперь открываются кэш метаданных модлоадеров,
  реестр Cleanroom и запасная ветка asset storage. Различающего теста нет:
  прежний код уже отказывал на ссылке в последнем компоненте, а единственный
  промежуточный компонент — настроенный якорь. Импорт архива Cleanroom
  загружает файл в удерживаемый временный каталог.
- Linux: 696 passed, 0 failed, 1 ignored. Clippy выдаёт одно новое
  предупреждение `too_many_arguments` для `forge::install::run_retained`;
  оно записано, не подавлено.

Итог проверки после этой группы. Во внутренних production-потоках ядра
запись под настроенными корнями идёт через удерживаемые каталоги, на Unix
покомпонентно без следования ссылкам. Оставшиеся вызовы
`Directory::ensure_path` делятся на две группы:

- только тестовые (`#[cfg(test)]`);
- публичные функции, принимающие путь от вызывающего, без внутренних
  production-вызовов: `utils::files::child` (возвращает путь),
  `utils::download::transfer::{download, place}`, `utils::files::atomic_write`,
  `instance::download::artifacts::hydrate`, `Natives::extract`.

**Статус B01 без изменений.** Для закрытия нужны:

1. решение о видимости этих публичных функций: сделать `pub(crate)` или
   задокументировать, что путь задаёт вызывающий. Решение затрагивает
   потребителя GUI;
2. нативная проверка Windows. На `not(unix)` операции `Directory` выполняются
   по пути, родительская цепочка удерживается открытой без delete sharing;
3. повторный эксперимент с конкурентной подменой из `bc1945d`, на этот раз
   против сервисного API, а не против `files::child`.

### B01. Граница публичного API и повторное наблюдение (`623e725`, `e41bcca`)

- **Инвариант:** записи ядра под настроенным корнем не оказываются вне
  этого корня при конкурентной подмене каталогов, принадлежащих лаунчеру.
  Потребитель не получает функций, разрешающих файлы ядра по пути.
- **Решение по видимости (принято агентом в режиме full-auto).**
  `utils::files::child` стал `pub(crate)`. `utils::files::atomic_write` и
  `utils::download::transfer::{download, place}` теперь `#[cfg(test)]`:
  production-вызовов у них не осталось. Четыре новых compile_fail doctests
  в `src/lib.rs`; проверено, что doctest падает, если функция публичная.
  Ни `src/main.rs`, ни `tests/`, ни исторические GUI-патчи 01–05 эти
  функции не используют. Полного исходного кода GUI в окружении нет,
  поэтому сборка GUI против этого коммита — ручная проверка.
- **Наблюдение (Linux, ignored-тесты `utils::files::concurrency_observation`,
  запуск с `--ignored`):** 7 повторов × 400 попыток при конкурентной замене
  компонента, принадлежащего лаунчеру.

  | Сценарий | Повторов с файлами вне корня | Завершённых операций в корне |
  |---|---|---|
  | Контроль: разрешение по пути | 7/7 | — |
  | `open_beneath` | 0/7 | 302–400 на повтор |
  | Импорт в object store | 0/7 | 553–797 на повтор |
  | Закрепления процессов | 0/7 | 496–798 на повтор |

  Наблюдение проверяет примитивы, через которые работают сервисы, а не
  сквозной вызов через `GlobalState`. Сквозной сценарий запуска не
  информативен: при ошибке natives убираются, и это скрыло бы выход за
  корень.
- Полный прогон Linux: 670 lib (5 ignored) + 2 CLI + 1 + 5 integration + 22
  doctests, 0 failed. Число предупреждений компилятора равно базовому, в
  clippy одно ранее записанное предупреждение.

**Статус B01: `FIXED / PLATFORM VALIDATION PENDING`.** Ограничения:

- нативная проверка Windows и macOS не выполнялась. На `not(unix)`
  операции `Directory` выполняются по пути, а родительская цепочка
  удерживается открытой без delete sharing;
- внутренние чтения через `files::child` (хеширование, classpath запуска)
  по-прежнему разрешают путь;
- настроенный корень и его предки разрешаются по пути намеренно, это
  решение пользователя;
- запись игры и процессоров установщиков в свои каталоги — граница F02;
- сохранность при потере питания не обещается.

### F02. Ограничение записи процессоров средствами ОС на Linux (`77807a1`)

- **Инвариант:** процессор установщика и все его потомки на Linux пишут
  только внутрь удерживаемого поколения установки и в `/dev/null`.
- **Компонент:** `utils/process_confinement.rs`, `modloader/forge/processor.rs`,
  `modloader/error.rs`.
- **Исправление.** Перед запуском строится набор правил Landlock. Право
  записи выдаётся по дескриптору удерживаемого каталога поколения, а не по
  пути. В дочернем процессе между fork и exec выставляется `no_new_privs`, и
  набор правил применяется. Ограничение наследуют все потомки. Обрабатываются
  все права, которые создают, меняют, связывают, переименовывают или удаляют
  файлы, включая `REFER` и `TRUNCATE`. При ABI 6 и выше сигналы и абстрактные
  Unix-сокеты ограничены деревом процессора.
- **Решение, принятое агентом в режиме full-auto.** Если ядро не даёт
  Landlock ABI 3 или выше, процессоры не запускаются. Возвращается
  `ModloaderError::ProcessorConfinementUnavailable`, запуска без ограничения
  нет. Так требует правило handoff: явный отказ, без тихой деградации. Это
  меняет поведение для Linux-хостов без Landlock (ядро старше 6.2 или
  Landlock не включён в списке LSM). Решение обратимо одной веткой; его
  нужно подтвердить. Windows и macOS не изменены.
- **Сеть не ограничена, это решение агента.** Современные установщики Forge и
  NeoForge скачивают маппинги внутри процессора. Запрет сети сломал бы эти
  установки, а такое изменение — продуктовое решение.
- **Проверка (Linux 7.3.4, Landlock доступен):**
  `processor_writes_stay_inside_the_retained_generation` — без `apply` падает
  с 2 файлами вне поколения (от процессора и от его потомка), с исправлением
  проходит. Также проходят `confined_processes_write_only_beneath_the_held_directory`,
  `confinement_follows_the_held_directory_not_its_former_path`,
  `confined_processes_cannot_signal_processes_outside_their_tree` и
  `hosts_without_the_minimum_abi_are_refused_not_skipped`. Разовое наблюдение,
  тест не закоммичен: JRE 21 (openjdk-minimal-jre 21.0.13) под тем же
  ограничением запускается с `-XshowSettings:properties -version`, код
  выхода 0, предупреждений нет. Настоящий процессор Forge под ограничением
  не запускался. Полный прогон Linux: 675 lib (5 ignored) + 2 CLI + 1 + 5
  integration + 22 doctests, 0 failed. fmt, check, build, clippy прошли,
  число предупреждений равно базовому. `Cargo.lock` не менялся.
- **Ограничения:** чтение, исполнение и сеть не ограничены. Процессор может
  читать файлы пользователя и передавать их по сети. Потомки при таймауте или
  отмене не завершаются группой (F21). Фактические пути записи по-прежнему не
  сверяются с объявленными outputs, но запись вне поколения теперь
  невозможна. Windows и macOS не ограничены.

**Статус F02: `BLOCKED`.** На Linux запись ограничена. Чтение и сеть на Linux
не ограничены. На Windows и macOS механизма ограничения нет.

### F02 и F21. Потомки процессоров (`f3732bb`)

- **Инвариант:** после возврата из запуска процессора на Unix ни один
  процесс из его группы не продолжает работать. Outputs проверяются, а
  закрепления подтверждаются только после этого.
- **Компонент:** `utils/process_group.rs`, `modloader/forge/processor.rs`.
- **Исправление.** Процессор запускается лидером новой группы процессов.
  При отмене, таймауте и ошибке вывода SIGKILL получает вся группа, пока
  лидер ещё не собран, поэтому идентификатор группы не может быть занят
  другим процессом. После любого исхода оставшиеся участники группы
  завершаются, и ядро ждёт, пока группа опустеет. Только потом проверяются
  outputs. Если группа не опустела за 5 секунд, запуск завершается ошибкой
  `processor descendants did not exit`, а закрепления остаются, так как
  состояние процессов неизвестно (правило F21). Проверка SHA-1 outputs
  перенесена из `run_child` и выполняется после завершения группы.
- **Проверка (Linux):** `descendants_cannot_write_after_a_successful_processor_returns`
  и `cancellation_stops_descendants_of_the_processor`. Без изоляции группы оба
  падают, потомок пишет файл после возврата; с исправлением проходят. Путь
  «группа не опустела» тестом не покрыт: SIGKILL нельзя заблокировать, и
  детерминированной фикстуры нет. Полный прогон Linux: 677 lib (5 ignored) + 2
  CLI + 1 + 5 integration + 22 doctests, 0 failed. Предупреждения
  компилятора на базовом уровне. В clippy новое `too_many_arguments` на
  `run_child` (8/7), записано, не подавлено. `Cargo.lock` не менялся.
- **Ограничения:** потомок, вышедший из группы через `setsid` или `setpgid`,
  не отслеживается; полное отслеживание потребует cgroup или
  subreaper-процесса. После обычного выхода лидер уже собран. Повторное
  использование номера группы теоретически возможно, только если группа
  опустела и счётчик PID прошёл полный круг между двумя системными вызовами.
  Группа процессора не получает сигналы терминала лаунчера, но при
  кооперативном завершении она всё равно останавливается. Если процесс
  лаунчера завершён аварийно, процессоры, как и раньше, не завершаются
  автоматически. Windows работает как раньше: учитывается только лидер, Job
  Objects нет.

**Статус F02 остаётся `BLOCKED`** (чтение, сеть, Windows и macOS).

### F21. Освобождение ресурсов после ошибки проверки результата

В снимке `3c9cb27` ошибка чтения результата обходила завершение двух
закреплений. Теперь проверка результата владеет закреплениями каталога
установки и managed Java до последнего чтения. При подтверждённом выходе она
завершает оба закрепления и возвращает исходный результат проверки.
Неопределённое состояние процесса сохраняет закрепления.

`output_read_failure_after_exit_releases_both_processor_pins` до исправления
падал на проверке доступности каталога для очистки. Тест использует дочерний
процесс и временную SQLite и проверяет оба ресурса.

Linux: fmt, check, build и clippy прошли. Полный офлайн-прогон с разрешённым
loopback дал 708 passed, 5 ignored, 0 failed. Прогон без loopback был ограничен
сетевыми фикстурами.

Windows GNU: проверка всех целей и линковка тестов прошли.
Статус F21 — `FIXED / PLATFORM VALIDATION PENDING`. Нативное выполнение нового
теста на Windows и macOS ожидается.

### F02. Каталоги записи и проверка выходов Forge/NeoForge

Финализация получает открытый Maven-каталог поколения. Объявленные выходы
проверяются как обычные файлы через удерживаемые родительские каталоги.
Проверка читает SHA-1 из открытого файла и подтверждает положение родителя
после чтения. На Linux запись разрешена в рабочем и Maven-каталогах.
Служебные файлы поколения находятся вне этих каталогов.

До исправления `processor_keeps_generation_bookkeeping_read_only` падал на
проверке сохранности служебного файла. `processor_output_requires_a_regular_file`
проверяет отказ до запуска, если ожидаемый выход не является обычным файлом.
Сквозная фикстура установки проверяет запись в рабочий каталог, создание
объявленного Maven-выхода и его хеш. Регрессия F21 остаётся в прогоне.

Linux: fmt, check, build и clippy прошли. Полный офлайн-прогон дал
710 прошедших тестов, 5 пропущенных и 0 упавших. Целевой набор Forge прошёл
39 тестов. Windows GNU прошёл проверку всех целей, сборку и
линковку тестов.

F02 остаётся `BLOCKED`. Политика Linux ещё допускает чтение и сеть и разрешает
запись в Maven-каталог целиком. Для Windows и macOS требуется механизм запуска
с ограниченными правами, согласованный с упаковкой лаунчера и доступом JVM.
Остаются нативные прогоны и проверки реальных установщиков. Варианты интеграции
описаны в документации платформ.
[Windows AppContainer](https://learn.microsoft.com/en-us/windows/win32/secauthz/appcontainer-isolation)
· [Apple App Sandbox](https://developer.apple.com/documentation/security/protecting-user-data-with-app-sandbox)

### F02. Чтение входов установки и выбор Java

Ядро открывает установщик от удерживаемого рабочего каталога. Профиль,
версия и распаковка используют один открытый ZIP. При выборе Java и чтении
`Main-Class` архивы открываются от удерживаемого Maven-каталога.
`processor_runtime_reads_only_regular_classpath_entries` падал до изменения
и прошёл после него. Целевой набор загрузчиков прошёл 60 тестов.
На Linux прошёл полный офлайн-прогон: 711 тестов, 5 пропущено, 0 упало.
Форматирование, проверка всех целей, сборка и Clippy прошли.
Windows GNU прошёл сборку и линковку тестов.

Сохраняется поддержка Forge/NeoForge на Linux, Windows и macOS. Полный F02
остаётся `BLOCKED`: ядро проверяет входы через удерживаемые каталоги, а JVM
по-прежнему получает пути. Требуются политика чтения и сети для Linux,
запуск с ограниченными правами для Windows и macOS, и проверка
реальных установщиков на каждой ОС.

### F02. Встроенные токены и реальные установщики

Имена, заданные ядром для клиентского процесса, зарезервированы. Профиль
установщика получает типизированную ошибку при переопределении этих имён.
`profile_data_cannot_change_the_core_installation_roots` подтвердил исходный
дефект и прошёл после исправления.

Forge 47.4.0 на Java 11 создал выходы с отличающимися контрольными суммами.
На Java 17 хеши обоих файлов совпали с профилем и этап процессоров завершился.
Для профилей с объявленными хешами теперь предпочитается версия Java игры,
если она удовлетворяет требованиям байткода процессоров. При её отсутствии
сохраняется прежний подбор. `hashed_processor_outputs_prefer_the_game_java`
падал до исправления и прошёл после него. В повторном запуске через CLI
с обеими Java в реестре ядро выбрало Java 17 и завершило этап процессоров.
Этот прогон остановлен после этапа процессоров. Локальный Linux-прогон дал 713
прошедших тестов, 5 пропущенных и 0 упавших. Windows GNU прошёл
проверку всех целей, сборку и линковку тестов.

Фикстуры установки запускались через CLI в выделенном дереве Linux с новой
SQLite. Для окружения JVM понадобились доступные только на чтение системные
настройки Java. Сведения относятся к скачанным релизам Forge 47.4.0 для
Minecraft 1.20.1 и NeoForge 21.1.172 для Minecraft 1.21.1.
[Forge](https://files.minecraftforge.net/net/minecraftforge/forge/index_1.20.1.html)
· [NeoForge](https://maven.neoforged.net/releases/net/neoforged/neoforge/21.1.172/)

NeoForge завершил все клиентские процессоры. Два прогона установки истекли
по лимиту времени на последующем этапе ассетов. Полный путь установки и
запуска остаётся непроверенным.

В обоих профилях есть сетевой этап загрузки маппингов. Большинство шагов
не объявляет выходные файлы. Для строгого списка разрешённых выходов требуется
дополнительный совместимый контракт, а для запрета сети требуется сначала
предоставить нужные зависимости процессорам. Статус F02 остаётся `BLOCKED`.
Полная изоляция Windows и macOS и нативные прогоны ещё нужны.

## F02. Перепроверка исходного файлового контракта

Исходный аудит целиком доступен в
`/tmp/launcher-core-readonly.vnN6DeRh/launcher-core-audit.md`. Работа начата
от `9ff520fe1874fe54acafd0e5389931438dd57776` в отдельном worktree
`/tmp/launcher-f02-completion`. На `fix/f02-boundaries` новых коммитов к этому
моменту не было. Основной checkout был на `689ef1117955be1bc6e30db46014baf31d542bb0`
с пустым индексом, изменениями в `.cargo/config.toml`, `docs/TASKS.md`,
`docs/agent-handoff.md`, `docs/launcher-core-remediation.md` и
`docs/platform-verification.md`, а также с незарегистрированными
`docs/manual-verification-plan.md` и `not-a-database-url`.

Исходный F02 касается доверия к файловому объекту ядра. Для Forge/NeoForge
условия включают приватные `ROOT` и cwd и проверку выходов, объявленных
установщиком. Требования из прежних записей про сетевую и читательскую изоляцию
JVM и полное удержание потомков относятся к отдельной задаче.

| Production-путь | Открытая область и основание решения |
|---|---|
| Assets | `AssetsData::sync_with_cancellation` открывает настроенный assets root и дочерний `objects`. `DbAssetStore` удерживает его при размещении. Шард открывается относительно `objects`. Импорт идентифицирует байты открытого файла по SHA-1, CAS хранит их отдельно по SHA-256. Регистрация `assets` сохраняет допуск CAS и проверяет ID и метаданные игровой копии перед коммитом SQLite. |
| Asset index | `IndexPublication::publish` открывает `indexes` и `meta/asset-indexes` под соответствующими настроенными корнями. Публикация игрового ID без перезаписи, повтор проверяет байты открытого индекса и его identity. `verify_published` читает открытый индекс и проверяет SHA-1 и размер. Индекс публикуется под тем же открытым корнем, который использовался при синхронизации. Открытый игровой индекс сверяется перед коммитом профиля. |
| Библиотеки и URL-кэш | `InstallWorkspace` открывает каталог поколения из удерживаемого корня libraries и сверяет identity. `hydrate_in` передаёт каталог в `Destination::Within`. `transfer::place_in` копирует в staging с проверкой digest фактически прочитанных CAS-байтов. `finish_in` перед публикацией профиля хеширует открытые файлы Maven и проверяет identity записей. `blobs` открывается от того же корня libraries. Физические ID и метаданные открытых Maven-файлов сверяются в транзакции перед публикацией SQLite. |
| CAS | `StoreAccess` удерживает каталог и lock. Существующие объекты, алиасы SHA-1 и скачанные файлы открываются через него или исходный каталог размещения. На cache hit при переносе digest повторно проверяется по скопированным байтам. Успешный no-clobber import подтверждает identity новой копии для ожидающего GC intent. |
| Контент и adoption | `install::execute_preparing` получает каталог экземпляра от `LayoutLease` и открывает `mods` и staging. Физические алиасы проверяются в открытых каталогах. Перед завершением SQL проверяются удерживаемые объекты, чьи байты дали основание для placement и provenance. При позднем отказе запись остаётся в состоянии publishing и сохраняет leases. |
| Recovery | `retry_recovery` и bootstrap используют журнал и leases SQLite и открывают `mods`, CAS и staging. Уже лежащий файл считается external после хеша, если его identity и метаданные совпадают перед завершением SQL. Пропущенный файл из CAS публикуется без перезаписи. Неоднозначность сохраняет журнал и файлы. |
| Legacy migration | `detach_registered_links` открывает экземпляр от lease, а объект CAS от `StoreAccess`. Для detach требуются совпадающие физические ID. Для replay требуются сохранённый ID и SHA-256 открытого файла, совпадающего со свидетелем. ID и stamp обоих открытых файлов снова проверяются перед коммитом. Кандидаты перечисляются в удерживаемом каталоге. Зарегистрированный предшественник переносится в приватный каталог по восстановимому журналу, после проверки копия публикуется в свободное имя. |
| CAS GC и asset roots | `Collection` потребляет допуск и SQL-снимок владельцев. Linux/macOS перечисляют записи по дескриптору, кандидаты и индексы открываются от удерживаемых каталогов. Intent v2 фиксирует физический ID. На POSIX открытый экземпляр для проверки ID и digest захватывается в приватном каталоге. На Windows проверка и удаление используют один handle. Replay пересматривает текущие roots и возраст. Intent v1 для существующего объекта перепланируется по открытым актуальным байтам. При несовпадении неизвестного объекта сохраняются файл и SQLite. |
| Generation GC и runtime blobs | `retention::snapshot` удерживает корень libraries и SQL-снимок. `blob_gc` открывает `blobs` от этого корня. `generation_gc` берёт owner, pin, возраст и SHA-1 из открытых файлов удерживаемого поколения. Intent v2 требует физический ID исходного каталога и при переносе в карантин, и при replay. Старый v1 intent без ID остаётся на месте с диагностикой. |
| Очистка и миграция library paths | Workspace сверяет identity поколения, `work` и `maven` и читает owner/pin через открытое поколение. `library_paths::migrate` сверяет запись или её подтверждённое отсутствие в удерживаемом каталоге перед коммитом. Content index/reconcile повторно сверяет имена, ID и метаданные файлов из инвентаря перед коммитом. |
| Managed Java GC и очистка загрузок | Java GC удерживает корень и карантин. Intent v2 фиксирует физический ID поколения для переноса и replay. Маркер partial v2 фиксирует физические ID файла и родителя. Старые записи без подтверждённого ID сохраняются. |
| Forge/NeoForge | `prepare` открывает установщик из generation work. `forge::run_retained` строит приватный cwd и ROOT. Объявленные Maven-выходы и выходы под приватным ROOT проверяются по SHA-1 открытого файла и его identity. `init::install::execute` публикует профиль после успешной верификации. Сквозная регрессия для обоих загрузчиков проверяет сохранность прежнего профиля и Maven-файла при ошибке выхода, удаление неудачного поколения и отсутствие записи в игровой каталог. |

**Пробелы, зафиксированные на `7790a94`.** На POSIX мутация привязана к дескриптору
родителя. В `Directory::remove_verified_file` и legacy replace проверка
identity leaf и вызов `unlinkat` или `renameat` остаются раздельными.
Для полного контракта требуется сохраняющий данные протокол захвата
namespace entry с проверяемым replay. На Windows удерживается цепочка
каталогов до корня тома или share с `FILE_TRAVERSE` и без `FILE_SHARE_DELETE`.
Это касается смены имени предков. Win32 pathname-вызовы в Directory
по-прежнему зависят от состояния reparse metadata. Для независимой гарантии
нужно связать открытие и изменение с handles или подтвердить эквивалентную
гарантию поддерживаемых файловых систем. Нативная проверка NTFS, UNC/SMB и
APFS ожидается. В `content::inventory` и `content::index` часть
инвентаризации и хеширования, которые используются при reconciliation SQL,
по-прежнему идут по путям. Остались проверки исторических `library_paths`
и отдельных записей managed Java GC, а также старых scratch/download markers
без записанной identity. Проверка asset index и всех файлов Maven отделена от коммита профиля и отдельных строк `assets`.
[Правила Windows delete sharing](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-fsa/82b364ce-6d7b-422f-8d88-4db32eea809a)
· [Правила Windows reparse metadata](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-fsa/4aeefef8-92c3-4abc-af7a-a610caf8a165)

До исправления `recovery_refuses_replacement_after_verifying_published_bytes`
и `deletion_intent_refuses_a_different_file_with_the_same_bytes` падали на
проверке ожидаемого отказа. После исправления обе прошли. Публичная
регрессия `adoption_requires_the_verified_local_file_until_sql_completion`
прошла с файловой SQLite. Проверены сохранность байтов, журнала и SQL и
успешный повтор. Полный прогон `930b879` выявил несовместимости replay
runtime blobs и managed Java. После общего декодирования v2 и повторного
связывания identity при подтверждённом импорте прошли все 20 тестов
с фильтром `replay`.

`workspace_cleanup_preserves_replacement_work_directory` и
`replay_requires_the_original_generation_even_when_ownership_records_match`
падали на прежнем поведении и прошли после привязки к физическому ID.
Целевые прогоны дали 11 тестов workspace, 12 process pins, 42 Forge и 35 GC.
Фикстура `processors_receive_a_private_root_inside_the_installer_work_directory`
до исправления получала ошибку для допустимого выхода под ROOT. Теперь
фикстура подтверждает успешный путь и отказ с `output checksum mismatch`.
`failed_forge_and_neoforge_output_validation_preserves_the_installed_profile`
вызвал тот же отказ через обычный `init::install::execute` для каждого
загрузчика и подтвердил сохранность прежних файлов и файловой SQLite.

### Верификация файловых изменений

| Среда | Результат на `7790a948062ad46a23fb8a5cb452553d3c23d447` |
|---|---|
| Linux x86-64, Rust 1.98.1 | PASS для `cargo fmt --check`, `cargo check --locked --offline --all-targets`, `cargo test --locked --offline`, `cargo build --locked --offline` и `cargo clippy --locked --offline --all-targets`. 689 lib, 2 CLI, 6 integration и 22 doctests прошли, всего 719. Пять ignored. Clippy завершился с предупреждениями. |
| Windows GNU x86-64 с Linux | PASS для форматирования, all-target check, линковки `cargo test --no-run` и сборки. |
| Native Windows NTFS и UNC/SMB | PENDING. Нативной среды нет. Требуются junction, reparse и UNC проверки из пункта 5 плана, включая отдельный `windows_directory_chain_pins_a_unc_root`. |
| Native macOS APFS | PENDING. Нативной среды нет. Требуются удерживаемые каталоги, очистка, replay и семантика case aliases из пунктов 1 и 5 плана. |

Runner `docs/verify-platform.py` записал чистый статус checkout и одинаковый
SHA-256 `Cargo.lock` до и после обоих прогонов. Все восемь Python-тестов
runner прошли. Доказательства в `/tmp/launcher-f02-evidence`.

Проверки повреждённого declared output и сохранения предыдущего профиля
прошли на Linux в
`failed_forge_and_neoforge_output_validation_preserves_the_installed_profile`.
На `d05573eb030559daf6c325dcfc95328742c5fe4f` реальные Forge 47.4.0 и
NeoForge 21.1.172 через CLI завершили `RunModloaderProcessors`. Временный
ROOT и cwd JVM наблюдались в каталоге установщика. Снимок игровых
каталогов до и после совпал. CLI остановлен после этого этапа.

На `7790a948062ad46a23fb8a5cb452553d3c23d447` это наблюдение повторено с
тем же изолированным протоколом. Forge 47.4.0 завершил этап на OpenJDK 17,
NeoForge 21.1.172 — на Zulu 8 в одиночном повторе. Первый прогон NeoForge
завершился кодом 1 на процессоре получения Mojang mappings. Повтор успешно
завершил этот процессор и весь этап. Оба успешных прогона подтвердили
приватные ROOT и cwd и неизменный снимок каталогов игровых экземпляров.
Логи `forge-7790a94-cli.log`, `neoforge-7790a94-cli.log` и
`neoforge-7790a94-retry-cli.log`. Полная установка и игра остаются
отдельными проверками.

### F02. Платформенные операции Directory

POSIX и Windows используют отдельные модули открытия файлов, lock-файлов
и дочерних каталогов. На POSIX сохранены `openat` и `mkdirat`.
На Windows `NtCreateFile` открывает или создаёт один компонент относительно
удерживаемого handle. Создание приватного каталога возвращает тот же handle.
Проверяемое удаление задаёт disposition на открытом файле после проверки.
Публикация в свободное имя переименовывает открытый источник через
`NtSetInformationFile`. Для перемещения каталога сначала сверяется его
физический ID. [NtCreateFile](https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntcreatefile)
· [FILE_RENAME_INFORMATION](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information)

Оценка на `689a20c`. Нативный Windows-прогон должен подтвердить Win32/NTFS и UNC/SMB поведение,
в том числе конфликты sharing и публикацию между каталогами. На Windows
замена с перезаписью, часть очистки и работа с именованными ссылками
по-прежнему используют пути. На POSIX соответствие проверенного leaf
последующей мутации остаётся отдельной задачей.


### Актуальное состояние F02

**OPEN / IMPLEMENTATION GAPS.** Проверенная ревизия кода `e61e9e59e8767a8bfafb59d471b280f5633b40ca`.
Временная копия исходного аудита была доступна в начале работы. После
перезапуска она исчезла вместе с первым worktree и частью исходных логов.
Для повторной сверки использованы сохранённый журнал, история Git и новый
worktree на `fix/f02-boundaries`. Последние отчёты сохранены в
`/home/quartix/Projects/launcher-native/core-refactor/target/f02-evidence`.

| Что изменено | Локальный коммит |
|---|---|
| POSIX и Windows используют отдельные реализации Directory | `689a20c` |
| Windows замена, hardlinks, перечисление и удаление работают через handles | `a8e6618` |
| POSIX CAS проверяет захваченную запись и восстанавливает её по журналу | `037f867` |
| Recovery удерживает CAS из LayoutLease. Миграция библиотек сверяет живые наблюдения перед SQLite | `61068b4` |
| Сверка модов сохраняет доказательства файловой идентичности до обновления привязок | `68f83a0` |
| Legacy detach журналирует предшественника и публикует копию в свободное имя | `eaa6bac` |
| Очистка удерживает проверенный маркер владения scratch | `e80b473` |
| Публикация профиля перепроверяет игровой индекс и Maven перед коммитом | `0ee1130` |
| Регистрация assets сохраняет допуск CAS и проверенные размещения до записи SQLite | `cf3a9bb` |
| Java GC проверяет исходное поколение по физическому ID | `ae7b916` |
| Маркер незавершённой загрузки фиксирует физические ID файла и родителя | `db37eb3` |
| Синхронизация assets и публикация индекса используют один открытый корень | `6a3ecb6` |
| Загрузка библиотек держит blobs от уже допущенного корня libraries | `e61e9e5` |

Новые регрессии в пункте 5 плана проверяют отказ, сохранение файлов и SQLite
и нормальный повтор. До исправлений наблюдались красные прогоны для
reconciliation, migration, recovery, legacy detach, scratch, публикации
профиля, assets, Java GC и partial. В журнале результата также есть повтор
после остановки в отдельном процессе, в том числе
`legacy_restart_completes_after_capture_or_publication` и
`crash_after_object_capture_restores_bytes_for_new_placement`.
Красный и зелёный логи последней правки libraries сохранены заново.

| Среда | Верификация на `e61e9e5` |
|---|---|
| Linux x86-64, f2fs для временных файлов | PASS. `cargo fmt --check`, `cargo check --locked --offline --all-targets`, `cargo test --locked --offline`, `cargo build --locked --offline` и `cargo clippy --locked --offline --all-targets`. 734 тестов прошли, 5 ignored. Clippy завершился с предупреждениями. Отчёт `/home/quartix/Projects/launcher-native/core-refactor/target/f02-evidence/linux-e61e9e5/report.json`. |
| Windows GNU с Linux | Кросс-проверка прошла. Выполнены форматирование, all-target check, линковка тестов с `--no-run` и сборка. Отчёт `/home/quartix/Projects/launcher-native/core-refactor/target/f02-evidence/windows-gnu-e61e9e5/report.json`. |
| Native Windows NTFS и UNC/SMB | PENDING. Нативная среда недоступна, нативных тестов нет. Нужны junction, reparse tags, alias, sharing, ссылки, rename и удаление. Отдельно требуется `windows_directory_chain_pins_a_unc_root` на SMB. |
| Native macOS APFS | PENDING. Нативная среда недоступна, нативных тестов нет. Нужны directory-relative операции, exclusive rename, захват и replay CAS, case aliases и очистка. |

Реальные Forge 47.4.0 (OpenJDK 17) и NeoForge 21.1.172 (Zulu 8) прошли этап процессоров на этой ревизии через CLI ядра. На обоих прогонах наблюдались приватные ROOT и cwd, снимок игровых каталогов совпал. Процессы остановлены после этапа процессоров. Полная установка и запуск игры остаются отдельными проверками. Отчёт real-processors-e61e9e5.log и журналы CLI сохранены в каталоге доказательств. Восемь Python-тестов platform runner прошли.

**Пробелы, зафиксированные на `e61e9e5`**

- POSIX `Directory::remove_verified_file` и `remove_empty_child` сохраняют
  дескриптор родителя. Проверка физического ID и `unlinkat` остаются
  раздельными. Для CAS aliases, intent-файлов и части cleanup scratch и
  runtime нужны удаление того же объекта и восстановление прерванной
  операции. Канонические CAS-объекты уже используют отдельный протокол захвата.
- Windows `Directory::create_symlink` для ссылки из архива Java вызывает
  `std::os::windows::fs::symlink_file` по пути. Для этой операции требуется
  подтверждённая гарантия при in-place изменении reparse metadata.
- Нативные Windows и macOS прогоны остаются условиями закрытия F02.


### Повторная проверка F02

**OPEN / IMPLEMENTATION GAPS.** Код `3bb647a08d1f70952adac2b52ed7bcaf7f838718`.
Использованы сохранённый журнал и история Git. Временная копия исходного
аудита после перезапуска машины недоступна.

- `f35fdef` переносит POSIX CAS-алиасы и deletion intent в приватный
  `.sonata-gc/.captured`. Перед удалением проверяется физический ID открытой
  записи. Replay возвращает метаданные в подтверждённый родитель без
  перезаписи и затем заново строит план. Совпавшее занятое имя блокирует
  очистку и сохраняет обе записи и SQLite. Импорт не занимает имя объекта
  или алиаса при соответствующем захвате. Пустой приватный каталог
  захвата сохраняется для следующего запуска.
- `3bb647a` создаёт Windows-ссылку на открытом файле через
  `FSCTL_SET_REPARSE_POINT`. При отказе новая запись удаляется через этот
  handle. Для Developer Mode на локальном NTFS предусмотрен путь через
  имя тома GUID. Удерживаемый временный подкаталог делает цепочку
  непустой на время Win32-вызова. Для SMB используется handle-операция.
  Эти ветви подлежат нативной проверке.
  [MS-FSA FSCTL_SET_REPARSE_POINT](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-fsa/4aeefef8-92c3-4abc-af7a-a610caf8a165)
  · [CreateSymbolicLinkW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-createsymboliclinkw)
  · [GetFinalPathNameByHandleW](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getfinalpathnamebyhandlew)

| Среда | Проверка на `3bb647a` |
|---|---|
| Linux x86-64, F2FS | PASS для `cargo fmt --check`, `cargo check --locked --offline --all-targets`, `cargo test --locked --offline`, `cargo build --locked --offline`, `cargo clippy --locked --offline --all-targets`. Прошли 736 тестов набора, 5 ignored. Clippy завершился с предупреждениями. Отчёт `/home/quartix/Projects/launcher-native/core-refactor/target/f02-evidence/linux-3bb647a/report.json`. |
| Windows GNU x86-64 с Linux | PASS для форматирования, check, линковки тестов и сборки. Отчёт `/home/quartix/Projects/launcher-native/core-refactor/target/f02-evidence/windows-gnu-3bb647a/report.json`. |
| Нативный Windows NTFS и UNC/SMB | PENDING. Тесты junction, reparse, UNC, режимов создания ссылки и sharing ещё не выполнялись на Windows. |
| Нативный macOS APFS | PENDING. Тесты удерживаемых каталогов, exclusive rename, replay CAS и case aliases ещё не выполнялись на macOS. |

`process_exit_replays_cas_alias_and_intent_captures` прошёл для обеих
точек прерывания. Красный прогон остановился на первой точке и записан
в `cas-metadata-before.log`. Прогон
`cas_metadata_replay_keeps_both_files_when_the_alias_name_is_occupied`
подтвердил сохранность обеих записей и SQL и успешный повтор на
освобождённом имени. Реальные Forge 47.4.0 и NeoForge 21.1.172 на
`3bb647a` прошли этап процессоров с приватными ROOT и cwd. Полная
установка и запуск игры остались за пределами процессорной проверки.
Логи находятся в `/home/quartix/Projects/launcher-native/core-refactor/target/f02-evidence/real-processors-3bb647a.log`.

На `3bb647a` оставались POSIX операции `remove_verified_file` и `remove_empty_child`
в cleanup scratch, незавершённых загрузок и runtime. Проверка физического
ID и удаление пути через `unlinkat` там выполняются отдельно. Кроме того,
замена CAS intent при `record_reimport` и обновлении v1 ещё состоит из
проверки записи и отдельной публикации. Для этих переходов нужна привязка
мутации к проверенной записи и восстановимый протокол. Нативные результаты
Windows и macOS остаются обязательными для полного закрытия.


### CAS intent и восстановление загрузок

**OPEN / IMPLEMENTATION GAPS.** Проверенная ревизия `53b40a1f837bf11f7b003a2bfba5a66ee0be3fff`.
Копия исходного аудита отсутствует. Использованы сохранённый журнал и
история Git.

- `37c9977` сохраняет исходный CAS intent при reimport и обработке v1.
  Приватный hardlink связывает его с кандидатом. Для reimport связь записывается
  перед публикацией кандидата. Replay проверяет физический ID intent и его
  содержимое. Сборщик повторно проверяет intent и отсутствие объекта перед
  SQLite-коммитом. Запись с неизвестным предшественником сохраняется.
- `53b40a1` захватывает устаревшие partial и маркер в приватной области того
  же родителя. После прерывания запись возвращается без перезаписи, затем
  повторно проверяются PID, физическая идентичность и возраст. Assets и runtime
  признают только подтверждённую область без ожидающих записей. Пустая область
  с lock-файлом сохраняется для повторного использования.

Красные прогоны воспроизвели замену исходного intent, повторное назначение
другого объекта старому v1 intent и отсутствие этапа захвата partial.
Все пять регрессий из пункта 5 плана прошли на этой ревизии. В публичной
очистке проверены откат SQLite при смене intent, сохранение файлов при
неподтверждённых данных и повтор после перезапуска.

| Среда | Проверка на `53b40a1` |
|---|---|
| Linux x86-64, F2FS | PASS для `cargo fmt --check`, `cargo check --locked --offline --all-targets`, `cargo test --locked --offline`, `cargo build --locked --offline` и `cargo clippy --locked --offline --all-targets`. Всего 742 успешных тестов, 5 ignored. Clippy завершился с предупреждениями. Отчёт `/home/quartix/Projects/launcher-native/core-refactor/target/f02-evidence/linux-53b40a1/report.json`. |
| Windows GNU x86-64 с Linux | PASS для форматирования, check, линковки тестов и сборки. Отчёт `/home/quartix/Projects/launcher-native/core-refactor/target/f02-evidence/windows-gnu-53b40a1/report.json`. |
| Windows NTFS и UNC/SMB | Нативный прогон PENDING. Нужны junction, reparse, sharing, UNC и обе ветви создания ссылки. |
| macOS APFS | Нативный прогон PENDING. Нужны directory-relative операции, захват CAS и partial, exclusive rename, case aliases и очистка. |

Реальные Forge 47.4.0 и NeoForge 21.1.172 снова прошли этап процессоров
через CLI с приватными ROOT и cwd. Снимок игровых каталогов сохранился.
Полная установка и запуск игры остались за пределами этого прогона.
Отчёт `/home/quartix/Projects/launcher-native/core-refactor/target/f02-evidence/real-processors-53b40a1.log`.

**Открытые пункты реализации**

- Обычный `OwnedEntry::drop` и POSIX `Directory::remove_tree` всё ещё
  используют отдельный `unlinkat` после проверки записи. В частности,
  `remove_empty_child` использует открытый дескриптор для проверки ID и
  имя для финального удаления. Рабочим каталогам и runtime нужен
  восстанавливаемый перенос подтверждённого дерева в приватную область
  до финальной мутации. Существующая очистка download recovery и CAS
  уже выполняется в своих областях захвата.
- Нужны нативные прогоны Windows и macOS для одной ревизии перед закрытием.


### F02. Приватная публикация и восстановление по физическому ID

**FIXED / PLATFORM VALIDATION PENDING.** Проверенная ревизия кода `53b89366abf795ae8b67f672055e4a3854adc3da`.
При исходном разборе был доступен полный аудит. Временная копия исчезла после
перезапуска. Повторная проверка опиралась на карту production-путей выше,
сохранённый журнал и историю `fix/f02-boundaries`. Основной checkout
сохранился на `689ef1117955be1bc6e30db46014baf31d542bb0` с пустым индексом
и исходными пользовательскими изменениями. Отдельный worktree перенесён в
`target/f02-evidence/worktree`. Коммиты локальные. Для них отключалась
подпись разовым параметром после таймаута GPG pinentry.

| Путь | Доверенный каталог и объект решения |
|---|---|
| Assets, индексы, Maven, URL-кэш, общие метаданные и журналы Forge | Существующие корни установки и хранилища удерживаются через `Directory`. Общий writer создаёт файл в удерживаемой внутренней области и фиксирует его ID до записи. Публикация переносит этот файл в целевое имя относительно обоих каталогов. На Windows ID проверяется на handle, используемом для rename. Asset index и Maven перепроверяются перед публикацией профиля. |
| CAS, adoption, legacy migration и content recovery | Приватная область writer сохраняет открытый источник для проверки digest. CAS reimport связывает intent с тем же объектом. Content adoption, recovery и миграция сверяют открытый файл и его identity перед изменением SQLite. GC перечитывает текущие roots и проверяет запись intent. |
| Partial загрузок | POSIX захватывает подтверждённый partial или маркер в приватной области исходного каталога до публикации или удаления. После остановки захваченная запись возвращается без перезаписи живого имени и проверяется повторно. Windows использует удерживаемый handle для rename и disposition. |
| Scratch, launcher natives и runtime GC | POSIX захватывает дерево с подтверждённым ID до обхода и удаления. Журнал сохраняет исходное имя и ID. Неоконченный перенос возвращается без перезаписи. Финальное удаление пустого каталога возобновляется по записанному ID после очистки маркера. Runtime intent проверяется по открытому захваченному файлу. |
| Managed Java recovery и GC | Recovery читает запись из удерживаемого каталога операций. Перед переходом в `AwaitingValidation` проверяются владелец поколения, архив, открытый executable и относительные ссылки внутри поколения. Журнал связывает предыдущую запись и новую публикацию по физическим ID. Повтор восстанавливает предшественника до публикации или завершает очистку после неё. Корни Java GC перечисляются и читаются через открытые каталоги. |

Коммиты исправлений в этой серии `5a3f1e1`, `081e45a`, `7eba841`,
`8f747b2` и `53b8936`. До исправлений
`recovery_requires_owned_java_home_and_keeps_an_unconfirmed_record` обнаружил
переход в `AwaitingValidation` у записи без подтверждённого владельца.
`recovery_accepts_an_owned_java_executable_alias_within_its_generation`
затем подтвердил регрессию допустимого относительного alias в промежуточной
реализации. Оба теста прошли на проверенной ревизии. Также прошли:

- `partial_drop_capture_survives_process_exit`
- `scratch_capture_replays_both_the_tree_and_final_empty_directory`
- `recovery_replays_record_capture_before_and_after_publication`
- `staged_file_is_private_and_recovered_after_process_exit`
- `process_exit_replays_every_home_and_archive_deletion_boundary`
- `failed_forge_and_neoforge_output_validation_preserves_the_installed_profile`

| Среда на `53b8936` | Результат |
|---|---|
| Linux x86-64 | Нативные `fmt --check`, `check --locked --offline --all-targets`, `test --locked --offline`, `build --locked --offline` и `clippy --locked --offline --all-targets` прошли. Тесты в tmpfs, 752 passed, 5 ignored. Целевые прогоны также прошли на F2FS. Clippy завершился с предупреждениями. Отчёт `/home/quartix/Projects/launcher-native/core-refactor/target/f02-evidence/linux-53b8936/report.json`. |
| Windows GNU x86-64 с Linux | Форматирование, check, линковка тестов и сборка прошли. Отчёт `/home/quartix/Projects/launcher-native/core-refactor/target/f02-evidence/windows-gnu-53b8936/report.json`. |
| Windows NTFS и UNC/SMB | Нативный прогон ожидается. Нужны junction и reparse, создание, rename и disposition через удерживаемую цепочку, оба режима разрешений symbolic link, recovery и UNC/SMB. |
| macOS APFS | Нативный прогон ожидается. Нужны directory-relative операции, exclusive rename, захват и recovery, поведение регистра и допустимые aliases. |

CLI ядра с одноразовыми данными дошёл до завершения процессоров Forge 47.4.0
на OpenJDK 17 и NeoForge 21.1.172 на Zulu 8. Для обоих подтверждены приватные
`ROOT` и cwd, а хеши файлов тестовых инстансов сохранились. Отказ с
недопустимым объявленным выходом покрывает сквозная регрессия штатной установки.
Реальный прогон ограничен этапом процессоров. Протокол `/home/quartix/Projects/launcher-native/core-refactor/target/f02-evidence/real-processors-53b8936.log`.
Полный статус `FIXED / VERIFIED` требует прогонов Windows и macOS из пункта 5
плана на этой же ревизии кода.


### F02. Повторная проверка статуса

**OPEN / IMPLEMENTATION GAPS** на `742bb30fb79ff284b5b921286e98e7b001db5af5`.
На исходной точке повторной проверки `24a7c57` код совпадал с `53b8936`.
Аудит из `/tmp` отсутствует. Для сверки контракта использованы сохранённый
разбор исходной находки, история Git, код и фактически выполненные тесты.

Регрессия `embedded_tree_copy_excludes_completed_staging_metadata` обнаружила
копирование служебного файла staging вместе с Maven-деревом. Тот же тест
прошёл после исправления. Forge и Cleanroom теперь копируют библиотечные
деревья от удерживаемого каталога распаковки. Копирование сверяет открытый
файл источника перед публикацией. Cleanroom использует один открытый ZIP для
проверки хеша и чтения. Стартовая очистка контента использует каталог
экземпляров, удерживаемый `LayoutLease`.

**Оставшиеся пробелы реализации**

1. `modloader::forge::install::run_retained` проверяет объявленные выходы
   по шагам и возвращает `()`. `init::install::execute` проверяет перед
   коммитом только список артефактов профиля. Для сгенерированного Maven-файла
   без SHA-1 в этом списке `artifacts::finish_in` использует текущий хеш.
   Привязку объявленного процессором SHA-1 и физического объекта надо довести
   до публикации профиля. Нужна регрессия штатной установки, проверяющая
   прежний профиль и его файлы при расхождении.
2. `instance::launch::resolved::prepare_command` хеширует native-архив
   через `transfer::check_file`, затем `Natives::extract_archive` заново
   открывает его по пути. Native-распаковка должна получать тот же открытый
   файл из удерживаемого Maven-каталога и сверять наблюдение. Нужна регрессия
   штатной подготовки запуска, проверяющая сохранность прежних файлов.

**Проверки.** На чистой ревизии `24a7c57` повторились 752 успешных Linux-теста.
На `742bb30` Linux `fmt`, `check`, `test`, `build` и `clippy` прошли.
Всего 753 passed, 5 ignored. Windows GNU прошёл кросс-сборку и
линковку тестов. Нативные NTFS, UNC/SMB и APFS остаются открытыми. Forge 47.4.0
и NeoForge 21.1.172 снова прошли этап процессоров через CLI с приватными
`ROOT` и cwd и сохранением содержимого одноразовых инстансов.
Протоколы `/home/quartix/Projects/launcher-native/core-refactor/target/f02-evidence/recheck-742bb30-linux/report.json`, `/home/quartix/Projects/launcher-native/core-refactor/target/f02-evidence/recheck-742bb30-windows-gnu/report.json` и `/home/quartix/Projects/launcher-native/core-refactor/target/f02-evidence/recheck-742bb30-processors.log`.

Отдельный реестр задач сохраняет B01, B02, B06, D08, S05, S06 и P11-V02.
Нативные проверки F04, F07, F12, F14, F15, F21 и F22 также остаются
в журнале. Изоляция JVM и полная ручная проверка установки и запуска
учитываются отдельно.


### F02. Проверка файлов до распаковки и коммита профиля

**FIXED / PLATFORM VALIDATION PENDING.** Ревизия кода `be77b718ca873462372f7a966304d58af2bf47b7`.
Исходная копия аудита в `/tmp` отсутствует. Использованы сохранённый разбор
исходного контракта, карта путей, предыдущие протоколы и история Git.

- `17d6d0e` открывает артефакты запуска от удерживаемого Maven-каталога.
  Native-распаковщик получает тот же открытый архив, по которому проверен SHA-1.
  Физический ID и метаданные перепроверяются после распаковки. Отказ удаляет
  новую временную область подготовки и сохраняет предыдущие файлы.
- `992a92d` удерживает открытый файл и его наблюдение после проверки
  объявленного SHA-1 каждого выхода процессора. Повторное объявление того же
  имени обновляет наблюдение. Ядро проверяет актуальные наблюдения после
  этапа процессоров и внутри транзакции перед коммитом профиля SQLite. Это
  включает сгенерированные Maven-артефакты без SHA-1 в манифесте.
- `be77b71` сверяет SHA-1 установщика Forge или NeoForge и читает ZIP из
  того же открытого файла удерживаемого рабочего каталога. Managed Java
  открывает архив от удерживаемого корня CAS, сверяет размер и SHA-256 и
  распаковывает тот же дескриптор. Подмена источника даёт диагностический
  отказ до публикации Java home.

На прежней реализации провалились три регрессии. После исправлений прошли:

- `reinstall_checks_declared_processor_outputs_at_profile_publication`
- `launch_preparation_extracts_only_a_verified_native_archive`
- `managed_install_rejects_an_archive_that_no_longer_matches_its_digest`

| Среда | Результат на `be77b71` |
|---|---|
| Linux x86-64 | Прошли `cargo fmt --check`, `cargo check --locked --offline --all-targets`, `cargo test --locked --offline`, `cargo build --locked --offline` и `cargo clippy --locked --offline --all-targets`. Всего 756 passed, 5 ignored. Clippy завершился с предупреждениями. 8 тестов runner и 8 целевых тестов на F2FS прошли. Отчёт `/home/quartix/Projects/launcher-native/core-refactor/target/f02-evidence/finish-be77b71-linux/report.json`. |
| Windows GNU x86-64 с Linux | Прошли check, линковка тестов и сборка. Отчёт `/home/quartix/Projects/launcher-native/core-refactor/target/f02-evidence/finish-be77b71-windows-gnu/report.json`. |
| Windows NTFS и UNC/SMB | Нативные результаты ожидаются. Требуются удержание цепочки, junction и reparse points, creation/rename/disposition, настроенные aliases, оба режима symbolic link и UNC/SMB. |
| macOS APFS | Нативные результаты ожидаются. Требуются directory-relative операции, case behavior и aliases, exclusive rename, crash recovery и процессорные фикстуры. |

Forge 47.4.0 на OpenJDK 17 и NeoForge 21.1.172 на Zulu 8 снова прошли через
CLI этап процессоров с приватными `ROOT` и cwd. Снимки тестовых игровых
каталогов совпали. Проверка объявленных выходов и сохранности прежнего
профиля также прошла через штатный путь установки в сквозной фикстуре.
Реальный прогон ограничен этапом процессоров. Протокол `/home/quartix/Projects/launcher-native/core-refactor/target/f02-evidence/finish-be77b71-processors.log`.

Статус `FIXED / VERIFIED` требует нативных протоколов Windows и macOS
на этой ревизии кода. План содержит имена исполняемых тестов.


## D08-MODE. Сохранённая политика и явная очистка

Режим автоматической или ручной сборки опубликованных данных сохраняется в SQLite до ответа API. Manual отключает startup GC контента, runtime generations/blobs, asset CAS и managed Java; recovery, регистрация владельцев и очистка временных файлов сохраняются. Ручная команда проходит существующие проверки возраста, владения, roots, leases и process pins и возвращает независимый typed результат каждого домена. Новых прав на удаление пользовательских файлов не добавлено.

Регрессии: `manual_policy_survives_restart_and_preserves_collectable_content_until_requested`, `unknown_cleanup_policy_never_enables_automatic_collection`. Linux: 2/2 PASS, full test 729 lib + 2 CLI + 1 bootstrap + 5 public API + 22 doctests PASS, 5 ignored. Сетевые fixture-тесты исполнены с разрешённым локальным HTTP. Linux fmt/check --all-targets/build также PASS; Cargo.lock сохранён. Нативные Windows/macOS и GUI остаются отдельными пунктами проверки. Commit: `feat(storage): persist cleanup policy and expose manual collection`.


## NATIVE-LAUNCH. Завершённый профиль и сообщение о готовности

Компонент: `InstanceService::launch`, `InstanceError::NotInstalled`. Сообщение об отсутствии завершённой установки соответствует как новым профилям, так и legacy fallback; тип ошибки не меняется. Новый offline service regression проверяет все шесть загрузчиков без legacy links: отсутствующий профиль даёт NotInstalled, опубликованный и перечитанный профиль достигает spawn после проверки библиотек. Linux 1/1 PASS. Исполняемый fixture намеренно отсутствует: игра не запускается, нативная и реальная install/launch верификация ожидается. Commit: `fix(launch): describe incomplete installations and verify loader dispatch`.
### PLATFORM-03: offline-проверка asset index

`verified_index_publication_and_reinstall_use_the_same_bytes` проверяет
публикацию индекса и URL-кэша и повторную публикацию тех же байтов через
production `IndexPublication::publish`, без локального HTTP-сервера.
Linux: 1 passed, протокол `/tmp/platform-index-positive-linux.log`.

Тот же offline-контракт добавлен только во временный detached worktree
`/tmp/launcher-core-platform-baseline-3c9cb27` и выполнен на пользовательской
исходной ревизии `3c9cb27`: 1 passed. Протокол
`/tmp/platform-index-baseline-3c9cb27-linux.log`. Он не воспроизводит
платформенный отказ на Linux. Нативные Windows/macOS остаются pending;
повтор существующего индекса и файловая публикация включены в native plan.


### PLATFORM-04: диагностика Verify Files

`ArtifactError::Verification` хранит полный путь проверяемого артефакта,
типизированный этап и исходный `io::Error` как source. Ошибки открытия
корня/parent/file, чтения SHA-1 и повторной проверки identity различимы.
Проверка артефактов перед коммитом SQLite возвращает ту же typed ошибку
через `InitError::Artifact`; текст не используется для классификации.
Экспорт `instance::error::ArtifactVerificationPhase` сохраняет nameable API.

Регрессии `missing_generated_file_retains_its_path_phase_and_io_source`,
`verification_identifies_a_missing_parent_before_opening_the_artifact` и
`final_verification_keeps_artifact_context_after_a_verified_file_disappears`
проверяют production entry points, source и сохранение контекста.
Artifact suite: 13 passed, 0 failed, Linux; протокол
`/tmp/platform-verification-diagnostics-linux.log`.
Нативный Verify Files пока не воспроизведён на этой машине. Новый контекст
предназначен для точного отчёта Windows/macOS; неизвестный исходный дефект
не объявляется исправленным изменением диагностики.


### PLATFORM-05: lifetime дерева процессоров на Windows

**FIXED / PLATFORM VALIDATION PENDING.** Инвариант: проверка выходов и
освобождение pins разрешены после подтверждённого завершения leader и всех
процессов его Windows Job Object. `process_group/windows.rs` создаёт
ненаследуемый Job Object с KILL_ON_JOB_CLOSE без разрешения breakaway.
Процесс стартует suspended, присоединяется к job и только затем возобновляется
через documented Win32 APIs. `QueryInformationJobObject` подтверждает нулевой
ActiveProcesses. Drop закрывает job; неподтверждённый исход сохраняет pins.
Ошибки настройки завершают child и ожидают его status с ограничением времени;
ошибка установки job не превращается в незащищённый запуск.

`processor_job_requires_descendant_exit_after_the_leader_finishes` и
`closing_the_processor_job_handle_terminates_its_descendants` прошли в Wine;
вместе с controlled worker suite 3 passed, 0 failed. Протокол родительского
агента `/tmp/launcher-wine-jobs.log`. Windows GNU compile/link и all-target
check прошли; `/tmp/platform-windows-job-{compile,check}.log`. Linux Forge:
42 passed, 0 failed, `/tmp/platform-job-linux-forge.log`. Cargo.lock сохранён.

[Job Objects](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects)
и [ResumeThread](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-resumethread)
задают используемый lifetime-контракт. Это Windows-совместимое исполнение в Wine,
не native Windows PASS. Настоящие NTFS/JVM и nested host jobs требуют
нативного прогона. Изоляция файловых прав, чтения и сети остаётся отдельной
задачей; делегированная внешним службам работа не входит в process job tree.
Unix descendants, покидающие process group, сохраняют прежнее ограничение.


### PLATFORM-PATH. Проверка пути в регрессии checksum

ChecksumMismatch корректно возвращался в Windows-бинарнике, но регрессия сравнивала канонический путь с неконаническим fixture path. Сравнение исправлено через `canonicalize` существующего fixture. Production API не изменён. Windows GNU compile/link PASS, Wine 13 artifact tests PASS (`/tmp/launcher-wine-artifacts-final.log`). Wine-публикация индекса и bootstrap не являются нативным результатом: каталоговый `ReOpenFile` отвергается реализацией Wine, которая добавляет `FILE_NON_DIRECTORY_FILE`. Нативные NTFS/SMB остаются в плане; обход защиты файлов ради Wine не добавлялся. Commit: `test(windows): compare canonical artifact diagnostic paths`.


### P11-CI. Единый platform pipeline

Проверки fmt, all-target check, test, build и all-target Clippy включены в один runner и workflow. Cross-mode по-прежнему использует test --no-run; runner не превращает failure, timeout, пропущенные шаги или изменение lockfile в PASS. 8 Python regressions PASS. Hosted Windows/macOS execution ожидается. Commit: `build(ci): include all-target clippy in platform verification`.


### PLATFORM-CHILD — владение suspended-процессом

`fix(forge): own suspended Windows children before asynchronous registration` устраняет подтверждённое окно в async-process: OS child мог создаться до ошибки регистрации reaper. Windows процессор теперь сразу получает owning std::process::Child с kill-on-drop; ожидание статуса асинхронно опрашивает OS handle. Unix сохраняет прежний async child. До Job assignment/resume нет await или fallible reaper registration. Pins завершаются только при подтверждённом exit и пустом Job.

Windows GNU compile/link PASS; Wine 5/5 процессных тестов PASS, включая две новые регрессии setup error и drop setup future (`/tmp/launcher-wine-child-final.log`). Это compatibility evidence, не native Windows PASS. Native nested-job/JVM проверки ожидаются. Cargo.lock сохранён.


### PLATFORM-STDIO — потоки вывода процессорного адаптера

`fix(forge): preserve processor output through the async child adapter` передаёт stdout/stderr через API выбранного child backend. Преобразование std::process::Command в async-process сбрасывает признаки явно настроенных потоков; Windows ownership-adapter сохраняется. Полный финальный Linux-прогон сначала обнаружил регрессию вывода/отмены. После исправления: 738 lib + 2 CLI + 1 bootstrap + 5 public API + 22 doctests PASS, 5 ignored. Неудачный прогон сохранён в `target/autonomous-final-linux`, успешный — `target/autonomous-delivered-linux`. Проверены существующие regression tests для flush stdout/stderr, cancellation и caller-drop.


### SANDBOX-WIN-SPAWN — подготовленный запуск LPAC

`refactor(forge): prepare owned streams and Windows sandbox launch` добавляет raw CreateProcessW backend со suspended child, явным списком трёх наследуемых handles, explicit Unicode environment, AppContainer capabilities и LPAC opt-out. Process/thread handles получают owning guard сразу после успешного CreateProcess. Пустой SID, ambient capabilities, относительный executable и некорректные environment keys отклоняются. PipeWriter сохраняется до выбора платформенного launcher; Unix передаёт stdio через async API. Это prerequisite, а не заявление о полной Windows sandbox: production wiring и ACL/staging policy — SANDBOX-READ-NET.

Windows all-target check и test compile/link PASS; 2 pure Windows validation tests PASS в Wine (не native AppContainer execution); Linux Forge 42/42 PASS. Независимое review lifetime/attributes проведено другим агентом. Native LPAC/JVM/handle-isolation acceptance остаётся обязательным после интеграции policy.
### UNIX-DESCENDANTS — inherited Linux process-group boundary

`fix(process): keep Linux processor descendants in their inherited group` adds a child-only, inherited syscall filter after the initial processor group has been established. The filter validates the syscall architecture and rejects the alternate x86-64 syscall namespace. Descendants may still fork/exec ordinary helpers and remain members of the same group, so the existing group termination/empty-group acknowledgment covers their permitted operations. Failure to install the filter aborts spawn; no unfiltered fallback is provided. Unsupported filter architectures return Unsupported.

Regression tests: `processor_group_filter_survives_fork_and_exec_without_blocking_child_work`, `group_filter_is_confined_to_the_prepared_child`, `controlled_group_worker`. Linux x86-64 focused: 3 passed; Forge subsystem: 42 passed, 0 failed. `cargo fmt` and diff checks passed, Cargo.lock unchanged. Logs `/tmp/unix-group-filter-focused.log` and `/tmp/unix-group-filter-forge.log`.

Scope: Linux group/session escape prevention is implemented. This does not add a watchdog after abrupt launcher death; conservative durable pins remain the process-crash contract. Other Unix/macOS hosts still require a verified lifetime backend; the Linux filter is not compiled there and their existing limitation is not declared closed. Seccomp supplements the filesystem/network policy and is not a complete sandbox by itself. Kernel inheritance/architecture contract: https://www.kernel.org/doc/html/latest/userspace-api/seccomp_filter.html .
### MACOS-SANDBOX — Seatbelt для внешних установщиков

Backend `process_confinement/macos.rs` формирует denied-default профиль Seatbelt с явными входами runtime/classpath и выходными рабочими каталогами. Сеть не разрешается; права на исполнение ограничены теми же разрешёнными входами/рабочими областями. Пути передаются параметрами процесса, а не вставляются в SBPL. Окружение остаётся очищенным с явными значениями. Запуск идёт через фиксированный системный `/usr/bin/sandbox-exec` до JVM; отсутствующий/неисполняемый helper даёт Unsupported, unconfined fallback отсутствует.

Интерфейс helper deprecated Apple. Это остающийся в macOS механизм custom Seatbelt для произвольной внешней JVM, не обещание его вечной доступности. Платформенная готовность требует реального native прогона; недоступный механизм должен завершать установку диагностическим отказом, а не незаметным снижением защиты. Источники: [Apple-authored manual](https://keith.github.io/xcode-man-pages/sandbox-exec.1.html), [первичный пример действующей реализации](https://openai.com/index/inside-the-codex-sandbox/).

Проверки здесь: 2/2 portable Rust tests PASS (параметризованный профиль и сохранение argv/cwd/explicit env), отдельный rustc harness на Linux с настоящим backend source; Cargo.lock не менялся. Native macOS tests добавлены, не выполнялись: разрешённые входы/выходы, сохранность посторонних данных и отказ TCP/UDP/Unix sockets, наследование той же политики потомком. Нативная проверка реальных Forge/NeoForge/JVM и совместимость SBPL остаются pending. Эти тесты не объявляются закрытием отдельной задачи lifetime процесса, покинувшего группу.

Commit: `feat(sandbox): add macOS Seatbelt installer confinement`. Общий `ConfinementPolicy` и wiring предоставляются отдельной задачей JVM-READ-NETWORK; этот commit не заменяет их stub-реализацией.


### MACOS-SINGLE-PROCESS — дополнительный ограниченный контракт

Добавлен отдельный `Prepared::new_single_process`: профиль запрещает создание OS children, а процесс остаётся владельцем сессии. JVM threads разрешены. Это опциональный контракт для процессоров, которым не нужны внешние helpers; общий режим по-прежнему допускает процессы с наследованием Seatbelt. Запрет не включается незаметно для всех загрузчиков: выбор поддерживаемой политики и реальные JVM требуют отдельного решения/проверки.

Portable policy tests: 3/3 PASS, включая неизменность общего режима. Добавлен native `native_single_process_policy_preserves_threads_and_session_ownership` (не выполнен здесь). В этом режиме ProcessGroup должен использовать отдельную подготовку без конфликта начальной группы; совместное production wiring принадлежит orchestration/lifetime задаче.

Основание scoped контракта: [Apple XNU process creation](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/kern_fork.c) и [Apple pthread thread creation](https://github.com/apple-oss-distributions/libpthread/blob/main/kern/kern_support.c). Это не утверждение, что Seatbelt имеет недоказанное правило для произвольной смены process group. Commit: `feat(sandbox): prepare an explicit single-process macOS policy`.


### UNIX-NAMESPACE — preserve the Linux group boundary across namespace APIs

The processor's inherited group boundary now includes namespace creation/joining, not only explicit group/session changes. The legacy process-creation entry point inspects its direct flags; the pointer-based entry point selects the libc fallback without dereferencing untrusted memory. Ordinary helper fork/exec and pthread creation remain permitted. The architecture guard and alternate-ABI exclusion are preserved. Installation failure does not fall back to an unfiltered child.

Implementation commit: `39e0394` (`fix(process): prevent namespace changes outside the processor group`). Focused Linux x86-64: 4 passed, 0 failed; Forge subsystem: 42 passed, 0 failed. The worker exercises namespace requests, helper exec and real Rust/pthread creation. `namespace_creation_policy_is_independent_of_host_namespace_permissions` evaluates the prepared BPF program independently of host namespace privileges/sysctl restrictions; host denial is not counted as proof of the policy. `cargo fmt --check` and diff check pass. Cargo.lock remains unchanged. Logs: `core-worktrees/unix/target/namespace-guard-evidence/`.

Native macOS remains separate; this Linux correction does not change the optional macOS policy, Windows Job Object, or the conservative abnormal-launcher-exit retention contract. Other supported Linux architectures have source guards but are not execution-tested by this x86-64 run. Full integration pipeline and native-host acceptance remain the parent task's verification boundary.


### SANDBOX-WIN-ARGV — проверка Windows command line

`test(sandbox): round-trip processor arguments through the Windows parser` проверяет сформированную строку реальным CommandLineToArgvW: пустые аргументы, пробелы, кавычки, завершающие слеши, non-BMP и WTF-16. Буфер parser получает RAII LocalFree. Windows test-compile/link PASS; Wine 3/3 launch validation tests PASS. Это не runtime-проверка AppContainer/LPAC. Cargo.lock не изменился.
### MACOS-SANDBOX — проверка runtime resources и stdout/stderr, 29 ноября

Доступ к sysctl ограничен явными hardware/OS/runtime именами; blanket разрешение удалено. OS read allowlist включает только конкретные Cryptex library subroots, ICU/timezone и публичный identity fallback, без широких `/System`, `/private`, home или Data-volume grants. Переносимый тест проверяет отсутствие широких filesystem/sysctl grants. Основание runtime paths: [первичный профиль Chromium](https://chromium.googlesource.com/chromium/src/+/f6811d94951b2bb555bf8913a19d1e4b73f3a29c/sandbox/policy/mac/common.sb).

Native worker теперь обязан вернуть собственные stdout и stderr через захваченные pipes в обычном и single-process режиме. Добавлен отдельный ignored native test реального `java -version` с явно заданным `SONATA_TEST_MACOS_JAVA`; PATH/runtime/credential discovery не выполняется. Версия JVM проверяется в обоих режимах, вывод должен сохраниться. Этот тест требует реального JDK и не был исполнен здесь.

Portable Rust harness: 3/3 PASS; логи в `target/macos-policy-evidence`. Native macOS/profile/JVM compatibility остаётся pending. Commit: `fix(sandbox): narrow macOS runtime access and verify captured pipes`.


### SANDBOX-WIN-IDENTITY — отдельная identity и ACL owned-копий

`feat(sandbox): prepare dedicated Windows identity and protected input ACLs` создаёт уникальный профиль без ambient capabilities и устанавливает protected DACL через identity-bound reopened handle. Доступ имеет текущий owner и конкретная package SID; input получает read/execute, output — modify без WRITE_DAC/WRITE_OWNER. Исходные Java/inputs не меняются: helper предназначен для owned-копий и удерживаемых каталогов. Drop освобождает SID memory, но не удаляет профиль при неизвестном process outcome; явное удаление требует доказанного выхода или pre-spawn rollback.

Windows GNU all-target check PASS; native regression проверяет фактический protected DACL и package access masks, но ещё НЕ выполнен на Windows. Это prerequisite для Windows Prepared, не закрытие runtime AppContainer policy. Cargo.lock неизменён.


### JVM-READ-NET / Linux policy — implementation checkpoint

Explicit processor input policy and Linux read/execute Landlock rules replace the production write-only policy on Linux. Only validated JDK layout, approved classpath inputs, held writable roots and enumerated OS runtime inputs are admitted; no broad home, /etc, /proc or /sys grants. An inherited seccomp filter denies external networking, io_uring and cross-process memory/descriptor access; filter storage is allocated before fork.

Implementation validation is IN PROGRESS: Rust child input/output/unrelated-read/socket tests passed; the real Java8/11/17/21/27 helper identified a Java11 NIO initialization incompatibility with denying anonymous Unix socket pairs. The policy is not declared complete at this checkpoint; the following change must allow only local AF_UNIX socketpair while retaining denial of external socket creation/connections. Windows/macOS strict backends remain separate tasks. Cargo.lock unchanged.


### JVM-READ-NET / Linux runtime compatibility

`fix(security): preserve JVM local descriptors under strict network policy` permits only anonymous AF_UNIX socket pairs required by Java NIO; externally addressable socket creation, connect/bind and descriptor-export operations remain denied. Exact canonical targets of known JDK configuration files support distribution JDK conf symlinks without admitting a broad /etc directory. Non-stdio inherited descriptors are sealed close-on-exec before the processor executes. The default OS allowlist has no broad /usr/bin: script executables admit only their declared absolute interpreter, while fixture child helpers are explicitly approved inputs.

Focused Linux 3/3 PASS: Rust child read/write/network/descriptor tests plus real Java8/11/17/21/27 file/socket/ProcessBuilder helper (available JVM paths, including default Java). This corrects observed Java11 NIO and Java27 distribution security-config failures; no unrelated read grant or network fallback was added. Log `/tmp/jvm-strict-resume-4.log`, CARGO_INCREMENTAL=0. Standard Forge suite integration and native backends remain separate checks; no Windows/macOS closure is claimed here. Cargo.lock unchanged.


### F02 / Processor Confinement Integration (`a58284e`, `6ea2936`, `91c4d76`, `2776647`)

- **Invariant:** External installer processors run under OS confinement on Linux (Landlock read/write/exec + seccomp network/group/namespace policy), macOS (Seatbelt in user-selected compatible mode: denied-default filesystem/network, child processes confined by the same policy), and Windows (dedicated zero-capability LPAC AppContainer with protected ACLs on staged runtime/classpath copies and held writable roots, plus Job Object lifetime and fail-closed crash-time profile reclamation). Hosts without confinement support fail closed with `Unsupported`; no unconfined fallback exists.
- **Affected components:** `src/utils/process_confinement.rs`, `src/utils/process_confinement/{macos,windows,windows_identity,lpac_cleanup}.rs`, `src/utils/process_pin.rs`, `src/modloader/forge/{processor,processor_tests,processor_retention_tests}.rs`, `src/app.rs`, `src/instance/init/generation_gc.rs`.
- **Summary of fixes:**
  - `a58284e`: declared explicit `sleep` helper input in `cancellation_stops_descendants_of_the_processor` (Linux Forge suite 42/42 PASS).
  - `6ea2936`: wired macOS Seatbelt compatible mode (`macos::Prepared::new`) into `Confinement::for_processor`, canonicalized writable roots in `ConfinementPolicy::new`, added `(allow file-read-metadata)`, and enforced fail-closed `Unsupported` on unknown platforms. Added portable policy integration test `processor_policy_builds_compatible_seatbelt_profile_with_canonical_roots`.
  - `91c4d76`: integrated Windows LPAC staging and confined launch (`ProcessorChild::spawn_confined`), durable `profile` marker creation prior to ACL/copy operations, private staging-root metadata isolation (ReadExecute granted only on `runtime`/`classpath`), blocking staging and teardown workers, `Unsupported` mapping for unavailable AppContainer HRESULTs, and native Windows LPAC/retention tests (`native_lpac_allows_only_staged_and_writable_inputs_and_releases_after_job_exit`, `preparation_rolls_back_owned_staging_after_missing_input`, `writable_hard_links_are_rejected_before_profile_creation`, `invalid_staged_executable_releases_both_processor_pins`).
  - `2776647`: added `lpac_cleanup.rs` and wired crash-time orphaned AppContainer profile reclamation into `startup scratch maintenance` (`src/app.rs`) and before `known_tree` checks in `generation_gc.rs`. Deletes the OS profile idempotently before removing `.sonata-lpac-*` only when generation pins are released and owner/child PIDs are confirmed dead; retains staging on profile-deletion errors or malformed markers. Added 6 portable regressions (`utils::process_confinement::lpac_cleanup::tests`).
- **Verification:**
  - Linux native-core (`target/sandbox-delivered-linux/report.json`): `fmt`/`check`/`test`/`build`/`clippy` PASS; **755 library + 2 CLI + 1 bootstrap + 5 public API + 22 doctests = 785 passed, 0 failed, 5 ignored**; `utils::process_confinement` 17/17 PASS (including real Java 11/17/21/27, 4 portable macOS tests, 6 LPAC cleanup tests); `utils::process_group::linux::tests` 4/4 PASS.
  - Windows GNU cross-compile-only (`target/sandbox-delivered-windows/report.json`): `fmt`/`check`/`test-compile`/`build`/`clippy` PASS without native execution.
  - Platform runner regressions (`docs/test_verify_platform.py`): 8/8 PASS. `Cargo.lock` unchanged.
- **Status & remaining limitations:** `FIXED / PLATFORM VALIDATION PENDING` for Linux/macOS/Windows confinement code. Native Windows execution (real LPAC, NTFS, real JDKs), native macOS execution (real Seatbelt, real JDKs, original 26.3 Verify Files retest), and macOS child-group/session escape under the user-selected compatible mode remain open. Power-loss durability and external writers with full tree permissions remain outside the core contract.
