# Place D'armes Launcher API — эталонная спецификация

Источник: спецификация от владельца проекта (передана 2026-12-02).
Этот файл — единственный источник истины по контракту API для кода и тестов.
Мок-бэкенд в тестах обязан повторять именно эти контракты.

- Base URL: `http://95.31.3.201`
- Формат данных: `application/json`
- Авторизация: `Authorization: Bearer <accessToken>` для защищённых маршрутов.
- `refreshToken` хранится только в защищённом хранилище ОС (keyring / safeStorage / keytar), не в localStorage и не в plaintext-файле.

## 1. Авторизация и профиль

### Вход в аккаунт

`POST /api/login`

```json
{ "username": "PlayerNick", "password": "userPassword" }
```

Успешный вход:

```json
{
  "status": "Успех",
  "accessToken": "eyJhbG...",
  "refreshToken": "d9f8a7..."
}
```

Если у игрока включена 2FA через Telegram:

```json
{
  "status": "2FA_REQUIRED",
  "userId": 12,
  "message": "Код подтверждения отправлен в Telegram"
}
```

### Подтверждение 2FA

`POST /api/login/2fa-verify`

```json
{ "userId": 12, "code": "123456" }
```

Ответ: возвращает `accessToken` и `refreshToken`.

### Обновление токена

`POST /api/refresh`

```json
{ "refreshToken": "d9f8a7..." }
```

### Выход

`POST /api/logout` — требует Bearer Token.

### Данные текущего игрока (шапка лаунчера)

`GET /api/me` — требует Bearer Token.

```json
{
  "authenticated": true,
  "user": {
    "id": 12,
    "username": "PlayerNick",
    "uuid": "550e8400-e29b-41d4-a716-446655440000",
    "role": "PLAYER",
    "donateTier": "VIP",
    "avatar": "http://95.31.3.201/uploads/avatar.webp",
    "isBanned": false,
    "banReason": null
  }
}
```

## 2. Конфигурация, серверы и новости

### Глобальная конфигурация лаунчера

`GET /api/launcher/config` — проверка обновлений лаунчера, лимиты RAM, ссылки.

```json
{
  "projectName": "Place D'armes",
  "apiBaseUrl": "http://95.31.3.201",
  "latestLauncherVersion": "1.0.0",
  "minSupportedVersion": "1.0.0",
  "downloadUrls": {
    "windows": "http://95.31.3.201/uploads/PlaceDarmesLauncher.exe",
    "macLinux": "http://95.31.3.201/uploads/PlaceDarmesLauncher.jar"
  },
  "ramLimits": { "minMb": 2048, "maxMb": 16384, "defaultMb": 4096, "stepMb": 512 },
  "links": {
    "site": "http://95.31.3.201",
    "register": "http://95.31.3.201/register",
    "discord": "https://discord.gg/placedarmes",
    "telegram": "https://t.me/place_darmes"
  }
}
```

### Каталог игровых серверов

`GET /api/launcher/servers`

```json
{
  "servers": [
    {
      "id": "server1",
      "name": "Server 1 — Военные действия",
      "shortDescription": "Тактические сражения, техника, клановые захваты...",
      "description": "Полное описание сервера...",
      "mcVersion": "1.7.10",
      "loader": "Forge",
      "loaderVersion": "10.13.4.1614",
      "address": "95.31.3.201",
      "port": 25565,
      "modpackId": "server1",
      "coverUrl": "http://95.31.3.201/uploads/server1-cover.webp",
      "recommendedRamMb": 4096,
      "minRamMb": 2048,
      "javaVersion": "8",
      "mods": [{ "name": "Flan's Mod Plus", "description": "Огнестрельное оружие и бронетехника" }],
      "status": "ONLINE",
      "onlinePlayers": 0,
      "maxPlayers": 100,
      "pingMs": 14
    }
  ]
}
```

Также: `GET /api/launcher/servers/:id`, `GET /api/launcher/servers/:id/status` (быстрый опрос статуса).

