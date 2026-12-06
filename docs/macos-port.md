# Prompt: port cirrus to macOS

Paste everything below the line into a coding agent (Claude Code etc.) opened in the root of
this repository on the Mac.

---

You are porting **cirrus** to macOS. cirrus is a native SoundCloud desktop client written in
Rust. Today it runs only on Linux (Arch + Hyprland). Your goal is that it builds, installs and is
pleasant to use on macOS (Apple Silicon first, Intel if it is cheap), **without breaking Linux**.
The person you work for is not a programmer: explain in plain words, in the language they write
to you in, and don't ask them technical questions you can answer yourself. Work autonomously
until it is done.

## Read first

- `PROMPT.md`: the original product brief.
- `docs/architecture.md`, `docs/design.md`, `docs/plan.md`.
- `docs/progress.md`: the journal; the newest entries are the most accurate. Add your own
  entries as you go.

Hard project rule: **minimal CPU and RAM**. The owner plays games while music plays. There is
no polling, timers only when needed, and nothing heavy in the background. Keep it so on macOS.

## Layout

The Cargo workspace lives in `crates/`:

- **`cirrus`**: the window (Slint, winit, software renderer).
  - It starts the daemon if it is not running, using `setsid -f` in `crates/cirrus/src/daemon.rs`.
- **`cirrusd`**: the headless daemon. It plays the music and owns MPRIS, the tray,
  notifications and Discord.
  - It is also a CLI: `cirrusd ctl …` and `cirrusd login --import-bsc`.
  - When started without a terminal it logs to `$XDG_STATE_HOME/cirrus/cirrusd.log`.
- **`cirrus-core`**: the SoundCloud api-v2 client.
  - Login storage: `keystore.rs`, using Secret Service.
  - Login renewal: `auth.rs`, a JWT plus a refresh token.
  - Cookie import from the BetterSoundCloud Electron app: `bsc_import.rs`.
- **`cirrus-player`**: the libmpv2 audio engine.
- **`cirrus-integrations`**:
  - MPRIS (`mpris-server`/zbus), tray (`ksni`), notifications (`notify-rust`), Discord RPC.
- **`cirrus-proto`**: IPC types and framing over a Unix socket.
  - The socket is `$XDG_RUNTIME_DIR/cirrus.sock`, falling back to the temp dir.
- **DRM-only SoundCloud tracks** fall back to the same recording on YouTube.
  - The code is our own client in `crates/cirrusd/src/youtube.rs`, with yt-dlp as the slow path.

## What is Linux-only and needs a macOS path

Gate each item with `#[cfg(target_os = "macos")]` and `#[cfg(target_os = "linux")]`, or with
target-specific `[target.'cfg(...)'.dependencies]` in Cargo.toml. Keep Linux behaviour
identical.

1. **Login storage.**
   - `secret-service` exists only on Linux.
   - On macOS use the Keychain, through the `security-framework` crate or the `keyring` crate
     with its apple-native feature.
   - Keep the same "kinds": the token, `soundcloud-refresh` and so on.
2. **BetterSoundCloud cookie import.**
   - On macOS the cookie DB is `~/Library/Application Support/BetterSoundCloud/Cookies`.
     `dirs::config_dir()` already points there; verify it.
   - Chromium on macOS encrypts cookies as `v10`:
     - The key is PBKDF2-HMAC-SHA1 of the Keychain item "BetterSoundCloud Safe Storage" (or
       "Electron Safe Storage"; check what exists), salt `saltysalt`, **1003 iterations**, 16 bytes.
     - The cipher is AES-128-CBC with an IV of 16 spaces.
     - Newer Chromium prefixes the plaintext with a 32-byte SHA-256 of the host. Handle both.
   - Also consider whether the friend uses BetterSoundCloud at all. If not, add a login that
     works without it:
     - The simplest is to let the user paste the `oauth_token` cookie value from a browser where
       they are logged in to soundcloud.com, with a short in-app instruction.
     - Better, if feasible: open soundcloud.com sign-in in a system webview (`wry`) and read the
       `oauth_token` and `oauth_refresh_token` cookies after sign-in.
   - Login renewal in `auth.rs` also needs the refresh token. Keep it working.
