//! The player daemon: one event loop on a current-thread runtime. Wakes only on events.

use cirrus_core::{Api, models::Playability, track_ref};
use cirrus_integrations::discord;
use cirrus_integrations::ksni::Handle;
use cirrus_integrations::mpris::{Mpris, Shared};
use cirrus_integrations::tray::Tray;
use cirrus_player::engine::EndReason;
use cirrus_player::{Engine, EngineEvent, Queue};
use cirrus_proto::{Event, QueueView, Repeat, Request, Settings, Status, TrackRef, unix_ms};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc};

/// Longest reuse of a resolved stream URL; the URL's own deadline usually ends it much earlier.
const URL_TTL: Duration = Duration::from_secs(90 * 60);
/// Reuse of a URL whose deadline cannot be read.
const URL_TTL_UNKNOWN: Duration = Duration::from_secs(4 * 60);
/// A URL must have this long left to be handed to mpv.
const URL_MARGIN: u64 = 60;
const MAX_SKIPS: u32 = 8;
/// A track that has not started playing this long after we asked is re-resolved once, then skipped.
/// How long a paused stream keeps the audio device awake.
const AUDIO_GRACE: Duration = Duration::from_secs(45);
const LOAD_TIMEOUT: Duration = Duration::from_secs(8);
/// A start slower than this is logged with where the time went.
const SLOW_START: Duration = Duration::from_millis(1500);

pub enum Msg {
    Req(Request),
    Engine(EngineEvent),
    Resolved { generation: u64, id: u64, url: Result<String, String> },
    Prefetched { id: u64, url: Option<String> },
    /// Autoplay tracks for the queue that ended on `seed`.
    Station { seed: u64, r: Result<Vec<TrackRef>, String> },
    /// Current track cannot be played: skip it (sent to self to avoid async recursion).
    Skip(String),
    /// An IPC client that had sent RegisterUi disconnected.
    UiGone,
    /// The track of this generation did not start in time.
    LoadTimeout(u64),
    /// Paused long enough: let the audio device sleep (pause serial).
    ReleaseAudio(u64),
}

#[derive(Serialize, Deserialize, Default)]
struct Saved {
    queue: QueueView,
    position_ms: u64,
    volume: u8,
    shuffle: bool,
    repeat: Repeat,
    autoplay: bool,
}

fn state_path() -> Option<PathBuf> {
    Some(dirs_state()?.join("cirrus/state.bin"))
}

fn dirs_state() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
}

pub struct Daemon {
    api: Api,
    engine: Engine,
    queue: Queue,
    status: Status,
    loaded: bool,
    generation: u64,
    start_ms: u64,
    seeking: bool,
    retried: Option<u64>,
    skips: u32,
    station_pending: bool,
    urls: HashMap<u64, (String, Instant)>,
    tx: mpsc::UnboundedSender<Msg>,
    events: broadcast::Sender<Event>,
    shared: Rc<RefCell<Shared>>,
    mpris: Option<Rc<Mpris>>,
    settings: Settings,
    discord: Option<mpsc::UnboundedSender<discord::Cmd>>,
    /// The current track's URL is being resolved / its file is being opened by mpv.
    resolving: bool,
    loading: bool,
    /// Tracks being resolved ahead of time (hover).
    warming: HashSet<u64>,
    /// Track whose Discord facts were last fetched.
    /// Tracks whose Discord facts were sent already.
    meta_known: Rc<RefCell<HashSet<u64>>>,
    tray: Option<Handle<Tray>>,
    tray_shown: (Option<u64>, bool),
    t_req: Instant,
    /// How long resolving the current track took (none: the URL was cached).
    t_resolve: Option<Duration>,
    /// The current track has not made a sound yet.
    starting: bool,
    pause_serial: u64,
    keep_alive: bool,
    ui_clients: u32,
    notified: (Option<u64>, u32),
    pub quit: bool,
}

