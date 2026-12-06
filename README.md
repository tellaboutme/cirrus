<p align="center"><img src="docs/readme/icon.png" width="96" alt=""></p>

<h1 align="center">cirrus</h1>

<p align="center">
A native SoundCloud player for Linux.<br>
Uses about 15× less memory than an Electron client and close to 0 % CPU on pause.
</p>

<p align="center">
<img alt="Linux" src="https://img.shields.io/badge/Linux-supported-b5a0c8">
<img alt="macOS" src="https://img.shields.io/badge/macOS-in%20progress-6b6776">
<img alt="Rust" src="https://img.shields.io/badge/Rust-2024-b5a0c8">
<img alt="License" src="https://img.shields.io/badge/license-MIT-6b6776">
</p>

<p align="center"><a href="README.ru.md">Русская версия</a></p>

![Feed](docs/screens/phase7-feed.png)

## Why

The official site and Electron wrappers keep a whole browser running while music plays. On a
gaming machine that browser costs 1.5 GB of RAM and a third of a CPU core.

cirrus is two small native programs:

- **`cirrusd`** plays the music and runs in the background (≈ 90 MB).
- **`cirrus`** is the window. It only exists while it is open: closing it frees its memory,
  and the music keeps playing.

## Numbers

![Resource usage](docs/readme/resources.svg)

| | cirrus | BetterSoundCloud (Electron) |
|---|---|---|
| RAM, playing, window closed | **89 MB** RSS (62 MB PSS) | ~1.5 GB |
| RAM, playing, window open | **136 MB** RSS (96 MB PSS) | ~1.5 GB |
| CPU, playing | **2.4 %** of one core | ~30 % |
| CPU, paused | **0.00 %** (1.8 wakeups/s) | — |
| GPU | not used (software rendering, never wakes a discrete GPU) | Chromium GPU process |
| Window opens in | **70–190 ms** | seconds |
| Track starts in | **0.2–0.8 s** (SoundCloud), 0.5–3 s (YouTube fallback) | — |
| Install size | 43 MB (two binaries) + libmpv | a full Chromium |

The numbers above were measured on a Ryzen 5 4600H laptop (Arch Linux, Hyprland, PipeWire)
with a release build. `scripts/measure.sh` measures them again, and the full history is in
[docs/perf.md](docs/perf.md). Nearly all of the 2 % CPU while playing is audio decoding and
output inside mpv.

Some of the details that keep it light:

- No polling and no timers in the background. The daemon sleeps until mpv or a command wakes it.
- The playback position is read on demand and is never streamed.
- While paused, the audio device is released after 45 s. Until then it stays open, so Bluetooth
  speakers don't fall asleep between tracks.
- Animations tick only while they run.

## Features

- **Pages:** feed (with or without reposts), likes, library, playlists, albums, artist pages,
  stations and search.
- **Waveforms:** every track row shows its waveform, drawn pixel-exact, and the playing row
  shows progress on it.
- **Tracks SoundCloud won't play** (DRM-only, previews, region blocks):
  - cirrus looks for an open upload of the same recording on SoundCloud. If there is none, it
    plays it from YouTube, matched by title and duration.
  - No DRM is bypassed.
  - A run of unavailable tracks folds into a single "N unavailable" line.
- **Queue:** shuffle, repeat, and autoplay of related tracks when the queue runs out.
- **Desktop integration:**
  - Media keys and `playerctl` through MPRIS.
  - A tray icon. Clicking it shows or hides the window.
  - Discord Rich Presence: the track and artist, with plays and likes on hover.
  - Optional notifications.
- **Keyboard:** Space pauses, the arrows seek.
- **Languages:** English and Russian, picked from the system locale.
- **Layout:** works in any window size, including tiling window managers.
- **Login:** renews itself. The SoundCloud web login lasts 24 h, and cirrus refreshes it the
  way the site does.

<table>
<tr>
<td><img src="docs/screens/phase7-artist.png" alt="Artist page"></td>
<td><img src="docs/screens/phase5-playlist.png" alt="Playlist"></td>
</tr>
<tr>
<td><img src="docs/screens/phase7-stations.png" alt="Stations"></td>
<td><img src="docs/screens/phase7-artist-narrow.png" alt="Narrow window"></td>
</tr>
</table>

## Install (Linux)

### Requirements

- **Rust 1.89+** (edition 2024), to build.
- **mpv**: cirrus uses `libmpv` for audio.
- **A Secret Service keyring** (GNOME Keyring or KWallet), where the login is stored.
- **Optional:** `yt-dlp`, as a slow-path fallback for YouTube.