3. **Starting the daemon.**
   - macOS has no `setsid` binary. Use `libc::setsid()` in a `pre_exec`, or double-fork.
   - The daemon must survive the window closing.
4. **Paths.**
   - The log goes to `~/Library/Logs/cirrus/cirrusd.log`.
   - The cache stays in `dirs::cache_dir()`.
   - Socket: `$TMPDIR` is per-user on macOS, which is fine. Watch the 104-byte limit on
     `sun_path`.
5. **Media keys and "Now Playing".**
   - MPRIS is replaced by `MPRemoteCommandCenter` plus `MPNowPlayingInfoCenter`:
     - Commands: play/pause, next, previous, seek.
     - Info: title, artist, artwork, duration, position.
   - Use the `objc2-media-player` crate or `souvlaki`.
   - The daemon then needs an NSApplication run loop on the main thread, or at least a
     CFRunLoop. Design this carefully, because today the daemon is a tokio `LocalSet` on the
     main thread.
6. **Tray.**
   - `ksni` is replaced by a menu-bar item: `tray-icon` plus `muda`, or objc2 NSStatusItem.
   - Same menu as Linux: show/hide the window, play/pause, next, previous, quit.
   - The menu bar also needs the main-thread run loop from item 5; solve both together.
7. **Notifications.** `notify-rust` works on macOS without `z-with-tokio`; check its features.
   Notifications are off by default anyway.
8. **Discord RPC.** The IPC socket is `$TMPDIR/discord-ipc-0`. `discord.rs` already looks at
   `TMPDIR`; verify it with the Discord app running.
9. **Audio (libmpv).**
   - Install with `brew install mpv`.
   - Make `libmpv2-sys` find `/opt/homebrew/lib`, through a `build.rs` or
     `LIBRARY_PATH`/`DYLD_LIBRARY_PATH`. For the bundled .app, ship or point to the dylib
     properly.
   - Check the mpv options in `crates/cirrus-player/src/engine.rs` on CoreAudio:
     - `audio-client-name` is PulseAudio-only. Harmless, but verify.
     - Keep `audio-samplerate`/`audio-stream-silence`.
   - Make sure there are no clicks and no slow starts.
10. **Window.**
    - Slint with winit works on macOS. Check HiDPI/Retina, the software renderer's speed at
      Retina sizes, keyboard shortcuts (⌘ instead of Ctrl where natural), and the title bar.
    - The app_id/Hyprland rule is irrelevant on macOS.
11. **YouTube fallback.** It needs `yt-dlp` (`brew install yt-dlp`) only for the slow path. It is
    off if yt-dlp is missing; keep it so.

## Packaging

- Make `cirrus.app`:
  - `Info.plist`, bundle id `app.cirrus` or similar.
  - Icon from `assets/` as `.icns`.
  - Both binaries inside `Contents/MacOS`.
  - `LSUIElement` is not needed for the window app.
- Bundling libmpv: either bundle it with its dylibs (`dylibbundler`) or document
  `brew install mpv`. A bundle that just works is better for a non-technical user.
- Add a `scripts/macos-bundle.sh`.
- Optionally add a GitHub Actions workflow on `macos-14` that builds the .app and uploads a
  zip, so the friend can download builds.
- No paid Apple signing. Ad-hoc sign it with `codesign -s -`. Tell the user how to allow it the
  first time: Settings → Privacy & Security → "Open Anyway", or `xattr -dr com.apple.quarantine`.

## Rules

- Don't break Linux. Before finishing, `cargo check --workspace` must still pass, and
  `cargo clippy --workspace --all-targets` must be clean on macOS. Cross-checking Linux from
  the Mac with `--target x86_64-unknown-linux-gnu` is a nice-to-have if the toolchain allows.
- Run `cargo test --workspace` and keep the tests passing.
- Do not bypass DRM (Widevine) or anti-bot captchas. That is a project decision.
- UI follows `docs/design.md`: minimalist, Inter font, lilac accent. No extra text badges.
- Small focused commits on a branch, for example `macos`. Open a pull request into `master`
  at the end, so the owner can merge it.
- Verify by running the real app: log in, play a track, pause and seek, use the media keys,
  check the menu-bar item and Discord. Write in `docs/progress.md` what was verified and what
  was not.