impl Daemon {
    pub fn new(
        api: Api,
        engine: Engine,
        tx: mpsc::UnboundedSender<Msg>,
        events: broadcast::Sender<Event>,
        shared: Rc<RefCell<Shared>>,
    ) -> Self {
        let saved: Saved = state_path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| postcard::from_bytes(&b).ok())
            .unwrap_or(Saved { volume: 70, autoplay: true, ..Default::default() });
        let mut queue = Queue::new();
        queue.restore(saved.queue, saved.shuffle, saved.repeat);
        let settings = cirrus_core::settings::load();
        cirrus_core::models::set_fallback(settings.youtube_fallback);
        let status = Status {
            playing: false,
            position_ms: saved.position_ms,
            at_unix_ms: unix_ms(),
            volume: saved.volume,
            shuffle: saved.shuffle,
            repeat: saved.repeat,
            autoplay: settings.autoplay,
            buffering: false,
        };
        engine.set_volume(saved.volume);
        Self {
            api,
            engine,
            queue,
            status,
            loaded: false,
            generation: 0,
            start_ms: 0,
            seeking: false,
            retried: None,
            skips: 0,
            station_pending: false,
            urls: HashMap::new(),
            tx,
            events,
            shared,
            mpris: None,
            settings,
            discord: None,
            meta_known: Rc::new(RefCell::new(HashSet::new())),
            warming: Default::default(),
            resolving: false,
            loading: false,
            tray: None,
            tray_shown: (None, false),
            t_req: Instant::now(),
            t_resolve: None,
            starting: false,
            pause_serial: 0,
            keep_alive: true,
            ui_clients: 0,
            notified: (None, 0),
            quit: false,
        }
    }

    pub fn initial_volume(&self) -> u8 {
        self.status.volume
    }

    pub fn set_mpris(&mut self, m: Rc<Mpris>) {
        self.mpris = Some(m);
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn set_discord(&mut self, tx: mpsc::UnboundedSender<discord::Cmd>) {
        let _ = tx.send(discord::Cmd::ShowWhenPaused(self.settings.discord_when_paused));
        let _ = tx.send(discord::Cmd::Enable(self.settings.discord));
        self.discord = Some(tx);
    }

    /// Tell MPRIS, the tray and Discord about the restored state (before anything changes).
    pub async fn announce(&mut self) {
        self.publish(false).await;
    }

    pub fn set_tray(&mut self, h: Handle<Tray>) {
        self.tray = Some(h);
    }

    fn show_ui(&self) {
        if self.ui_clients > 0 {
            let _ = self.events.send(Event::Raise);
            return;
        }
        let exe = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.join("cirrus"))).filter(|p| p.exists());
        let mut cmd = std::process::Command::new(exe.unwrap_or_else(|| "cirrus".into()));
        use std::os::unix::process::CommandExt;
        cmd.process_group(0).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        match cmd.spawn() {
            Ok(mut child) => {
                // Reap it when it exits, without blocking the loop.
                tokio::task::spawn_blocking(move || child.wait());
            }
            Err(e) => self.notice(format!("cannot start the window: {e}")),
        }
    }

    async fn apply_settings(&mut self, s: Settings) {
        if let Err(e) = cirrus_core::settings::save(&s) {
            tracing::warn!("settings: {e}");
        }
        if let Some(d) = &self.discord {
            let _ = d.send(discord::Cmd::ShowWhenPaused(s.discord_when_paused));
            let _ = d.send(discord::Cmd::Enable(s.discord));
        }
        self.status.autoplay = s.autoplay;
        cirrus_core::models::set_fallback(s.youtube_fallback);
        self.settings = s;
        let _ = self.events.send(Event::Settings(self.settings.clone()));
        self.publish(false).await;
    }

    pub fn snapshot(&self) -> Event {
        Event::Snapshot { status: self.status.clone(), queue: self.queue.view() }
    }

    pub async fn handle(&mut self, m: Msg) {
        match m {
            Msg::Req(r) => self.request(r).await,
            Msg::Engine(e) => self.engine_event(e).await,
            Msg::Resolved { generation, id, url } => {
                if let Ok(u) = &url {
                    self.urls.insert(id, (u.clone(), Instant::now()));
                }
                if generation != self.generation {
                    return;
                }
                self.resolving = false;
                match url {
                    Ok(u) => {
                        tracing::info!("resolved after {:?}", self.t_req.elapsed());
                        self.t_resolve = Some(self.t_req.elapsed());
                        self.load_url(&u, self.start_ms, !self.status.playing);
                    }
                    Err(e) => self.skip(&e).await,
                }
            }
            Msg::Skip(why) => self.skip(&why).await,
            Msg::ReleaseAudio(serial) => {
                if serial == self.pause_serial && !self.status.playing && self.keep_alive {
                    tracing::info!("paused for a while: releasing the audio device");
                    self.keep_alive = false;
                    self.engine.set_keep_alive(false);
                }
            }
            Msg::UiGone => self.ui_clients = self.ui_clients.saturating_sub(1),
            Msg::LoadTimeout(generation) => {
                if generation == self.generation && (!self.loaded || self.status.buffering) && self.status.playing && !self.resolving {
                    let id = self.queue.current().map(|t| t.id);
                    tracing::warn!("track {id:?} did not start within {LOAD_TIMEOUT:?}");
                    match id {
                        Some(id) if self.retried != Some(id) => {
                            self.retried = Some(id);
                            self.urls.remove(&id);
                            let pos = self.status.position_ms;
                            self.play_current(pos, false).await;
                        }
                        _ => self.skip("the stream did not start").await,
                    }
                }
            }
            Msg::Prefetched { id, url } => {
                self.warming.remove(&id);
                if let Some(url) = url {
                    self.urls.insert(id, (url, Instant::now()));
                }
            }
            Msg::Station { seed, r } => {
                self.station_pending = false;
                // The user started something else meanwhile: drop it.
                let at_end = self.queue.place().is_some_and(|(i, n)| i + 1 == n);
                if self.queue.current().map(|t| t.id) != Some(seed) || !at_end || self.loaded {
                    return;
                }
                match r {
                    Ok(tracks) => {
                        let have: std::collections::HashSet<u64> = self.queue.ids().collect();
                        let fresh: Vec<_> = tracks.into_iter().filter(|t| !have.contains(&t.id)).collect();
                        if fresh.is_empty() {
                            self.stop().await;
                            return;
                        }
                        self.queue.enqueue(fresh);
                        self.publish_queue();
                        if self.queue.advance(false).is_some() {
                            self.play_current(0, false).await;
                        }
                    }
                    Err(e) => {
                        self.notice(format!("autoplay: {e}"));
                        self.stop().await;
                    }
                }
            }
        }
    }

    async fn request(&mut self, r: Request) {
        match r {
            Request::Play { tracks, start, context, shuffle } => {
                self.queue.shuffle = shuffle;
                self.status.shuffle = shuffle;
                self.queue.replace(tracks, start, context);
                self.publish_queue();
                self.skips = 0;
                self.play_current(0, false).await;
            }
            Request::PlayNext(t) => {
                let was_empty = self.queue.current().is_none();
                self.queue.play_next(t);
                self.publish_queue();
                if was_empty {
                    self.play_current(0, false).await;
                }
            }
            Request::Enqueue(t) => {
                let was_empty = self.queue.current().is_none();
                self.queue.enqueue(t);
                self.publish_queue();
                if was_empty {
                    self.play_current(0, false).await;
                }
            }
            Request::JumpTo(i) => {
                if self.queue.jump(i).is_some() {
                    self.publish_queue();
                    self.play_current(0, false).await;
                }
            }
            Request::TogglePause => {
                let p = self.status.playing;
                self.set_paused(p).await;
            }
            Request::SetPaused(p) => self.set_paused(p).await,
            Request::Next => self.next(false).await,
            Request::Prev => {
                if self.loaded && self.engine.position_ms().unwrap_or(0) > 3000 {
                    self.seek(0).await;
                } else if self.queue.back().is_some() {
                    self.publish_queue();
                    self.play_current(0, false).await;
                }
            }
            Request::SeekTo { ms } => self.seek(ms).await,
            Request::SetVolume(v) => {
                self.status.volume = v.min(100);
                self.engine.set_volume(self.status.volume);
                self.publish(false).await;
                self.save();
            }
            Request::SetShuffle(on) => {
                self.queue.set_shuffle(on);
                self.status.shuffle = on;
                self.publish_queue();
                self.publish(false).await;
                self.save();
            }
            Request::SetRepeat(r) => {
                self.queue.repeat = r;
                self.status.repeat = r;
                self.publish(false).await;
                self.save();
            }
            Request::SetAutoplay(on) => {
                let mut s = self.settings.clone();
                s.autoplay = on;
                self.apply_settings(s).await;
            }
            Request::SetSettings(s) => self.apply_settings(s).await,
            Request::RegisterUi => self.ui_clients += 1,
            Request::Warm(id) => self.warm(id),
            Request::ReloadToken => {
                let t = cirrus_core::keystore::load_token().await.ok().flatten();
                tracing::info!("login changed: {}", if t.is_some() { "signed in" } else { "signed out" });
                self.api.set_token(t).await;
                self.urls.clear();
            }
            Request::ShowUi => self.show_ui(),
            Request::ToggleUi => {
                if self.ui_clients > 0 {
                    let _ = self.events.send(Event::Toggle);
                } else {
                    self.show_ui();
                }
            }
            Request::Snapshot => {
                self.refresh_position();
                let _ = self.events.send(self.snapshot());
                let _ = self.events.send(Event::Settings(self.settings.clone()));
            }
            Request::Quit => {
                self.refresh_position();
                self.save();
                self.engine.quit();
                self.quit = true;
            }
        }
    }

    async fn set_paused(&mut self, paused: bool) {
        if !self.loaded {
            if self.resolving || self.loading {
                // Still resolving/loading: remember the wish; the load uses it. (While resolving,
                // the paused file in mpv is still the previous track: leave it alone.)
                self.status.playing = !paused;
                if self.loading {
                    self.engine.set_paused(paused);
                }
                self.publish(false).await;
            } else if !paused && self.queue.current().is_some() {
                let pos = self.status.position_ms;
                self.play_current(pos, false).await;
            }
            return;
        }
        if !paused && !self.keep_alive {
            self.keep_alive = true;
            self.engine.set_keep_alive(true);
        }
        self.engine.set_paused(paused);
        // mpv reports the change back as EngineEvent::Paused; publish then.
    }

    async fn seek(&mut self, ms: u64) {
        if self.loaded {
            self.seeking = true;
            self.engine.seek(ms);
        } else {
            // Not loaded yet: start there when it loads.
            self.start_ms = ms;
            self.status.position_ms = ms;
            self.publish(true).await;
        }
    }

    async fn next(&mut self, auto: bool) {
        if self.queue.advance(auto).is_some() {
            self.publish_queue();
            self.play_current(0, false).await;
        } else if auto && self.status.autoplay && !self.station_pending {
            if let Some(seed) = self.queue.current().map(|t| t.id) {
                self.station_pending = true;
                let api = self.api.clone();
                let tx = self.tx.clone();
                tokio::task::spawn_local(async move {
                    let r = async {
                        let p = api.station(seed, 30).await.map_err(|e| e.to_string())?;
                        Ok(p.collection.iter().filter(|t| t.streamable()).map(track_ref).collect())
                    }
                    .await;
                    let _ = tx.send(Msg::Station { seed, r });
                });
            }
        } else if auto {
            self.stop().await;
        }
    }

    async fn stop(&mut self) {
        self.engine.stop();
        self.loaded = false;
        self.status.playing = false;
        self.status.buffering = false;
        self.status.position_ms = 0;
        self.publish(false).await;
    }

    async fn skip(&mut self, why: &str) {
        let title = self.queue.current().map(|t| t.title.clone()).unwrap_or_default();
        tracing::warn!("skipping {title}: {why}");
        self.notice(format!("skipped “{title}”: {why}"));
        self.skips += 1;
        if self.skips > MAX_SKIPS {
            self.notice("too many tracks failed in a row; stopped".into());
            self.stop().await;
            return;
        }
        self.next(true).await;
    }

    async fn play_current(&mut self, start_ms: u64, paused: bool) {
        let Some(t) = self.queue.current().cloned() else {
            self.stop().await;
            return;
        };
        if !paused && !self.keep_alive {
            self.keep_alive = true;
            self.engine.set_keep_alive(true);
        }
        self.generation += 1;
        self.t_req = Instant::now();
        self.t_resolve = None;
        self.starting = true;
        tracing::info!("play {} «{}»", t.id, t.title);
        self.start_ms = start_ms;
        self.loaded = false;
        self.retried = self.retried.filter(|id| *id == t.id);
        self.status.playing = !paused;
        self.status.buffering = true;
        self.status.position_ms = start_ms;
        // Network first (the slow part), then tell everyone.
        match self.urls.get(&t.id).filter(|(u, at)| url_fresh(u, *at)).map(|(u, _)| u.clone()) {
            Some(u) => {
                // A track clicked before this one may still be resolving: its result is dropped
                // (older generation), so the flag must not wait for it. Left set, it disabled the
                // "did not start" watchdog until the next uncached track.
                self.resolving = false;
                self.load_url(&u, start_ms, paused);
            }
            None => {
                // The previous file must not keep playing under this title: pause it (stopping
                // would close the audio device, and reopening it clicks). Its events are ignored
                // while nothing is `loaded`, and the next loadfile replaces it.
                self.engine.set_paused(true);
                self.loading = false;
                self.resolving = true;
                let api = self.api.clone();
                let tx = self.tx.clone();
                let generation = self.generation;
                let yt = self.settings.youtube_fallback;
                let sink = self.meta_sink();
                tokio::task::spawn_local(async move {
                    let url = resolve(&api, t.id, yt, sink).await;
                    let _ = tx.send(Msg::Resolved { generation, id: t.id, url });
                });
            }
        }
        self.publish(false).await;
        self.save();
    }

    /// Hand a stream to mpv; the "did not start" timer runs from here (resolving can be slow).
    fn load_url(&mut self, url: &str, start_ms: u64, paused: bool) {
        self.loading = true;
        if let Err(e) = self.engine.load(url, start_ms, paused) {
            self.loading = false;
            let _ = self.tx.send(Msg::Skip(format!("mpv: {e}")));
            return;
        }
        let (tx, generation) = (self.tx.clone(), self.generation);
        tokio::task::spawn_local(async move {
            tokio::time::sleep(LOAD_TIMEOUT).await;
            let _ = tx.send(Msg::LoadTimeout(generation));
        });
    }

    fn meta_sink(&self) -> MetaSink {
        if self.meta_known.borrow().len() > 2000 {
            self.meta_known.borrow_mut().clear();
        }
        self.discord.clone().map(|d| (d, self.meta_known.clone()))
    }

    fn prefetch_next(&self) {
        let Some(next) = self.queue.peek_next() else { return };
        if self.urls.get(&next.id).is_some_and(|(u, at)| url_fresh(u, *at)) {
            return;
        }
        let (api, tx, id, yt, sink) = (self.api.clone(), self.tx.clone(), next.id, self.settings.youtube_fallback, self.meta_sink());
        tokio::task::spawn_local(async move {
            let url = resolve(&api, id, yt, sink).await.ok();
            let _ = tx.send(Msg::Prefetched { id, url });
        });
    }

    /// Resolve a track ahead of a likely click (hover). One request per track at a time.
    fn warm(&mut self, id: u64) {
        if self.urls.len() > 300 {
            self.urls.retain(|_, (_, at)| at.elapsed() < URL_TTL);
        }
        if self.urls.get(&id).is_some_and(|(u, at)| url_fresh(u, *at)) || self.warming.len() >= 3 || !self.warming.insert(id) {
            return;
        }
        let (api, tx, yt, sink) = (self.api.clone(), self.tx.clone(), self.settings.youtube_fallback, self.meta_sink());
        tokio::task::spawn_local(async move {
            let url = resolve(&api, id, yt, sink).await.ok();
            let _ = tx.send(Msg::Prefetched { id, url });
        });
    }

    async fn engine_event(&mut self, e: EngineEvent) {
        // While the current track resolves, mpv holds only the previous file (paused): its late
        // events (loaded, playing, ended, failed) are not this track's. Taken for it, they marked
        // a track as loaded that was not, and play then resumed the old file under the new title.
        if self.resolving && !matches!(e, EngineEvent::Shutdown | EngineEvent::Paused(_)) {
            return;
        }
        match e {
            EngineEvent::Loaded => {
                tracing::info!("loaded after {:?}", self.t_req.elapsed());
                self.loading = false;
                self.loaded = true;
                self.skips = 0;
                self.status.position_ms = self.start_ms;
                self.publish(false).await;
                self.prefetch_next();
            }
            EngineEvent::Restarted => {
                let took = self.t_req.elapsed();
                if std::mem::take(&mut self.starting) {
                    if took > SLOW_START {
                        let net = self.t_resolve.map(|d| format!("{d:.1?} resolving (network)")).unwrap_or_else(|| "URL was cached".into());
                        tracing::warn!("slow start: audio after {took:.1?}: {net}, the rest opening the stream in mpv");
                    } else {
                        tracing::info!("audio after {took:?}");
                    }
                }
                self.status.buffering = false;
                // It plays: a later URL expiry on this track may be retried again.
                if !self.seeking {
                    self.retried = None;
                }
                let seeked = std::mem::take(&mut self.seeking);
                self.publish(seeked).await;
            }
            EngineEvent::Paused(p) => {
                if self.loaded {
                    self.status.playing = !p;
                    self.publish(false).await;
                    self.pause_serial += 1;
                    if p {
                        self.save();
                        let (tx, serial) = (self.tx.clone(), self.pause_serial);
                        tokio::task::spawn_local(async move {
                            tokio::time::sleep(AUDIO_GRACE).await;
                            let _ = tx.send(Msg::ReleaseAudio(serial));
                        });
                    }
                }
            }
            EngineEvent::Buffering(b) => {
                if self.loaded {
                    self.status.buffering = b;
                    self.publish(false).await;
                }
            }
            EngineEvent::Ended(EndReason::Eof) if self.loaded => {
                self.loaded = false;
                self.next(true).await;
            }
            EngineEvent::Ended(EndReason::Error) => {
                let id = self.queue.current().map(|t| t.id);
                let pos = self.status.position_now(unix_ms());
                self.loaded = false;
                match id {
                    Some(id) if self.retried != Some(id) => {
                        // Most likely an expired signed URL: resolve again and continue where we were.
                        self.retried = Some(id);
                        self.urls.remove(&id);
                        let paused = !self.status.playing;
                        self.play_current(pos, paused).await;
                    }
                    _ => self.skip("the stream failed").await,
                }
            }
            EngineEvent::Ended(_) => {}
            EngineEvent::Shutdown => self.quit = true,
        }
    }

    fn refresh_position(&mut self) {
        if self.loaded
            && let Some(p) = self.engine.position_ms()
        {
            self.status.position_ms = p;
        }
        self.status.at_unix_ms = unix_ms();
    }

    async fn publish(&mut self, seeked: bool) {
        self.refresh_position();
        {
            let place = self.queue.place();
            let mut s = self.shared.borrow_mut();
            s.status = self.status.clone();
            s.track = self.queue.current().cloned();
            s.has_next = place.is_some_and(|(i, n)| i + 1 < n) || self.status.repeat != Repeat::Off;
            s.has_prev = s.track.is_some();
        }
        let _ = self.events.send(Event::Status(self.status.clone()));
        if let Some(m) = &self.mpris {
            m.update(seeked).await;
        }
        let track = self.queue.current().cloned();
        if let Some(d) = &self.discord {
            let np = discord::now_playing(track.as_ref(), &self.status).map(|mut n| {
                n.queue = self.queue.place();
                n.context = self.queue.context.clone();
                n
            });
            let _ = d.send(discord::Cmd::Update(np));
            // Track facts for the card (avatar, plays, likes): once per track, and only when
            // resolving (which fetches the track anyway) did not already deliver them.
            if let Some(id) = track.as_ref().map(|t| t.id)
                && !self.resolving
                && self.meta_known.borrow_mut().insert(id)
            {
                let (api, d) = (self.api.clone(), d.clone());
                tokio::task::spawn_local(async move {
                    if let Ok(t) = api.track(id).await {
                        let _ = d.send(discord::Cmd::Meta(discord_meta(&t)));
                    }
                });
            }
        }
        let key = (track.as_ref().map(|t| t.id), self.status.playing);
        if key != self.tray_shown
            && let Some(h) = &self.tray
        {
            self.tray_shown = key;
            let title = track.as_ref().map(|t| format!("{} — {}", t.artist, t.title)).unwrap_or_default();
            let playing = self.status.playing;
            h.update(move |t| {
                t.title = title;
                t.playing = playing;
            })
            .await;
        }
        if self.settings.notifications
            && self.loaded
            && self.status.playing
            && let Some(t) = &track
            && self.notified.0 != Some(t.id)
        {
            let id = cirrus_integrations::notify_track(&t.title, &t.artist, self.notified.1).await.unwrap_or(0);
            self.notified = (Some(t.id), id);
        }
    }

    fn publish_queue(&self) {
        let _ = self.events.send(Event::Queue(self.queue.view()));
    }

    fn notice(&self, s: String) {
        let _ = self.events.send(Event::Notice(s));
    }

    fn save(&self) {
        let Some(p) = state_path() else { return };
        let saved = Saved {
            queue: self.queue.view(),
            position_ms: self.status.position_now(unix_ms()),
            volume: self.status.volume,
            shuffle: self.status.shuffle,
            repeat: self.status.repeat,
            autoplay: self.settings.autoplay,
        };
        if let Ok(b) = postcard::to_stdvec(&saved) {
            let _ = std::fs::create_dir_all(p.parent().unwrap_or(&p));
            let tmp = p.with_extension("tmp");
            if std::fs::write(&tmp, b).is_ok() {
                let _ = std::fs::rename(tmp, p);
            }
        }
    }
}

