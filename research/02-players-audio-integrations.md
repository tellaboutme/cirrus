# 02. Референс-плееры, аудио-стек, интеграции, IPC (cirrus)

Дата исследования: 2026-12-04. Платформа проверки: Arch Linux, mpv 0.42.0 (libmpv.so.2.6.0, `MPV_CLIENT_API_VERSION` = 2.6 в `/usr/include/mpv/client.h`), GStreamer 1.28.9, PipeWire.

Источники двух типов:
- **[src]** — я клонировал репозиторий / скачал crate с crates.io и читал исходники (даны ссылки на файлы).
- **[bench]** — мои собственные замеры на этой машине (методика в разделе 2.6). Это НЕ ноутбук Ryzen 5 4600H, поэтому важны относительные цифры, а не абсолютные.
- Всё, что я вывел сам (не прочитал), помечено **[вывод]**.

Даты «активность» = `pushed_at` / `last_activity_at` из GitHub/GitLab API на 2026-12-04.

---

## 1. Нативные Rust-плееры как референсы

### 1.1 Сводная таблица

| Проект | Репо | Активность / звёзды | UI | Аудио | MPRIS | Client/daemon |
|---|---|---|---|---|---|---|
| ncspot | [hrkfdn/ncspot](https://github.com/hrkfdn/ncspot) | 2026-12-03 / 6824 | TUI, cursive (crossterm) | librespot-playback (pulseaudio/alsa/rodio/portaudio backend) | свой, `zbus` 6 + tokio | нет; есть IPC unix-сокет для удалённого управления |
| spotify-player | [aome510/spotify-player](https://github.com/aome510/spotify-player) | 2026-11-17 / 7339 | TUI, ratatui + crossterm | librespot-playback (по умолчанию rodio-backend) | `souvlaki` 0.8.3 | режим `--daemon` (feature `daemon`), CLI-команды к запущенному экземпляру |
| psst | [jpochyla/psst](https://github.com/jpochyla/psst) | 2026-12-03 / 9527 | GUI, druid (форк автора) | свой `psst-core`: symphonia 0.5.4 + cpal 0.15.3 (опц. cubeb) | `souvlaki` 0.8.2 (`use_zbus`) | нет |
| termusic | [tramhao/termusic](https://github.com/tramhao/termusic) | 2026-11-27 / 2258 | TUI (клиент `termusic`) | 3 бэкенда: rusty (symphonia + rodio 0.23), GStreamer, **libmpv** (libmpv-sirno) | `souvlaki` 0.8.3 (`use_zbus`) | **да**: `termusic-server` + `termusic` (TUI) по gRPC |
| rmpc / rmpcd | [mierak/rmpc](https://github.com/mierak/rmpc) | 2026-11-27 / 3569 | TUI (ratatui-подобный) | нет — клиент MPD; плеер = MPD | `rmpcd`: свой на zbus 6.2 | **да**: MPD (плеер-демон) + `rmpcd` (демон интеграций) + `rmpc` (TUI) |
| euphonica | [htkhiem/euphonica](https://github.com/htkhiem/euphonica) | 2026-11-28 / 918 | GTK4 + libadwaita | MPD (может поднять свой) | `mpris-server` 0.8.1 | MPD + «run in background» через XDG portal |
| amberol | [gitlab World/amberol](https://gitlab.gnome.org/World/amberol) | 2026-11-26 | GTK4 + libadwaita | GStreamer (`gstreamer-play`) | `mpris-server` 0.8 | нет; фон через XDG Background portal (`ashpd`) |
| kew (C) | [ravachol/kew](https://github.com/ravachol/kew) | 2026-11-26 / 3231 | TUI | C (не Rust) | «desktop integration» | нет |

Про «gelly»: репозиторий по именам `sidit77/gelly` и т.п. на GitHub не нашёл (404) — не использую.

### 1.2 ncspot

- Cargo: `cursive` UI, `librespot-playback` 0.8, `zbus 6` (`default-features=false`, features `tokio`,`service`), `tokio` с `rt-multi-thread`, `notify-rust` как фича, `reqwest 0.13`. Фичи по умолчанию: `share_clipboard, pulseaudio_backend, mpris, notify, crossterm_backend` — [Cargo.toml](https://github.com/hrkfdn/ncspot/blob/HEAD/Cargo.toml) **[src]**.
- **Очередь**: [src/queue.rs](https://github.com/hrkfdn/ncspot/blob/HEAD/src/queue.rs). Структура `Queue { queue: Arc<RwLock<Vec<Playable>>>, random_order: RwLock<Option<Vec<usize>>>, current_track: RwLock<Option<usize>>, ... }`. Комментарий в коде: `queue` — «raw data», не меняется при shuffle/repeat; `random_order` — «playback order as indices into queue». Т.е. shuffle = отдельная **перестановка индексов**, а не перемешивание самого списка. `RepeatSetting { None, RepeatPlaylist, RepeatTrack }`. Состояние очереди (`queue`, `current_track`, `random_order`) сохраняется в `cfg.state().queuestate` и восстанавливается при старте.
- **Кэш**: опции `audio_cache` (bool) и `audio_cache_size` (MiB, `Option<u32>`) в [config.rs](https://github.com/hrkfdn/ncspot/blob/HEAD/src/config.rs); значение передаётся в `librespot` `Cache::new(..., size_limit)` как `size * 1048576` ([spotify.rs](https://github.com/hrkfdn/ncspot/blob/HEAD/src/spotify.rs)). Т.е. лимит размера аудио-кэша реализован внутри librespot, документирован в [doc/users.md](https://github.com/hrkfdn/ncspot/blob/HEAD/doc/users.md) («Maximum size of audio cache in MiB»).
- **MPRIS**: [src/mpris.rs](https://github.com/hrkfdn/ncspot/blob/HEAD/src/mpris.rs) (576 строк) — собственная реализация на `#[zbus::interface]`, запускается как задача на общем tokio-рантайме (`ASYNC_RUNTIME.spawn`), команды в неё идут через `mpsc::unbounded_channel`. Имя шины `instance_bus_name()` (инстанс-специфичное).
- **IPC**: [src/ipc.rs](https://github.com/hrkfdn/ncspot/blob/HEAD/src/ipc.rs) — `tokio::net::UnixListener`, при старте проверяет, жив ли старый сокет (`is_open_socket`), удаляет при выходе. «IPC socket for remote control» в README.
- **Уведомления**: `notify-rust` (feature `notify`), вызывается из `Queue` при смене трека, формат настраивается (`notification_format`).
- **Футпринт**: [doc/resource_footprint.md](https://github.com/hrkfdn/ncspot/blob/HEAD/doc/resource_footprint.md): ncspot 22.1 MiB private / 46.2 MiB total vs Spotify 407 MiB private / 1000 MiB total (`ps_mem`, во время воспроизведения). **[src]**
- Урок: shuffle как перестановка индексов + сериализация очереди на диск; unix-сокет для внешнего управления; один рантайм на всё.

### 1.3 spotify-player

- Cargo: [spotify_player/Cargo.toml](https://github.com/aome510/spotify-player/blob/HEAD/spotify_player/Cargo.toml): `ratatui 0.30`, `crossterm 0.29`, `librespot-* 0.8`, `souvlaki 0.8.3` (feature `media-control`, по умолчанию вкл.; тянет `winit`/`windows` для не-Linux), `notify-rust` (feature `notify`), `daemonize` (feature `daemon`, **выключена по умолчанию**), `ratatui-image` (обложки; sixel/pixelate).
- **Daemon**: README «Daemon»: сборка с `--features daemon`, запуск `spotify_player -d`; не поддерживается на Windows; требует streaming + audio backend. Это не разделение «UI-процесс ↔ демон» (демон = тот же бинарь без TUI). CLI-подкоманды (`spotify_player playback ...`) общаются с запущенным экземпляром по **UDP на 127.0.0.1** (`std::net::UdpSocket`/`tokio::net::UdpSocket` в [cli/handlers.rs](https://github.com/aome510/spotify-player/blob/HEAD/spotify_player/src/cli/handlers.rs)). **[src]**
- **Кэш**: в [docs/config.md](https://github.com/aome510/spotify-player/blob/HEAD/docs/config.md): `enable_cover_image_cache` (default true), `audio_cache` (default **false**), `normalization` (default false); лимита размера в конфиге не нашёл.
- **MPRIS через souvlaki**: [media_control.rs](https://github.com/aome510/spotify-player/blob/HEAD/spotify_player/src/media_control.rs) — отдельный поток с `loop { update_control_metadata(); thread::sleep(1s) }`. Комментарий автора: refresh «should be no less than 1s to avoid overloading linux dbus handler provided by the souvlaki library, which only handles an event every 1s». То есть **souvlaki-мост + поллинг раз в секунду** — анти-паттерн для нашего «ноль CPU в простое».
- Модель shuffle/repeat: делегирована Spotify Connect (в `state/player.rs` просто копируется `shuffle_state` из ответа API) — для SoundCloud неактуально.

### 1.4 psst

- [psst-gui/Cargo.toml](https://github.com/jpochyla/psst/blob/HEAD/psst-gui/Cargo.toml): `druid` (git-форк), `souvlaki 0.8.2` с `default-features=false, features=["use_zbus"]`, `lru`, `threadpool`, `ureq 3`, `crossbeam-channel`. Ядро: [psst-core/Cargo.toml](https://github.com/jpochyla/psst/blob/HEAD/psst-core/Cargo.toml): `cpal 0.15.3` (опц.), `symphonia 0.5.4` (ogg), без tokio — на потоках и `crossbeam`.
- **Очередь**: [psst-core/src/player/queue.rs](https://github.com/jpochyla/psst/blob/HEAD/psst-core/src/player/queue.rs): `Queue { items, user_items, position, user_items_position, positions: Vec<usize>, behavior }`, `QueueBehavior { Sequential, Random, LoopTrack, LoopAll }`. `positions` — предвычисленный порядок (`compute_positions()`), `user_items` — отдельная пользовательская очередь «играть следующим» поверх основной. **[src]**
- **Плеер**: [player/mod.rs](https://github.com/jpochyla/psst/blob/HEAD/psst-core/src/player/mod.rs) — собственный автомат команд/событий; `preload()` следующего трека в отдельном `thread::spawn` — реализация gapless вручную.
- **Кэш**: [psst-core/src/cache.rs](https://github.com/jpochyla/psst/blob/HEAD/psst-core/src/cache.rs) — каталоги `track/`, `episode/`, `audio/`, `key/` в базовой директории; ограничения размера в этом файле не нашёл. Картинки: `LruCache` на **256 элементов в RAM** ([psst-gui/src/webapi/cache.rs](https://github.com/jpochyla/psst/blob/HEAD/psst-gui/src/webapi/cache.rs), `IMAGE_CACHE_SIZE = 256`).
- Урок: ручной пайплайн (symphonia + cpal) реален и живёт, но работает только потому, что Spotify отдаёт один формат (Ogg Vorbis); для HLS fMP4 он не показатель.

### 1.5 termusic (server/client по gRPC) — главный референс по архитектуре

- Workspace `members = ["lib", "playback", "server", "tui"]`, версия 0.13.2, edition 2024 ([Cargo.toml](https://github.com/tramhao/termusic/blob/HEAD/Cargo.toml)). **[src]**
- **Протокол**: `.proto`-файлы в [lib/proto](https://github.com/tramhao/termusic/tree/HEAD/lib/proto): `player.proto` (ChangeRunningState, SkipNext, SkipPrevious, GetProgress, ChangeVolume, ChangeSpeed, ToggleGapless, Seek), `queue.proto` (GetPlaylist, PlaySpecific, ChangeLoopMode, AddToPlaylist, RemoveFromPlaylist, SwapTracks, ShufflePlaylist, SortPlaylist), `server.proto` (Info, ReloadConfig, QuitServer), `stream.proto` (`rpc SubscribeServerUpdates(Empty) returns (stream StreamUpdates)`).
- **Push-события**: `StreamUpdates { oneof: missed_events, volume_changed, speed_changed, play_state_changed, track_changed, gapless_changed, playlist_changed, progress_changed }`. Есть `UpdateMissedEvents` («like a Lagged error from tokio-stream») — клиент знает, что пропустил события, и перезапрашивает полное состояние. Это хороший паттерн для cirrus.
- **Транспорт**: tonic, Unix Domain Socket на unix ([server/src/server.rs](https://github.com/tramhao/termusic/blob/HEAD/server/src/server.rs) `uds_stream`) либо TCP; путь по умолчанию `std::env::temp_dir().join("termusic.socket")` с TODO «maybe include user id» ([lib/src/config/v2/server/mod.rs](https://github.com/tramhao/termusic/blob/HEAD/lib/src/config/v2/server/mod.rs)) — т.е. **/tmp/termusic.socket**, чего делать не надо: используем `$XDG_RUNTIME_DIR`. Сервер считает активные подключения (`ActiveConnectionData`) — основа для «выйти, когда клиентов нет».
- **Режимы повтора**: `LoopMode { Track, Playlist (default), Random, PlaylistOnce }` — shuffle слит с repeat в один enum (менее гибко, чем отдельные флаги).
- **Аудио-бэкенды** ([playback/Cargo.toml](https://github.com/tramhao/termusic/blob/HEAD/playback/Cargo.toml)): `rusty` (default: `symphonia 0.6`, `rodio 0.23`, `stream-download 0.24`, `symphonia-adapter-libopus` опц.), `gst` (`gstreamer`), `mpv` (`libmpv-sirno 2.0.2-fork.1`). В mpv-бэкенде [backends/mpv/mod.rs](https://github.com/tramhao/termusic/blob/HEAD/playback/src/backends/mpv/mod.rs) `set_property("vo","null")`, `volume`, `speed`, `gapless-audio` yes/no; управление через канал + отдельный поток событий mpv. В README таблица поддерживаемых контейнеров/кодеков по бэкендам: `Opus` в rusty требует feature `rusty-libopus` (системная libopus).
- **MPRIS**: `souvlaki 0.8.3` с `use_zbus`; обложка для MPRIS пишется в файл `termusic-cover.EXT` (README, таблица файлов).
- **Discord RPC**: [playback/src/discord.rs](https://github.com/tramhao/termusic/blob/HEAD/playback/src/discord.rs): `discord-rich-presence 1.1.0`, **обычный `std::thread` + `mpsc::channel`**, команды `Update/Resume/Pause/Stop`; включается/выключается на лету при перезагрузке конфига.
- Урок: архитектура «демон с аудио+MPRIS+Discord, UI подключается позже и может отвалиться» уже работает в продакшене; её схема push-событий — шаблон для cirrus. Минусы: gRPC (tonic+prost+protobuf-compiler, tokio multi-thread) — тяжёлая зависимость для нашей задачи.

### 1.6 rmpc / rmpcd

- Workspace: `rmpc` (TUI), `rmpcd` (демон), `rmpc-mpd`, `rmpc-shared` ([Cargo workspace](https://github.com/mierak/rmpc)). README rmpcd: «A companion MPD client to rmpc intended to run as a daemon»; помечен **«very early stages, not ready for daily use»**. Фичи: Lua-конфиг, **MPRIS server**, idle inhibition во время воспроизведения, плагины (Last.fm, Notify, Lyrics, Discord rich presence, ...). **[src]**
- `rmpcd`: `#[tokio::main]`, `zbus 6.2 (default-features=false, features=[tokio, proxy, service])`, MPRIS в [rmpcd/src/mpris/](https://github.com/mierak/rmpc/tree/HEAD/rmpcd/src/mpris) (root/player/tracklist/metadata/seek). Урок: «интеграции — отдельный процесс-плагин-хост рядом с плеером»; для cirrus проще держать их внутри демона.

### 1.7 euphonica и amberol (GTK)

- euphonica ([README](https://github.com/htkhiem/euphonica)): GTK4+libadwaita, зависимости из Cargo.toml: `mpris-server 0.8.1`, `libsecret 0.9`, `ashpd 0.10.2`, `pipewire`, `libblur`; заявлено «Flatpak-friendly run-in-background», «LRU-cached album art (cut disk reads and RAM)», «MPD passwords stored in login keyring». Настройка `run_in_background` в `preferences/integrations.rs` вызывает `update_xdg_background_request`.
- amberol ([Cargo.toml](https://gitlab.gnome.org/World/amberol/-/blob/main/Cargo.toml)): `gtk4 0.11`, `gstreamer-play`, `mpris-server 0.8`, `lofty`, `ashpd` (feature `background`). [src/audio/player.rs](https://gitlab.gnome.org/World/amberol/-/blob/main/src/audio/player.rs): `RepeatMode { Consecutive, RepeatAll, RepeatOne }`; shuffle = `ShuffleListModel` (GTK) + флаг `shuffled`; есть `CoverCache`; фон через `ApplicationHoldGuard` (`background_hold`) при включённой настройке `background-play`.
- Урок: GTK-приложения «прячутся в фон», удерживая процесс; для нас важно ровно обратное — **UI-процесс должен реально завершаться**, а не «висеть скрытым» (GTK/Qt/webview-процесс скрытым всё равно держит 50-150 MiB).

### 1.8 kew (C)

README: [ravachol/kew](https://github.com/ravachol/kew) — gapless, replay gain, crossfade (experimental), «desktop integration», Discord статус opt-in. Не Rust; полезно лишь как список фич (auto-resume — «Auto-Resume» в списке).

### 1.9 Общие выводы по разделу 1 (для cirrus)

1. **Очередь**: хранить «сырой список» + отдельный `play_order: Vec<usize>` (ncspot, psst) + отдельную «user queue / play next» (psst). Repeat и shuffle — **ортогональные** флаги (amberol/ncspot/psst; termusic слил в один enum — хуже для MPRIS, у которого `LoopStatus` и `Shuffle` отдельные).
2. **Персистентность** очереди и позиции на диск (ncspot `queuestate`) — нужна, т.к. демон может быть перезапущен.
3. **Daemon/UI**: единственный готовый Rust-референс с настоящим разделением — termusic (gRPC по UDS, server-streaming событий, `missed_events`). Берём идею, но не gRPC.
4. **Кэш аудио с лимитом в MiB** есть в ncspot (через librespot) — свой LRU по размеру нужно писать самим, у mpv такого нет (см. 2.1).
5. **souvlaki** во всех TUI-плеерах — де-факто стандарт, но у него проблема простоя (см. 3.2 — замер).
6. Все сравнимые проекты используют `notify-rust` для уведомлений и вешают MPRIS на zbus.

---

## 2. Аудио-стек

### 2.1 Кандидаты

**(a) libmpv** через Rust-обёртку.

| Crate | Версия | Обновлён | Заметки |
|---|---|---|---|
| [libmpv2](https://crates.io/crates/libmpv2) (репо [kohsine/libmpv-rs](https://github.com/kohsine/libmpv-rs)) | 7.0.1 | 2026-11-07 | 143k загрузок; README: «Libmpv version 2.0 (mpv version 0.35.0) is the minimum required»; sys-крейт `libmpv2-sys 4.0.1` с **pregenerated bindings** (bindgen опциональна); CHANGELOG за 2026 содержит фиксы (use-after-free и гонки в wakeup/render callback — 6.0.0). Линкуется с `libmpv.so` (на Arch сейчас `libmpv.so.2`, API 2.6). |
| [libmpv-sirno](https://crates.io/crates/libmpv-sirno) | 2.0.2-fork.1 | 2022-12-28 | заброшен, но его использует termusic |
| [libmpv](https://crates.io/crates/libmpv) | 2.0.1 | 2020-09-29 | заброшен |
| `libmpv-rs` как имя | — | — | отдельного крейта с таким именем в моём запросе к crates.io нет (ответ не `crate`) |

**Вывод [src]:** из обёрток живая — только **libmpv2** (kohsine). Подтверждение API-совместимости с 0.42: это тонкая обёртка над C API (`client.h`, MPV_CLIENT_API_VERSION 2.x), мажорный номер `libmpv.so.2` не менялся (на этой системе установлен 2.6 при mpv 0.42.0). Я не компилировал libmpv2 против 0.42 — **не проверено**.

**(b) Свой пайплайн**: `symphonia 0.6.1` (2026-08-13) + `rodio 0.23.0` (2026-10-11) / `cpal 0.18.2` (2026-08-16) + HLS-фетчер (`m3u8-rs 6.0.1`, `hls_m3u8 0.7.0`, `stream-download 0.25.1`).

**(c) GStreamer**: `gstreamer 0.25.4` (gstreamer-rs, gitlab) + `playbin3` + `hlsdemux2`.

### 2.2 Сравнение

| Критерий | (a) libmpv (libmpv2) | (b) symphonia + rodio/cpal + свой HLS | (c) GStreamer (playbin3) |
|---|---|---|---|
| HLS (m3u8, fMP4/TS AAC, Opus) | через ffmpeg `hls` demuxer; в man mpv: «HLS prefetching depends on the demuxer cache settings and is on by default», выбор варианта `--hls-bitrate=<no\|min\|max\|rate>` (default `max`). **[bench]** Мои тестовые потоки (AAC 160k fMP4, AAC 160k TS, Opus 64k fMP4) играли без настроек. | Нужно писать самим: m3u8-rs/hls_m3u8 парсят плейлист; `stream-download` — **не** HLS (README: HTTP-загрузка с seek по Range, bounded/adaptive storage). Сегментный fetch + склейка = свой код. | `hlsdemux2` в `adaptivedemux2` (gst-plugins-good), rank primary+1 — [docs](https://gstreamer.freedesktop.org/documentation/adaptivedemux2/hlsdemux2.html); `gst-launch playbin3 uri=...m3u8` по документации. **[bench]** оба моих HLS-потока играли. |
| fMP4 в symphonia | — | Открытые issues symphonia по `isomp4`: [#601](https://github.com/pdeljanov/Symphonia/issues/601) (fMP4 duration = 0), [#586](https://github.com/pdeljanov/Symphonia/issues/586) (fMP4 reader хранит каждый moof навсегда: неограниченная память на live), [#583](https://github.com/pdeljanov/Symphonia/issues/583), [#559](https://github.com/pdeljanov/Symphonia/issues/559), [#582](https://github.com/pdeljanov/Symphonia/issues/582) — паники на битом fMP4. Для AAC-LC в README: «Great», gapless «No»; **Opus-декодер в symphonia: статус «-» (не готов)**, termusic берёт `symphonia-adapter-libopus` (системная libopus). | ffmpeg/libav в составе (`avdec_aac`, rank primary; `opusdec`) |
| Gapless | `--gapless-audio=<no\|yes\|weak>`, default `weak` (man mpv); у плейлиста `--prefetch-playlist` (default no; HLS префетчится сам). Для нашего случая треков из разных источников лучше `yes` + фиксированные `--audio-samplerate/--audio-format` (см. цитату man: иначе ресэмплинг к формату первого трека). | symphonia: AAC-LC и MP4-demuxer gapless «No», MP3 «Yes». Свой preload следующего (как psst — `preload()` в потоке). | `about-to-finish` сигнал playbin3 («You can set the uri... to make sure that playback continues», вызывается из streaming-потока); `instant-uri` (с 1.22). |
| Seek внутри HLS | штатный `seek` в ffmpeg hls (VOD). При отказе — перезапуск `loadfile <url> replace -1 start=<pos>` (опции `loadfile` в man). **[вывод]** | Сами: пересчёт сегмента по сумме `EXTINF`, затем seek внутри fMP4 (в symphonia с багами выше). | штатный seek playbin3/hlsdemux2. |
| Re-resolve протухшего URL | Событие `end-file` с `reason=error` (в libmpv2: `Event::EndFile(reason)`), демон резолвит заново и делает `loadfile ... start=pos`. **[вывод]** | Полный контроль: ловим HTTP 401/403 на сегменте → повтор. | сообщение ERROR на bus + `souphttpsrc` http-код → пересоздать URI. **[вывод]** |
| ReplayGain / loudness | `--replaygain=track\|album`, `--replaygain-fallback=<dB>` («gain if no tags»; у SoundCloud тегов нет → можно задать фиксированный пред-гейн). Динамическая нормализация — через `--af=lavfi=[loudnorm...]` / `dynaudnorm`. | Писать самим (EBU R128 крейт `ebur128`), либо считать оффлайн. | `rgvolume` (ReplayGain, нужны теги), `audiodynamic`; в **установленных** у меня плагинах нет loudnorm-аналога (проверил `gst-inspect-1.0`). |
| Дисковый кэш с лимитом | `--cache-on-disk` — это **временный append-only файл демуксера, удаляется при закрытии** (man mpv); persistent LRU-кэша между треками нет, лимит `--demuxer-max-bytes` применяется только к метаданным в этом режиме. Для лимитированного кэша нужен свой слой (качать трек в файл / раздавать через `file://`). | Свой слой (stream-download имеет `BoundedStorageProvider` — circular buffer, и `adaptive`/temp-storage). | `ring-buffer-max-size` у playbin3 (default 0 = выкл.), `buffer-size`, `buffer-duration`; персистентного кэша нет. |
| Equalizer | `--af=lavfi=[equalizer=...]` или `superequalizer`; цена замерена ниже. | Свой биквад-каскад (rodio/своё) | `equalizer-10bands` / `equalizer-nbands` (есть в системе, rank none = подключать вручную) |
| PipeWire | `--ao=pipewire` (man: опции `--pipewire-buffer`, `--pipewire-remote`, `--pipewire-volume-mode`), `--audio-client-name`. | cpal 0.18 (бэкенд ALSA/PulseAudio-совместимый слой; PipeWire через pipewire-pulse/ALSA-плагин **[вывод]**) | `pipewiresink` (есть, rank none → задавать `audio-sink` явно) |
| Зависимости / бинарь | `libmpv.so.2` системная (тянет ffmpeg, libplacebo, vulkan и т.д.; RSS 55 MiB даже в idle, см. ниже); в Rust-коде крошечно | чистый Rust, нет системных C-библиотек (кроме libopus при Opus и alsa) | `libgstreamer` + плагины (системные), gstreamer-rs bindings; сборка заметно тяжелее |
| Надёжность | зрелый ffmpeg-демуксер, устойчив к «кривым» HLS | зависит от открытых багов fMP4 в symphonia | зрелый, но много состояний/сообщений bus |
| Поддержка обёртки | libmpv2: 2026-11-07 | rodio/symphonia/cpal активны | gstreamer-rs: 0.25.4 (2026-09-21), 14M загрузок |

### 2.3 Реальные примеры использования
- termusic поддерживает все три варианта (rusty / gst / mpv) в одном проекте — [playback/Cargo.toml](https://github.com/tramhao/termusic/blob/HEAD/playback/Cargo.toml). Их README ведёт таблицу поддержки форматов: Opus в rusty только с `rusty-libopus` (+ системная libopus).
- ncspot/spotify-player/psst — свои пайплайны, но на единственном форматe (Vorbis).
- amberol — GStreamer (`gstreamer-play`).

### 2.4 Механика mpv, важная для cirrus (из `man mpv` 0.42, **[src]**)
- Дефолты (из `mpv --list-options`): `--demuxer-max-bytes` = **150 MiB**, `--demuxer-max-back-bytes` = 50 MiB, `--cache-secs` = 3 600 000, `--demuxer-readahead-secs` = 1, `--audio-buffer` = 0.2 s. Для сетевого потока кэш включается автоматически (`--cache=auto`). Для 160-kbps аудио 150 MiB — это ~2 часа, то есть **демуксер без ограничений может держать трек целиком в RAM** → задавать `--demuxer-max-bytes` в единицы MiB.
- `--idle=yes` — mpv не выходит без файла. `--audio-display=no`, `--vid=no`, `--ytdl=no`, `--load-scripts=no`, `--osc=no` — отключить всё лишнее для embedded-режима (termusic ставит `vo=null`).
- `--gapless-audio`, `--prefetch-playlist`, `--replaygain*` — см. таблицу.

### 2.5 Seek/expiry и устойчивость
- У нас подписанные URL: демон хранит `track_id` + «как резолвить» и при `end-file(reason=error)` либо ошибке открытия сегмента заново получает transcoding URL и делает `loadfile ... start=<last_pos>`. Для (b) это естественно (мы владеем фетчером); для (a)/(c) — на уровне событий плеера. **[вывод]**
- spotify-player/psst/ncspot эту проблему не решают (у них не истекающие URL), прямых референсов нет.

### 2.6 Собственные замеры (mpv 0.42.0 и GStreamer 1.28.9) **[bench]**

Методика: локальный HTTP-сервер (`python3 -m http.server`) отдаёт синусоиду+шум 240 с в виде: MP3 128k (progressive), HLS AAC 160k fMP4, HLS AAC 160k MPEG-TS, HLS Opus 64k fMP4 (ffmpeg, сегменты по 10 с). Плеер играет в PipeWire с `volume=0`; через 6 с после старта 30 с меряется `utime+stime` из `/proc/<pid>/stat`; RSS/PSS/private — `/proc/<pid>/status`, `smaps_rollup`. Флаги mpv «tuned»: `--vid=no --audio-display=no --ytdl=no --load-scripts=no --osc=no --load-stats-overlay=no --load-console=no --demuxer-max-bytes=4MiB --demuxer-max-back-bytes=1MiB`. Один прогон на конфигурацию, повтор базовой конфигурации дал 2.40 / 2.57 / 2.43 % → **шум порядка ±0.5–1 п.п.**; разница в 1 п.п. недостоверна. Процент — от одного ядра.

| Конфигурация | CPU, % ядра | RSS, MiB | PSS, MiB | Private, MiB | Потоков |
|---|---|---|---|---|---|
| mpv `--idle`, файл не загружен | 0.00 | 55 | 32 | 27 | 12 |
| mpv, **на паузе** (HLS AAC, tuned) | **0.00** | 78 | 53 | 48 | 16 |
| mpv, MP3 128k, без тюнинга | 2.73 | 89 | 58 | 52 | 17 |
| mpv, HLS AAC fMP4, без тюнинга | 2.90 | 87 | 56 | 50 | 17 |
| mpv, HLS AAC TS, без тюнинга | 3.13 | 99 | 68 | 62 | 17 |
| mpv, HLS Opus fMP4, без тюнинга | 3.20 | 83 | 53 | 47 | 17 |
| mpv, HLS AAC fMP4, tuned | 2.4–2.6 | 71 | 43–48 | 37–44 | 13 |
| то же, `--ao=null` (без вывода в PipeWire) | 1.20 | 68 | 42 | 36 | 11 |
| tuned + `lavfi=[loudnorm=I=-14:TP=-1:LRA=11]` | **4.9–5.3** | 96 | 68–73 | 62–68 | 25 |
| tuned + `lavfi=[dynaudnorm]` | 1.4–1.5 | 82–83 | 54–60 | 48–56 | 25 |
| tuned + 3×`equalizer` (lavfi) | 2.9 | 72 | 44 | 38 | 25 |
| tuned + 10×`equalizer` (lavfi) | 3.2 | 72 | 49 | 45 | 25 |
| tuned + `superequalizer` (4 полосы) | 1.7 | 73 | 50 | 46 | 25 |
| GStreamer playbin3, HLS AAC fMP4 | 2.8 | 64 | 40 | 35 | 15 |
| GStreamer playbin3, HLS Opus fMP4 | 3.0 | 34 | 19 | 18 | 15 |
| GStreamer playbin3, MP3 128k | 2.2 | 28 | 15 | 14 | 12 |

Интерпретация (аккуратно, шум большой):
- «~1% CPU» из вашего ТЗ у меня **не воспроизвёлся**: на этой машине играющий mpv даёт 2.4–3.2% ядра; значительная часть (≈1.2 п.п.) приходится на вывод в PipeWire (`--ao=null`: 1.2%). **[bench]**
- **На паузе mpv = 0.00%** CPU, и в idle без файла 0.00%. Это важнее «играющих» цифр для сценария Dota: пауза/стоп не будят процесс.
- `loudnorm` — единственный фильтр, который явно заметен: +2.5 п.п. CPU и +25 MiB RSS (он двухпроходный/с look-ahead, **[вывод]**); любой `--af=lavfi` добавляет потоки (13 → 25) и ~10-25 MiB RSS. `dynaudnorm` и эквалайзеры в пределах шума по CPU.
- GStreamer по RSS легче mpv (28–64 MiB против 71–99 MiB) на моей машине, CPU сравним. Объяснение по причине не проверял (mpv тянет больше библиотек: ffmpeg + libplacebo и т.д. — **[вывод]**, но idle-RSS mpv 55 MiB это подтверждает).
- Эти замеры — холодный синтетический трафик на `127.0.0.1`; реальные TLS-сегменты SoundCloud добавят CPU/RAM на сеть. Замеров для своего пайплайна (b) я не делал.

### 2.7 Рекомендация по аудио

**Основной вариант: libmpv через `libmpv2` 7.0.1**, с жёстким тюнингом (`vid=no`, `ytdl=no`, `load-scripts=no`, `demuxer-max-bytes` ≈ 4–8 MiB, `gapless-audio=yes` + фиксированные samplerate/format, `ao=pipewire`, `audio-client-name=cirrus`). Причины:
1. HLS (AAC fMP4/TS, Opus) и MP3 работают из коробки на зрелом ffmpeg-демуксере; в Rust-экосистеме HLS+fMP4+Opus собрать самим — реальный объём работы + открытые баги symphonia в fMP4.
2. Seek, gapless, ReplayGain/af, PipeWire — готовы; у termusic это один из трёх рабочих бэкендов.
3. Пауза/idle = 0% CPU (замер).
4. Минусы: системная зависимость `libmpv.so.2` (на Arch — норма), RSS 70–100 MiB пока играет (в простое без файла 55 MiB), нет персистентного кэша с лимитом.

**Нормализация громкости**: по умолчанию не включать `loudnorm` в реальном времени (самый дорогой фильтр в замере). Варианты: (1) `--replaygain-fallback=<dB>` фиксированный пред-гейн; (2) `dynaudnorm` (в замере в пределах шума); (3) опция «Normalize» выключена по умолчанию, включается пользователем. **[вывод]**

**Эквалайзер**: `--af=lavfi=[equalizer=...]` цепочкой биквадов — в замере ≈ шум (3.2% против 2.4–2.9%), добавляет ~12 потоков; включать только когда пользователь включил EQ (менять через property `af` на лету).

**Кэш**: свой слой в демоне — качать прогрессивный MP3 или собранные сегменты в `~/.cache/cirrus/audio/` с LRU по размеру (аналог `audio_cache_size` в ncspot), отдавать mpv `file://`. HLS-кэширование — только если нужно офлайн.

**Запасной вариант**: GStreamer (`gstreamer-rs`) — легче по RSS в замере, `hlsdemux2` из коробки, EQ `equalizer-10bands`; но нет loudnorm-аналога и сборка/зависимости тяжелее; `libmpv2` проще для API управления. Свой пайплайн (b) — отложить: слишком рискованный по fMP4/Opus.

---

## 3. Интеграции (крейты)

### 3.1 Discord Rich Presence

| | discord-rich-presence | discord-presence | discord-sdk (Embark) | свой IPC |
|---|---|---|---|---|
| Версия / дата | [1.1.0](https://crates.io/crates/discord-rich-presence), 2026-01-26, 855k загрузок | [3.2.0](https://crates.io/crates/discord-presence), 2026-01-20, 116k | [0.4.0](https://crates.io/crates/discord-sdk), 2024-12-17; репо **archived** (GitHub API: `archived: true`) | — |
| Рантайм | нет, блокирующий `UnixStream`; зависимости: log, serde, serde_json, serde_repr, thiserror, uuid 0.8 | `crossbeam-channel`, `parking_lot`, `quork`, serde*; свой поток | async (tokio) — не рассматриваем | любой |
| Потоки | не создаёт; вызовы блокирующие, мы держим свой поток (как termusic) | создаёт свой поток-клиент | — | — |
| Поддержка полей (в исходниках 1.1.0) | `ActivityType { Playing=0, Listening=2, Watching=3, Competing=5 }`, `StatusDisplayType { Name, State, Details }`, `.details_url/.state_url`, `Assets::large_image/large_url/large_text/small_*`, `buttons(Vec<Button>)`, `Timestamps` | аналогично (не детально проверял) | — | любое |

**Вывод:** `discord-rich-presence 1.1.0` — самый простой и легкий: нет рантайма, поддерживает Listening + status_display_type + URL-поля. **[src]** ([activity.rs](https://github.com/vionya/discord-rich-presence/blob/HEAD/src/activity.rs)).

**Что говорит Discord** (docs, [gateway-events → Activity](https://docs.discord.com/developers/events/gateway-events)): `type` 2 = Listening; `status_display_type` 0/1/2 = Name/State/Details (пример: Details → «Listening to Never Gonna Give You Up»); `timestamps.start/end` в мс (с обоими — полоса прогресса для Listening/Watching); `details_url`, `state_url`, `assets.large_url`; **внешние картинки**: `large_image` может быть `mp:...`, а при отправке — просто публичный URL (в gateway остаётся `mp:`); кнопки: ≤ 2, `label` 1–32, `url` 1–512 символов; лимит «5 обновлений за 20 секунд».

**Поиск сокета** (исходник [ipc_unix.rs](https://github.com/vionya/discord-rich-presence/blob/HEAD/src/ipc_unix.rs)): базовые каталоги из `XDG_RUNTIME_DIR, TMPDIR, TMP, TEMP`, подпути `"", app/com.discordapp.Discord/, app/dev.vencord.Vesktop/, .flatpak/com.discordapp.Discord/xdg-run/, .flatpak/dev.vencord.Vesktop/xdg-run/, snap.discord-canary/, snap.discord/`, имена `discord-ipc-0..9`. То есть и flatpak Discord, и **flatpak Vesktop** (`$XDG_RUNTIME_DIR/app/dev.vencord.Vesktop/discord-ipc-N`) перебираются автоматически.

**Что я увидел на вашей машине [bench/env]:**
- Vesktop установлен как flatpak (`dev.vencord.Vesktop 1.6.9`). `flatpak info --show-permissions`: filesystems = `xdg-download; xdg-pictures:ro; xdg-videos:ro; xdg-run/pipewire-0; xdg-run/speech-dispatcher; xdg-config/vesktop/themes:ro; ~/.steam` — **`xdg-run/arRPC`/`discord-ipc` в разрешениях нет**. В `/run/user/1000/app/dev.vencord.Vesktop/` лежат только временные файлы Chromium (`.org.chromium.Chromium.*`), сокета `discord-ipc-N` там нет.
- Поэтому у вас работает пользовательский сервис `discord-ipc-bridge.service` (`~/.local/bin/discord-ipc-bridge`): слушает `/run/user/1000/discord-ipc-0` на хосте и на каждое соединение делает `nsenter` в sandbox Vesktop и пробрасывает в его `discord-ipc-N` (в самом скрипте комментарий: «BetterSoundCloud (host AppImage) can't see the sandbox's private XDG_RUNTIME_DIR»). Значит cirrus с `discord-rich-presence` найдёт `$XDG_RUNTIME_DIR/discord-ipc-0` — **сработает как есть**, но только при запущенном bridge. Альтернатива (не проверял): выдать Vesktop доступ к `xdg-run/` через `flatpak override` — **[не проверено]**.
- Наш Application ID нужно зарегистрировать в Discord Developer Portal (в termusic зашит свой `APP_ID`, [discord.rs](https://github.com/tramhao/termusic/blob/HEAD/playback/src/discord.rs)).

**Рекомендация:** `discord-rich-presence` 1.1.0, один выделенный `std::thread` в демоне с `mpsc::Receiver` (блокирующий `recv()`, 0 пробуждений в простое), троттлинг обновлений ≥ 4–5 с; реконнект при `IPCNotFound`/`BrokenPipe` с backoff 15–30 с и **только пока включён пункт «Discord» и Discord запущен** (проверять наличие файла сокета, не спамить connect). `type=Listening`, `status_display_type=Details` (в статусе виден заголовок трека), `timestamps` start/end для прогресс-бара, `large_image` = URL обложки SoundCloud (внешний), `buttons` ≤ 2 (ссылка на трек). Свой IPC не нужен: формат — фрейм (opcode u32 LE, length u32 LE, JSON) поверх unix-сокета, но крейт уже делает это без зависимостей-рантаймов.

### 3.2 MPRIS

| | mpris-server | souvlaki | mpris-player |
|---|---|---|---|
| Версия / дата | [0.11.0](https://crates.io/crates/mpris-server), 2026-10-26 | [0.9.3](https://crates.io/crates/souvlaki), 2026-10-27 | [0.6.3](https://crates.io/crates/mpris-player), 2023-11-12 (заброшен) |
| Основа | `zbus 6.0`, `async-channel`, `futures-channel`, `serde`, `trait-variant`; feature `tokio` → `zbus/tokio` (по умолчанию — async-io внутри zbus) | default feature `use_dbus` (libdbus, C-библиотека, `dbus`+`dbus-crossroads`); альтернатива `use_zbus` (`zbus 5.15`, `pollster`) | `dbus 0.6.5`, `glib 0.15` — тянет GLib/libdbus |
| Модель | async трейты `PlayerInterface` / `LocalPlayerInterface`, `Server::new(...)`, `server.run()`, `properties_changed(...)`, `emit(Signal)` | синхронный `MediaControls::attach(handler)`, `set_metadata`, `set_playback`, `set_volume` — кросс-платформа | — |
| Потоки | сам не создаёт (кроме внутренних zbus) | **свой поток** на `attach()` | — |
| Mutiplatform | только MPRIS | Linux/macOS/Windows | Linux |

**Критическая находка [bench + src] — idle-пробуждения:** в исходнике souvlaki 0.9.3 ([zbus.rs](https://docs.rs/crate/souvlaki/0.9.3/source/src/platform/mpris/zbus.rs), `loop { if let Ok(event) = event_channel.recv_timeout(Duration::from_millis(10)) {...} }`) поток просыпается каждые 10 мс; в `dbus`-бэкенде тот же цикл плюс `conn.process(Duration::from_millis(1000))` (команды доходят с задержкой до ~1 с — именно поэтому spotify-player ставит свой 1-секундный poll). Я собрал минимальный тест (крейты souvlaki 0.9.3 `use_zbus` и mpris-server 0.11.0 на `async-io::block_on`, 10 с в простое, сумма `voluntary_ctxt_switches` по всем потокам):

| Крейт | Пробуждений / с в простое | Потоков в процессе |
|---|---|---|
| souvlaki 0.9.3 (`use_zbus`) | **100.7** | 5 |
| mpris-server 0.11.0 (async-io) | **0.1** | 4 |

Т.е. souvlaki даёт ~100 пробуждений в секунду постоянно — ровно то, чего нужно избегать при требовании «ноль CPU в скрытом состоянии». **mpris-server** не опрашивает ничего и спит на сокете D-Bus.

Про runtime: `mpris-server` на zbus 6 — работает с любым рантаймом; для tokio включается feature `tokio`. ncspot запускает zbus-MPRIS как задачу на tokio ([mpris.rs](https://github.com/hrkfdn/ncspot/blob/HEAD/src/mpris.rs)); `ksni` README в примере использует `#[tokio::main(flavor = "current_thread")]`. Я не тестировал mpris-server с tokio `current_thread` отдельно — **[не проверено]**, но в моём тесте он спокойно работал на `async-io::block_on` в одном потоке.

**Предупреждение о версиях zbus:** `ksni 0.3.8` → zbus 5; `souvlaki 0.9.3` → zbus 5.15; `mpris-server 0.11`, `notify-rust 4.19`, `oo7 0.7.3`, `secret-service 6.0` → zbus 6; `keyring 4.2` (через `zbus-secret-service-keyring-store 1.0.1`) → `secret-service 5` + zbus 5. Итог: в дереве зависимостей будут **две мажорные версии zbus**, если брать разные крейты. README ksni предупреждает о [z-galaxy/zbus#526](https://github.com/z-galaxy/zbus/issues/526): паника в рантайме, если один крейт включает `zbus/tokio`, а другой нет и запускает zbus в собственном executor-е (типично при «blocking» API над async). Совет самого ksni: либо оставить tokio (если уверены), либо `default-features=false, features=["async-io"]` — «runtime-agnostic and works seamlessly even if your main application is running on top of Tokio».

**Рекомендация:** `mpris-server 0.11` напрямую (демон — единственный владелец `org.mpris.MediaPlayer2.cirrus`). Не использовать souvlaki (idle-пробуждения, нет нужды в кросс-платформе).

### 3.3 Медиа-клавиши на Hyprland

- Hyprland не обрабатывает медиа-клавиши сам: wiki ([binds/flags.md](https://github.com/hyprwm/hyprland-wiki/blob/HEAD/content/configuring/core/binds/flags.md), актуальный Lua-синтаксис) биндит `XF86AudioPlay/Prev/Next` на `playerctl play-pause / previous / next` с флагом `locked = true` (работает при блокировке), комментарий «Requires playerctl». **[src]**
- В вашем `~/.config/hypr/modules/binds.lua` то же: `XF86AudioNext` → `playerctl next`, `XF86AudioPrev` → `playerctl previous`, `XF86AudioPlay` → `ryoku-media play-pause`. `playerctl` установлен (`/usr/bin/playerctl`). Т.е. MPRIS — стандартный путь; ничего, кроме MPRIS-сервера, cirrus делать не нужно. Прямая привязка клавиш (global shortcuts portal) не требуется.
- Важно: `playerctl` без `-p` выбирает «активный» плеер среди MPRIS-имён; у вас может быть несколько (браузер, Vesktop). Для cirrus: корректный `PlaybackStatus`, `CanControl=true`, `CanGoNext/Previous`, имя шины `org.mpris.MediaPlayer2.cirrus` (без инстансного суффикса, как делает ncspot, если один экземпляр). **[вывод]**

### 3.4 Tray (StatusNotifierItem)

| | ksni | tray-icon (Tauri) |
|---|---|---|
| Версия | [0.3.8](https://crates.io/crates/ksni), 2026-11-26, 2.9M загрузок | [0.28.0](https://crates.io/crates/tray-icon), 2026-12-03 |
| Реализация | чистый SNI по D-Bus, `zbus 5` | default feature `libappindicator` (GTK3 + libappindicator + `muda/gtk3`); есть feature `ksni` (`ksni 0.3.6` + `muda-snapshot`) |
| Рантайм | default feature `tokio` (`tokio rt,macros` + `zbus/tokio`); альтернатива `async-io`; feature **`blocking`** — «non-async API» | нужен GTK main loop при default-фиче |
| Лицензия | Unlicense | MIT/Apache |

Вывод: `ksni` без GTK. Для нашего демона подойдёт `ksni` 0.3 с features `["blocking"]` + `async-io` (или tokio, если демон на tokio и версии zbus согласованы). Меню (Play/Pause, Next, Prev, Open UI, Quit) собирается декларативно через `Tray::menu()`. На Hyprland нужен хост SNI (waybar `tray` модуль / quickshell и т.п.) — это внешний предусловие. Tray — это **часть демона**; UI-процесс по клику на иконку запускается/активируется демоном (`spawn cirrus-ui`).

### 3.5 Уведомления

`notify-rust` [4.19.0](https://crates.io/crates/notify-rust) (2026-11-08, 22M загрузок): default feature `z` = `zbus 6` + `serde` + `async` (`zbus/default-rt`); `d` (libdbus) опционально; `images` — через `image` crate (тянет много); `tokio`/`z-with-tokio` для tokio. Так как zbus уже в дереве через mpris-server, `notify-rust` с `z` не добавляет C-зависимостей, но подтягивает `futures-lite`, `serde`. Альтернатива «raw zbus» — один вызов `org.freedesktop.Notifications.Notify`: экономит зависимость и позволяет переиспользовать единственное соединение; для cirrus уведомления редки (смена трека, опционально), оба варианта по CPU равны. **Рекомендация:** `notify-rust` с `default-features = false, features = ["z"]` (как у ncspot: `default-features=false`), либо вызвать `Notify` через уже существующее zbus-соединение демона, если хотим минимум зависимостей. ncspot/spotify-player делают так же (notify-rust).

### 3.6 Секреты

| | keyring | oo7 | secret-service |
|---|---|---|---|
| Версия | [4.2.0](https://crates.io/crates/keyring), 2026-08-29, 45M загрузок | [0.7.3](https://crates.io/crates/oo7), 2026-11-21, 4.7M | [6.0.0](https://crates.io/crates/secret-service), 2026-11-22, 31M |
| Linux-бэкенд | v1-фича по умолчанию → `zbus-secret-service-keyring-store` 1.0.1 (→ `secret-service 5` + zbus 5, крипто `crypto-rust`); `dbus-secret-service-keyring-store` (libdbus, `vendored`) — опционально; `linux-keyutils` | чистый zbus 6, свой клиент Secret Service; features: `tokio` (default) или `async-std`; `native_crypto` (RustCrypto) по умолчанию или `openssl_crypto`; тянет `ashpd` (portal secret) | zbus 6 (`zruntime`), features `rt-tokio`/`rt-default`, `crypto-rust`/`crypto-openssl` |
| API | sync, очень простой (`Entry::new(service,user).set_password`), но в 4.x README подчёркивает «keyring-core» экосистему — для приложений рекомендуют линковаться на `keyring-core` + конкретный store | async | async |
| Нужен ли libdbus | нет при default `v1` (zbus-store) | нет | нет |

Замечание: описание оо7 — часть `linux-credentials` (GNOME-ориентированная org), поддерживает и file-backend/portal (внутренняя информация из Cargo зависимостей: `ashpd`, `endi`, …). Тут подробно не копал.

**Рекомендация:** `keyring` 4.x со стандартным `v1` (sync API, чистый zbus-store, **без libdbus**; нужно держать в голове, что store внутри — отдельный zbus 5) — самый простой для хранения 2-3 строк (OAuth-токены SoundCloud). Если хотим единый zbus 6 в дереве и async — `secret-service 6` / `oo7`. Токены читаются один раз при старте демона; в простое никакой активности. Обязателен fallback (зашифрованный файл или «не сохранять»), если `org.freedesktop.secrets` недоступен. **[вывод]**

---

## 4. IPC демон ↔ UI

| Вариант | Плюсы | Минусы |
|---|---|---|
| Unix-сокет + свой протокол (serde + [postcard](https://crates.io/crates/postcard) / JSON lines) | минимум зависимостей; полный контроль (push-события, backpressure, бинарные обложки); сокет в `$XDG_RUNTIME_DIR/cirrus.sock`, права 0700; ncspot ([ipc.rs](https://github.com/hrkfdn/ncspot/blob/HEAD/src/ipc.rs)) делает то же на `UnixListener` | свою версионность/совместимость нужно вести самим |
| D-Bus (zbus), расширение интерфейса `org.cirrus.Player` | zbus уже в дереве (MPRIS); сигналы PropertiesChanged из коробки; **D-Bus-активация демона** по имени (`.service`-файл) — UI может «просто вызвать» демон; интроспекция/`busctl`/`gdbus` для отладки | типизация через variants; большие бинарные данные (обложки, списки на сотни треков) неудобны; шина = ещё один процесс-посредник и мелкая задержка; event-stream без backpressure |
| gRPC (как termusic) | готовые схемы, server-streaming | tonic + prost + protoc + tokio multi-thread — тяжёлые зависимости; /tmp сокет у termusic (плохо) |

Данные по сериализации (crates.io API, 2026-12-04): `postcard` 1.2.0, обновлён 2026-11-29, 109M загрузок, репо активно (pushed 2026-11-29); `bincode` 3.0.0 (2025-12-16) — README репозитория сообщает о переезде на sourcehut и заявляет принципиальный отказ от GitHub (AI-интеграция) — **это де-факто «тихая» пересадка проекта**; для новой кодовой базы `postcard` безопаснее по поддержке. **[src]**

**Рекомендация:** гибрид — **MPRIS по D-Bus** для внешнего мира (медиа-клавиши, виджеты), а для UI ↔ демон — **unix-сокет `$XDG_RUNTIME_DIR/cirrus/ctl.sock`** с кадрированием (u32 length-prefix) и сообщениями `serde` + `postcard`:
- `Request` (команды/запросы состояния) → `Response`;
- `Subscribe` → односторонний поток `Event { TrackChanged, PlayState, Position(throttled), QueueChanged, Volume, ... }` по модели termusic `StreamUpdates` + `MissedEvents` (если подписчик отстал — послать «resync»);
- позиция воспроизведения **не пушится** постоянно: UI сам считает `position = base + now - t0` пока `playing`, демон шлёт `Seeked`/`PlayState` — демон не просыпается ради тика прогресс-бара. **[вывод]**
- версия протокола в handshake; UI-процесс запускается при открытии окна и **завершается при закрытии**; демон помнит очередь/позицию (как ncspot `queuestate`).
D-Bus-активация демона (`org.cirrus.Daemon.service`) — опциональный удобный способ «запустить демон при первом обращении»; можно добавить позже.

---

## Рекомендации для cirrus

1. **Архитектура**: `cirrus-daemon` (аудио + очередь + MPRIS + Discord + tray + уведомления + секреты + кэш) и `cirrus-ui` (запускается по требованию, реально завершается при закрытии). Референс — termusic (server/TUI, push-события, `MissedEvents`), но транспорт — unix-сокет + postcard, не gRPC.
2. **Аудио**: `libmpv2` 7.0.1 (`libmpv.so.2`), embedded-режим: `vid=no, ytdl=no, load-scripts=no, osc=no, demuxer-max-bytes≈4–8MiB, demuxer-max-back-bytes≈1MiB, gapless-audio=yes, ao=pipewire, audio-client-name=cirrus, idle=yes`. На паузе/в простое mpv у меня 0.00% CPU. Fallback-вариант — GStreamer (легче по RSS в замере). Свой пайплайн (symphonia+HLS) — не брать: fMP4-баги symphonia (#601, #586, #583, #559, #582) и неготовый Opus-декодер.
3. **Нормализация/EQ**: `loudnorm` в реальном времени не включать по умолчанию (+2.5 п.п. CPU, +25 MiB в замере); использовать `dynaudnorm` или `replaygain-fallback` пред-гейн; EQ — `af=lavfi=[equalizer=...]`, подключать только когда включён пользователем (любой `af` добавляет ~12 потоков).
4. **Re-resolve URL**: демон хранит `track_id`; на `end-file(reason=error)` или ошибке открытия — резолв заново и `loadfile <url> replace -1 start=<pos>`.
5. **Кэш**: собственный LRU-кэш аудио с лимитом в MiB (ncspot: `audio_cache`/`audio_cache_size`), LRU в RAM для миниатюр (psst: 256 элементов) + дисковый кэш обложек/метаданных; у mpv `cache-on-disk` — временный и удаляется при закрытии, не подходит как постоянный кэш.
6. **Очередь**: `Vec<Track>` + `play_order: Vec<usize>` (shuffle) + отдельный `user_queue` (play next); независимые `repeat {off,all,one}` и `shuffle`; сохранять на диск (ncspot, psst, amberol).
7. **MPRIS**: `mpris-server` 0.11 (не souvlaki: 100 пробуждений/с в простое по моему замеру, против 0.1/с). Медиа-клавиши Hyprland идут через `playerctl` → MPRIS (wiki Hyprland + ваш `binds.lua`).
8. **Discord**: `discord-rich-presence` 1.1.0 в выделенном `std::thread` с `mpsc::recv()`; `Listening`, `status_display_type=Details`, `timestamps start/end`, внешний `large_image` URL, ≤ 2 кнопки, троттлинг ≥ 4–5 с; учитывать, что у вас Vesktop во flatpak и сокет в хосте обеспечивает `discord-ipc-bridge.service`; сокет-проверку делать до connect, без постоянных реконнектов.
9. **Tray**: `ksni` 0.3 (`blocking` или `async-io`), без GTK; **Уведомления**: `notify-rust` (`z`, без `images`) или прямой zbus-вызов; **Секреты**: `keyring` 4.x (`v1`, без libdbus) либо `secret-service 6`/`oo7` — зависит от выбранной версии zbus.
10. **Версии zbus**: свести к одной мажорной (ksni 0.3 → zbus 5, mpris-server/notify-rust/oo7/secret-service → zbus 6): проверить `cargo tree -d`; помнить о zbus#526 (смешивание `zbus/tokio` и не-tokio crate-ов) — безопаснее `async-io`-фичи везде **или** tokio везде.
11. **Не делать**: webview/GTK/Qt в демоне; поллинг позиции для MPRIS (отдавать `Position` по запросу из `Instant`); постоянные таймеры в простое; сокет в `/tmp` (как у termusic) — только `$XDG_RUNTIME_DIR`.

### Что не проверено
- Совместимость `libmpv2` 7.0.1 на практике с mpv 0.42 (не собирал).
- Поведение mpv/ffmpeg при истечении подписанных URL сегментов (нужен реальный SoundCloud).
- Замеры на ноутбуке Ryzen 5 4600H и во время Dota 2; реальные TLS-сегменты; пайплайн (b) не замерялся.
- Работа mpris-server на tokio `current_thread`.
- Альтернативный способ дать Vesktop flatpak доступ к IPC-сокету без bridge.