### Новости

`GET /api/launcher/news` — до 5 последних новостей проекта (заголовок, краткое описание, обложка `mediaUrl`).

### События и вайпы

`GET /api/launcher/events` — актуальные ивенты и анонсы вайпов.

## 3. Синхронизация сборки и античит-проверка

### Манифест сборки

`GET /api/launcher/modpacks/:id/manifest` (например `/api/launcher/modpacks/server1/manifest`)

```json
{
  "modpackId": "server1",
  "mcVersion": "1.7.10",
  "loader": "Forge",
  "loaderVersion": "10.13.4.1614",
  "java": {
    "requiredVersion": "8",
    "downloadUrl": "https://adoptium.net/temurin/releases/?version=8"
  },
  "cleanupRules": [{ "folder": "mods", "strict": true }, { "folder": "coremods", "strict": true }, { "folder": "scripts", "strict": true }],
  "totalFiles": 42,
  "totalSizeBytes": 154829100,
  "files": [
    {
      "path": "mods/FlansMod-1.7.10.jar",
      "size": 12458900,
      "sha256": "a3f5c8d9...",
      "downloadUrl": "http://95.31.3.201/modpacks/server1/mods/FlansMod-1.7.10.jar"
    }
  ],
  "generatedAt": "2026-11-15T11:30:00.000Z",
  "signature": "9f8e7d6c..."
}
```

### Алгоритм при нажатии «Играть»

1. Скачать манифест для `modpackId` выбранного сервера.
2. Пройти по директориям из `cleanupRules` (`strict: true`) в локальной папке клиента и удалить любые файлы, которых нет в `files` (защита от подкидывания сторонних .jar).
3. Для каждого файла из `files` вычислить локальный SHA-256. Если файл отсутствует или хэш не совпадает — скачать по `downloadUrl`.

## 4. Запуск игры и игровая сессия

### Одноразовый билет перед стартом Java

`POST /api/launcher/game-session` — требует Bearer Token.

```json
{ "serverId": "server1" }
```

```json
{
  "sessionTicket": "c3b2a1d0-9988-7766-5544-33221100ffaa",
  "username": "PlayerNick",
  "uuid": "550e8400-e29b-41d4-a716-446655440000",
  "serverAddress": "95.31.3.201:25565",
  "skinUrl": "http://95.31.3.201/api/skins/PlayerNick.png",
  "capeUrl": "http://95.31.3.201/api/capes/PlayerNick.png",
  "expiresIn": 120
}
```

Передача в клиент Minecraft: `--accessToken <sessionTicket>`, `--uuid <uuid>`.
Билет действует 120 секунд и сгорает сразу при входе на сервер.

### Текстуры

- Скин: `GET /api/skins/:username.png`
- Плащ: `GET /api/capes/:username.png` (404, если плащ не установлен)

### Проверка на игровом сервере (вне области лаунчера, справочно)

`POST /api/internal/game-session/verify`, заголовок `x-internal-key: <INTERNAL_SERVICE_KEY>`,
тело `{ "sessionTicket": "...", "username": "PlayerNick", "serverId": "server1" }`.
Ответ: `{ "valid": true, "userId": 12, "username": "PlayerNick", "uuid": "...", "role": "PLAYER", "donateTier": "VIP" }`.
Просроченный/поддельный билет → `401 Unauthorized`.

## Примечания по трактовке спеки

- Поля `message`, `status` приходят в кириллице (`"Успех"`); статусы сервера — ASCII-enum (`ONLINE`). Клиент обязан быть устойчив к неизвестным значениям и не падать на них.
- `capeUrl` опционален (404 допустим). `banReason`/`isBanned` влияют на возможность запуска.
- `signature` манифеста: алгоритм и публичный ключ в спеке не указаны. Решение — в `docs/DECISIONS.md`.
- `refreshToken` не должен появляться в логах, кэше запросов, отладочных дампах и URL-адресах.