fn discord_meta(t: &cirrus_core::models::Track) -> discord::Meta {
    let u = t.user.as_ref();
    discord::Meta {
        id: t.id,
        artist_url: u.map(|u| u.permalink_url.clone()).unwrap_or_default(),
        avatar: u
            .and_then(|u| u.avatar_url.as_deref())
            .filter(|a| !a.contains("default_avatar"))
            .map(|a| cirrus_core::models::art_url(a, cirrus_core::models::ArtSize::S500))
            .unwrap_or_default(),
        plays: t.playback_count.unwrap_or(0),
        likes: t.likes_count.unwrap_or(0),
    }
}

/// A resolved source is still usable: stream URLs expire, cached files may have been pruned.
fn url_fresh(u: &str, at: Instant) -> bool {
    if u.starts_with('/') {
        return std::path::Path::new(u).exists();
    }
    match url_deadline(u) {
        Some(deadline) => unix_ms() / 1000 + URL_MARGIN < deadline && at.elapsed() < URL_TTL,
        None => at.elapsed() < URL_TTL_UNKNOWN,
    }
}

/// When a signed stream URL stops working (unix seconds). SoundCloud's carry two dates: the
/// `expires=` parameter (~2 h) and the CloudFront policy (`DateLessThan`, only ~5-7 min), and
/// the policy is the one enforced (403 after it). YouTube's say `expire=`.
fn url_deadline(u: &str) -> Option<u64> {
    let url = url::Url::parse(u).ok()?;
    let mut deadline: Option<u64> = None;
    let mut earliest = |t: u64| deadline = Some(deadline.map_or(t, |d| d.min(t)));
    for (k, v) in url.query_pairs() {
        match &*k {
            "expires" | "expire" => {
                if let Ok(t) = v.parse() {
                    earliest(t);
                }
            }
            "Policy" => {
                // CloudFront's URL-safe base64: '-' for '+', '_' for '=', '~' for '/'.
                let b64: String = v.chars().map(|c| match c {
                    '-' => '+',
                    '_' => '=',
                    '~' => '/',
                    c => c,
                }).collect();
                let policy: Option<u64> = cirrus_core::auth::base64url(&b64)
                    .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                    .and_then(|j| j.pointer("/Statement/0/Condition/DateLessThan/AWS:EpochTime")?.as_u64());
                if let Some(t) = policy {
                    earliest(t);
                }
            }
            _ => {}
        }
    }
    deadline
}

