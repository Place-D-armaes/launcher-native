# Реестр устранения замечаний

## Автономный checkpoint 30 ноября 2026 — изоляция процессоров и контроль потомков

**Итоговая проверка (`2776647`):** Linux native-core `fmt`/`check`/`test`/`build`/`clippy` PASS (**755 lib + 2 CLI + 1 bootstrap + 5 public API + 22 doctests = 785 passed, 0 failed, 5 ignored**, `target/sandbox-delivered-linux/report.json`); Windows GNU cross-compile-only `fmt`/`check`/`test-compile`/`build`/`clippy` PASS без native execution (`target/sandbox-delivered-windows/report.json`); Python runner `test_verify_platform.py` **8/8 PASS**; `Cargo.lock` и защищённые файлы пользователя не изменены. [Машиночитаемый итог](autonomous-verification.json).

В ветку `refactor/all-audit-findings` интегрированы все три ранее открытых контракта изоляции внешних установщиков (все коммиты локальные, без GPG):

- **Linux read/network + контроль потомков:** Landlock ограничивает чтение/запись/выполнение процессоров и потомков явными входами и удерживаемыми каталогами; seccomp запрещает внешнюю сеть, `io_uring`, смену группы/сессии и namespace-операции (`e542235`, `2d1928a`, `19673e7`, `839d3ef`, `34560cf`). Все строгие Forge-фикстуры, включая отмену с потомками (`d4cec6f`, `a58284e`), и реальные Java 11/17/21/27 проходят на Linux.
- **macOS Seatbelt (совместимый режим по выбору пользователя):** `Confinement::for_processor` на macOS подключён к `macos::Prepared::new` (дочерние процессы разрешены в той же песочнице; опциональный single-process не включён по умолчанию). Рабочие корни канонизируются, добавлено `(allow file-read-metadata)`, отсутствующий `/usr/bin/sandbox-exec` возвращает `Unsupported` без fallback (`d26ca8f`, `319706f`, `722119a`, `6ea2936`). Переносимые тесты `macos::tests` (4/4) исполняются и проходят на Linux.
- **Windows LPAC staging + аварийная очистка профилей:** процессоры на Windows копируют runtime и classpath в изолированный `.sonata-lpac-*`, получают выделенный AppContainer без ambient/сетевых прав с protected DACL (без доступа к служебным маркерам корня staging) и запускаются через `ProcessorChild::spawn_confined` (`327383e`, `90f11e0`, `dd65955`, `91c4d76`). Аварийная очистка `lpac_cleanup` (`2776647`) при старте и перед `generation_gc` fail-closed удаляет OS AppContainer-профиль и `.sonata-lpac-*` только при мёртвых owner/child PID и свободных process pins (6/6 portable regressions PASS).

**Не объявлено закрытым:** фактическое нативное выполнение на Windows и macOS (`PLATFORM VALIDATION PENDING`), повтор исходного отказа Verify Files на macOS 26.3, реальные установки загрузчиков на Windows/macOS, успешный CurseForge с API-ключом и ручная проверка GUI. На macOS в выбранном совместимом режиме контроль потомков, покидающих группу/сессию, остаётся явным незакрытым ограничением. B02/B06/D08/S05/S06 сохраняют ограничения исторических данных; power-loss durability не обещается.

---

## Автономный checkpoint 28 ноября 2026

**Итоговая проверка:** Linux fmt/check/test/build/Clippy PASS (738 lib + 30 прочих тестов, 5 ignored); Windows GNU fmt/check/test-compile/build/Clippy PASS без native execution; GUI 241 PASS, 7 ignored, build PASS. 8 runner tests PASS. Clippy завершился с предупреждениями. [Машиночитаемый итог](autonomous-verification.json).

Код интегрирован в рабочий `refactor/all-audit-findings`; финальное исправление адаптера — `571be0c`. GUI `master` содержит `a7ad775`. Далее сохранена историческая детализация; старые числа относятся к своим снимкам.

Реализованы и закоммичены отдельно: D08-MODE/API/CLI, GUI STORAGE-UI, Darwin device identity, Prism architecture rules с реальными метаданными 26.3/LWJGL, typed Verify Files diagnostics, offline index publication, loader launch dispatch для всех шести loaders, Windows Job Object и ownership suspended-child, переносимый diagnostic-path test, полный CI pipeline. Каждый task имеет запись ниже; все новые коммиты без GPG.

**Не объявлено закрытым:** фактический native Windows/macOS runtime; исходный пользовательский отказ Verify Files на macOS `3c9cb27` для Vanilla/Fabric/Forge 26.3 ещё требует повторения на новой ревизии и полного текста ошибки. Найденный Darwin дефект появился позже `3c9cb27`, поэтому его нельзя приписывать исходному отказу. `NotInstalled` после неуспешной установки — ожидаемый отказ без завершённого профиля; сообщение уточнено.

B02/B06/D08/S05/S06 сохраняют ограничения исторических данных и недоказанного владения. Полная изоляция чтения/сети внешней JVM, macOS sandbox и Unix descendants вне группы остаются отдельными незакрытыми контрактами. Нельзя заменять эти статусы одним PASS сборки. Power-loss durability не обещается.

Проверки и следующий native прогон: [manual-verification-plan.md](manual-verification-plan.md). Протоколы текущей работы — `target/autonomous-delivered-linux` и `target/autonomous-delivered-windows`; Wine используется только как compatibility evidence. Исходные локальные правки сохранены также в stash `codex preserve user changes before autonomous integration` и `target/autonomous-user-baseline`; исходный manual plan сохранён там отдельно.


## Платформенные исправления установки, 27 ноября 2026

| ID | Задача | Статус | Доказательство и ограничения |
|---|---|---|---|
| PLATFORM-01 | Согласовать файловую identity Darwin между `stat` и открытым файлом | FIXED / PLATFORM VALIDATION PENDING | `fix(files): preserve native device identity encoding on Darwin`: `from_stat` использует то же расширение знака `dev_t`, что и `MetadataExt::dev()`. Два регрессионных теста сверяют `fstat` с открытым файлом и кодирование device number. Linux: 2 passed. Нативный macOS pending; это исправление регрессии после `4cbe2b7`, а не доказанная причина пользовательского сбоя на `3c9cb27`. B01/F02 остаются в своих платформенных статусах. |
| PLATFORM-02 | Выбирать библиотеки Prism по ОС и архитектуре | FIXED / PLATFORM VALIDATION PENDING | `fix(install): respect Prism architecture-specific library rules`: источник правил сохраняется на каждой Prism library, включая legacy Forge, а generic Mojang/installer libraries сохраняют прежнюю семантику. Exact classifiers предшествуют fallback, bare OS допустим только для x86/x86_64. Реальная сокращённая fixture Minecraft 26.3 + LWJGL 3.4.3 проверяет пять платформ, JSON round-trip и смешивание loader metadata. Регрессия без аннотации источника FAIL; после исправления artifact suite 11 passed. Нативные macOS/Windows и первоначальный Verify Files pending; это подтверждённый дефект выбора ARM-библиотек, а не доказанная причина ошибки публикации. |
| PLATFORM-03 | Независимая offline-проверка публикации asset index | Реализован контракт | `test(install): verify index publication without a network fixture`: новая установка и повторная публикация тех же байтов проверяются без HTTP на текущей ветке. Linux: 1 passed; тот же контракт на `3c9cb27` также 1 passed. Windows/macOS ожидаются; тест не доказывает закрытие исходного Verify Files. |
| PLATFORM-04 | Сохранять путь, этап и причину ошибки Verify Files | Реализован контракт | `fix(install): retain file context in artifact verification failures`: typed `ArtifactError::Verification` содержит path, phase и исходный `io::Error`, включая повторную проверку перед SQL commit. `ArtifactVerificationPhase` доступен через `instance::error`. Три регрессии production entry points проверяют отсутствующий parent/file и потерю уже проверенного файла; artifact suite 13 passed. Нативный прогон исходного отказа остаётся открытым. |
| PLATFORM-05 | Удерживать дерево Windows-процессоров до подтверждённого выхода | FIXED / PLATFORM VALIDATION PENDING | `fix(forge): retain Windows processor descendants in a job`: CREATE_SUSPENDED, Job Object до resume, KILL_ON_JOB_CLOSE без breakaway; pins завершаются после выхода leader и нулевого ActiveProcesses. Ошибка setup явно останавливает child и ожидает подтверждения с timeout. Linux Forge 42 passed; Windows GNU compile/link + all-target check PASS; Wine 3 passed (два поведения и controlled worker). Настоящий Windows/NTFS и JVM pending. Это контракт lifetime, не sandbox файлов/чтения/сети. |

Основание: [аудит](core-architecture-audit-2026-11-17.md). Пакеты и критерии завершения: [план](README.md).

48 основных пунктов + 8 persistence + 17 локальных = **73 пункта**, все распределены. L01–L17 присвоены строкам таблицы раздела 5 аудита по порядку. Реализация началась в рабочей копии. Статус «запланировано» не означает подтверждённый runtime-баг: актуальность риска проверяется перед реализацией.

При закрытии заменить статус и записать commit, regression/contract test, результат проверки и ограничения. Для дефекта требуется regression; для проектного решения — реализованный проверяемый контракт и обоснование. Одного переноса файла или общей ссылки на сборку недостаточно.

