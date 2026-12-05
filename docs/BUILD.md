# Сборка и проверки в этом окружении

## Ворота

Из корня репозитория, перед каждым коммитом:

```sh
cargo fmt --check
cargo check --locked --all-targets
cargo test --locked --workspace
```

Полная пересборка ядра с тестами: ~55 с wall-clock на этом хосте.

## Куда кладётся компилированный вывод

Диск с репозиторием заполнен до ~99 %, а артефакты workspace занимают гигабайты.
Поэтому `.cargo/config.toml` (корень и `core/`) задаёт:

```toml
[build]
target-dir = "/tmp/opencode/target"
```

`/tmp/opencode` — разрешённая scratch-область на tmpfs. Удалять её можно свободно:
`cargo clean --locked` или `rm -rf /tmp/opencode/target`. Корневой `Cargo.toml` дополнительно
держит dev-профиль тонким (`debug = "line-tables-only"`, `incremental = false`): стек-трейсы
сохраняются, отладочная информация в размере не разрастается (2.0 ГБ вместо ~17 ГБ).

Не переопределяйте `CARGO_TARGET_DIR` вручную: разные target- directories заставляют
кэш пересобирать зависимости заново.

## БД и `.sqlx`

Закоммиченные метаданные `core/.sqlx/` плюс `SQLX_OFFLINE = "true"` в `[env]` позволяют собирать
и тестировать без development-БД. Compile-time макросы `sqlx::query!`/`query_as!` требуют
свежих метаданных при добавлении новых запросов:

```sh
export DATABASE_URL=sqlite:///tmp/opencode/sqlx-prepare.db
sqlx migrate run                      # из core/, применяет migrations/0001..00NN к чистой БД
SQLX_OFFLINE=false cargo sqlx prepare --workspace   # из корня
```

`[env]` в cargo-config не перекрывает уже выставленную переменную процесса, поэтому
`SQLX_OFFLINE=false` перед `cargo sqlx prepare` работает. Метаданные коммитятся в том же
коммите, что и миграция; существующие файлы метаданных не должны меняться содержательно.

## HTTP в интеграционных тестах

Библиотека в интеграционных тестах собрана без `cfg!(test)`, поэтому скачивания остаются
HTTPS-only и запрещают loopback. Тест, которому нужен локальный mock-сервер, выставляет
`SONATA_TEST_ALLOW_LOCAL_HTTP=1` (константа `utils::download::TEST_LOCAL_HTTP`); переменная
разрешает HTTP только к loopback и не влияет на обычный запуск без неё.

## Живой keyring

`keyring`-хранилище `refreshToken` проверяется явно помеченным тестом:

```sh
cargo test --locked --workspace -- --ignored the_os_credential_store
```

Тест создаёт и удаляет одну запись в системном хранилище под service id `sonata.launcher.test`.
CI его не запускает. На этом хосте Secret Service доступен и тест проходит за доли секунды.

## Кросс-компиляция

`cargo check --locked -p sonata_launcher_core --target x86_64-pc-windows-gnu` проходит (запуск
тестов на Windows идёт через wine, см. `core/.cargo/config.toml`). macOS-таргет на этом хосте
не установлен: `apple-native` проверен только разрешением зависимостей.

## Известные флэки

`utils::files::concurrency_observation` иногда даёт 2–3 падения независимо от изменений
(проверено на чистом checkout). Это не наши правки; подавлять или «чинить» их без задачи нельзя.
