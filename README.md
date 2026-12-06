# cirrus

A lightweight native SoundCloud client in Rust (Slint UI and an mpv-based daemon). It is built to
use almost no CPU or RAM while music plays.

- Linux: supported (Arch, Wayland/Hyprland tested).
- macOS: not yet. See [docs/macos-port.md](docs/macos-port.md), a ready-made prompt for a coding
  agent that ports it.

## Build (Linux)

```sh
# dependencies: rust, mpv (libmpv), optionally yt-dlp
cargo build --release
install -Dm755 target/release/cirrus target/release/cirrusd -t ~/.local/bin/
cirrusd login --import-bsc   # takes the login from the BetterSoundCloud app
cirrus
```

Docs live in `docs/`: architecture, design, plan and the progress journal.