The package names for those requirements on common distributions:

```sh
# Arch
sudo pacman -S --needed rust mpv sqlite gnome-keyring
# Debian / Ubuntu
sudo apt install cargo libmpv-dev libsqlite3-dev gnome-keyring
# Fedora
sudo dnf install cargo mpv-libs-devel sqlite-devel gnome-keyring
```

### Build and install

```sh
git clone https://github.com/tellaboutme/cirrus
cd cirrus
cargo build --release
install -Dm755 target/release/cirrus target/release/cirrusd -t ~/.local/bin/
install -Dm644 packaging/cirrus.desktop -t ~/.local/share/applications/
for s in 16 24 32 48 64 128 256 512; do
  install -Dm644 assets/icon/png/cirrus-$s.png ~/.local/share/icons/hicolor/${s}x${s}/apps/cirrus.png
done
```

### Log in

cirrus uses your normal SoundCloud web login. There are two ways to give it to cirrus.

**If you use the BetterSoundCloud desktop app:** take the login from it.

```sh
cirrusd login --import-bsc
```

**Without BetterSoundCloud:**

1. Open soundcloud.com in a browser where you are logged in.
2. Open DevTools → Application → Cookies and copy the value of `oauth_token`.
3. Paste it into the command below and press Ctrl-D:

```sh
cirrusd login --paste
```

The login is kept in your system keyring and renews itself. To sign out, run `cirrusd logout`.

### Run

Start **cirrus** from your app launcher, or run `cirrus` in a terminal. The window starts the
daemon on its own. Closing the window keeps the music playing; quit from the tray menu.

## Command line

```sh
cirrusd ctl toggle        # play / pause
cirrusd ctl next | prev
cirrusd ctl volume 40
cirrusd ctl status        # what is playing
cirrusd ctl quit          # stop the daemon
```

Media keys work out of the box through MPRIS. So does
`playerctl --player=cirrus play-pause`.

## Files

| What | Where |
|---|---|
| Settings | `~/.config/cirrus/settings.toml` |
| Cache (covers, waveforms, YouTube audio, max 400 MB) | `~/.cache/cirrus/` |
| Daemon log | `~/.local/state/cirrus/cirrusd.log` |
| Login | system keyring (application `cirrus`, kinds `soundcloud-oauth` and `soundcloud-refresh`) |

If a track starts slowly or gets skipped, the daemon log says why: look for `slow start` lines.

## Limitations

- **Linux only for now.** A macOS port is being worked on. If you have a Mac and a coding agent,
  [docs/macos-port.md](docs/macos-port.md) is a ready-made brief for one.
- **Liking, reposting and following** need SoundCloud's official API. You connect your own API
  app with `cirrusd login --app <client_id>`, and the secret is read from stdin. SoundCloud
  only gives API apps to Artist Pro accounts, so most people get a read-only client.
- **DRM-only tracks** are never decrypted. They play from an open copy if one exists.
- cirrus uses the same private API as soundcloud.com, and SoundCloud can change it at any time.

## How it works

```
cirrus (window, Slint, on demand) ──unix socket──► cirrusd (daemon, always)
                                                    ├─ libmpv: audio
                                                    ├─ SoundCloud api-v2 client, stream URL resolver
                                                    ├─ YouTube fallback: own client, parallel ranged download
                                                    └─ MPRIS, tray, notifications, Discord RPC
```

| Crate | Role |
|---|---|
| `cirrus` | The window: Slint with winit and the software renderer |
| `cirrusd` | The daemon, plus the `login` / `ctl` command line |
| `cirrus-core` | The SoundCloud api-v2 client, login and its renewal, settings, disk cache |
| `cirrus-player` | The libmpv engine: one event thread, no polling |
| `cirrus-integrations` | MPRIS, tray, notifications, Discord |
| `cirrus-proto` | The IPC messages, length-prefixed postcard over a Unix socket |

Design notes are in [docs/architecture.md](docs/architecture.md) and
[docs/design.md](docs/design.md). The development journal is [docs/progress.md](docs/progress.md).

## Development

```sh
cargo test --workspace
cargo clippy --workspace --all-targets
RUST_LOG=info cargo run --release --bin cirrusd   # daemon in the foreground, logs to the terminal
```

## License

MIT. See [LICENSE](LICENSE). cirrus is not affiliated with SoundCloud.
