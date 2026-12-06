//! cirrusd — the cirrus player daemon (audio, queue, MPRIS, Discord, tray) and debug commands.

mod daemon;
mod ipc;
mod youtube;

use cirrus_core::{Api, Secret, bsc_import, keystore, track_ref};
use cirrus_proto::{Event, Repeat, Request, unix_ms};
use std::cell::RefCell;
use std::io::Read;
use std::rc::Rc;

fn usage() -> ! {
    eprintln!(
        "usage: cirrusd [command]\n  (none)                 run the player daemon\n  ctl <toggle|next|prev|status|quit|play-likes [--shuffle]|play <track id>…>\n  login --import-bsc     import the SoundCloud login from BetterSoundCloud into the keyring\n  login --paste          read an OAuth token from stdin into the keyring\n  logout                 remove the token from the keyring\n  whoami                 show the signed-in user\n  likes                  count your liked tracks (all pages)"
    );
    std::process::exit(2)
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let daemon = std::env::args().len() == 1;
    match daemon.then(log_file).flatten() {
        // Started by the window, stderr goes nowhere: keep a log (a few lines per track) so a
        // slow start or a skipped track can be looked at afterwards.
        Some(f) => {
            let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,zbus=warn".into());
            tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false).with_writer(std::sync::Mutex::new(f)).init();
        }
        None => tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_writer(std::io::stderr).init(),
    }
    if daemon {
        return tokio::task::LocalSet::new().run_until(run_daemon()).await;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["login", "--import-bsc"] => login_bsc().await,
        ["login", "--paste"] => login_paste().await,
        ["logout"] => keystore::delete_token().await.map(|_| println!("signed out")),
        ["whoami"] => whoami().await,
        ["likes"] => likes().await,
        ["ctl", rest @ ..] => ctl(rest).await,
        // Developer aid, read-only.
        ["get", path] => async {
            let api = signed_in().await?;
            let v: serde_json::Value = api.get_json(path).await?;
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            Ok(())
        }
        .await,
        ["login", "--app", client_id] => async {
            // The secret is read from stdin so it never lands in shell history.
            let mut secret = String::new();
            std::io::stdin().read_line(&mut secret).map_err(|e| cirrus_core::Error::Import(e.to_string()))?;
            cirrus_core::official::login(client_id, secret.trim()).await?;
            let o = cirrus_core::official::Official::load().await.ok_or(cirrus_core::Error::NeedsApp)?;
            println!("connected as {}", o.whoami().await?);
            Ok(())
        }
        .await,
        _ => usage(),
    };
    if let Err(e) = r {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

/// ~/.local/state/cirrus/cirrusd.log, unless stderr is a terminal (run by hand). The previous
/// log is kept as cirrusd.log.old once it passes 1 MiB.
fn log_file() -> Option<std::fs::File> {
    use std::io::IsTerminal;
    if std::io::stderr().is_terminal() {
        return None;
    }
    let dir = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state")))?
        .join("cirrus");
    std::fs::create_dir_all(&dir).ok()?;
    let p = dir.join("cirrusd.log");
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > 1 << 20) {
        let _ = std::fs::rename(&p, dir.join("cirrusd.log.old"));
    }
    std::fs::File::options().create(true).append(true).open(p).ok()
}

async fn verify_and_store(token: Secret, refresh: Option<Secret>) -> cirrus_core::Result<()> {
    // Stored first: a token that has already expired is renewed (from the keyring) by `me`.
    keystore::store_token(&token).await?;
    match &refresh {
        Some(r) => keystore::store_refresh(r).await?,
        None => keystore::delete(keystore::KIND_REFRESH).await?,
    }
    let api = Api::new();
    api.set_token(Some(token.clone())).await;
    let me = api.me().await?;
    println!("signed in as {} — token saved in the keyring", me.username);
    Ok(())
}

async fn login_bsc() -> cirrus_core::Result<()> {
    let db = bsc_import::default_cookie_db().ok_or_else(|| cirrus_core::Error::Import("~/.config/BetterSoundCloud/Cookies not found".into()))?;
    let (token, refresh) = bsc_import::import_bsc_login(&db).await?;
    verify_and_store(token, refresh).await
}

async fn login_paste() -> cirrus_core::Result<()> {
    let mut s = String::new();
    std::io::stdin().read_to_string(&mut s).map_err(|e| cirrus_core::Error::Import(e.to_string()))?;
    verify_and_store(Secret::new(s.trim()), None).await
}