| ID | Замечание | Пакет | Статус | Доказательство закрытия |
|---|---|---|---|---|
| A01 | P2 — `data` одновременно инфраструктура и сборщик приложения | P10 | Реализован контракт | Этот commit (`refactor(app): move service composition out of data`): app владеет GlobalState/LauncherServices/bootstrap/orchestration/shutdown; data содержит только infrastructure modules и временные compatibility re-exports. 2 contract tests: type compatibility и failed DB bootstrap без background maintenance. Linux fmt/check/test/build: 551 passed, 0 failed, 1 ignored; /tmp/opencode/core-a01-{check,test,build}.log. Первый fixture использовал допустимый SQLite filename вместо ошибочного URL; заменён directory-as-DB failure, полный повтор прошёл. Shims/consumer migration — P11; узкая ContentInitError — Q07. |
| A02 | P1/P2 — InstanceService зависит от внутреннего SQL контента | P02 | Исправлено | Общий InstanceActivity координирует launch, install, content и unregister. ContentService хранит узкие зависимости registry и activity. InstanceService использует контракт проверки публикации. Тест pending и unregister прошёл. Коммит `77bbbbe`. |
| A03 | P2 — Взаимная зависимость modloader и instance | P06 | Исправлено | Lifecycle установки принадлежит instance, транспорт находится в utils, правила манифеста в version. Аргументы запуска имеют собственную типизированную ошибку. Старый API jobs остался адаптером. Тесты резервации и ошибок аргументов прошли. Коммит `b2b7b0e`. |
| A04 | P2 — Общая политика Java принадлежит modloader | P07 | Исправлено | Java владеет политикой и выбором runtime. Адаптер версий разбирает поля манифеста. Выбор учитывает allow_newer и возвращает конкретный совместимый runtime. Старый импорт политики сохранён. Тест прошёл. Коммит `16e04df`. |
| A05 | P2 — SQL внутри content service | P03 | Исправлено | SQL и декодирование провайдера перенесены в storage::registered_mods. Коммит `0157666`. |
| A06 | P2 — Durable recovery DTO в API-модуле | P10 | Исправлено | Формат записи и PublishedFile перенесены во внутренний модуль journal. Коммит `ca2e8a9`. |
| A07 | P2 — Широкий pub API позволяет обходить service-инварианты | P11 | Реализован контракт | Этот commit (`refactor(api): close infrastructure capabilities after consumer audit`): DB/pool/state/registry и low-level install/recovery/storage/process APIs internal; GlobalState composition private, operations() — read-only reconciliation DTOs, error DTOs nameable. CLI использует root export и Cleanroom facade. По inventory/history удалены data composition aliases, managed validate shim, modloader jobs adapter и неподключённые java/parse + utils/system. Positive external consumer создаёт/настраивает isolated instance, читает recovery/managed reports и проверяет shutdown admission; 18 independent rustdoc compile-fail contracts исключают обходы и shims. Startup discovery host policy по умолчанию true; disabled fixture не записывает done flag. Реальный GUI мигрирован только в snapshot, source patch/runner — docs/gui-migration; source GUI/dependency не изменены. Linux core fmt/check/test/build: 566 library + 2 CLI + 2 integration + 18 doctests passed, 1 ignored. GUI fmt/check/test/build: 220 passed, 0 failed, 7 ignored; шесть старых digest fixtures исправлены после первого отказа parser. Логи /tmp/opencode/core-p11-{check,test,build}.log и core-p11-gui-{check,test,build}.log. Arbitrary external FS/SQL writers не защищены; полный P11 manual/platform и GUI lifecycle/diagnostics/recovery остаются открытыми. |
| A08 | P2 — Три модели задач и частично дублированные состояния | P09 | Реализован контракт | Этот commit (`refactor(jobs): share managed operation identity and outcomes`): JobId = session OperationId; instance/content/managed используют общий OperationRegistry/history/Outcome и opaque Cancellation, специфичные phases остаются в domains. Managed install и validation отдельные jobs в общем bus/registry bootstrap, job_id(UUID) даёт correlation; retry новый JobId. Session IDs не пишутся в durable records и не присваиваются при recovery. Content snapshot проецирует общий terminal Outcome. 2 regressions: validation success + restart correlation, failure/retry distinct IDs/outcomes. Linux fmt/check/test/build: 549 passed, 0 failed, 1 ignored; /tmp/opencode/core-a08-{check,test,build}.log. Persistent managed records — ownership/recovery, не completed ring; bounded terminal history не GC root. GUI новые stage variants/correlation/reconciliation — P11. |
| A09 | P2 — Скрытая конфигурация и неверно определённая область root lock | P10 | Реализован контракт | Этот commit (`fix(config): inject credentials and lock the instances resource`): CurseForge credential явно в Config, env adapter только CLI; app не читает credentials. Lifetime lock actual instances directory защищает общий override между разными roots/canonical aliases; прежний root lock сохранён для old-launcher compatibility, CAS имеет свой lock. 2 regressions: distinct roots/shared instances + release/re-admission, symlink alias. Linux fmt/check/test/build повтор: 554 passed, 0 failed, 1 ignored; /tmp/opencode/core-a09-verified-{check,test,build}.log. Первый full run: 553 passed, 1 failed (2-секундный timeout прежнего offline validation fixture), повтор без изменений прошёл; flaky timing не объявлен исправленным. GUI credential adapter — P11; старые launchers с разными roots не соблюдают новый instances lock. |
| B01 | P1 — Missing target под escaping symlink проходит child() | P01 | FIXED / PLATFORM VALIDATION PENDING | Тест child_rejects_missing_targets_beneath_external_or_dangling_links. Конкурентная подмена предков и Windows требуют отдельной проверки. Спостереження E (20.11): статичний шлях — 7/7 відхилено shipped child(); при конкурентній підмені предка 7/7 записей опинилися поза коренем — задокументоване вікно підтверджене, статус без змін. Коммит `7e72122`. 21.11: `a8b3c97` перевёл сброс кэша версий и каталог операций managed Java на открытые каталоги (`force_invalidation_preserves_files_behind_a_redirected_provider_directory`). Затем `95c924b`, `ce88044`, `a3233fe`: корни ObjectStore, каталог инстанса и natives, кэш версий, Maven-каталог поколения и работа установщиков открываются от удерживаемых каталогов. Алиасы настроенных корней сохранены. Затем `f325c67`: закрепления процессов в удерживаемых каталогах (`pins_refuse_a_resource_whose_ancestor_was_replaced`). Внутренние production-потоки на Unix идут через удерживаемые каталоги. 21.11, `623e725`: функции, работающие по пути, больше не публичные (`files::child` — `pub(crate)`, `atomic_write` и `transfer::{download, place}` — только для тестов), добавлены 4 compile_fail doctests. `e41bcca`: повторное наблюдение конкурентной подмены (7 повторов × 400 попыток). Контрольный вариант с разрешением по пути — 7/7 повторов с файлами вне корня. `open_beneath`, импорт в object store и закрепления процессов — 0/7, при 302–800 завершённых операциях в каждом повторе. Статус изменён на FIXED / PLATFORM VALIDATION PENDING. Ограничения: нативная проверка Windows и macOS; чтение через `files::child` остаётся разрешением пути; настроенный корень разрешается по пути намеренно; запись игры и процессоров — граница F02. Сборку GUI против `623e725` нужно проверить. |
| B02 | P1 — Hardlink делает CAS изменяемым из экземпляра | P01 | Частично | `171b9db`, commit `77e5d34` (`fix(content): isolate proven renamed legacy hardlinks`) и этот commit (`fix(content): resolve Windows physical file identity for legacy hardlink migration`): новые placements — copy; startup migration сохраняет recorded-path policy и по physical identity находит уникальный CAS alias в ContentKind inventory — Unix device/inode и Windows volume serial + 128-bit file ID (windows-sys `GetFileInformationByHandleEx`/`FILE_ID_INFO`, fail-closed `None` при query failure), включая disabled mods. Equal bytes/size/mtime, missing/replaced CAS, ambiguous aliases/claims, occupied path_key, unsafe/non-Unicode/out-of-scope и unsupported identity не дают ownership. SQL relocation сохраняет ID/pin/provider metadata при совпадении digest, очищает stale object/provider при modified bytes; corrupt CAS не ремонтируется. UPDATE повторно проверяет текущий binding и collisions. Owned Tasks worker удерживает activity, CAS admission и три Arc lifetime locks после bootstrap caller drop до SQL completion; shutdown ждёт. `remove_file`-перед-`persist` исключён из scope как доказанно избыточный: REPLACE_EXISTING/REPLACE semantics на Windows (Win10 1607+ = Unix), production `detach()` unchanged. 18 Linux regressions PASS (identity-assert'ы — path-based `same_physical_file`; семь gates `any(unix, windows)`, `dropped_bootstrap` ungated с portable lock API; два unix-only fixtures остались unix-only), включая real SQLite write lock/drop/shutdown, replacement и SQL failure; non-identity defer test скомпилирован для platform'ов без physical identity, не выполнен. Full Linux fmt/all-target check/test/build: 620 library + 2 CLI + 2 integration + 18 doctests, 0 failed, 1 ignored; Windows GNU cross compile/link PASS без execution; native Windows execution pending — выполнит пользователь на dual-boot. docs/legacy-hardlink-migration.md и /tmp/opencode/core-b02-{native,windows-gnu}{,-2}/report.json. Unknown/multiple/out-of-scope aliases и FS/SQL failure window остаются partial; GUI не запускался/не проверялся. |
| B03 | P1 — Pending content journal не блокирует обычный install | P02 | Исправлено | Тест unfinished_publication_blocks_launch_and_install_until_recovery. Общая проверка для launch/install выполняется при удержании резервации. Коммит `7e72122`. |
| B04 | P1 — Ошибка одного recovery блокирует остальные | P02 | Исправлено | Независимое восстановление экземпляров и фильтр по instance_id в SQL. Тест unreadable_journal_does_not_prevent_other_instances_from_recovering. Коммит `ca2e8a9`. |
| B05 | P1 — Нет прикладного способа разрешить RecoveryConflict | P02 | Реализован контракт | `b804b63` и P11-G04 (`fix(gui): expose content recovery with confirmed file-preserving abandon`): core/CLI и изолированный GUI показывают pending operations, позволяют retry после устранения конфликта или abandon выбранного journal/leases без изменения файлов. GUI recovery-панель доступна при отключённом Mods catalog; abandon требует подтверждения. Core regressions проверяют owner mismatch, сохранение bytes/leases и owned SQL delete после caller drop с shutdown wait; GUI reducer/adapter/page/headless tests проверяют confirmation, stale/duplicate callbacks, busy gate, typed error retention после polling и отсутствие automatic catalog search. Source-only patch 05, Linux fmt/check/test/build прошли; native/manual/platform evidence остаётся P11-V02. |
| B06 | P1 — Resolver не учитывает уже установленные моды | P03 | Частично | `44c7dfe` + этот task commit (`fix(content): resolve dependencies of fixed installed releases`): Required/Unknown связи всех verified active seeds входят в solver/catalog traversal; fixed releases, exact/provider constraints, transitive edges, dedup/cycles/backtracking и request budget сохранены. NULL → typed MissingDependencyMetadata, [] → known empty, corrupt JSON → Json; modified/disabled/missing/ambiguous files не дают metadata. 25 новых graph/catalog/real SQLite-files regressions. Linux fmt/check --all-targets/test/build PASS: 615 library + 2 CLI + 2 integration + 18 doctests, 0 failed, 1 ignored; Windows GNU fmt/check/test --no-run/build compile/link PASS без execution. Historical metadata и unknown/cross-provider ambiguous identity не угадываются; native/manual GUI/live providers не PASS. Уточнение от 20 ноября: real-JVM detection probe PASS и live-provider endpoint observations записаны в platform-verification.md; code-path execution на реальных responses отсутствует, `CURSEFORGE_API_KEY` на машине нет. Contracts/results/limits: installed-resolver-contract.md. |
| B07 | P1/P2 — Ошибка невыбранного кандидата обрывает весь подбор | P04 | Исправлено | Непригодные релизы исключаются из подбора, ошибки сети сохраняются. Лимит 128 охватывает все запросы плана. Общий кеш точных ответов Modrinth хранит до 8 записей, включая 404. Тест повторного поиска без бюджета HTTP прошёл. Коммиты `e8171f4` и `c588ca4`. |
| B08 | P1 — CurseForge exact release не проверяет loader | P04 | Исправлено | Точный стабильный релиз ищется в списке CurseForge с фильтром по Minecraft и загрузчику. Проверяется до четырёх страниц. Локальный тест проверяет параметры запроса и отбор файлов. Живой API не проверялся. Коммит `e8171f4`. |
| B09 | P1 — Проверка Java перед launch закомментирована | P07 | Исправлено | Подготовка запуска проверяет major и известную архитектуру выбранной Java до файловых операций. Тест prepare_rejects_incompatible_java_before_creating_the_game_directory. Коммит `2e0221e`. |
| B10 | P1/P2 — Assets cache доверяет БД, не файлу | P01 | Исправлено | Тест asset_cache_checks_contents_even_when_database_already_has_the_asset. Коммит `7e72122`. |
| B11 | P1/P2 — Assets hash не валидируется перед slicing/path join | P01 | Исправлено | Тест invalid_hashes_fail_before_building_paths. Коммит `7e72122`. |
| B12 | P2 — Watcher/identity policy не подключены к рабочему индексатору | P03 | Исправлено | Для зарегистрированных модов работает полный скан перед запуском и фоновая сверка по событиям. Отсутствие watcher не отключает проверку запуска. Интеграционный тест с SQLite и системным уведомлением прошёл. Индексатор активен для 16 недавних экземпляров. Коммит `52633b0`. |
| B13 | P2 — Найденный existing file не получает provenance | P03 | Исправлено | Ядро регистрирует существующий JAR после сверки с хешем провайдера. Интеграционный тест подтверждает сохранение байтов и идентичности файла без сетевого скачивания. Коммит `ae4af77`. |
| B14 | P2 — Удалённый вручную мод продолжает блокировать reinstall | P03 | Исправлено | Удалённый файл перестаёт считаться установленным. Переустановка по тому же пути заменяет старую запись. Интеграционный тест прошёл. Коммит `0157666`. |
| B15 | P2 — Signature является слабым несогласованным snapshot | P03 | Исправлено | Снимок включает SHA-256 содержимого и проверку метаданных во время чтения. Проверяется до и после планирования и перед публикацией. Тест изменения байтов с прежним размером и mtime прошёл. Коммит `0157666`. |
| B16 | P2 — Atomic publish не означает durability при power loss | P08 | Контракт process-crash | API InstanceContentService и файловые helpers явно не обещают power-loss durability; порядок/ограничения описаны в publication-contract.md. Subprocess regression process_exit_recovers_each_publication_boundary_without_duplicate_links проверяет шесть FS/SQL границ на file SQLite без destructors; process_exit_followed_by_a_user_edit_keeps_the_journal_and_user_bytes сохраняет конфликтующий файл и leases. Полный test: 303 passed, 0 failed, 1 ignored; fmt/check прошли на Linux. Power-cut, падение внутри syscall/commit и Windows/macOS runtime не проверены; более сильная гарантия не заявляется и риск power loss не объявлен исправленным. Коммит `8752028`. |
| B17 | P2 — Recovery записывает запланированный placement вместо фактического | P02 | Исправлено | Созданный заново файл учитывается как copy. Совпадающий файл неизвестного происхождения учитывается как external. Коммит `ca2e8a9`. |
| D01 | P2 — Три streaming downloader | P06 | Исправлено | Assets, артефакты и Managed Java используют общий цикл HTTP, редиректов, чтения и хеширования. Адаптеры задают предел, алгоритм и политику HTTPS. Тесты лимита, перехода на HTTP, SHA-256, прогресса и ошибки записи прошли. Коммит `a94cba8`. |
| D02 | P2 — Пять похожих JSON/bytes transport | P06 | Исправлено | Общий HTTP-код проверяет статус, ограничивает тело и применяется к пяти путям метаданных. Лимиты и обработка 404 задаются адаптерами. Тесты размера, приоритета статуса, неверного URL и JSON прошли. Коммит `58e231f`. |
| D03 | P2 — Три cancellation type и утечка atomic representation | P06 | Исправлено | Один непрозрачный токен для Java, загрузки артефактов, контента и Forge. HTTP и ожидание повторной попытки прерываются сигналом. Тесты нескольких одновременных ожиданий, незавершённого чтения и сохранения вывода Forge прошли. Коммит `3444b6b`. |
| D04 | P1/P2 — Два launch pipeline и три rule evaluator | P07 | Исправлено | Обе схемы установок используют один pipeline запуска, общий evaluator правил и одинаковую обработку аргументов и cwd. После проверки импортов ядра и GUI дублирующий launch builder удалён. Сравнительный тест старой и новой установки прошёл. Коммиты `03ed44b` и `3ea6a67`. |
| D05 | P2 — Hash loops повторяются, контент читается многократно | P06 | Исправлено | Общий проход читает файл частями с отменой. CAS проверяет три хеша при копировании и валидирует staging перед публикацией без повторного чтения файла. Forge по-прежнему считает только SHA-1. Тест проверки staged-байтов и отсутствия публикации при отказе прошёл. Коммит `001025f`. |
| D06 | P2 — Copy Maven tree почти одинаков в Forge/Cleanroom | P06 | Исправлено | Forge и Cleanroom вызывают один перенос дерева Maven с отменой и атомарной заменой файлов. Символические ссылки и специальные файлы отклоняются. Тесты замены, отмены и ссылок прошли. Коммит `4d037f1`. |
| D07 | P2 — Несколько stores без единого контракта идентичности | P08 | Реализован контракт | `c20d4a9`, `081230b`, `b63e623`: все четыре byte domains используют utils::object_store и actual SHA-256 identity; roles/placements/provenance отдельно, aliases/URL/package metadata не proof bytes. Copies/homes независимы, corrupt CAS не перезаписывается. `18f3c37`/`c9b8402`/`d364886`: managed roots, independent process pins и replayable home/archive GC. Linux fmt/check/test/build: 526 passed, 0 failed, 1 ignored. Relocation/reuse/actual digest/corrupt/cache-no-transport и domain GC regressions прошли; физические domains намеренно раздельны. Historical ownership не угадывается; API/consumer/platform audit остаётся P11. |
| D08 | P2 — Нет GC поколений/CAS, sweeper не понимает новые partials | P08 | Частично | Scratch/admission: `31d9d2f`/`7859409`/`9be8fe8`/`0493299`/`2d37a3d`; content GC: `aef7a11`; runtime generation/blob GC: `150e1f2`/`9659851`; asset CAS GC: `534b79d`; managed staging: `b5bc1e7`, published home/archive GC: `d364886`. Startup collectors требуют complete owner roots, process/age gate и replay; managed home quarantine предшествует новому archive snapshot. Owned workers удерживают admission/SQL locks после caller drop. Linux fmt/check/test/build: 526 passed, 0 failed, 1 ignored; 16 новых GC tests, десять subprocess deletion boundaries и startup integration. Historical/unknown data и SHA-1 asset/virtual placements сохраняются; более агрессивный placement GC требует ownership migration. Реальные JVM/descendants и Windows/macOS не проверены; power-loss не обещается. Этот commit (`fix(gc): reject ambiguous asset index retention metadata`): строгий typed schema private asset index roots — duplicate keys с потерей первого root, unknown field types и явный `null` отвергаются до plan/replay; reader/layout/lock gates сохранены. 5 новых regressions: duplicate variants, unknown types, invalid sizes, valid controls, subprocess replay boundaries. Red 1 PASS/4 FAIL; focused 5 passed, retention 17 passed; Linux fmt/check/test/build: 620 library + 2 CLI + 2 integration + 18 doctests, 0 failed, 1 ignored; Windows GNU compile/link PASS без execution. Подробности — retention-contract.md и asset-index-retention-contract.md. |
| D09 | P2 — Одинаковые settings/rename меняют разные события | P05 | Исправлено | Оба сервисных пути публикуют одинаковые доменные события. Старые уведомления Scan и Option оставлены для совместимости. Тест событий патча прошёл. Коммит `7e0e7d1`. |
| D10 | P2 — Platform normalization дублируется и расходится | P06 | Исправлено | Единый HostPlatform задаёт архитектуру и версию ОС. Установка и запуск получают один RuleContext. Названия Prism и Java остаются в своих адаптерах. Тест общего контекста и алиасов i386/i586 прошёл на Linux. Коммит `f938656`. |
| Q01 | P2 — Overview patch частично сохраняется при ошибке rename | P05 | Исправлено | Имя и поля обзора меняются в одной транзакции. Тест конфликта имени проверяет откат тегов. Коммит `d2f869c`. |
| Q02 | P1/P2 — Нет валидации памяти; JVM quoting ломается | P05 | Исправлено | При записи и запуске проверяется эффективный диапазон памяти. Аргументы разбираются по правилам shell quoting без запуска shell. Тест наследования и аргумента с пробелом прошёл. Коммит `2be46aa`. |
| Q03 | P2 — Registry mutex не обеспечивает согласованность cache | P05 | Исправлено | Кеши экземпляров и Java синхронизированы. Java перечитывает обновлённые записи после backfill и при list. Тест backfill прошёл. Коммит `d16c640`. |
| Q04 | P2 — Managed Java зависит обратно от owning JavaService | P09 | Реализован контракт | `3d49bc3`: validate_with принимает owned Arc<dyn RuntimeRegistrar>; managed implementation не импортирует JavaService/registry/bus. JavaService adapter владеет registration/query/events, notification только после durable Ready; GlobalState orchestration вызывает validate_managed. Standalone fake registrar, durable registration failure/retry и compatibility call-shape tests прошли, прежние caller-drop/Ready/pins regressions сохранены. Linux fmt/check/test/build: 529 passed, 0 failed, 1 ignored. Deprecated старый validate shim находится в owning service module до P11 consumer audit; GUI использует неизменённый GlobalState::validate_managed_java, полный GUI compile/manual ещё не проверен. |
| Q05 | P2 — Один плохой managed record ломает initialize всех | P09 | Исправлено | `8f9a953`: bounded regular 1 MiB record reads и strict known schema/identity/home validation; decode/cleanup/write errors диагностируются по path/operation, исправные records восстанавливаются независимо. installations_report возвращает snapshots + diagnostics; specific excluded UUID возвращает recovery_record. Bad records/unknown scratch не перемещаются и продолжают блокировать GC; failed durable write не публикует незакоммиченный transition. Четыре новых regression tests покрывают corrupt/oversized/future/unsafe/identity/unknown file, cleanup isolation, linked external data и unchanged GC gate; прежние unsafe-path tests обновлены под record-local contract. Linux fmt/check/test/build: 533 passed, 0 failed, 1 ignored. Первый focused run выявил устаревшее fail-fast ожидание в escaping-home fixture; ожидание заменено проверкой diagnostics/сохранения bytes, full повтор прошёл. History limits и supervision остаются отдельными P09; GUI отображение report diagnostics — consumer integration P11. |
| Q06 | P2 — Forge processors выбирают просто самый новый Java major | P07 | Исправлено | Минимум Java определяется по базовым классам клиентских процессоров и их classpath. Выбирается ближайший подходящий major. Тест зависимостей, multi-release и недоступной Java прошёл. Тестового запуска внешнего Forge installer не было. Коммит `d0a7933`. |
| Q07 | P2 — Typed causes превращаются в строки и UI-текст | P10 | Реализован контракт | Этот commit (`refactor(errors): preserve typed causes and durable diagnostics`): SQL unique/FK классифицируются по metadata с sqlx source; Options/Instance/Content сохраняют typed causes, Busy/StalePlan/Incompatible/Cancelled/RecoveryPending и snapshot cause; cancellation outcome не зависит от token/message/history eviction. Bootstrap выделен в ContentInitError. JSON и managed download/catalog/validation/registration/storage adapters сохраняют runtime sources; ManagedJavaErrorKind с Unknown round-trip, durable diagnostic fields не переинтерпретируются, source не сериализуется. Retryability по typed status/transport/IO, не domain code/UI text; nested diagnostics сохраняются. 7 новых regressions: SQL misleading trigger/source, Options IO source, content cancellation/busy, transport/bootstrap, terminal outcome/history cause, managed retryability и durable round-trip; прежние cancellation/mutation/streaming tests переведены на typed assertions. Linux fmt/check/test/build: 565 passed, 0 failed, 1 ignored; /tmp/opencode/core-q07-{check,test,build}.log. Первый full run выявил Arc source wrapper и потерю nested IO diagnostic, исправлено и повтор прошёл. Generic Invalid остаётся для validation diagnostics, исторические unrelated string adapters не объявлены полностью устранёнными; UI локализация/consumer migration — P11, disk source намеренно отсутствует. |
| Q08 | P2 — Retry/отмена неодинаковы и имеют лишние ожидания | P06 | Исправлено | Потоковые загрузки повторяют только временные сбои. Retry-After учитывается до 120 секунд. После последней попытки ожидания нет. Отмена передана в assets и проверку файлов. Тесты 404, отказа доступа, исчерпания диска, Retry-After и сигнала отмены прошли. Коммит `b8bdd5a`. |
| Q09 | P2 — Cache-hit copy не атомарна | P01 | Исправлено | Cache-hit публикует копию через временный соседний файл. Тест cancelled_cache_hit_preserves_existing_destination. Коммит `7e72122`. |
| Q10 | P2/P3 — ScanIntegrity сообщает фиктивное значение | P05 | Исправлено | Проекция проверяет каталог экземпляра перед заполнением пути. Отсутствующий или непроверенный путь остаётся пустым. Тест прошёл. Коммит `7e0e7d1`. |
| Q11 | P2/P3 — Новый mods scanner дублирует inventory и паникует | P07 | Исправлено | Запрос модов использует общий файловый индекс и возвращает список или типизированную ошибку. Тест отсутствующего каталога, фильтра архивов и ошибочного пути прошёл. Коммит `45f0497`. |
| Q12 | P2 — Background tasks не имеют общего supervision/shutdown | P09 | Реализован контракт | Этот commit (`feat(jobs): supervise owned workers and cooperative shutdown`): shared Tasks tickets переживают caller drop; shutdown atomically seals admission, signals cancellation и ждёт workers/SQL/blocking cleanup, никогда не abort publishing future. Instance/content install, managed install/validation, recovery, pruning/index watchers и startup discovery/sweeper подключены; sweeper после fallible bootstrap. Game preparation ticket передаётся watcher без readmission; running games не убиваются автоматически, shutdown ждёт exit. Owned operation abandonment = Failed; managed panic сохраняет durable Failed, content panic запускает recovery/terminal fallback. CLI ждёт shutdown. 5 regressions: caller-drop commit wait/admission, panic + concurrent shutdown, owned future panic, durable registrar panic, game preparation/exit. Linux fmt/check/test/build: 547 passed, 0 failed, 1 ignored; /tmp/opencode/core-q12-{check,test,build}.log. GUI shutdown wiring и external low-level foreground consumers — P11; crash/power-loss/platform ограничения сохраняются. |
| S01 | P2 — Journal не версионирован | P02 | Исправлено | Новые записи содержат версию 1. Ранее сохранённые массивы читаются. Неизвестная версия возвращает отдельную ошибку. Коммит `ca2e8a9`. |
| S02 | P2 — Stringly typed состояния | P02 | Исправлено | Состояния и переходы журнала ограничены схемой и Rust enum. Провайдер, размещение и статусы сверки передаются как типизированные значения. Старые журналы читаются. Коммит `2a0b147`. |
| S03 | P2 — Preferred provider FK не гарантирует принадлежность object | P08 | Исправлено | Миграция 0011 проверяет принадлежность при INSERT и UPDATE с обеих сторон. Старые неверные preferences сбрасываются без изменения файлов, object_id и журналов. Тест provider_ownership_upgrade_preserves_files_and_enforces_all_mutations проверяет upgrade, все пути нарушения, SET NULL, CASCADE и RESTRICT на SQLx pool. Regression и cargo check прошли. Коммит `e5715cf`. |
| S04 | P3 — plan_json содержит фиктивный `{}` | P02 | Исправлено | Миграция 0009 удаляет дублирующий plan_json. Версионированный recovery_json остаётся источником плана. Интеграционные тесты записи и восстановления прошли. Коммит `b804b63`. |
| S05 | P2 — Leases покрывают только publishing | P08 | Частично | `0e97c9a`: preparing до lookup/download и atomic identity/lease; `2d37a3d`/`aef7a11`: content admission/roots/SQL locks; `dd96cdd`/`47dbe51`/`150e1f2`/`9659851`: game/runtime roots и replay; `081230b`/`534b79d`: asset workers/owned collector; `c9b8402`/`d364886`: managed broad pin до production reads и independent game/probe/Forge child pins, protected home/archive GC. Drop caller не освобождает owned worker SQL/admission; kill-on-drop не подтверждает exit. Minecraft asset copies не собираются, game private CAS pin не нужен текущему collector. Linux fmt/check/test/build: 526 passed, 0 failed, 1 ignored; retained read/commit/drop/process-exit regressions прошли. Real-JVM detection probe `probes_java_on_path` PASS от 20 ноября на этой машине (real JDK `27.0.1.0.3`, отдельный `--include-ignored` run — platform-verification.md). Реальные JVM descendants/live game/installer JVM и external low-level consumer/API audit остаются открытыми. |
| S06 | P2/P3 — Абсолютные paths и дублируемая истина | P08 | Частично | `c20d4a9`: CAS paths из root/SHA-256, 0013 запрещает store_path, сохраняет FK/leases; `a69c75a`: root-aware upgrade/writers обоих legacy library snapshots и linked_libs_at; `2c38a4b`: managed Java SQL pair upgrade и root-aware DbJavaStore/JavaService. Меняются только доказанно внутренние placements; unknown/external/old-root/unsafe/conflicting paths сохраняются без guessing/merging IDs. Runtime consumers получают absolute paths текущего root; unrooted reader relative managed rows отвергает. Полный Linux fmt/check/test/build: 474 passed, 0 failed, 1 ignored; 13 новых Java path tests, включая relocation, IDs/metadata/FK/identity, SQL crash boundaries, aliases/links, bulk dedup/early rejection, non-Unicode, caller drop. Historical catalogue DB paths автоматически не переносятся; внешние Java paths не становятся managed, поэтому полный S06 остаётся частичным. |
| S07 | P2 — Hash не определяет semantic library identity | P08 | Исправлено | Миграция 0012 сохраняет старые пути, роли и порядок в instance_library_placements. Новые snapshots принадлежат экземпляру и не меняют чужие записи; download/cache key учитывает путь. Тесты identical_bytes_keep_distinct_instance_paths_roles_and_positions, missing_destination_is_not_a_cache_hit_for_identical_bytes_elsewhere и library_placement_upgrade_preserves_legacy_order_paths_and_roles прошли. Полный test: 288 passed, 0 failed, 1 ignored; cargo check прошёл. Старые tables сохранены как upgrade snapshot; ранее потерянные роли восстановить из БД нельзя. Коммит `b623af7`. |
| S08 | P2/P3 — NameTaken обрабатывается неодинаково | P05 | Исправлено | Создание, изменение имени и патч обзора возвращают типизированный конфликт при нарушении уникальности. Проверено на SQLite. Коммит `d2f869c`. |
| L01 | P2 — ZIP extraction блокирует executor; ошибки архивов только логируются, возвращается Ok. Общий extractor в blocking worker, ошибки наружу. Старый fallback реально вызывает этот путь. | P07 | Исправлено | Обе точки вызова используют одну распаковку в blocking worker. Ошибка архива прерывает подготовку запуска. Тест повреждённого ZIP прошёл. Коммит `afd7d64`. |
| L02 | P2 — Каждый запуск создаёт UUID natives directory без cleanup. Владение каталогом связать с процессом, удалять после exit и stale leftovers при старте. | P07 | Исправлено с ограничениями | Каталог принадлежит подготовке и затем процессу; удаляется после подтверждённого выхода. Startup sweep удаляет только каталоги с подтверждённо отсутствующим владельцем и, после spawn intent, отсутствующим child PID. Тест stale_sweep_keeps_live_launches_and_unverified_ownership сохраняет живые и неизвестные каталоги. При неполной записи PID и его повторном использовании очистка консервативно откладывается; старые каталоги без markers не удаляются. Коммиты `0ecd437`, `db4de73`. Windows/macOS runtime не проверен. |
| L03 | P2 — Лексический starts_with принимает libraries/../outside. Проверять относительный остаток/предков. Это validation outputs, не sandbox исполняемых Java processors: они и так имеют права launcher. | P01 | Исправлено | Forge проверяет относительный остаток через files::child. Тесты файлового helper. Коммит `7e72122`. |
| L04 | P2 — Cache key — basename URL: разные origin/path с profile.json сталкиваются. Запись неатомарна. Использовать URL identity и общий repository cache. | P06 | Исправлено | Манифесты и загрузчики используют общий SHA-256 ключ полного URL и атомарную запись. Тест двух origin, разных путей и параметров прошёл. Старый кеш по basename требует однократного сетевого обновления. Коммит `998c869`. |
| L05 | P2 — Read-modify-write JSON registry без serialization теряет параллельные регистрации. Atomic persist не защищает от lost update. Нужен mutex/transaction. | P10 | Исправлено | Этот commit (`fix(cleanroom): serialize registry read-modify-write under file lock`): canonical file lock охватывает read/modify/atomic write в owned blocking worker, отдельные Repository objects/processes используют одну область. Explicit unlock не продлевается inherited descriptor. 2 regressions: 32 конкурентных registrations сохраняют все entries, corrupt registry не заменяется. Linux fmt/check/test/build: 556 passed, 0 failed, 1 ignored; /tmp/opencode/core-l05-{check,test,build}.log. Не sandbox против внешней concurrent подмены FS; power-loss не обещается. |
| L06 | P2 — Очищается память, но не disk/in-flight refresh; следующий read может вернуть прежнюю запись. Уточнить контракт/название, для force invalidation — generation token. | P10 | Исправлено | Этот commit (`fix(version): invalidate disk caches and in-flight generations`): async Result force invalidation сериализует memory/disk/publication/result delivery epoch gate; старый flight получает Invalidated и не удаляет новый flight. Owned invalidation переживает caller drop; disk failure возвращается наружу, текущий process не перечитывает старый disk после invalidation. 2 regressions: reopening без старого disk и old/new controlled flights с проверкой memory/disk. Linux fmt/check/test/build: 558 passed, 0 failed, 1 ignored; /tmp/opencode/core-l06-{check,test,build}.log. Найденных callers sync API нет; независимо открытые каталоги/внешние writers не координируются этим process-local gate; ранее доставленные snapshots не отзываются. |
| L07 | P3 — Eager unwrap_or ищет default home даже при root_override и может ошибиться. Явный match с lazy async fallback. | P10 | Исправлено | Этот commit (`fix(paths): resolve default home only without root override`): explicit match, async fallback вызывается только при отсутствии override. Injected default-home regression доказывает отсутствие вызова при override и сохранение HomeNotAvailable без override, без global env mutation. Linux fmt/check/test/build: 552 passed, 0 failed, 1 ignored; /tmp/opencode/core-l07-{check,test,build}.log. |
| L08 | P3 — Нулевые capacity/buffer_size не запрещены: panic channel либо ложный EOF. NonZeroUsize/Result и разумные пределы. | P01 | Исправлено | Допустимо до 4096 буферов и 64 МиБ, умножение проверяется до выделения памяти. Граничный тест прошёл. Коммит `9936d17`. |
| L09 | P3 — Usage create требует лишний loader, dispatch его не принимает. Исправить help; parse/help выполнять до GlobalState, иначе даже ошибочная команда запускает DB/recovery. | P10 | Исправлено | Этот commit (`fix(cli): parse commands and help before bootstrap`): pure typed Command parser перед dotenv/config/GlobalState; help/no args exit 0, ошибочная форма/ID/loader/major/URL/UUID exit 2 без services; usage create без лишнего loader, java-add не игнорирует extra args. Dispatch exhaustive, не вызывает process exit и всегда проходит shutdown при runtime error. 2 parser regressions и subprocess fixture девяти help/error invocations с dotenv DB path: не создают DB/root/maintenance files и не печатают opening database. Linux fmt/check/test/build: 565 library + 2 binary + 1 integration passed, 0 failed, 1 ignored; /tmp/opencode/core-l09-{check,test,build}.log. Domain/network/file-content validation остаётся в services, syntax parsing не обещает успешное выполнение команды; GUI/platform integration — P11. |
| L10 | P3 — Эвристический parser и строковые paths рядом с проверяемым MavenCoordinate. Проверить потребителей, deprecated/migrate/delete; форматы результата различаются, механическая замена неверна. | P07 | Исправлено | Удалён неиспользуемый эвристический parser. Дескрипторы проходят проверку относительных путей. Для старого публичного строкового helper отмечена устаревшая совместимость. Тест пути и выхода из корня прошёл. Коммит `a5af6ad`. |
| L11 | P3 — Read не обновляет LinkedHashMap order: ограниченный cache фактически FIFO, не LRU. Документировать или изменить при измеренной необходимости. | P05 | Исправлено | Чтение обновляет порядок кеша Java. Граничный тест LRU прошёл. Коммит `d16c640`. |
| L12 | P3 — n-1 при n=0 может panic/underflow. Zero-based API либо checked_sub/NonZeroUsize. | P06 | Исправлено | Порядковый номер 0 возвращает None. Нумерация с 1 и байтовые позиции UTF-8 сохранены. Граничный тест прошёл. Коммит `aedc5f9`. |
| L13 | P3 — Active jobs и история имеют общий лимит; error предлагает restart. Bounded completed ring отдельно от active capacity, периодический pruning plans. | P09 | Исправлено | Этот commit (`fix(content): separate active admission from completed history`): active map (128) и общий completed ring (128/1 час) независимы; completion atomically переносит job, eviction не запрещает start. Latest сохраняет creation ordering; terminal cancel идемпотентен. Plans/history pruning каждые 60 секунд через weak ownership, также на обращениях; stale plans не удерживаются после service drop. 2 regressions: 1000 completions + полный active capacity/re-admission, out-of-order completions. Linux fmt/check/test/build: 542 passed, 0 failed, 1 ignored; /tmp/opencode/core-l13-{check,test,build}.log. Periodic worker будет включён в общий shutdown в Q12. |
| L14 | P3 — TTL истории от начала задачи, не окончания: долгая установка может сразу исчезнуть при новом start. finished_at отдельно. | P09 | Исправлено | Этот commit (`fix(content): expire job history from completion`): completed monotonic time отдельно от creation ordering; публичный finished_at для Completed/Failed/Cancelled. Start/latest pruning считают полный час после окончания. Regression длительной (>2 часов) установки проверяет все terminal phases, active retention и точную TTL границу. Linux fmt/check/test/build: 540 passed, 0 failed, 1 ignored; /tmp/opencode/core-l14-{check,test,build}.log. Отдельный admission/history limit — следующий L13. |
| L15 | P2/P3 — Ошибка одного major скрывает успешно полученные пакеты всех остальных. Определить контракт partial results+warnings либо явную строгую атомарность. | P04 | Исправлено | Каталог сохраняет успешно полученные пакеты и возвращает предупреждения по major. Полный отказ остаётся ошибкой. Тест прошёл. Коммит `bba652e`. |
| L16 | P3 — IDs непустые/уникальные, но hash и URL segment не проверяются. Общий URL builder и digest type. | P06 | Исправлено | Индекс Prism проверяет типизированный SHA-256 и идентификатор версии. URL строится общим builder с кодированием сегмента. Тест произвольных символов и некорректного digest прошёл. Коммит `61a12f8`. |
| L17 | P2/P3 — Finish публикуется до удаления active snapshot; terminal result не сохраняется. Для переподписки/overflow нужны reconciliation и bounded terminal history. | P09 | Исправлено | Этот commit (`fix(jobs): reconcile terminal operations before finish events`): один mutex atomically удаляет active и сохраняет snapshot/outcome/finished_at до Finish. reconcile даёт active + bounded completed ring (128/1 час), capacity/TTL не ограничивают begin. Panic Drop записывает Failed, обычный Drop — Cancelled. 4 operation regressions и 2 общих history tests: Finish ordering, overflow/resubscription, panic/drop, zero retention, eviction и completion TTL. Linux fmt/check/test/build: 539 passed, 0 failed, 1 ignored; /tmp/opencode/core-l17-{check,test,build}.log. History in-memory, не durable journal/retention pin; consumer integration остаётся P11. |

Дополнительные обязательные работы P11: consumer imports, удаление неподключённого кода и итоговая Linux/Windows/macOS проверка. Сборочная среда P00 отслеживается отдельно в плане.

### Интеграционные задачи P11

Эти задачи раскрывают consumer-часть основных пунктов, не добавляют новых замечаний к 73 пунктам аудита. Каждая задача коммитится вместе со своим patch, tests и evidence.

| ID | Задача | Статус | Evidence |
|---|---|---|---|
| P11-G01 | GUI credentials и cooperative close (A09/Q12) | Реализован контракт | Этот commit (`fix(gui): inject credentials and await cooperative close`): source-only 02-host-lifecycle.patch. Host читает CURSEFORGE_API_KEY и передаёт Config; empty key исключён без logging credentials. Main native close request не закрывает окно до core.shutdown; повтор не запускает второй future, routing/admission UI закрыты, publishing future не abort/timeout. Waiting view объясняет cleanup/живые игры, Stop games — только явное действие пользователя. 3 regressions: injected config без env mutation, repeated close state, isolated core shutdown/admission. Linux GUI fmt/check/test/build: 223 passed, 0 failed, 7 ignored; /tmp/opencode/core-p11-lifecycle-{check,test,build}.log. Core owned worker/process wait покрыт Q12; native close/живой game/manual и platform runtime не проверены, abnormal renderer/process termination не обещает cooperative close. Исходный GUI не изменён. |
| P11-G02 | Operation reconciliation/correlation (A08/L17) | Реализован контракт | Этот commit (`fix(gui): reconcile operations with typed domain correlation`): OperationSubject задаётся до Start у instance/content/managed install/validation, остаётся в bounded terminal history; legacy без subject не распознаётся по name. GUI 03-operation-reconciliation.patch подписывается до initial signal, recv() сообщает overflow; App читает свежий operations() после queued updates, поэтому старый progress не выигрывает у snapshot. Ops принимает только InstanceInstall своего instance, исключает baseline operations, восстанавливает active/completed без caller; RunGeneration защищает новые runs от старых callbacks. Stage caches/output сохраняются, lost logs не реконструируются, неизвестный duration явно Done (timing unavailable). Pruned terminal — result unavailable, не success и не вечный busy. 3 core regressions (subject before Start/history/serde, legacy, interrupted stage); 6 GUI regressions (domains/baseline, initial/terminal/cache, stale callback, pruning, stale progress/output, subscribe/overflow), existing output fixtures адаптированы. Linux core fmt/check/test/build: 569 library + 2 CLI + 2 integration + 18 doctests passed, 1 ignored; GUI 229 passed, 7 ignored. Логи /tmp/opencode/core-p11-operations-{check,test,build}.log и core-p11-operations-gui-{check,test,build}.log. Fresh replay fmt/check проверен; manual native UI/platform не проверены; GUI показывает один instance-install slot, не полный dashboard всех jobs. |
| P11-G03 | Managed reports и typed UI errors (Q05/Q07/L15) | Реализован контракт | Этот commit (`fix(gui): retain managed reports and typed runtime errors`): 04-managed-reports.patch использует catalog_report/installations_report; partial catalog warnings и recovery-only diagnostics отображаются с copyable code/stage/path/installation/details, здоровые packages остаются доступны, неуспешный refresh не стирает предыдущие diagnostics. Poll equality включает diagnostics даже при неизменных installations. RecoveryAction выбирается по ManagedJavaErrorKind; unknown code — Details/Inspect, не validation/reinstall по тексту; reinstall требует typed retryable. Runtime selection/settings/load messages удерживают UiError с enum kind и Arc typed source, строковый GUI fixture не реконструирует typed cause; load error details копируются. Shared adapter доступен следующим GUI flows; старые string adapters вне Java runtime/settings этой задачей не объявлены мигрированными. 1 core regression equality; 3 GUI regressions typed cause/text, reports preservation/render, enum actions/unknown diagnostics; существующие geometry tests прошли. Linux core fmt/check/test/build: 570 library + 2 CLI + 2 integration + 18 doctests passed, 1 ignored; GUI 232 passed, 7 ignored. Логи /tmp/opencode/core-p11-reports-{check,test,build}.log и core-p11-reports-gui-{check,test,build}.log. Fresh replay fmt/check проверен; live API/native/manual/platform не проверены. Уточнение от 20 ноября: real-JVM detection probe PASS и live-provider endpoint observations (Modrinth 200 real JSON, CurseForge 403 без `x-api-key`) записаны в platform-verification.md; execution кодового пути на реальных responses по-прежнему отсутствует. |
| P11-G04 | GUI content recovery actions (B05) | Реализован контракт | Этот commit (`fix(gui): expose content recovery with confirmed file-preserving abandon`): 05-content-recovery.patch добавляет instance-bound recovery reducer/public service adapter и доступную Mods recovery-панель; каталог остаётся disabled, Load/Poll читают local pending recovery без search. Retry/Abandon используют service API; abandon требует confirmation и сохраняет файлы, SQL удаляет только выбранный publishing journal/leases. Core abandon SQL commit передан owned Tasks worker с activity guard до durable completion после caller drop; shutdown ждёт и закрывает admission. Generation/single-flight/busy gates игнорируют stale/duplicate callbacks, successful polling сохраняет failed action UiError/typed source до следующего action. 1 core caller-drop/SQL lock/shutdown regression, 6 GUI regressions (confirmation/stale/busy, conflict, poll diagnostic/source, public adapter/rejected abandon/files/shutdown, actual Mods page Load/Poll/render/confirmation, headless confirmation/busy labels). Page test использует controlled callbacks; реальные conflict/journal preservation проверяются core tests, не raw SQL в GUI. Linux core fmt/check/test/build: 571 library + 2 CLI + 2 integration + 18 doctests passed, 1 ignored; GUI 238 passed, 7 ignored. Логи /tmp/opencode/core-p11-recovery-{check,test,build}.log и core-p11-recovery-gui-{check,test,build}.log. Fresh replay fmt/check проверен. Manual native interaction/live providers/platform не проверены. Уточнение от 20 ноября: P11-V01 replay подтверждён повтором против текущего core (gui-migration/linux-verification.md); real-JVM detection probe PASS и live-provider endpoint observations — platform-verification.md. |
| P11-V01 | Итоговая документация и Linux verification | Реализован контракт | Этот commit (`docs: record final Linux consumer verification and remaining limits`): docs/README.md актуализирован, consumer/publication/retention contracts описывают текущие API/roots/recovery/shutdown, historical evidence явно отделён. docs/gui-migration/linux-verification.md фиксирует inputs/patch SHA-256/logs/ignores/ограничения. Core code 9594de6: fmt/check/test/build — 571 library + 2 CLI + 2 integration + 18 doctests passed, 0 failed, 1 ignored. Полный fresh GUI replay 01–05 без --checks: apply-check/resolve/fmt/check/test/build PASS, 238 passed, 0 failed, 7 ignored; /tmp/opencode/core-p11-final-replay.log и core-gui-verify.gryce229/verification-*.log. Сравнение SHA-256 inventory 173 source GUI files и Git status до/после replay, preserved core lock hash и source-only numstat audit прошли; dependency/lock меняются только в snapshot. Исходный GUI/local Cargo.lock не переключены/не committed. P11-V02 и B02/B06/D08/S05/S06 остаются open/partial; manual/native/platform/power-loss не PASS; live JVM detection probe — PASS от 20 ноября (real JDK `27.0.1.0.3`, platform-verification.md). Refresh от 20 ноября (`841a64b`): тот же полный fresh replay без `--checks` против текущего core `4f4f3b2`, inputs не менялись (patch hashes/GUI HEAD/config/Luminate), apply-check/apply/resolve/fmt/check/test/build PASS, GUI numbers не изменились (238/0/7); baseline inventory 175 (2 новых untracked файла пользователя), snapshot lock копии `7e478a27…`. Прежние raw evidence dirs checkpoint'а очищены до refresh. |
| P11-V02 | Windows/macOS CI и manual isolated launch/install/content | Частично | Этот commit (`build(ci): verify native core contracts across platforms`): native Linux/Windows/macOS workflow с fmt/check --all-targets/test/build и always artifact; hosted CI ещё не запускался. docs/verify-platform.py различает native-core и cross-compile-only, target tests только --no-run; failure/timeout/not-run и lock mutation не становятся PASS, credentials/user DB исключены. 8 Python regressions PASS. 4 прежде Unix-only running/shutdown/native scratch tests используют controlled Rust child fixture и компилируются на Windows, production code не менялся. Linux full: 572 library + 2 CLI + 2 integration + 18 doctests passed, 0 failed, 1 ignored. Windows GNU locked/offline all-target check/test --no-run/build PASS без execution; MSVC dependency build FAIL (нет подходящего C toolchain), macOS runner/target отсутствует. docs/platform-verification.md и /tmp/opencode/core-p11-v02-{native,windows-gnu,windows-msvc}/report.json. От 20 ноября (этот commit): Modrinth-ветка live providers — execution кодового пути против live responses PASS из внешнего scratch-потребителя через public API (search/dispatch, normalize по top hit, exact_release); CurseForge — keyless `MissingCurseForgeKey` до сети и `Err Http(403)` с invalid key; success path открыт до `CURSEFORGE_API_KEY`; новых core-тестов не добавлено, standard Linux totals сохранены. GUI не запускался/не проверялся по уточнению пользователя; manual/native GUI и actual Windows/macOS остаются открытыми. Source GUI files/status, patches 01–05 и local core lock сохранены; push/dispatch нет. |

Итог на 19 ноября 2026: A07/P11-G01–G04 и P11-V01 имеют Linux API/consumer/replay
evidence. Это не blanket закрытие всего P08/P11 или всех 73 пунктов: B02, B06,
D08, S05, S06 остаются частичными, P11-V02 частичен. Строки основного реестра и
хронология ниже сохраняют evidence **на соответствующий commit**; фразы «GUI/P11
далее» в старых evidence не отменяют выполненные интеграционные задачи выше.

Update от 20 ноября 2026: P11-V01 replay подтверждён повтором против текущего core
(`841a64b`), real-JVM detection probe `probes_java_on_path` PASS на этой машине
(`b46e43d`), live providers — HTTP-level observations точных code-path URLs
(Modrinth 200 real JSON, CurseForge 403 без `x-api-key`; execution кодового пути
не выполнялся). B02 native Windows evidence по-прежнему ждёт dual-boot запуск
пользователя; push не выполнялся.

### D08. Режимы очистки

Автоматическая очистка остаётся режимом по умолчанию. В будущем в настройках
лаунчера пользователь сможет выбрать автоматический режим или ручной запуск
очистки общих хранилищ и устаревших поколений. В ручном режиме такая очистка
выполняется по команде пользователя. В обоих режимах ядро проверяет владение
файлами и сохраняет используемые ресурсы.

Выбор режима реализован в задаче D08-MODE (`feat(storage): persist cleanup policy and expose manual collection`). `GlobalState::cleanup_mode`, `set_cleanup_mode` и `cleanup_storage` доступны через service API; CLI: `cleanup-mode [automatic|manual]`, `cleanup`. Политика хранится в `launcher_state`, отсутствие значения означает automatic, неизвестное значение не включает сборщик. Все четыре домена startup GC читают политику; recovery, ownership attach и очистка временных файлов продолжаются в manual. Явный запуск сохраняет прежний порог 7 дней, корни всех владельцев, leases и process pins. Отчёт разделён по доменам, сохраняет typed причины отказа и считает записи, а не освобождённые байты. Owned workers переживают drop вызывающего кода и входят в shutdown.

Linux: 2 новых регрессионных теста (persist/restart/manual collection/shutdown; unknown policy), полный suite: 729 lib + 2 CLI + 1 bootstrap + 5 public API + 22 doctests passed, 5 ignored, 0 failed. Логи `/tmp/launcher-core-autonomous-full-test.log` и `/tmp/launcher-core-maintenance-test.log`. Нативные Windows/macOS и GUI-настройка — отдельные проверки. Ограничения historical ownership из D08 сохраняются.

### Продолжение P08 после runtime pins

`47dbe51` уточняет частичные D08/S05: library catalogue/current roots gate теперь
реализован (generation/blob deletion protocol ещё открыт). Attach предшествует
workspace outputs/launch reads, unknown/historical/ephemeral owners fail-closed,
known writer допускается под shared lock без ожидания чужой установки. Все
catalogued persistent SQLite identities удерживают BEGIN IMMEDIATE и maintenance;
snapshot учитывает текущие профили и оба legacy placement snapshots, missing
artifacts и SHA-1 независимо от ролей. Unknown schema/fields/paths/hashes,
missing/replaced owners и broad game pins блокируют gate, aliases — не roots.
Owned attach переживает drop caller. Полный Linux fmt/check/test/build:
**383 passed, 0 failed, 1 ignored**, 13 новых tests и прежние content GC regressions.
На этой исторической точке (`47dbe51`) startup был diagnostic-only; последующие
commits ниже включают проверенные collectors. Подробности и логи —
[retention contract](retention-contract.md#runtime-catalogue-и-current-roots-gate).

`150e1f2` продолжает D08/S05: versioned generation record до outputs, отказ
uncatalogued writer и no-clobber UUID directory; startup GC только catalogued,
dead-owned, unrooted поколений старше 7 дней и без live/unknown process pins.
Intent/quarantine/outputs/metadata/completion replay сохраняет неизвестные данные,
links и replacement identity; новые current roots до replay возвращают оставшиеся
quarantined bytes без overwrite. Весь collector удерживает SQL/maintenance после
drop caller. Полный Linux fmt/check/test/build: **399 passed, 0 failed, 1 ignored**,
16 новых tests, включая subprocess exits шести deletion границ и проверку возраста
новых outputs. Runtime blob GC, portability, assets и managed Java остаются
открытыми; P08 ещё не объявлен завершённым.

`8a38e9d` выделяет общий FS deletion protocol в нейтральный Collection, без SQL
и domain roots; полный Linux fmt/check/test/build: 399 passed, 0 failed, 1 ignored.
`9659851` подключает startup runtime blob GC после generation maintenance (7 дней).
Roots — SHA-1 current profiles/обоих legacy snapshots и проверенные maven/work bytes
всех surviving generations. Library → blobs admission и все DB write-locks живут
в owned collector до cleanup; live/unknown/future preparations, unknown layouts,
pending/corrupt quarantine откладывают всю blob-область, даже ещё не materialized
inputs. Aliases/URL indexes не semantic roots, flat SHA-1 legacy blobs сохраняются.
Полный Linux fmt/check/test/build: **417 passed, 0 failed, 1 ignored**; 18 новых
blob tests: четыре process-exit границы, новые roots/reimport age при replay,
drop caller на snapshot и в blocking intent, independent blob reader, несколько DB,
missing files, surviving generations, future timestamps, canonical root aliases,
unknown metadata/layout/quarantine, links и startup generation→blob integration.
P08 остаётся частичным: portability legacy paths, assets и managed Java открыты.

`a69c75a` продолжает S06: owned migration под library maintenance/BEGIN IMMEDIATE
меняет только paths обоих legacy snapshots, без изменения bytes, roles, positions,
associations, InstalledProfile JSON и retention identity. Не угадывает прежний root
после relocation. Старый linked_libs deprecated: это raw snapshot, paths могут быть
relative; production legacy launch использует root-aware linked_libs_at под ранее
добавленным broad pin. Root-aware writers отвергают outside до transport и сохраняют
relative placements. Семь новых regressions и полный Linux fmt/check/test/build:
**424 passed, 0 failed, 1 ignored**, логи core-library-paths-verified-{check,test,build}.
Assets/managed Java ещё открыты; missing historical DB остаётся fail-closed, его
catalogue path автоматически не переносится. Windows/macOS/manual не проверены.

`081230b` продолжает D07: assets теперь хранят immutable SHA-256 bytes в общем
ObjectStore (`assets/objects/.sonata-cas`), Mojang SHA-1 paths остаются проверяемыми
copy placements. Legacy valid bytes импортируются без сети/удаления/смены SQL IDs;
missing/corrupt placement восстанавливается только из независимо verified CAS.
Corrupt authoritative object, symlinks/escaping ancestors не перезаписываются;
register требует verified bytes до SQL. Owned blocking cache/import worker держит
admission после drop caller. Startup очищает только dead-owned CAS scratch.
Полный Linux fmt/check/test/build: **433 passed, 0 failed, 1 ignored**; девять новых
tests плюс два прежних asset regressions: relocation, copies, SQL/alias/corrupt
bytes, cancellation, links, drop caller, process exit между import и SQL/replay,
production sync без transport. Логи core-assets-cas-verified-{check,test,build}.
Published asset GC намеренно пока не включён: roots/complete catalogue/pins gate
ещё не доказаны; SQL rows и aliases сами по себе не разрешают удаление.

На следующей точке `534b79d` включён только private asset CAS GC (7 дней), не
Mojang placements/virtual projections. Каждый writer attach до bytes; старые
uncatalogued stores и unknown/ephemeral/missing/replaced owner DB блокируют GC.
Conservative roots: все asset SQL hashes всех owners, hashes всех regular indexes
и всех canonical SHA-1 placements, даже corrupt placements (для будущего repair).
Unknown/future index/object/layout metadata, links и pending imports блокируют
область. Owned collector удерживает CAS admission и все SQL write-locks до FS
completion после drop caller. Повторяемый Collection не меняет SQL identity.
Полный Linux fmt/check/test/build: **445 passed, 0 failed, 1 ignored**; 12 новых
tests: multiple DB/identity, unknown ownership, SQL/index/placement roots, layouts,
age/future bytes, four process-exit boundaries, replay new roots/reimport age,
corrupt intents, drop caller snapshot/blocking intent с SQL probe, canonical aliases
и links, startup integration. Первый focused run обнаружил пропущенный test hook
после intent cleanup; hook добавлен, expanded и полный повторные прогоны прошли.
Логи core-assets-gc-verified-{check,test,build}; managed Java остаётся следующим P08.

`b5bc1e7` продолжает managed часть D08/S05: versioned owner (UUID/PID) в record
и staging marker; no-clobber staging creation, cleanup только matching regular
bounded marker. Recovery под exclusive canonical .managed admission; normal
writers под shared admission и exclusive per-operation scope. Dead-owned scratch
terminal records тоже очищается, опубликованные homes не удаляются. Active
live/unknown/legacy/future owner и unknown/mismatched marker сохраняются без
перезаписи record. Foreign cancel запрещён; validation перечитывает durable record
под operation lock, поэтому stale snapshot не присваивает чужую active операцию.
Paths records/staging/home/executable проверяются до чтения/записи/probe;
существующий publication destination не заменяется (внешняя concurrent FS подмена
не поддерживается). Drop start/validation/recovery caller не освобождает worker
admission во время blocking staging/cleanup/record commit.
Полный Linux fmt/check/test/build: **461 passed, 0 failed, 1 ignored**; 16 новых
tests плюс прежние managed regressions. Four process-exit boundaries (directory
creation до marker, marker, home publication, terminal staging cleanup), отдельный
live writer process, canonical aliases/escaping links, unknown owners/markers,
durable identity/home safety, duplicate operation, stale validation, caller drop
и preexisting destination. Focused: 41 managed tests. Первый expanded run не
скомпилировал visibility test hooks; scope исправлен, expanded/focused/full прошли.
Логи core-managed-owner-verified-{check,test,build}; прежние warnings/ignore.
Q04 registrar/Q05 corrupt-record isolation остаются P09; managed archive identity,
SQL portability и published-home roots/process pins/GC остаются P08, не PASS.

`2c38a4b` продолжает S06: JavaService использует root-aware DbJavaStore; новые
managed SQL exec/home pairs сохраняются relative под managed/ текущего Java root.
Consumer JavaRuntime возвращает resolved absolute placements. External/manual/
discovered rows не мигрируются; old-root/outside/unsafe/mixed/conflicting pairs
сохраняются, IDs/FK никогда не сливаются. Upgrade под тем же exclusive .managed
admission и BEGIN IMMEDIATE; owned task удерживает SQL/lock после drop caller.
Startup пытается upgrade без discovery/probe; busy/error откладывается, следующий
service initialize/discovery повторяет. Уже loaded registry snapshots не pins.
13 новых path tests: metadata/IDs/FK/DB identity/bytes, relocation, missing/external/
old paths, aliases/escaping ancestors, conflicts/bulk dedup, unsafe/non-Unicode
early rejection и bulk rollback, root-aware read, caller drop с SQL probe, busy
retry, production service и actual process exit до/после SQL commit.
Полный Linux fmt/check/test/build: **474 passed, 0 failed, 1 ignored**, focused
Java: 83 passed, 1 ignored. Логи core-managed-paths-verified-{check,test,build}.
Managed archive identity и published-home roots/pins/GC остаются следующим P08;
catalogued DB paths не переносятся, реальные JVM/platform/manual ещё не проверены.

`b63e623` продолжает D07: managed Java immutable archive bytes в `.managed/bytes`
через общий ObjectStore. Cache lookup независимо перечитывает actual SHA-256/size,
import проверяет bytes, даже если transport сообщил ожидаемый digest. URL/package
role не меняют identity. Extracted homes — независимые placements, не hardlinks.
Archive capability целиком передаётся blocking extractor; importer/extractor
держат admission после drop caller. Startup sweep только dead-owned import scratch,
published archives/homes не удаляются. Corrupt canonical bytes сохраняются и не
выдаются за hit; escaping root/shard/staging/alias ancestors отвергаются до publish.
10 новых tests: reuse/relocation, independent homes, production cache install без
transport, actual digest/size, corrupt preservation/cancel, caller drop import и
extract, dead/live/unknown scratch, escaping layouts и fresh direct lookup/admission.
Ownership process-exit fixture расширен пятой границей archive-imported.
Focused: **51 managed tests**. Первый full run: 483 passed, 1 failed, 1 ignored —
прежний raw lifetime File lock пережил drop из-за descriptor, унаследованного
параллельным fork. `c35d25e` применяет explicit-unlock StoreLock и к content lifetime
root/store locks, добавляет deterministic duplicated-descriptor regression.
Повторный полный Linux fmt/check/test/build: **485 passed, 0 failed, 1 ignored**;
логи core-managed-bytes-verified-{check,test,build}, прежние warnings/ignore.
Managed published-home ownership/catalogue/roots/process pins/GC — следующая работа;
P08 остаётся частичным, P09–P11 не закрыты.

`18f3c37` добавляет managed Java append-only owner catalogue до production SQL
upgrade/operations/bytes и independent versioned `.sonata-java-home.json` до home
publication. Marker связывает generation/operation/package, source archive digest/
size, original publisher PID/time и optional persistent DB identity; validation
не переименовывает publisher и не присваивает historical homes. First catalogue
с pre-existing metadata/homes, ephemeral или unbound writer неполный навсегда.
Protected roots snapshot держит `.managed` → archive maintenance → все owner DB
BEGIN IMMEDIATE locks. Все Java registrations всех owners (не только selected),
checked operation homes и archive identities — roots; surviving owned home
сохраняет archive даже после потери SQL/operation roots. Manual aliases в owned
home тоже удерживают generation, включая missing executable. Missing/replaced DB,
unknown/legacy/future/mismatched marker/record/schema/path, active operations и
pending/unknown scratch откладывают всю область. Startup только inspect, GC нет.
12 новых regressions и sixth process-exit phase home-owned; полный Linux
fmt/check/test/build: **497 passed, 0 failed, 1 ignored**, прежние warnings/ignore.
Логи core-managed-roots-verified-{check,test,build}. Первый focused run исправил
shadowing test helper, затем fixture identity deletion упёрся в immutable trigger:
fault injection теперь явно снимает trigger; expanded и final full прошли.
Managed validation/game/installer process pins и replayable published GC — дальше;
complete GC eligibility, real JVM/platform/GUI/power-loss ещё не PASS.

`c9b8402` добавляет managed Java broad durable retention до production runtime
selection/launch/install/discovery reads и independent pin каждого game/probe/Forge
child. JavaUse держит shared `.managed` admission; discovery blocking scan получает
clone capability. Validation owned worker сохраняет broad pin через probe, release
reads, registration и Ready/failure record commit. Child completion не завершает
broad pin, а broad completion не подтверждает unknown spawn/exit отдельного child.
Game handoff/finish поддерживает несколько resource pins (libraries и Java), Forge
сохраняет прежний generation pin и добавляет Java child pin. Install retention
живёт через cleanup и последующий auto-selection; прежние публичные unscoped
probe/finalize wrappers остаются для externally retained Java, не дают managed pin
из raw path. Drop/kill-on-drop не пишут exited; nonzero exit и timeout освобождают
child только после status/kill-wait confirmation. Ошибка spawn оставляет intent.
13 новых regressions: broad/drop/cancel/owned-reader clone, independent unknown
child, retained release fallback, probe success/failure/timeout/spawn/drop, multi-pin
game handoff/failed spawn, Forge repeated children/cancel/drop и dropped validation
после child exit до Ready commit. Полный Linux fmt/check/test/build:
**510 passed, 0 failed, 1 ignored**, прежние warnings/ignore; логи
core-java-pins-verified-{check,test,build}. Published Java GC остаётся выключенным;
real JVM/descendants, external unscoped consumers/platform/manual/power-loss не PASS.

`d364886` включает startup managed home/archive GC (7 дней). Home eligibility:
complete catalogue и protected multi-DB roots, original catalogued/dead publisher,
отсутствие SQL/operation roots и process pins, возраст marker/всех regular outputs.
Intent → quarantine → outputs → marker → directory → intent cleanup сохраняет
unknown/replaced/linked data. Replay заново получает оба maintenance и все DB locks,
перепроверяет roots/pins/age; новые roots восстанавливают surviving quarantine без
overwrite, новые outputs откладывают удаление. Archive GC получает новый snapshot
после home GC: surviving homes/все SQL/operation roots удерживают source archives,
pending home quarantine блокирует archive unlink. Общий Collection проверяет actual
bytes перед unlink, aliases не roots, corrupt canonical objects сохраняются.
Owned collector и blocking work держат guards до SQL pool close после caller drop.
16 новых GC regressions: десять subprocess boundaries, multiple DB/operation roots,
live/recent/pins/admission, missing DB, unknown/future metadata/layout/scratch,
root restoration, fresh output/reimport age, replacement/partial quarantine,
caller-drop SQL probe/оба barriers, aliases/links, corrupt bytes и startup.
Expanded Java: **129 passed, 0 failed, 1 ignored**; полный Linux fmt/check/test/build:
**526 passed, 0 failed, 1 ignored**, прежние warnings/ignore; логи
core-java-gc-verified-{check,test,build}. D07 byte identity contract реализован;
D08/S05/S06 и весь P08 не объявлены blanket PASS: historical placements/ownership,
external low-level APIs/consumer audit, real JVM/descendants/platform/manual остаются
ограничениями. Power-loss не обещается. Далее P09 registrar/recovery/history/shutdown.


### NATIVE-LAUNCH — completed profiles and launch diagnostics

`fix(launch): describe incomplete installations and verify loader dispatch` сохраняет тип `InstanceError::NotInstalled`, но сообщение говорит об отсутствии завершённой установки, а не об отсутствии legacy SQL links. Современная установка хранит `InstalledProfile` и не обязана создавать старые links.

Регрессия `completed_profiles_reach_launch_without_legacy_links_for_every_loader` проходит штатный `InstanceService::launch` для всех шести loaders: до публикации профиля — typed NotInstalled; после записи и повторного чтения профиля из SQLite — успешная подготовка и ожидаемый Spawn для заведомо отсутствующего fixture executable. Таблица legacy links остаётся пустой. Vanilla/Fabric/Forge/NeoForge/Quilt проверяются с fixture 26.3, Cleanroom с поддерживаемой 1.12.2. Это offline contract test, не живой запуск игры и не доказательство доступности всех loader releases для 26.3. Linux focused: 1/1 PASS; нативные Windows/macOS и реальные installations остаются в плане.


### PLATFORM-PATH — канонические пути в диагностическом тесте

`test(windows): compare canonical artifact diagnostic paths` исправляет проверку самого теста `verification_returns_checksum_details_without_changing_file`: backend возвращает канонический путь Windows с префиксом extended-length, а fixture сравнивал его с исходным Win32-путём. Production checksum/identity-проверки сохранены. Windows GNU compile/link PASS, Wine artifact suite 13/13 PASS; нативный Windows остаётся pending.


### P11-CI — полный воспроизводимый pipeline

`build(ci): include all-target clippy in platform verification` добавляет Clippy к `docs/verify-platform.py` для native и compile-only запусков и явно устанавливает компонент в workflow. Ошибка предыдущего шага оставляет последующие проверки `not-run`, cross-target тесты только линкуются, Cargo.lock контролируется. 8/8 runner regressions PASS. Hosted execution не выполнялся и не обозначается PASS.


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


### SANDBOX-INTEGRATION — Linux fixtures, macOS compatible wiring, Windows LPAC и crash-time profile cleanup

- `a58284e` (`test(forge): declare sleep helper in descendant cancellation fixture`): объявляет helper `sleep` в `cancellation_stops_descendants_of_the_processor`; полный Forge-набор на Linux: 42/42 PASS.
- `6ea2936` (`feat(sandbox): wire macOS Seatbelt processor confinement in compatible mode`): подключает `macos::Prepared::new` в `Confinement::for_processor` (совместимый режим по выбору пользователя; дочерние процессы разрешены, single-process остаётся опциональным), канонизирует writable-корни в `ConfinementPolicy::new`, добавляет `(allow file-read-metadata)`, отказывает с `Unsupported` на неподдерживаемых ОС без fallback. Portable `utils::process_confinement::macos::tests`: 4/4 PASS на Linux (`processor_policy_builds_compatible_seatbelt_profile_with_canonical_roots` и три прежних теста). Статус: `FIXED / PLATFORM VALIDATION PENDING` (требуется нативный прогон macOS; контроль потомков вне группы в совместимом режиме остаётся открытым ограничением).
- `91c4d76` (`feat(sandbox): stage and confine Windows Java processors`): интегрирует Windows LPAC staging и запуск (`windows.rs`, `windows_identity.rs`, `processor.rs`, `processor_retention_tests.rs`). Маркер `profile` пишется сразу после создания AppContainer-профиля; LPAC получает `ReadExecute` только на поддеревья `runtime`/`classpath`, без доступа к метаданным корня staging; staging и удаление staging при выходе вынесены на `spawn_blocking`; неподдерживаемые Win32/HRESULT коды AppContainer (`E_NOTIMPL`/`ERROR_NOT_SUPPORTED`/`ERROR_CALL_NOT_IMPLEMENTED`) классифицируются как `ErrorKind::Unsupported`. Добавлены нативные тесты `native_lpac_allows_only_staged_and_writable_inputs_and_releases_after_job_exit`, `preparation_rolls_back_owned_staging_after_missing_input`, `writable_hard_links_are_rejected_before_profile_creation`, `invalid_staged_executable_releases_both_processor_pins`. Статус: `FIXED / PLATFORM VALIDATION PENDING` (Windows GNU compile/link/clippy PASS; нативное выполнение на Windows pending).
- `2776647` (`fix(sandbox): reclaim orphaned Windows LPAC profiles after crash`): добавляет `lpac_cleanup.rs` с fail-closed проверкой `process_pin::allows_cleanup_open`, `.sonata-owner`, `child` и строгого формата `profile` (`version=1`, префикс `Sonata.Processors.` + 32 hex, совпадение `owner_pid`); сначала вызывает идемпотентное удаление OS AppContainer-профиля (`delete_profile_if_present`), и только после успеха удаляет `.sonata-lpac-*`. Подключено к `startup scratch maintenance` в `src/app.rs` и перед проверкой `known_tree` в `src/instance/init/generation_gc.rs`. 6 новых переносимых regressions в `utils::process_confinement::lpac_cleanup::tests`: 6/6 PASS на Linux; Windows GNU `--all-targets` PASS.

Полный прогон после интеграции (`2776647`): Linux native-core PASS (**755 lib + 2 CLI + 1 bootstrap + 5 public API + 22 doctests = 785 passed, 0 failed, 5 ignored**, `target/sandbox-delivered-linux/report.json`); Windows GNU cross-compile-only PASS (`fmt`/`check`/`test-compile`/`build`/`clippy`, `target/sandbox-delivered-windows/report.json`); `test_verify_platform.py` 8/8 PASS; `Cargo.lock` неизменён. Нативные проверки Windows и macOS остаются pending.