/// Track facts for the Discord card, sent as a by-product of resolving (no second request).
type MetaSink = Option<(mpsc::UnboundedSender<discord::Cmd>, Rc<RefCell<HashSet<u64>>>)>;

async fn resolve(api: &Api, id: u64, youtube: bool, meta: MetaSink) -> Result<String, String> {
    let t0 = std::time::Instant::now();
    let mut t = api.track(id).await.map_err(|e| e.to_string())?;
    if let Some((d, known)) = meta {
        known.borrow_mut().insert(id);
        let _ = d.send(discord::Cmd::Meta(discord_meta(&t)));
    }
    tracing::debug!("track {id}: info in {:?}", t0.elapsed());
    if t.playability() != Playability::Playable {
        // DRM-only or blocked here: another open upload of the same recording on SoundCloud,
        // else the same recording on YouTube.
        // the YouTube search runs alongside, so a miss on SoundCloud costs no extra wait
        let dur = t.full_duration.unwrap_or(t.duration).max(t.duration);
        let (alt, ()) = tokio::join!(api.find_alternative(&t), async {
            if youtube {
                crate::youtube::prepare(id, t.artist(), &t.title, dur).await;
            }
        });
        let alt = alt.ok().flatten();
        tracing::debug!("track {id}: open upload lookup done at {:?}", t0.elapsed());
        match alt {
            Some(alt) => {
                tracing::info!("track {id}: playing open upload {}", alt.id);
                t = alt;
            }
            None if youtube => {
                let dur = t.full_duration.unwrap_or(t.duration).max(t.duration);
                return crate::youtube::audio_url(id, t.artist(), &t.title, dur).await.ok_or_else(|| "not available".to_string());
            }
            None => return Err("not available".into()),
        }
    }
    let tr = t.best_transcoding().ok_or("no stream")?;
    api.stream_url(&t, tr).await.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::url_deadline;

    #[test]
    fn soundcloud_policy_beats_expires() {
        // A real URL (signature cut): expires= says 06:00:40, the policy 04:02:40, which is what
        // CloudFront enforced (403 at 05:01).
        let u = "https://playback.media-streaming.soundcloud.cloud/DwyEeO4vyIbG/aac_160k/x/playlist.m3u8?expires=1796536840&Policy=eyJTdGF0ZW1lbnQiOlt7IlJlc291cmNlIjoiaHR0cHM6Ly9wbGF5YmFjay5tZWRpYS1zdHJlYW1pbmcuc291bmRjbG91ZC5jbG91ZC9Ed3lFZU80dnlJYkcvYWFjXzE2MGsvZGFkM2Q5YmYtOTQ0My00ZGRhLTkwZGMtMzdmMzE2YmUzZTU0L3BsYXlsaXN0Lm0zdTg~ZXhwaXJlcz0xNzk2NTM2ODQwIiwiQ29uZGl0aW9uIjp7IkRhdGVMZXNzVGhhbiI6eyJBV1M6RXBvY2hUaW1lIjoxNzk2NTI5NzYwfX19XX0_&Signature=abc&Key-Pair-Id=K";
        assert_eq!(url_deadline(u), Some(1796529760));
        assert_eq!(url_deadline("https://rr1.googlevideo.com/videoplayback?expire=1796550000&itag=251"), Some(1796550000));
        assert_eq!(url_deadline("https://example.com/a.mp3"), None);
    }
}