async fn signed_in() -> cirrus_core::Result<Api> {
    let api = Api::new();
    let t = keystore::load_token().await?.ok_or_else(|| cirrus_core::Error::Import("not signed in: run `cirrusd login --import-bsc`".into()))?;
    api.set_token(Some(t)).await;
    Ok(api)
}

async fn whoami() -> cirrus_core::Result<()> {
    let me = signed_in().await?.me().await?;
    println!(
        "{} (id {}) · followers {} · following {} · tracks {} · playlists {} · likes {}",
        me.username, me.id, me.followers_count.unwrap_or(0), me.followings_count.unwrap_or(0),
        me.track_count.unwrap_or(0), me.playlist_count.unwrap_or(0), me.likes_count.unwrap_or(0)
    );
    Ok(())
}

async fn likes() -> cirrus_core::Result<()> {
    use cirrus_core::models::Playability as P;
    let api = signed_in().await?;
    let me = api.me().await?;
    let t0 = std::time::Instant::now();
    let first = api.track_likes(me.id, 200).await?;
    let all = api.all(first, 5000).await?;
    let count = |k| all.iter().filter(|l| l.track.playability() == k).count();
    println!(
        "{} liked tracks in {:.1}s: playable {}, preview {}, drm {}, blocked {}",
        all.len(), t0.elapsed().as_secs_f32(), count(P::Playable), count(P::Preview), count(P::Drm), count(P::Blocked)
    );
    if std::env::var_os("CIRRUS_DEBUG_LIKES").is_some() {
        for l in all.iter().filter(|l| matches!(l.track.playability(), P::Preview | P::Blocked)).take(10) {
            let t = &l.track;
            let ts: Vec<_> = t.media.iter().flat_map(|m| &m.transcodings).map(|x| format!("{}/{}{}", x.preset, x.format.protocol, if x.snipped { "/snip" } else { "" })).collect();
            println!("{:?} policy={:?} dur={} full={:?} {} {:?}", t.playability(), t.policy, t.duration, t.full_duration, t.title, ts);
        }
    }
    Ok(())
}

async fn run_daemon() {
    let Some(listener) = (match ipc::bind().await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("cirrusd: socket: {e}");
            std::process::exit(1)
        }
    }) else {
        eprintln!("cirrusd is already running");
        return;
    };
    let api = Api::new();
    match keystore::load_token().await {
        Ok(t) => api.set_token(t).await,
        Err(e) => tracing::warn!("keyring: {e}; playing as guest"),
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (events, _) = tokio::sync::broadcast::channel(64);

    // mpv events → daemon messages
    let (etx, mut erx) = tokio::sync::mpsc::unbounded_channel();
    let shared = Rc::new(RefCell::new(cirrus_integrations::mpris::Shared::default()));
    let engine = match cirrus_player::Engine::new(etx, 70) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("cirrusd: {e}");
            std::process::exit(1)
        }
    };
    let mut d = daemon::Daemon::new(api, engine, tx.clone(), events.clone(), shared.clone());
    let fwd = tx.clone();
    tokio::task::spawn_local(async move {
        while let Some(e) = erx.recv().await {
            if fwd.send(daemon::Msg::Engine(e)).is_err() {
                break;
            }
        }
    });

    // MPRIS → requests
    let (mtx, mut mrx) = tokio::sync::mpsc::unbounded_channel::<Request>();
    let raise_tx = mtx.clone();
    match cirrus_integrations::mpris::Mpris::new(shared, mtx.clone(), move || {
        let _ = raise_tx.send(Request::ShowUi);
    })
    .await
    {
        Ok((m, task)) => {
            tokio::task::spawn_local(task);
            d.set_mpris(m);
        }
        Err(e) => tracing::warn!("mpris: {e}"),
    }
    let fwd = tx.clone();
    tokio::task::spawn_local(async move {
        while let Some(r) = mrx.recv().await {
            if fwd.send(daemon::Msg::Req(r)).is_err() {
                break;
            }
        }
    });

    // Discord Rich Presence
    let (dtx, drx) = tokio::sync::mpsc::unbounded_channel();
    let lang = d.settings().lang();
    tokio::task::spawn_local(cirrus_integrations::discord::run(drx, lang));
    d.set_discord(dtx);

    // Tray
    {
        use cirrus_integrations::ksni::TrayMethods;
        let tray = cirrus_integrations::tray::Tray { tx: mtx.clone(), title: String::new(), playing: false, ru: lang == "ru" };
        match tray.spawn().await {
            Ok(h) => d.set_tray(h),
            Err(e) => tracing::warn!("tray: {e}"),
        }
    }

    d.announce().await;
    tokio::task::spawn_local(ipc::serve(listener, tx.clone(), events.clone()));
    let quit_tx = tx.clone();
    tokio::task::spawn_local(async move {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut term), Ok(mut int)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt())) else { return };
        tokio::select! { _ = term.recv() => {}, _ = int.recv() => {} }
        let _ = quit_tx.send(daemon::Msg::Req(Request::Quit));
    });

    let _ = d.initial_volume();
    d.handle(daemon::Msg::Req(Request::Snapshot)).await;
    while let Some(m) = rx.recv().await {
        d.handle(m).await;
        if d.quit {
            break;
        }
    }
    let _ = std::fs::remove_file(cirrus_proto::socket_path());
    // State is saved and mpv is told to quit: leave now. Returning would wait for background
    // work (e.g. the reaper of a window we started), leaving a socket-less ghost behind while a
    // new daemon starts next to it.
    std::process::exit(0);
}

