# cirrus: исследование 01 — клиенты SoundCloud, API, условия, импорт логина

Дата проверки: 2026-12-04. Всё ниже взято со страниц/исходников, которые я реально открывал (ссылки приведены). Что не удалось проверить, помечено **[НЕ ПРОВЕРЕНО]**. Звёзды и даты коммитов взяты из GitHub API на дату проверки.

Исходники yt-dlp и NewPipeExtractor я клонировал и читал локально; ссылки даны на `master` / конкретные коммиты:
- yt-dlp @ `2cae166` (2026-12-04): https://github.com/yt-dlp/yt-dlp/blob/2cae166fe498a2eddf93ce2b363cc171f40612ea/yt_dlp/extractor/soundcloud.py
- NewPipeExtractor @ `8e4b1fb` (2026-12-01): https://github.com/TeamNewPipe/NewPipeExtractor/tree/8e4b1fb7e7b224a87c86cbde6829a35e0a2d8e7d/extractor/src/main/java/org/schabi/newpipe/extractor/services/soundcloud

Сокращения: `YT` = yt_dlp/extractor/soundcloud.py (путь выше), `NP` = каталог `.../services/soundcloud/` в NewPipeExtractor.

---

## 0. Главные находки (коротко)

1. **Регистрация приложений в официальном API снова возможна, но только с подпиской Artist Pro** (страница https://developers.soundcloud.com/docs/api/register-app, плюс ответ сотрудника в https://github.com/soundcloud/api/issues/628). «Закрыто годами» устарело: в 2025 это было закрыто (см. DEV_DIARY sctui), сейчас — платно через Artist Pro.
2. Официальный API (`api.soundcloud.com`, OAuth 2.1 + PKCE, client secret обязателен) жёстко лимитирован: **1500 запросов к `/tracks/:id/stream(s)` за 24 ч на приложение**, ~100 req/мин общий бюджет (https://developers.soundcloud.com/docs/api/rate-limits). Для персонального клиента «один слушатель = одно приложение» это терпимо, для распространяемого — нет (секрет нельзя шипить, см. sctui: relay на Cloudflare Worker).
3. Неофициальный `api-v2.soundcloud.com` с публичным `client_id` из JS сайта **жив и я сам проверил его живыми запросами** (curl и reqwest+rustls, 200 OK, без cookies/DataDome-челленджа с моего IP). Так работают yt-dlp, NewPipe, KittyTune, rsoundcloud и др.
4. Полные треки сейчас отдаются как **HLS fMP4 (CMAF) AAC** (`aac_96k`, `aac_160k`, `abr_sq`); `progressive` для полных треков в моей выборке НЕ было (только у 30-секундных SNIP-превью). Opus в выборке не встретился.
5. **DRM-треки** (`ctr-encrypted-hls` / `cbc-encrypted-hls`) в моей выборке из 41 трека "house" — 2 штуки (policy у них `ALLOW`!). Без Widevine не воспроизводятся; обходить не будем.
6. Для `/me/*` и ленты нужен пользовательский `oauth_token` (cookie `oauth_token` на soundcloud.com), заголовок `Authorization: OAuth <token>`.

---

## 1. Существующие open-source клиенты SoundCloud

Метки: стар = звёзды на 2026-12-04; «послед. коммит» = `pushed_at`. Данные об авторизации/стриминге — из README и/или исходников (указано где).

### 1.1 Сводная таблица

| Проект | Язык / тип | Звёзды | Послед. коммит | Авторизация | Стриминг | Фичи (по README/коду) |
|---|---|---|---|---|---|---|
| [Illogicalll/sctui](https://github.com/Illogicalll/sctui) | Rust, TUI (ratatui), MIT | 16 | 2026-12-02 | **Официальный API**, OAuth 2.1+PKCE через браузер, `client_id` зашит, секрет хранит внешний relay (Cloudflare Worker) — `src/auth/oauth.rs`, `worker/src/index.js` | `GET api.soundcloud.com/tracks/{urn}/streams` → `hls_aac_160_url` / `hls_aac_96_url` / `hls_mp3_128_url`, HLS-сегменты, кэш сегментов, подписанные URL обновляются — `src/player/stream/hls.rs:25-45` | лайки, плейлисты, альбомы, фиды (activities), поиск (треки/альбомы/плейлисты/люди), followings, станции (related), gapless/crossfade, MPRIS, текст (LRCLIB), 14 визуализаторов, эквалайзер, лайк/плейлист-редактирование |
| [motly-suana/MotlySCL](https://github.com/motly-suana/MotlySCL) | Rust, нативный GUI (winit+glutin+egui_glow, rodio/symphonia, rustls), GPL-3.0 | 32 | 2026-12-04 (репо создан 2026-12-02) | OAuth 2.1+PKCE через собственный шлюз `motlysuana.org`, импорт cookies Firefox/Zen/LibreWolf, вставка `oauth_token`/Cookie/cURL; дальше `api-v2.soundcloud.com` с `Authorization: OAuth` (`desktop/src/api/mod.rs:293`) | MP3, Ogg Opus, AAC, `encrypted-hls` (AES-128-CBC), 30-с превью для Widevine-треков («PREVIEW 30S») — по README | лайки, плейлисты, профили артистов, поиск треков/людей, 10-полосный EQ, трей, SMTC. **Только Windows** (Linux/macOS — в roadmap). Заявлено 5.2 МБ в трее, <80 МБ окно (README, не проверял) |
| [dest4590/rustcloud](https://github.com/dest4590/rustcloud) | Rust, GPUI (Zed), symphonia 0.6 + cpal, souvlaki (MPRIS), reqwest rustls | 0 | 2026-11-10 (1 коммит в клоне) | вход в окне (WebKitGTK на Linux) через обычную страницу SoundCloud, либо вставка токена; токен в keychain (README) | «hls / mp3 → symphonia → cpal», крейт `sc-api` = `api-v2` + `client_id` | не сверял по коду; README заявляет «jam» (совместное слушание). **Лучший по стеку аналог cirrus, но 0 звёзд, 1 коммит, зрелость [НЕ ПРОВЕРЕНО]** |
| [pablozr/cloudrs](https://github.com/pablozr/cloudrs) | Rust, GPUI, symphonia (features aac/isomp4/mp3), cpal | 0 | 2026-10-26 | как у rustcloud (окно входа + вставка токена) | HLS/MP3 → symphonia → cpal | структура и README почти идентичны rustcloud (crates/sc-api) — вероятно родственные проекты; **связь не проверялась** |
| [7ito/soundcloud-tui](https://github.com/7ito/soundcloud-tui) | Rust, TUI, MIT | 8 | 2026-04-20 | **Официальный API**: пользователь вводит СВОИ app credentials и авторизуется в браузере (README) | «bundled native streaming» на FFmpeg (libav*) | поиск (треки/люди/плейлисты), фид, лайки, плейлисты, очередь, добавление в плейлисты/лайки; AUR-пакет |
| [laguser/soundcloud-tui](https://github.com/laguser/soundcloud-tui) (crate `soundcloud-tui` 0.3.20) | Rust TUI, Apache-2.0 | 1 | 2026-11-07 | `oauth_token` вручную в `~/.config/soundcloud-tui/config.json`; `api-v2.soundcloud.com/users/...`, `/resolve` (по grep исходников) | воспроизведение через **mpv IPC**, поиск через yt-dlp | синхронизация лайков по `oauth_token` (README) |
| [Mvkweb/soundcloud-tui](https://github.com/Mvkweb/soundcloud-tui) | Rust TUI | 12 | 2026-08-11, **репо archived** | поле `oauth_token` в конфиге (`src/config.rs`) | libmpv/mpv | профиль/лайки (клавиша `u`) |
| [cherbie/soundcloud-tui](https://github.com/cherbie/soundcloud-tui) | Rust TUI | 21 | 2024-08-08 | README: «api-client expansion» — в планах | «HLS audio stream processing» — в планах | заброшен/недоделан |
| [alan7383/kittytune](https://github.com/alan7383/kittytune) (Android) и [KittyTuneDesktop](https://github.com/alan7383/KittyTuneDesktop) | Kotlin, GPL-3.0 | 121 / 31 | 2026-11-28 / 2026-12-04 | логин/refresh с **встроенными client_id/secret, извлечёнными из официального приложения SoundCloud Android** (`utils/Config.kt:21-31`, комментарий в коде); гостевой режим со scrape `client_id` (`AppBootstrap.kt:202-208`) | Media3; DRM-пути в тестах Desktop-версии (`NativeWidevineLiveTest.kt`, **не анализировал, обходить не будем**) | feed (`stream`), лайки (`users/{id}/track_likes`), `me/library/all`, станции (`system-playlists/...track-stations`), mixed-selections, чарты, импорт плейлистов из других сервисов, YouTube-фолбэк, Together |
| [AlirezaKJ/BetterSoundCloud](https://github.com/AlirezaKJ/BetterSoundCloud) | TypeScript (Electron), MIT | 494 | 2026-11-28 | — оборачивает **web-плеер SoundCloud** (README: «runs SoundCloud's own web player») | веб-плеер как есть | lyrics, Discord RPC, Last.fm, эквалайзер, pitch и др.; AppImage/deb/rpm |
| [zxcloli666/SoundCloud-Desktop-EN](https://github.com/zxcloli666/SoundCloud-Desktop-EN) | репо без языка (похоже на витрину/релизы) | 67 | 2026-11-25 | **[НЕ ПРОВЕРЕНО]** | **[НЕ ПРОВЕРЕНО]** | README: без рекламы, 10-полосный EQ, lyrics, видео, голосовой ассистент, «400 000+ скачиваний» (маркетинговое утверждение) |
| [sneljo1/auryo](https://github.com/sneljo1/auryo) | TypeScript (Electron), GPL-3.0 | 619 | 2022-12-10 | **[НЕ ПРОВЕРЕНО]** (README про rewrite) | **[НЕ ПРОВЕРЕНО]** | практически заброшен (последний пуш 2022) |
| [orta/cosmic-soundcloud](https://github.com/orta/cosmic-soundcloud) | Rust, COSMIC DE | 7 | 2026-03-18 | **[НЕ ПРОВЕРЕНО]** (README скачан, детально не читал) | — | — |
| [lerboe/SoundCloud](https://github.com/lerboe/SoundCloud) | Swift-библиотека «private API v2», MIT | 41 | 2026-12-03 | OAuth-токен из cookie `oauth_token`, передаётся **как query `oauth_token=`** (`Sources/SoundCloud/SoundCloud.swift:157`); README: «use your own client id, it will expire» | — (только метаданные) | /me, library, stream, лайки, followings, станции, history, лайк/репост — лучший компактный справочник эндпоинтов (см. §3) |
| [TeamNewPipe/NewPipeExtractor](https://github.com/TeamNewPipe/NewPipeExtractor) (SoundCloud service) | Java, GPL | 2096 | 2026-12-01 | **без логина**, только публичный `client_id`, скрейпится из JS | HLS и progressive; зашифрованные пропускает (см. §3.5) | поиск, подсказки, каналы (tracks/playlists/albums/likes), плейлисты, чарты, related, комментарии, импорт followings (по публичному профилю) |
| [yt-dlp](https://github.com/yt-dlp/yt-dlp) (soundcloud.py) | Python | ~212 тыс. | 2026-12-04 | `client_id` из JS; опционально `oauth_token` (cookie или `--username oauth --password <token>`) | HLS (`hls`, `hls-aes`), `http`(progressive), оригинальный файл `/download` | треки, плейлисты, пользователь (tracks/likes/reposts/…), станции, поиск |
| [scdl-org/scdl](https://github.com/scdl-org/scdl) | Python, GPL-2.0 | 4208 | 2026-11-24 | `--client-id`, `--auth-token` (README) | скачивание, `--opus` предпочесть opus | загрузчик (лайки с токеном и т.п.), не плеер |

### 1.2 Крупные плееры, у которых SoundCloud НЕ подтверждён

README **Nuclear** (nukeop/nuclear, 19 тыс. звёзд), **Harmonoid** (harmonoid/harmonoid) и **Tauon** (Taiko2k/Tauon) не содержат слова «soundcloud» (grep по README, 0 совпадений). Поддержка SoundCloud в их плагинах/коде мной **не проверялась** — [НЕ ПРОВЕРЕНО]. Приложения-обёртки/плейлисты "tauon soundcloud" отдельно не искал.

Прочие Rust-проекты, где SoundCloud — лишь один из источников (страницы не вскрывал глубже описания в поиске GitHub): Kopuz-org/kopuz, noobsera13-hash/music-cli, norifm/nori, JustRoccat/rs-pug (TUI + mpv + yt-dlp), fabox-os/Senthym, getcapsule/desktop. Подробности **[НЕ ПРОВЕРЕНО]**.

### 1.3 Заметки

- **sctui** — единственный, чьё поведение с официальным API хорошо документировано кодом и дневником разработки (`DEV_DIARY.md:29-45`): автор не смог зарегистрироваться через Google Form (форма закрыта), получил одобрение через тикет у API-команды (ссылка на Reddit), и только после этого пошёл по офиц. API. В `src/api/rate_limit.rs:1-5` он сам запрещает себе повторные запросы во время 429 («the API terms forbid working around a limit»). Нюанс: комментарий в этом файле говорит про поле `reset_time` в теле 429, но актуальная документация лимитов (https://developers.soundcloud.com/docs/api/rate-limits) утверждает, что такого поля больше нет и надо читать `X-Ratelimit-Reset` / `Retry-After`. Расхождение либо устаревший комментарий, либо документация не точна — **[НЕ ПРОВЕРЕНО]** живым 429.
- **KittyTune** показывает «серую» практику: зашитые client_id/secret официального Android-приложения. В отчёт сами значения не вношу. Для cirrus это неприемлемо по условиям использования (см. §4).
- **MotlySCL** и **rustcloud/cloudrs** — ближайшие аналоги «лёгкий нативный Rust»; MotlySCL при этом Windows-only. Оба явно заявляют, что Widevine-DRM треки не играют и показывают 30-с превью.
- **BetterSoundCloud** — это обёртка веб-версии; доступность Widevine в его окружении я не проверял — **[НЕ ПРОВЕРЕНО]**.

---

## 2. Rust-крейты для SoundCloud API

Источник: crates.io API (`/api/v1/crates?q=soundcloud`) + чтение исходников клонов.

| Крейт | Версия / обновлён | Скачиваний | Какой API | Состав | Пригодность |
|---|---|---|---|---|---|
| [`rsoundcloud`](https://github.com/barthofu/rsoundcloud) (barthofu, MIT) | 0.2.6, 2026-04-24 | ~4.97 тыс. | **api-v2** (`https://api-v2.soundcloud.com`, `src/lib.rs:26`), регэксп `client_id:\"([^\"]+)\"` по JS-ассетам (`lib.rs:28-29`), `Authorization: OAuth <token>` (`client.rs:54-55,118-121`) | порт python `soundcloud-v2`; README: «read/GET only methods»; в коде есть `api_post/put/delete`, модуль `me.rs`; модель Track содержит `track_authorization` | Лучший кандидат как **референс** моделей (serde). 2117 строк. Данные о `Datadome`/429 в README нет. Пользоваться как зависимостью рискованно (один автор, мало загрузок) |
| [`soundcloud-rs`](https://github.com/emilsharkov/soundcloud-rs) (emilsharkov) | 0.14.0, 2026-01-09 | ~4.2 тыс. | **api-v2**, авто-поиск `client_id`, `retry_on_401` с обновлением client_id (`src/client/builder.rs:24`, `client/client.rs:93-94`) | поиск (треки/пользователи/плейлисты/альбомы), user tracks/followers/followings/reposts, related, `get_stream_url`, скачивание через ffmpeg (HLS); лицензия в репо не указана | Нет `/me`, нет лайков/ленты, нет логина → для плеера с библиотекой недостаточно. Лицензия не указана |
| [`soundcloud`](https://github.com/maxjoehnk/soundcloud-rs) (maxjoehnk) | 0.4.0, 2020-06-03 (репо последний коммит 2021-09-06) | ~5.9 тыс. | старый публичный `api.soundcloud.com` с client_id | — | **Заброшен**, не годится |
| `soundcloud-rust` (rxzsu/soundcloud-rs, Apache-2.0) | 0.5.1, 2026-07-12 | 42 | `api.soundcloud.com` (официальный, судя по grep; в README скопирован текст maxjoehnk) | 2535 строк, `next_href` и OAuth в коде | Выглядит как форк/переписывание старого; зрелость **[НЕ ПРОВЕРЕНО]** |
| `soundcloud-v2` (KlugesBuch1/soundcloud-protocol) | 0.2.0, 2026-11-14 | 33 | **[НЕ ПРОВЕРЕНО]** | — | не открывал |
| `soundcloud-tui` (laguser), `waveline`, `riva`, `plavno`, `sndcld`, `mdd-soundcloud`, `soundcloud-fs` | разное | разное | **[НЕ ПРОВЕРЕНО]** (не открывал) | — | — |

**Вывод по п.2:** готового, живого, достаточно полного крейта под api-v2 с `/me`, лайками, лентой, пагинацией `next_href` и логином нет. Лучший из просмотренных — `rsoundcloud`, но он: read-only по README, 1 автор, нет данных про обработку 401/403/429. **Рекомендация: писать собственный тонкий клиент** (`reqwest` + `serde`), используя `rsoundcloud`, lerboe/SoundCloud (Swift) и yt-dlp/NewPipe как справочник. Объём небольшой: десять GET-эндпоинтов + резолв стрима + скрейп client_id.

Подтверждено лично: `reqwest 0.12` с `rustls-tls` (feature `default-features=false`) с UA `cirrus-research-test/0.0` и с UA Firefox получил `200 OK` на `api-v2.soundcloud.com/search/tracks` и на `https://soundcloud.com/` (2026-12-04, мой IP, один запрос на вариант). Это **не доказывает** отсутствие блокировок DataDome в целом (см. §3.4).

---

## 3. Практика SoundCloud API v2 (неофициальный)

### 3.1 client_id: скрейпинг, ротация

**Как добывают (подтверждено в исходниках):**

- yt-dlp `YT:122-134`: GET `https://soundcloud.com/`, берёт все `<script src>`, идёт **с конца списка**, на каждый JS-ассет применяет `client_id\s*:\s*"([0-9a-zA-Z]{32})"`, кэширует результат.
- NewPipe `NP/SoundcloudParsingHelper.java:100-136`: GET `https://soundcloud.com`, выбирает `script[src*="sndcdn.com/assets/"][src$=".js"]`, **реверс**, запрос с `Range: bytes=0-50000`, регэксп `,client_id:"(.*?)"`.
- rsoundcloud `src/lib.rs:28-29`: `src="(https:\/\/a-v2\.sndcdn\.com\/assets\/.*\.js)"` и `client_id:\"([^\"]+)\"`.

**Моя проверка (2026-12-04):** главная страница отдала 200 с UA Firefox; скриптов `https://a-v2.sndcdn.com/assets/NN-hash.js` ~11 штук; регэксп сработал в ассете `55-8b11a541.js` (то есть **не в последнем** по порядку, но при обходе с конца нашёлся первым; это значит, что нужно просматривать все, а не только последний). Длина id — 32 символа. Поиск `search/tracks?...&client_id=<id>` вернул 200.

**Как часто ротируется:** точной частоты я **не нашёл**. Косвенные данные:
- В логе yt-dlp issue [#15660](https://github.com/yt-dlp/yt-dlp/issues/15660) (январь 2026) — один `client_id`; в issue [#16742](https://github.com/yt-dlp/yt-dlp/issues/16742) (2026-05-16) — другой; сегодняшний (2026-12-04) отличается от обоих. Значит за ~11 месяцев он менялся минимум дважды; предположение «порядка месяцев» — вывод, не измерение.
- lerboe/SoundCloud (README): «use your own client id, since it's likely to expire at some point».
- Кэшированный yt-dlp `client_id` в мае 2026 перестал работать, а сайт был за JS-челленджем AWS WAF (#16742, 2026-05-16); через две недели bashonly пишет, что главная снова открывается напрямую (2026-05-31). Т.е. **получение client_id с главной страницы может временно ломаться**.

**Реакция на 401/403 (подтверждено):** yt-dlp `YT:136-154` — при 401/403 на **первую** попытку стирает кэш, заново скрейпит client_id и повторяет **один раз**; если не помогло — ошибка. NewPipe: `clientId` статическое поле, кэшируется в процессе; сброса при ошибках я в коде не нашёл (поиск по `clientId = null`, `reset…` дал 0 результатов) — **[вывод по grep, не по полному чтению]**. emilsharkov/soundcloud-rs: `retry_on_401` по умолчанию `true`.

**Рекомендация:** кэш на диск; при 401/403 — один refresh и повтор; если скрейп не удался — показать понятную ошибку и дать ручной ввод client_id (yt-dlp сам просили добавить такой аргумент, issue #16742).

### 3.2 Заголовки и параметры

| Что | Значение | Источник |
|---|---|---|
| Базовый URL | `https://api-v2.soundcloud.com/` | YT:85, NP/SoundcloudParsingHelper.java:91 |
| Анонимный доступ | `?client_id=<32 симв.>` в query | YT:142, NP:164 |
| Авторизованный | `Authorization: OAuth <oauth_token>` (+ `client_id` в query по-прежнему) | YT:167, rsoundcloud `client.rs:118-121`; Android-вариант KittyTune: `SectionsRepository.kt:114` |
| Альтернативная передача | query `oauth_token=<token>` | lerboe `SoundCloud.swift:157` |
| Проверка токена | `POST https://api-auth.soundcloud.com/connect/session?client_id=…` с JSON `{"session":{"access_token":"…"}}` | YT:162-167 |
| Cookie на сайте | `oauth_token` (домен soundcloud.com) | YT:175; python soundcloud.py README; MotlySCL `i18n.rs:459` |
| `Origin` / `Referer` | **не требовались**: мои запросы без Origin вернули 200 | живая проверка 2026-12-04 |
| User-Agent | yt-dlp: Chrome 84 в константе, но реально для листинга использует impersonation Chrome ≥116 (см. 3.4); rsoundcloud: Firefox 93; мой reqwest с кастомным UA прошёл | YT:87, YT:998, rsoundcloud lib.rs:24 |
| `app_version`, `app_locale` | сайт добавляет их в запросы; обязательность не доказана (мои запросы без них прошли) | комментарий bashonly в [#15660](https://github.com/yt-dlp/yt-dlp/issues/15660); версия берётся из `https://soundcloud.com/versions.json` (я получил JSON с полем `app`) |
| Мобильный API | `https://api-mobile.soundcloud.com/...` (лайки create/delete, профиль, сообщения) и `graph.soundcloud.com/graphql` используются Android-клиентом KittyTune | `SoundCloudApi.kt:23,55,149-166` |

### 3.3 Эндпоинты

Статус: **[Л]** — я сам вызвал анонимно 2026-12-04 (GET, один запрос); **[К]** — подтверждён в исходниках (файл:строка); **[—]** — не проверял.

**Чтение**

| Назначение | Эндпоинт (относительно `api-v2.soundcloud.com`) | Статус / источник |
|---|---|---|
| Резолв URL | `GET /resolve?url=<url>` | [К] YT:411; NP/SoundcloudParsingHelper.java:162 |
| Текущий пользователь | `GET /me` (нужен токен; без токена **401** [Л]) | [К] lerboe `APIRequest.swift:179`; KittyTune `SoundCloudApi.kt:20` |
| Библиотека (плейлисты/альбомы/system-playlists, **не треки**) | `GET /me/library/all?limit=&linked_partitioning=1` | [К] KittyTune `SoundCloudApi.kt:184` (модель `StationLibraryItem` с `playlist`/`system_playlist`); lerboe `APIRequest.swift:180` (`Like<AnyPlaylist>`) |
| Лента (feed) | **`GET /stream`** (не `/me/stream`!), без токена **401** [Л] | [К] lerboe `APIRequest.swift:181`; KittyTune `SoundCloudApi.kt:49` |
| Лента конкретного юзера | `GET /stream/users/{id}`; репосты `GET /stream/users/{id}/reposts` | [К] KittyTune `SoundCloudApi.kt:128`; YT:1130-1139 |
| Лайки треков | `GET /users/{id}/track_likes` (**работает анонимно для публичных лайков** [Л]) | [Л][К] lerboe `APIRequest.swift:200`; KittyTune `SoundCloudApi.kt:170` |
| Лайки плейлистов | `GET /users/{id}/playlist_likes` | [К] KittyTune `SoundCloudApi.kt:177` |
| «Лайки» у yt-dlp/NewPipe | `GET /users/{id}/likes` | [К] YT:1130-1139; NP/SoundcloudChannelTabExtractor.java:47 |
| Плейлисты юзера | `GET /users/{id}/playlists` (NewPipe: `/playlists_without_albums`; альбомы `/albums`) | [К] YT:1130; NP/SoundcloudChannelTabExtractor.java:43-46 |
| Треки юзера | `GET /users/{id}/tracks` | [К] YT:1175; NP:41 |
| Подписки | `GET /users/{id}/followings`; также `/users/{id}/followers` | [К] NP/SoundcloudSubscriptionExtractor.java:48; lerboe `APIRequest.swift:184-185`; rsoundcloud |
| Подписки (только id) | `GET /me/followings/ids`, `GET /me/track_likes/ids` | [К] pablozr/cloudrs `crates/sc-api/src/client.rs:403-407` (одиночный источник, малый проект) |
| Поиск | `GET /search`, `/search/tracks`, `/search/users`, `/search/playlists`, `/search/albums` (`?q=&limit=&linked_partitioning=1`) | [Л] все пять вернули 200; [К] NP/linkHandler/SoundcloudSearchQueryHandlerFactory.java:40-50; YT:1359 |
| Подсказки | `GET /search/queries?q=&limit=10` → `collection[].query` (и `output`) | [Л][К] NP/extractors/SoundcloudSuggestionExtractor.java:30-35 |
| Похожие треки | `GET /tracks/{id}/related` | [Л][К] NP/SoundcloudStreamExtractor.java:281; YT:1228-1236 |
| Станция трека | **`GET /stations/soundcloud:track-stations:{id}/tracks`** [Л] — 200; `/stations/track/{id}/tracks` (форма из задания) — **404** [Л]. Альтернатива: `GET /system-playlists/soundcloud:system-playlists:track-stations:{id}` [Л] 200 | [К] YT:1198 (`'stations/{}/tracks'.format(track['id'])`, где `track['id']` = `soundcloud:track-stations:N`); lerboe `APIRequest.swift:215-216` |
| Станция артиста | `GET /system-playlists/soundcloud:system-playlists:artist-stations:{userId}` | [К] lerboe `APIRequest.swift:216`; KittyTune `SoundCloudApi.kt:361` |
| Плейлист | `GET /playlists/{id}`; пачка треков `GET /tracks?ids=1,2,3` | [К] NP/SoundcloudPlaylistExtractor.java:50,171; lerboe |
| Один трек | `GET /tracks/{id}` | [К] YT:792 |
| Комментарии | `GET /tracks/{id}/comments` | [К] YT:428; NP |
| История прослушиваний | `GET /me/play-history/tracks`; запись `POST /me/play-history` `{"track_urn":…}` | [К] lerboe `APIRequest.swift:193-194,232,244` |
| Чарты | `GET /charts?kind=trending&genre=soundcloud:genres:all-music[&region=soundcloud:regions:XX]` | [К] NP/SoundcloudChartsExtractor.java:44-52 |
| Mixed selections (главная) | `GET /mixed-selections` | [К] lerboe `APIRequest.swift:182`; KittyTune `SoundCloudApi.kt:60` |

**Запись (только документирую, мной НЕ вызывались; **[К]** = найдено в чужом коде)**

| Действие | Метод и путь | Источник |
|---|---|---|
| Лайк трека | `PUT /users/{myId}/track_likes/{trackId}`; снять — `DELETE` там же | lerboe `APIRequest.swift:201-202,233-234` |
| Лайк трека (мобильный API) | `POST api-mobile.soundcloud.com/likes/tracks/create` и `/likes/tracks/delete` с JSON-телом | KittyTune `SoundCloudApi.kt:149-156` |
| Лайк плейлиста | `PUT/DELETE /users/{myId}/playlist_likes/{id}` | lerboe `APIRequest.swift:209-210` |
| Репост трека | `PUT/DELETE /me/track_reposts/{trackId}` | lerboe `APIRequest.swift:203-204`; KittyTune `:135-144` |
| Репост плейлиста | `PUT/DELETE /me/playlist_reposts/{id}` | lerboe `:211-212` |
| Подписка | `PUT/DELETE /me/followings/{userId}` | pablozr/cloudrs `client.rs:465` (малый проект) |
| Состав плейлиста | `PUT /playlists/{id}` с `{"playlist":{"tracks":[ids]}}` | lerboe `:213,238-242` |

### 3.4 Анти-бот: DataDome / WAF (важно для HTTP-клиента на Rust)

- yt-dlp `YT:996-1013`: «Any browser target older than chrome-116 is 403'd by Datadome» — для листингов (`/users/{id}/tracks` и пр.) yt-dlp использует **impersonation** Chrome ≥116 (через curl_cffi). Причина — issue [#15660](https://github.com/yt-dlp/yt-dlp/issues/15660): запросы `.../users/{id}/tracks?limit=200...` давали **403** с cookie `datadome`; один пользователь пришёл к выводу, что это IP-лимит и помогала смена IP (VPN); решение bashonly: импёрсонейт новейшего Chrome. Автор отмечает, что результаты у разных пользователей разные.
- yt-dlp [#16742](https://github.com/yt-dlp/yt-dlp/issues/16742) (2026-05-16): «The main Soundcloud page is always behind an AWS WAF JS challenge now» → не удавалось скрейпить client_id; 2026-05-31 — «seems not an issue anymore».
- Браузер использует `limit=20`, yt-dlp — `limit=200` (комментарий в #15660); официальный максимум для linked_partitioning, по yt-dlp, 200 (`YT:1016`, ссылка на блог SoundCloud «offset-pagination-deprecated» в комментарии; саму страницу не открывал). lerboe ограничивает `min(limit,150)` (`SoundCloud.swift:73`).
- **Мои запросы** (curl с UA Firefox; reqwest+rustls с любым UA) на `api-v2` и главную 2026-12-04 прошли без челленджа. Это одна точка измерения, без cookies, малое число запросов.

**Что учесть в cirrus:** не использовать агрессивный параллелизм/`limit=200` без нужды; держать общий пул соединений (cookie jar включить — `datadome` cookie выставляется сервером); при 403 с телом/куки DataDome — показывать «сессия заблокирована антиботом», не зацикливаться; запасной путь — запускать запросы через привилегированную сессию пользователя (его `oauth_token`).

### 3.5 Транскодинги, протоколы, DRM, policy

Структура трека (проверено живым запросом на 41 треке, `search/tracks?q=house`): поля `policy`, `monetization_model`, `track_authorization`, `media.transcodings[]` (`url`, `preset`, `snipped`, `quality`, `format.protocol`, `format.mime_type`), `duration`, `full_duration`.

Что я реально увидел в выборке (n=41, 2026-12-04, один поисковый запрос — **не репрезентативно**):

| preset | protocol | mime | quality | snipped | число |
|---|---|---|---|---|---|
| `aac_96k` | hls | audio/mp4; codecs="mp4a.40.2" | lq | false | 33 |
| `abr_sq` | hls | audio/mpegurl | sq | false | 33 |
| `aac_160k` | hls | audio/mp4; mp4a.40.2 | sq | false | 24 |
| `mp3_1_0` | hls | audio/mpeg | sq | **true** | 6 |
| `mp3_1_0` | progressive | audio/mpeg | sq | **true** | 6 |
| `aac_160k`/`aac_96k`/`abr_sq` | **ctr-encrypted-hls** и **cbc-encrypted-hls** | как выше | | false | по 2 трека |

- 6 треков с `policy: SNIP`: `duration` = 30000 мс, `full_duration` = 125–300 тыс. мс → это **30-секундные превью (Go+-контент)**; у них единственные транскодинги — `mp3_1_0` hls/progressive с `snipped:true`.
- 2 трека с `policy: ALLOW`, но **только** `cbc-encrypted-hls` + `ctr-encrypted-hls` → DRM; обычных HLS у них нет. **То есть `policy` ALLOW не гарантирует проигрываемость**: нужно смотреть набор транскодингов.
- Для полных треков: **progressive для полных треков в выборке нет**, opus (`opus_0_0`, который yt-dlp ожидает как `http_opus`/`hls_opus`, `YT:~100`) в выборке не встретился. Не исключаю, что на других треках есть.

**Шаг получения URL (подтверждено и мной):**
1. Из трека берём transcoding `url` вида `https://api-v2.soundcloud.com/media/soundcloud:tracks:ID/UUID/stream/hls`.
2. `GET <url>?client_id=<id>[&track_authorization=<JWT из track.track_authorization>]` (+ `Authorization: OAuth …` если есть). NP `SoundcloudStreamExtractor.java:185-203` (добавляет `track_authorization`, если непустой); yt-dlp `YT:329-331` (у yt-dlp `track_authorization` в коде **не встречается**, grep=0, но `secret_token` передаётся, YT:256-258).
3. Ответ — JSON `{"url": "..."}` (я получил именно это, единственный ключ `url`).
4. Для `hls` в `url` лежит `https://playback.media-streaming.soundcloud.cloud/.../aac_160k/<uuid>/playlist.m3u8?expires=…&Policy=…&Signature=…&Key-Pair-Id=…` (CloudFront-подписанный). Плейлист: `#EXT-X-VERSION:7`, `#EXT-X-MAP:URI=".../init.mp4"`, сегменты `dataNNN.m4s` по ~10 с → **fMP4 (CMAF) AAC-LC**, а не MPEG-TS. Это важно для выбора декодера: нужен демуксер fMP4 (symphonia `isomp4` с `aac`; rustcloud/cloudrs так и подключают symphonia с `aac`/`isomp4`/`mp3`), либо mpv/ffmpeg/GStreamer.
5. **TTL подписанной ссылки**: `expires` отстоял от «сейчас» на ~7387 с (≈2 ч) в моём запросе — измерение на одном URL. sctui тоже прямо пишет, что URL подписаны и протухают, и переразрешает их при ошибке сегмента (`src/player/stream/hls.rs:~55-60`, комментарий).
6. Мой тест без `track_authorization` на этом одном ALLOW-треке тоже вернул 200. Оставлять параметр всё равно нужно (NewPipe его добавляет); поведение для SNIP/приватных треков не проверял — **[НЕ ПРОВЕРЕНО]**.

**policy** (NP `SoundcloudStreamExtractor.java:62-76`): `ALLOW` и `MONETIZE` — играть; `SNIP` → у NewPipe исключение `SoundCloudGoPlusContentException` (контент Go+); `BLOCK` → «not available in user's country» (гео); иное → «policy X». yt-dlp (`YT:378-379`): если форматов нет и `policy == BLOCK` → geo-restricted. Значение `MONETIZE` в моей выборке не встретилось (видел только ALLOW и SNIP).

**DRM-протоколы:**
- yt-dlp `YT:309-311`: `protocol.startswith(('ctr-','cbc-'))` → `has_drm=True`, формат пропускается; при пустом списке форматов `report_drm`. Но `encrypted-hls` (без префикса) yt-dlp **играет как `hls-aes`** (`YT:316-317`).
- NewPipe `SoundcloudStreamExtractor.java:219-223`: пропускает **всё**, где в протоколе есть «encrypted» (то есть и `encrypted-hls`) — комментарий «Skip DRM-protected streams».
- MotlySCL (README): `encrypted-hls` = AES-128-CBC, проигрывают; Widevine/PlayReady CENC — нет. Это согласуется с yt-dlp: `encrypted-hls` — обычное HLS-AES-128, DRM — только `ctr-/cbc-encrypted-hls`. В моей выборке `encrypted-hls` как таковой не встретился — **[НЕ ПРОВЕРЕНО живьём]**.
- Позиция yt-dlp по DRM: issue [#17335](https://github.com/yt-dlp/yt-dlp/issues/17335) и [#18040](https://github.com/yt-dlp/yt-dlp/issues/18040) — «Downloading DRM-protected content isn't and won't be supported».

**snipped / превью:** признак `t.get('snipped')`, либо `/preview/` в URL транскодинга, либо `/(preview|playlist)/0/30/` в итоговом URL (`YT:357-359`); у yt-dlp превью получают `preference -10`.

**Пресеты и качество (yt-dlp):** `quality == 'hq'` = премиум (Go+), условно 256 kbps AAC (`YT:351-355`); `abr_*` yt-dlp пропускает как «broken» (`YT:320-322`); `aac_160k` = «sq», `aac_96k` = «lq». NewPipe маппит `mp3*`→MP3 128, `opus*`→Opus 64, `aac_160k`, `aac_96k` (`:234-245`). Открытый issue [yt-dlp #17948](https://github.com/yt-dlp/yt-dlp/issues/17948) (2026-10-28): «Soundcloud not finding Premium audio stream for certain tracks» — содержание не читал.

### 3.6 Пагинация

Ответы-коллекции: `{"collection":[…], "next_href": "...", "total_results"?, "query_urn"?}`. Подтверждено:
- Параметры: `limit` и `linked_partitioning=1` (YT:1016-1021; NP/SoundcloudChannelTabExtractor.java:66-67). Старый `offset` у yt-dlp убирается после первой страницы (`YT:1056`).
- Следующая страница: брать **`next_href` как есть**, но он **не содержит `client_id`** (мой запрос: `'client_id' in next_href` = False; в нём были `limit`, `offset`, `q`/`query_urn`). NewPipe дописывает `&client_id=...`, если его нет (`SoundcloudParsingHelper.java:369-371, 429-431`). Для авторизованных вызовов — тот же заголовок.
- Для лайков/ленты элементы обёрнуты: `{"created_at","kind":"like","track":{…}}` [Л]; для ленты (`stream`) — элементы `{type, track|playlist, …}` (YT `resolve_entry(e, e.get('track'), e.get('playlist'))`, `YT:1049-1050`).

### 3.7 Rate limits / 429 / 5xx

- **Неофициальный api-v2:** yt-dlp в сообщении пишет «API rate limit, which is ~600 requests per 10 minutes» (`YT:806-815`), повторы через `RetryManager` (`--extractor-retries`, `--retry-sleep`). Это комментарий разработчиков, не документация SoundCloud — **точность не гарантирована**. В моих ответах (search, stream) заголовков `X-Ratelimit-*` и `Retry-After` **не было** (смотрел заголовки search-запроса: только `Cache-Control`, `Server`). 502 при листинге yt-dlp ретраит (`YT:1022-1042`, ссылка на issue #872).
- **Официальный api.soundcloud.com** (https://developers.soundcloud.com/docs/api/rate-limits, текст страницы прочитан напрямую curl'ом):
  - лимиты **на приложение (client_id)**; общий бюджет «порядка 100 запросов в минуту»;
  - `GET /tracks/:id/stream(s)` — 1500 за 24 ч; поиск — 3000 за час; `/download` — 10 за минуту; репосты — 500/24 ч; лайки (чтение, ставить, снимать, списки) — 500/24 ч;
  - одобренные приложения могут получить до 10× больше;
  - заголовки `X-Ratelimit-Limit`, `X-Ratelimit-Remaining`, `X-Ratelimit-Reset` (unix-время сброса); при 429 смотреть `Retry-After` «when present»; тело ответа — общий error payload, старого `reset_time` нет;
  - токены: Client Credentials — 50 токенов/12 ч на приложение и 30 токенов/час на IP (из API Guide, получено через сводку WebFetch, не дословно).
- API Guide (https://developers.soundcloud.com/docs/api/guide): на 503 рекомендуется retry с backoff.
- **Рекомендуемое поведение для cirrus (моё предложение на основе вышеперечисленного):** уважать `Retry-After`/`X-Ratelimit-Reset` если есть; иначе экспоненциальный backoff с джиттером (например 2→4→8→… до ~5 мин, как «fallback hold 300 с» в sctui `rate_limit.rs:13-17`); глобальный «hold» на всех запросах после первого 429 (sctui `send_gated`), не ретраить 4xx кроме 401/403(refresh client_id)/429; кэшировать метаданные и резолв стрима; ленивая подгрузка страниц; не вызывать резолв стрима для всей очереди заранее (лимит 1500/24 ч у официального API).

### 3.8 Что я НЕ смог проверить

- Поведение 401 при просроченном/неверном `oauth_token` на `/me` (токена у меня нет; делать запросы с чужими токенами не нужно).
- Живое поведение 429 на api-v2 (специально не нагружал).
- Эндпоинты записи (по заданию не вызывались).
- Существование opus/progressive для полных треков (в моей выборке нет).
- `encrypted-hls` без DRM (AES-128) живьём.
- Срок жизни `oauth_token` из cookie (yt-dlp-комментарий в python-lib: «new token generated each time you log out and log back in»; срок не указан).

---

## 4. Юридическое / условия использования

### 4.1 Официальный API

- **API Terms of Use**, дата вступления в силу 30 марта 2024 (https://developers.soundcloud.com/docs/api/terms-of-use; прочитано через сводку WebFetch, цитаты ниже — по её выдаче): 
  - «You must not attempt to circumvent any restrictions or limitations that we impose.»
  - запрет «use the SoundCloud API to circumvent any usage restrictions or content protection measures»;
  - запрет «stream ripping, stream capture or similar applications designed to make permanent copies»;
  - нельзя: сохранение файлов/постоянное хранение User Content (допускается кэш на время сессии), офлайн-доступ, агрегирующий on-demand сервис из контента многих пользователей, смешивание контента SoundCloud с другими сервисами в одном плеере, webcasting-radio;
  - обязательна атрибуция (uploader + SoundCloud + ссылка на страницу трека); обязанности контроллера персональных данных; удаление данных пользователя в 7 дней после отключения.
- **Регистрация приложений:** страница https://developers.soundcloud.com/docs/api/register-app (HTML получен напрямую): для получения Client ID/Secret требуется подписка **Artist Pro**; создание — через CLI `sc-api-auth.mjs` (remote pairing) или в браузере на «Your Apps» (https://soundcloud.com/you/apps). Подтверждение от сотрудника в репо https://github.com/soundcloud/api/issues/628 (2026-11-30): «API registration is now available exclusively through Artist Pro subscriptions.» В issue [#625](https://github.com/soundcloud/api/issues/625) (2026-11-24) на вопрос о доступе без Artist Pro для личного Android-приложения для полного воспроизведения без рекламы ответ: «Why would we support an app that is trying to circumvent the monetization that finance the platform…». Issue [#630](https://github.com/soundcloud/api/issues/630) (2026-12-01): у свежезарегистрированного Artist Pro приложения все вызовы `api.soundcloud.com` вернули 500 (закрыто; суть решения я не читал до конца). То есть **доступ платный и политика SoundCloud явно настороженная к ad-free-клиентам**; для дистрибутива «открытого клиента» это правовой риск.
- **Auth в офиц. API** (API Guide): OAuth 2.1, **PKCE обязателен**, access token ≈ 1 ч, refresh-токен одноразовый, все клиенты считаются confidential (нужен client secret) — поэтому sctui и MotlySCL держат relay/шлюз с секретом. Client Credentials только для публичных ресурсов.
- **Стриминг в офиц. API:** отдаёт транскодированные AAC (не оригинал); у ограниченных треков (paywall/geo/ограничения автора) нет stream URL и они помечены blocked; кастомные плееры должны показывать логотип SoundCloud, аплоадера и ссылку (API Guide).
- Есть открытый OpenAPI: https://github.com/soundcloud/api/tree/HEAD/openapi (api.yaml) — **не читал**.

### 4.2 Неофициальный путь (yt-dlp, NewPipe, KittyTune, rsoundcloud …)

- yt-dlp и NewPipe используют **публичный `client_id` веб-клиента** `api-v2.soundcloud.com` без регистрации (YT:119-134; NP:100-136). Никаких явных разрешений SoundCloud на это я не нашёл; ToS сайта soundcloud.com мной **не читались** — [НЕ ПРОВЕРЕНО]. Python-библиотека `soundcloud-v2` и rsoundcloud прямо предупреждают, что API приватный и может сломаться (rsoundcloud README: «NOT the official… SoundCloud is not accepting application registration requests anymore» — это уже устарело, см. выше).
- KittyTune использует зашитые client_id/secret официального Android-приложения — самый рискованный вариант.

### 4.3 DRM (Widevine)

Факты: в моей выборке на 41 трек 2 имели только `ctr-encrypted-hls`/`cbc-encrypted-hls` (§3.5). Воспроизведение таких потоков требует Widevine CDM, которого у нативного Rust-клиента нет. **cirrus НЕ будет обходить/извлекать/ломать DRM** (и не использует Widevine-обходы, которые есть в чужих проектах). Как это делают другие клиенты:

| Клиент | UX для недоступных треков |
|---|---|
| MotlySCL | играет официальное 30-секундное превью с янтарным бейджем «PREVIEW 30S» (README) |
| NewPipeExtractor | бросает исключения: `SoundCloudGoPlusContentException` для SNIP, `GeographicRestrictionException` для BLOCK, `ContentNotAvailableException` иначе → в приложении «контент недоступен» (`SoundcloudStreamExtractor.java:62-76`) |
| yt-dlp | `report_drm` — «DRM protected», `raise_geo_restricted` (YT:375-379); принципиально не поддерживает |
| sctui | запрашивает лайки с `access=playable,preview,blocked` (`likes.rs:13`) — то есть получает и заблокированные/превью-треки и (насколько видно из параметра) не скрывает их; как рисует в UI — **[НЕ ПРОВЕРЕНО]** |

Для cirrus: помечать трек значком (замок/«Go+»/«DRM»), серым в списке; «играть превью 30 с» только если оно есть в `snipped` транскодинге; кнопка «Открыть в браузере» (`permalink_url`); авто-пропуск в очереди; **не** ловить это молча.

---

## 5. Импорт существующего логина из Electron/Chromium (Linux)

Только документация, реальные cookie-файлы и токены на этой машине **не читались**.

### 5.1 Где лежит

- Chromium/Chrome: SQLite-файл `Cookies` (новее — `Default/Network/Cookies`); yt-dlp ищет рекурсивно `Cookies` по профилю и берёт самый свежий (`yt_dlp/cookies.py` `_newest(_find_files(search_root,'Cookies',…))`, строка ~320 в `_extract_chrome_cookies`). Каталоги профилей на Linux: `~/.config/{google-chrome,chromium,BraveSoftware/Brave-Browser,microsoft-edge,opera,vivaldi,naver-whale}` (`cookies.py` `_get_chromium_based_browser_settings`, функция начинается на строке 234). Для Electron-приложений путь — `~/.config/<имя-приложения>/` [стандартный userData; это мой вывод, в источниках из списка выше явно не подтверждён].
- Таблица `cookies`: yt-dlp читает `host_key, name, value, encrypted_value, path, expires_utc, is_secure` (`cookies.py:336`). Версия схемы берётся из `meta` (`SELECT value FROM meta WHERE key = 'version'`, `cookies.py:328`). Файл БД yt-dlp **копирует во временный каталог** перед чтением (`_open_database_copy`), чтобы не мешать работающему браузеру.
- Нужная cookie SoundCloud: имя `oauth_token`, хост `.soundcloud.com`/`soundcloud.com` (YT:175; формат значения вида `2-<цифры>-<цифры>-<строка>`: по примеру в `yt-dlp` issue и MotlySCL i18n «starts with 2-…»).

### 5.2 Алгоритм (Linux)

Источники: yt-dlp `yt_dlp/cookies.py` (строки 396-490, 958-992, 1040-1054) и Chromium `components/os_crypt/async/...` (файлы ниже).

1. Читать `encrypted_value` (BLOB). Если `value` непустой — cookie в открытом виде. 
2. **Префикс версии — первые 3 байта**: `v10` или `v11`. Остальное — шифртекст (`cookies.py:470-471`).
   - `v10`: ключ получен из **жёстко заданного пароля `"peanuts"`** (Chromium `posix_key_provider.cc`: тег `"v10"`, комментарий «PBKDF2-HMAC-SHA1(1 iteration, key = "peanuts", salt = "saltysalt")», 16-байтовый ключ `fd 62 1f e5 a2 b4 02 53 9d fa 14 7c a9 27 27 78`).
   - `v11`: ключ из пароля, лежащего в хранилище секретов (Secret Service/GNOME Keyring/libsecret, KWallet): Chromium `freedesktop_secret_key_provider.cc`: тег `"v11"`, соль `"saltysalt"`, 1 итерация, ключ 128 бит, PBKDF2-HMAC-SHA1 (константы `:41-44`, вывод ключа `:911-920`).
3. **Деривация ключа**: `key = PBKDF2-HMAC-SHA1(password, salt="saltysalt", iterations=1, dkLen=16)` (yt-dlp `cookies.py:454-457`, комментарий ссылается на Chromium `os_crypt_linux.cc`).
4. **Шифр**: AES-128-**CBC**, **IV = 16 пробелов (0x20)** (`kFixedIvForAes128Cbc` в `encryptor.cc:39-42`; yt-dlp `initialization_vector=b' ' * 16`, `cookies.py:1044`), падинг PKCS#7 (yt-dlp `unpad_pkcs7`).
5. **Фолбэк пустого пароля**: если расшифровка не удалась, Chromium пробует ключ от пустого пароля (`PBKDF2("", "saltysalt", 1)` = `d0 d0 ec 9c 7d 77 d4 3a c5 41 87 fa 48 18 d1 7f`), см. `encryptor.cc:183-190` (ссылка на crbug.com/40055416); yt-dlp делает то же (`_empty_key`, `_decrypt_aes_cbc_multi(ciphertext, (v10_key, empty_key), …)`, `cookies.py:441-442, 475-477`).
6. **Хэш хоста (схема БД версии ≥ 24)**: Chromium `net/extras/sqlite/sqlite_persistent_cookie_store.cc`: «Version 24 adds a SHA256 hash of the domain value to front of the encrypted_value» (строки 217-218, `kCurrentVersionNumber = 24` на 320). При загрузке: после расшифровки проверяется, что открытый текст **начинается с `SHA256(host_key)`** (32 байта), иначе cookie отбрасывается; значение = остаток (`:1057-1064`). yt-dlp: `hash_prefix = meta_version >= 24` → `plaintext[32:]` без проверки хэша (`cookies.py:473-477, 1048-1049`). `host_key` берётся целиком, как хранится в БД (включая ведущую точку, например `.soundcloud.com`) — Chromium хэширует `domain` из записи; точное строковое представление в моём чтении не проверялось отдельно, **безопаснее проверять хэш необязательно, просто отбрасывать 32 байта**, как yt-dlp.
7. Результат декодировать как UTF-8.

Если версия не `v10`/`v11` (например нет префикса) — yt-dlp считает значение «other» и (для Linux) возвращает как есть / пропускает (`cookies.py:~486-492`, ветка «unsupported»; точный код ветки я не перечитывал).

### 5.3 Откуда взять пароль для `v11`

- Метка секрета: `"<Product> Safe Storage"` — в yt-dlp для Gnome: перебор всех элементов дефолтной коллекции и сравнение `item.get_label() == f'{browser_keyring_name} Safe Storage'` (`cookies.py:958-972`); `browser_keyring_name` = `Chrome`/`Chromium`/`Brave`/`Vivaldi`(=`Chrome`)/`Whale`, для Edge и Opera на Linux = `Chromium` (`cookies.py:275-285`).
- Chromium: «Chrome Safe Storage» c атрибутом `application=chrome`, и «Chromium Safe Storage» c `application=chromium` (`freedesktop_secret_key_provider.cc:164-169`).
- **Для Electron-приложений** на Linux имя метки/приложения зависит от приложения. Для macOS в исходниках Electron подтверждено: сервис `app_name + " Safe Storage"`, аккаунт `app_name` (`shell/browser/electron_browser_main_parts.cc:685-687`). Для Linux прямого подтверждения я **не нашёл** — [НЕ ПРОВЕРЕНО]. Практика: перебирать элементы Secret Service с меткой, оканчивающейся на `Safe Storage` (как yt-dlp).
- Бэкенд выбирается по окружению/флагу `--password-store=<basic|gnome-libsecret|kwallet|kwallet5|kwallet6>` (комментарий yt-dlp `cookies.py:976-980`; документация Electron safeStorage: https://github.com/electron/electron/blob/main/docs/api/safe-storage.md). При `basic_text` («hardcoded plaintext password») все cookie — `v10` (`cookies.py:989-991`; Electron docs: «items … will be unprotected as they are encrypted via hardcoded plaintext password»). На Hyprland (нет GNOME/KDE-сессии) Chromium/Electron часто выберет `basic` или потребует `--password-store`; **это нужно проверять на целевом приложении** — не выяснял.
- Замечание: в актуальном Chromium `main` старый sync-код `components/os_crypt/sync/...` перенесён/заменён async-провайдерами (`components/os_crypt/async/browser/*`; в каталоге `sync` GitHub-зеркала по запросу на 2026-12-04 ничего не было). Формат данных (v10/v11, PBKDF2 1 итерация, IV из пробелов) в константах async-кода сохранён и помечен как «duplicated from the sync backend».
- Windows (`v10` AES-GCM + DPAPI, `v20` app-bound) и macOS (1003 итерации) — вне задачи; yt-dlp `cookies.py:408-418, 506`.

### 5.4 Что делают готовые клиенты

MotlySCL (README) умеет автоимпорт cookie **Firefox/Zen/LibreWolf** (SQLite `moz_cookies`, открытый текст — в `desktop/src/ui` / `api/oauth_login.rs`), «1-click Browser Authorization» и вставку Cookie/cURL/JSON; yt-dlp/scdl принимают токен вручную (`--username oauth --password <token>`, `--auth-token`). Для Chromium-кук MotlySCL у себя импорт не заявляет — только OAuth через шлюз.

### 5.5 Безопасность

Токен — полноправный доступ к аккаунту. Хранить в Secret Service/keyring (rustcloud: «your sign-in token stays in your system's keychain», README), не логировать (в yt-dlp issue #15660 токен утёк в логе — комментарий удалён мейнтейнером, пользователю рекомендовано разлогиниться), маскировать при показе.

---

## 6. Рекомендации для cirrus

1. **Собственный тонкий клиент** `reqwest (rustls, http2, gzip, cookie store)` + `serde` для `api-v2`; крейты не брать (лучший — `rsoundcloud`, read-only, 1 автор). Модели сверять с `rsoundcloud`, lerboe/SoundCloud и ответами yt-dlp/NewPipe. Ограничить типы до нужных: Track, User, Playlist, Collection<T>, Transcoding.
2. **Режим доступа по умолчанию — неофициальный api-v2**: `client_id` скрейпить с `https://soundcloud.com/` (обход `<script src>` с конца, регэксп `client_id\s*:\s*"([0-9a-zA-Z]{32})"`, проверять все ассеты), кэшировать на диск; на 401/403 — один refresh и повтор; ручной ввод/override client_id в конфиге. Официальный API (Artist Pro, секрет, лимит 1500 stream/24ч, враждебное отношение к ad-free-клиентам) — только как опция «свой app», по образцу 7ito/soundcloud-tui.
3. **Логин**: основной — импорт `oauth_token` (вставка + импорт из cookie Firefox (plain) и Chromium/Electron (v10/v11 по §5.2)); заголовок `Authorization: OAuth <token>`; токен хранить в Secret Service; проверка токена `POST api-auth.soundcloud.com/connect/session`. Собственную форму логина/пароля не делать (yt-dlp закомментировал — требовалась reCAPTCHA/подпись, `YT:188-218`).
4. **Эндпоинты v1**: `/me`, `/me/library/all` (плейлисты/станции), `/stream` (лента; **не** `/me/stream`), `/users/{id}/track_likes`, `/users/{id}/playlists`, `/users/{id}/followings`, `/search/{tracks,users,playlists,albums}`, `/search/queries`, `/tracks/{id}/related` и `/stations/soundcloud:track-stations:{id}/tracks`. Пагинация только по `next_href` (дописывать `client_id`), `limit` умеренный (20–50, не 200).
5. **Аудио**: выбирать транскодинг в порядке `hls aac_160k` → `hls aac_96k` → `hls mp3` / `progressive mp3`; игнорировать `ctr-/cbc-encrypted-*`; `encrypted-hls` (AES-128) допускать позже; для `SNIP` — маркировать превью. Плейлисты — **fMP4/CMAF HLS** (EXT-X-MAP + .m4s): нужен fMP4-демуксер (symphonia `isomp4`+`aac`, либо ffmpeg/libmpv/GStreamer). Резолвить stream URL лениво (текущий + следующий для gapless), переразрешать при ошибке сегмента (TTL ≈ 2 ч по моему замеру).
6. **DRM**: детект по `protocol` с префиксом `ctr-`/`cbc-`; не обходить, не использовать Widevine-хаки. UX: значок и серый пункт, превью 30 с если `snipped`, «Открыть в браузере», авто-пропуск в очереди, понятная ошибка.
7. **Устойчивость к лимитам и антиботу**: единый `RateGate` (как sctui `send_gated`) с глобальной паузой на 429; читать `Retry-After`/`X-Ratelimit-Reset` если есть; иначе exp-backoff с джиттером; не ретраить на 403 с DataDome-тело/куки — показывать «заблокировано антиботом, попробуйте позже». Кэш метаданных и обложек. Держать cookie store (DataDome cookie). Заранее продумать запасной транспорт с TLS-имперсонацией — **только если** реально появится блокировка reqwest (у меня на 2026-12-04 не было).
8. **Условия**: не кэшировать аудио на диск постоянно (ToU запрещает постоянное хранение и офлайн; session-кэш допустим), без скачивания/stream-ripping, показывать атрибуцию (uploader, ссылка `permalink_url`, SoundCloud как источник), не смешивать с другими сервисами в одном плеере (для официального API). Для неофициального пути честно писать в README о риске и «unofficial».
9. **Linux/Hyprland**: аудио через cpal/PipeWire, MPRIS через `souvlaki`(zbus) (как в rustcloud), трей/hotkeys — через MPRIS и/или `hyprland` keybinds; не использовать WebKitGTK для логина без необходимости (rustcloud требует webkit для окна входа).
10. **Что проверить прототипом до архитектуры**: (а) поведение 401/429/403 на живом `oauth_token` пользователя; (б) наличие opus/progressive/`encrypted-hls` на разных треках; (в) какой Secret-Service бэкенд выбирает целевой Electron-клиент на Hyprland и как называется его метка `* Safe Storage`; (г) воспроизведение fMP4 HLS в выбранном декодере.

---

## 7. Приложение: важные ссылки

- Офиц. документация: https://developers.soundcloud.com/docs/api/guide ; https://developers.soundcloud.com/docs/api/rate-limits ; https://developers.soundcloud.com/docs/api/terms-of-use ; https://developers.soundcloud.com/docs/api/register-app
- Трекер API: https://github.com/soundcloud/api/issues (в т.ч. #625, #628, #630)
- yt-dlp SoundCloud: https://github.com/yt-dlp/yt-dlp/blob/2cae166fe498a2eddf93ce2b363cc171f40612ea/yt_dlp/extractor/soundcloud.py ; issues #15660, #16742, #17335, #18040
- yt-dlp cookies: https://github.com/yt-dlp/yt-dlp/blob/2cae166fe498a2eddf93ce2b363cc171f40612ea/yt_dlp/cookies.py
- NewPipeExtractor SoundCloud: https://github.com/TeamNewPipe/NewPipeExtractor/tree/8e4b1fb7e7b224a87c86cbde6829a35e0a2d8e7d/extractor/src/main/java/org/schabi/newpipe/extractor/services/soundcloud
- Chromium os_crypt (async): https://github.com/chromium/chromium/tree/main/components/os_crypt/async (файлы `browser/posix_key_provider.cc`, `browser/freedesktop_secret_key_provider.cc`, `common/encryptor.cc`); cookie store: https://github.com/chromium/chromium/blob/main/net/extras/sqlite/sqlite_persistent_cookie_store.cc ; Electron safeStorage: https://github.com/electron/electron/blob/main/docs/api/safe-storage.md ; Electron macOS Safe Storage name: https://github.com/electron/electron/blob/main/shell/browser/electron_browser_main_parts.cc
- Клиенты: sctui https://github.com/Illogicalll/sctui ; MotlySCL https://github.com/motly-suana/MotlySCL ; rustcloud https://github.com/dest4590/rustcloud ; cloudrs https://github.com/pablozr/cloudrs ; KittyTune https://github.com/alan7383/kittytune ; lerboe/SoundCloud https://github.com/lerboe/SoundCloud ; rsoundcloud https://github.com/barthofu/rsoundcloud ; soundcloud.py https://github.com/7x11x13/soundcloud.py

Методологические оговорки: страницы developers.soundcloud.com `rate-limits` и `register-app` я получил напрямую (curl) и прочитал; `guide` и `terms-of-use` — через инструмент WebFetch (краткое изложение моделью, цитаты могут быть не дословны). Все живые запросы к api-v2 — 15–20 анонимных GET с моего IP 2026-12-04, без токенов и без запросов записи. Случайно я один раз вызвал `gh api` с флагом `-f` без `-X GET` (это превратило запрос в POST на `repos/soundcloud/api/issues`); сервер отклонил его (422, нет title), ничего создано не было.
