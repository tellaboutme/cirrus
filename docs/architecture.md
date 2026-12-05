# cirrus — архитектура (черновик, до выбора тулкита)

Главный критерий: когда окна нет, работает только маленький демон. Всё, что рисует, живёт в
отдельном процессе, который при «закрыть в трей» завершается целиком.

## Процессы

```
            ┌────────────────────── cirrusd (демон, всегда) ──────────────────────┐
 media keys │  player (libmpv)   queue/shuffle/repeat/station   resolver (stream URLs)│
 playerctl ─┤  mpris-server (zbus)   tray (ksni)   notify-rust   discord IPC thread  │
 Ryoku     ─┤  api client (core) — только то, что нужно для воспроизведения        │
            └──────────────▲──────────────────────────────────────────────────────┘
                           │ unix socket $XDG_RUNTIME_DIR/cirrus.sock, postcard-кадры
            ┌──────────────┴──────────── cirrus (UI, по требованию) ────────────────┐
            │  GUI-тулкит   api client (core) + кэш обложек   навигация/экраны      │
            └───────────────────────────────────────────────────────────────────────┘
```

- `cirrus` (UI) при старте подключается к сокету; если демона нет, запускает `cirrusd`
  (detached, `setsid`) и ждёт сокет. Закрытие окна = выход UI-процесса (настройка, по умолчанию вкл).
- `cirrusd --headless` — то же самое, только явно без автозапуска UI; из трея «Открыть» спавнит `cirrus`.
- Два бинарника, а не один с флагом: демон не линкует GUI-тулкит, шрифты, декодеры картинок.

## Cargo workspace

| crate | что | зависимости (ключевые) |
|---|---|---|
| `cirrus-core` | API-клиент api-v2, модели, client_id, пагинация, классификация треков, auth (keyring, импорт cookie BSC), дисковый кэш с лимитом | reqwest (rustls), serde, keyring, rusqlite (только импорт), aes/cbc/pbkdf2 |
| `cirrus-proto` | типы IPC: команды, события, снимок состояния; framing | serde, postcard |
| `cirrus-player` | обёртка libmpv, очередь, shuffle (перестановка индексов), repeat, станция, переразрешение URL | libmpv2 |
| `cirrus-integrations` | MPRIS, трей, уведомления, Discord RPC | mpris-server, ksni, notify-rust, discord-rich-presence |
| `cirrusd` (bin) | склейка: tokio current_thread, IPC-сервер | все выше, кроме UI |
| `cirrus` (bin) | UI | тулкит, core, proto, image |

## Потоки данных

- **UI → API напрямую** (через `cirrus-core`): профиль, лента, лайки, поиск. Демону эти данные не нужны,
  и гонять их через сокет — лишняя копия. Токен оба процесса читают из keyring.
- **UI → демон**: `Play { queue: Vec<TrackRef>, start }`, `PlayNext`, `Enqueue`, `Toggle`, `Seek`, `Next/Prev`,
  `SetVolume`, `SetShuffle`, `SetRepeat`, `Like/Repost` (только по клику пользователя).
  `TrackRef` = id + минимум метаданных (название, артист, обложка, длительность, permalink, класс).
- **Демон → UI**: при подключении `Snapshot`, дальше события `TrackChanged`, `StateChanged {playing, pos_ms, at}`,
  `QueueChanged`, `Error`. Позиция **не стримится**: UI интерполирует `pos_ms + (now - at)` и рисует прогресс
  только пока окно видно (тик ≤ 4 Гц, только на экране плеера).
- **Демон → внешние**: MPRIS (`Position` по запросу, `Seeked` по событию), Discord (дифф + троттлинг 4 с, как в BSC),
  уведомление о смене трека (выкл по умолчанию).

## Модель состояния (демон)

```
PlayerState { queue: Vec<TrackRef>, order: Vec<usize> /* перестановка при shuffle */, cursor,
              repeat: Off|All|One, shuffle, volume, playing, position, source: Context /* лайки, плейлист, станция */ }
```
Сохраняется в `$XDG_STATE_HOME/cirrus/state.postcard` при изменении очереди (не по таймеру) и при выходе:
после перезапуска продолжаем с того же трека (на паузе).

## Сон, когда окна нет

1. Окна нет — нет UI-процесса. Это основной механизм; он не зависит от того, умеет ли тулкит засыпать.
2. Демон event-driven: tokio current_thread, ни одного периодического таймера. Пробуждения только от mpv
   (события), D-Bus, сокета, Discord (переподключение с бэкоффом 5/15/30/60 с, только если RPC включён).
3. mpv: `--no-video`, `--demuxer-max-bytes` ~4 МиБ, без `--af` по умолчанию (каждый фильтр +~12 потоков и CPU).
4. UI, пока открыт: рендер только по событию; тики прогресса — только когда окно не suspended (Hyprland шлёт
   `suspended` окнам на невидимом воркспейсе) и не чаще 4 Гц.
5. GPU: предпочтение программному рендеру (без открытия /dev/dri/renderD128) — решение после замеров.

## Ошибки, client_id, ретраи

- `client_id`: кэш в `$XDG_CACHE_HOME/cirrus/client_id`; на 401/403 без токена или с валидным токеном —
  один раз перескрейпить с soundcloud.com (регэксп по JS-бандлам, с конца), повторить запрос.
- Токен: на 401 после свежего client_id — состояние «нужен вход», UI предлагает повторить импорт/вставку.
  Токен никогда не логируется (обёртка `Secret<String>` без Debug/Display).
- 429 и 5xx: экспоненциальный бэкофф 1/2/4/8 с + jitter, `Retry-After` уважается; максимум 4 попытки.
  Ограничение параллелизма: семафор на 4 запроса к API, 6 — к CDN обложек.
- Поток: подписанный HLS-URL живёт ~2 ч. URL разрешается непосредственно перед загрузкой трека в mpv;
  на ошибку mpv при seek/загрузке — переразрешить и `loadfile` с `start=<pos>` (1 попытка), иначе пропуск трека с событием.

## DRM и недоступные треки

Классификация по `media.transcodings` (не по `policy`):
- `Playable` — есть `hls`/`progressive` без шифрования (`encrypted-hls` с AES-128 — тоже, mpv умеет);
- `Preview` — только `snipped` (30 с);
- `Drm` — только `ctr-/cbc-encrypted-hls`. Никаких обходов Widevine;
- `Blocked` — `policy=BLOCK` / пусто.

Всё, что не `Playable`, в UI сворачивается в разделитель «N недоступно» (см. design.md), в очередь не попадает;
раскрытая строка по клику открывает трек в браузере (`xdg-open permalink`).

## Тесты

- `cirrus-core`: юнит-тесты парсинга на фикстурах `crates/cirrus-core/tests/fixtures/*.json`
  (снятые один раз ответы api-v2, очищенные от токенов и персональных данных), классификация транскодингов,
  пагинация `next_href` (+client_id), регэксп client_id на сохранённом фрагменте JS, расшифровка cookie на
  синтетическом векторе (ключ «peanuts»), бэкофф — на фейковых часах. Сети в тестах нет.
- `cirrus-player`: очередь/shuffle/repeat/станция — чистая логика, без mpv.
- `cirrus-proto`: round-trip сериализации.
- Ручные проверки: `scripts/measure.sh` (RSS/PSS, CPU idle/hidden, старт) после каждой фазы → `docs/perf.md`.