fn fmt_ms(ms: u64) -> String {
    format!("{}:{:02}", ms / 60000, ms / 1000 % 60)
}

async fn ctl(args: &[&str]) -> cirrus_core::Result<()> {
    let io = |e: std::io::Error| cirrus_core::Error::Net(format!("daemon socket: {e} (is cirrusd running?)"));
    let simple = |r: Request| async move { ipc::call(&[r], |e| matches!(e, Event::Snapshot { .. })).await };
    match args {
        ["toggle"] => simple(Request::TogglePause).await.map_err(io)?,
        ["next"] => simple(Request::Next).await.map_err(io)?,
        ["prev"] => simple(Request::Prev).await.map_err(io)?,
        ["quit"] => ipc::call(&[Request::Quit], |_| false).await.map_err(io)?,
        ["volume", v] => simple(Request::SetVolume(v.parse().map_err(|_| io(std::io::Error::other("bad volume")))?)).await.map_err(io)?,
        ["repeat", m] => simple(Request::SetRepeat(match *m { "one" => Repeat::One, "all" => Repeat::All, _ => Repeat::Off })).await.map_err(io)?,
        ["status"] => ipc::call(&[], |e| {
            if let Event::Snapshot { status, queue } = e {
                let cur = queue.current.and_then(|c| queue.tracks.get(c));
                println!(
                    "{} {} — {}  {}/{}  vol {}  shuffle {} repeat {:?}  queue {}/{} ({})",
                    if status.playing { "▶" } else { "⏸" },
                    cur.map(|t| t.artist.as_str()).unwrap_or("-"),
                    cur.map(|t| t.title.as_str()).unwrap_or("-"),
                    fmt_ms(status.position_now(unix_ms())),
                    fmt_ms(cur.map(|t| t.duration_ms).unwrap_or(0)),
                    status.volume, status.shuffle, status.repeat,
                    queue.current.map(|c| c + 1).unwrap_or(0), queue.tracks.len(), queue.context
                );
                true
            } else {
                false
            }
        })
        .await
        .map_err(io)?,
        ["play-likes", rest @ ..] => {
            cirrus_core::models::set_fallback(cirrus_core::settings::load().youtube_fallback);
            let api = signed_in().await?;
            let me = api.me().await?;
            let first = api.track_likes(me.id, 200).await?;
            let all = api.all(first, 5000).await?;
            let tracks: Vec<_> = all.iter().filter(|l| l.track.streamable()).map(|l| track_ref(&l.track)).collect();
            let n = tracks.len();
            let shuffle = rest.contains(&"--shuffle");
            let start = if shuffle { (unix_ms() as usize) % n.max(1) } else { 0 };
            let reqs = [Request::Play { tracks, start, context: "likes".into(), shuffle }];
            ipc::call(&reqs, |e| matches!(e, Event::Queue(_))).await.map_err(io)?;
            println!("playing {n} liked tracks{}", if shuffle { " (shuffled)" } else { "" });
        }
        ["warm", id] => {
            let id = id.parse().map_err(|_| io(std::io::Error::other("bad id")))?;
            ipc::call(&[Request::Warm(id)], |_| true).await.map_err(io)?;
        }
        ["play", ids @ ..] if !ids.is_empty() => {
            let api = signed_in().await?;
            let mut tracks = vec![];
            for id in ids {
                let t = api.track(id.parse().map_err(|_| io(std::io::Error::other("bad id")))?).await?;
                tracks.push(track_ref(&t));
            }
            let reqs = [Request::Play { tracks, start: 0, context: "cli".into(), shuffle: false }];
            ipc::call(&reqs, |e| matches!(e, Event::Queue(_))).await.map_err(io)?;
        }
        _ => usage(),
    }
    Ok(())
}
