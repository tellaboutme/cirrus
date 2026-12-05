//! cirrus — the window. Runs only while visible; music lives in cirrusd.
//!
//! Threads: the Slint/winit UI thread (main) + one current-thread tokio runtime ("net") for HTTP,
//! image decoding hand-off and the daemon socket.

mod daemon;
mod media;

use cirrus_core::models::{Playability, Track};
use cirrus_core::{Api, keystore, track_ref};
use cirrus_proto::{Event, Repeat, Request, Settings, Status, TrackRef, unix_ms};
use slint::{ComponentHandle, Model, ModelRc, SharedPixelBuffer, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use tokio::sync::mpsc;

slint::include_modules!();

/// Commands from the UI thread to the net thread.
enum NetCmd {
    LoadLikes,
    LoadFeed,
    Cover { key: String, url: String, size: u32 },
    Wave { key: String, url: String },
    Daemon(Request),
}

/// A list entry as the UI keeps it (Send, no images).
#[derive(Clone)]
struct Item {
    track: TrackRef,
    playable: bool,
    likes: Option<u64>,
    art_url: String,
    wave_url: String,
}

fn item(t: &Track) -> Item {
    Item {
        track: track_ref(t),
        playable: t.playability() == Playability::Playable,
        likes: t.likes_count,
        art_url: t.artwork(cirrus_core::models::ArtSize::S120).unwrap_or_default(),
        wave_url: t.waveform_url.clone().unwrap_or_default(),
    }
}

/// What a row in the list stands for.
#[derive(Clone, Copy, PartialEq)]
enum Slot {
    Track(usize),
    Divider(usize),
}

struct State {
    lang: &'static str,
    items: Vec<Item>,
    slots: Vec<Slot>,
    expanded: HashSet<usize>,
    model: Rc<VecModel<Row>>,
    images: HashMap<String, slint::Image>,
    image_order: Vec<String>,
    pending: HashSet<String>,
    current_id: Option<u64>,
    now: Option<TrackRef>,
    status: Status,
    settings: Settings,
    context: String,
    liked_ids: HashSet<u64>,
    page: i32,
}

const IMAGE_CACHE: usize = 400;

fn fmt_dur(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

fn fmt_count(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..10_000 => format!("{:.1}k", n as f64 / 1000.0).replace(".0k", "k"),
        10_000..1_000_000 => format!("{}k", n / 1000),
        _ => format!("{:.1}M", n as f64 / 1e6).replace(".0M", "M"),
    }
}

/// Russian plural: one / few / many.
fn ru_plural(n: usize, one: &str, few: &str, many: &str) -> String {
    let (m10, m100) = (n % 10, n % 100);
    let w = if m10 == 1 && m100 != 11 {
        one
    } else if (2..=4).contains(&m10) && !(12..=14).contains(&m100) {
        few
    } else {
        many
    };
    format!("{n} {w}")
}

fn meta_line(lang: &str, user: &str, n: usize, total_ms: u64) -> String {
    let h = total_ms / 3_600_000;
    let m = total_ms / 60_000 % 60;
    if lang == "ru" {
        format!("{user} · {} · {h} ч {m} мин", ru_plural(n, "трек", "трека", "треков"))
    } else {
        format!("{user} · {n} track{} · {h} h {m} min", if n == 1 { "" } else { "s" })
    }
}

impl State {
    /// Groups consecutive unavailable tracks behind one divider.
    fn rebuild_slots(&mut self) {
        self.slots.clear();
        let mut i = 0;
        while i < self.items.len() {
            if self.items[i].playable {
                self.slots.push(Slot::Track(i));
                i += 1;
                continue;
            }
            let start = i;
            while i < self.items.len() && !self.items[i].playable {
                i += 1;
            }
            self.slots.push(Slot::Divider(start));
            if self.expanded.contains(&start) {
                self.slots.extend((start..i).map(Slot::Track));
            }
        }
    }

    fn group_len(&self, start: usize) -> usize {
        self.items[start..].iter().take_while(|it| !it.playable).count()
    }

    fn row(&self, slot: Slot) -> Row {
        match slot {
            Slot::Divider(start) => Row {
                kind: 1,
                count: self.group_len(start) as i32,
                expanded: self.expanded.contains(&start),
                group: start as i32,
                ..Default::default()
            },
            Slot::Track(i) => {
                let it = &self.items[i];
                let num = self.items[..=i].iter().filter(|x| x.playable).count();
                let art = self.images.get(&format!("a{}", it.track.id));
                let wave = self.images.get(&format!("w{}", it.track.id));
                Row {
                    kind: if it.playable { 0 } else { 2 },
                    num: if it.playable { num as i32 } else { 0 },
                    title: it.track.title.clone().into(),
                    artist: it.track.artist.clone().into(),
                    duration: fmt_dur(it.track.duration_ms).into(),
                    likes: it.likes.map(fmt_count).unwrap_or_default().into(),
                    art: art.cloned().unwrap_or_default(),
                    has_art: art.is_some(),
                    wave: wave.cloned().unwrap_or_default(),
                    has_wave: wave.is_some(),
                    playing: Some(it.track.id) == self.current_id,
                    group: -1,
                    count: 0,
                    expanded: false,
                }
            }
        }
    }

    fn refresh_rows(&mut self) {
        self.rebuild_slots();
        let rows: Vec<Row> = self.slots.iter().map(|s| self.row(*s)).collect();
        self.model.set_vec(rows);
    }

    fn update_rows_for(&self, id: u64) {
        for (r, s) in self.slots.iter().enumerate() {
            if let Slot::Track(i) = s
                && self.items[*i].track.id == id
            {
                self.model.set_row_data(r, self.row(*s));
            }
        }
    }

    fn put_image(&mut self, key: String, img: slint::Image) {
        if self.images.insert(key.clone(), img).is_none() {
            self.image_order.push(key);
        }
        while self.image_order.len() > IMAGE_CACHE {
            let old = self.image_order.remove(0);
            self.images.remove(&old);
        }
    }

    fn playable_queue(&self) -> Vec<TrackRef> {
        self.items.iter().filter(|i| i.playable).map(|i| i.track.clone()).collect()
    }
}

fn to_image(p: media::Pixels) -> slint::Image {
    slint::Image::from_rgba8(SharedPixelBuffer::clone_from_slice(&p.rgba, p.w, p.h))
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    if let Err(e) = slint::BackendSelector::new().backend_name("winit".into()).renderer_name("software".into()).select() {
        eprintln!("cirrus: {e}");
        std::process::exit(1);
    }
    let settings = cirrus_core::settings::load();
    let lang = settings.lang();
    if lang != "en" {
        let _ = slint::select_bundled_translation(lang);
    }
    let ui = AppWindow::new().expect("window");
    let model = Rc::new(VecModel::<Row>::default());
    ui.set_rows(ModelRc::from(model.clone()));
    ui.set_page(1);
    ui.set_heading(if lang == "ru" { "Лайки".into() } else { "Likes".into() });
    ui.set_loading(true);

    let st = Rc::new(RefCell::new(State {
        lang,
        items: Vec::new(),
        slots: Vec::new(),
        expanded: HashSet::new(),
        model,
        images: HashMap::new(),
        image_order: Vec::new(),
        pending: HashSet::new(),
        current_id: None,
        now: None,
        status: Status::default(),
        settings,
        context: String::new(),
        liked_ids: HashSet::new(),
        page: 1,
    }));

    let (net_tx, net_rx) = mpsc::unbounded_channel::<NetCmd>();
    let weak = ui.as_weak();
    std::thread::Builder::new().name("net".into()).spawn(move || net_thread(net_rx, weak)).expect("net thread");
    NET.with(|n| *n.borrow_mut() = Some(net_tx.clone()));
    // Position ticks: 1 Hz, only while playing (stopped otherwise).
    TICK.with(|c| *c.borrow_mut() = Some(Rc::new(slint::Timer::default())));

    wire_ui(&ui, &st, &net_tx);
    let _ = net_tx.send(NetCmd::LoadLikes);
    ui.run().expect("event loop");
    // Window closed: the UI process ends; cirrusd keeps playing.
    std::process::exit(0);
}

thread_local! {
    static TICK: RefCell<Option<Rc<slint::Timer>>> = const { RefCell::new(None) };
    static STATE: RefCell<Option<Rc<RefCell<State>>>> = const { RefCell::new(None) };
}

fn wire_ui(ui: &AppWindow, st: &Rc<RefCell<State>>, net: &mpsc::UnboundedSender<NetCmd>) {
    STATE.with(|c| *c.borrow_mut() = Some(st.clone()));
    let send = {
        let net = net.clone();
        move |r: Request| {
            let _ = net.send(NetCmd::Daemon(r));
        }
    };

    {
        let (st, net) = (st.clone(), net.clone());
        ui.on_row_needs_art(move |i| {
            let mut s = st.borrow_mut();
            let Some(Slot::Track(idx)) = s.slots.get(i as usize).copied() else { return };
            let it = s.items[idx].clone();
            let (ak, wk) = (format!("a{}", it.track.id), format!("w{}", it.track.id));
            if !it.art_url.is_empty() && !s.images.contains_key(&ak) && s.pending.insert(ak.clone()) {
                let _ = net.send(NetCmd::Cover { key: ak, url: it.art_url.clone(), size: 112 });
            }
            if !it.wave_url.is_empty() && !s.images.contains_key(&wk) && s.pending.insert(wk.clone()) {
                let _ = net.send(NetCmd::Wave { key: wk, url: it.wave_url.clone() });
            }
        });
    }
    {
        let (st, send) = (st.clone(), send.clone());
        ui.on_row_clicked(move |i| {
            let mut s = st.borrow_mut();
            match s.slots.get(i as usize).copied() {
                Some(Slot::Divider(start)) => {
                    if !s.expanded.remove(&start) {
                        s.expanded.insert(start);
                    }
                    s.refresh_rows();
                }
                Some(Slot::Track(idx)) => {
                    let it = s.items[idx].clone();
                    if !it.playable {
                        let _ = std::process::Command::new("xdg-open").arg(&it.track.permalink_url).spawn();
                        return;
                    }
                    let q = s.playable_queue();
                    let start = q.iter().position(|t| t.id == it.track.id).unwrap_or(0);
                    let context = s.context.clone();
                    drop(s);
                    send(Request::Play { tracks: q, start, context });
                }
                None => {}
            }
        });
    }
    {
        let (st, send) = (st.clone(), send.clone());
        ui.on_play_all(move |shuffle| {
            let s = st.borrow();
            let q = s.playable_queue();
            if q.is_empty() {
                return;
            }
            let start = if shuffle { (unix_ms() as usize) % q.len() } else { 0 };
            send(Request::SetShuffle(shuffle));
            send(Request::Play { tracks: q, start, context: s.context.clone() });
        });
    }
    {
        let (st, net, w) = (st.clone(), net.clone(), ui.as_weak());
        ui.on_nav(move |p| {
            let Some(ui) = w.upgrade() else { return };
            let mut s = st.borrow_mut();
            if s.page == p {
                return;
            }
            s.page = p;
            ui.set_page(p);
            let ru = s.lang == "ru";
            let title = match p {
                0 => if ru { "Лента" } else { "Feed" },
                1 => if ru { "Лайки" } else { "Likes" },
                2 => if ru { "Плейлисты" } else { "Playlists" },
                _ => if ru { "Профиль" } else { "Profile" },
            };
            ui.set_heading(title.into());
            ui.set_meta(SharedString::new());
            ui.set_error(SharedString::new());
            s.items.clear();
            s.expanded.clear();
            s.refresh_rows();
            match p {
                0 => {
                    ui.set_loading(true);
                    let _ = net.send(NetCmd::LoadFeed);
                }
                1 => {
                    ui.set_loading(true);
                    let _ = net.send(NetCmd::LoadLikes);
                }
                _ => {
                    ui.set_loading(false);
                    ui.set_meta(if ru { "скоро".into() } else { "soon".into() });
                }
            }
        });
    }

    let p = ui.global::<Player>();
    {
        let send = send.clone();
        p.on_toggle(move || send(Request::TogglePause));
    }
    {
        let send = send.clone();
        p.on_next(move || send(Request::Next));
    }
    {
        let send = send.clone();
        p.on_prev(move || send(Request::Prev));
    }
    {
        let (send, st) = (send.clone(), st.clone());
        p.on_seek(move |f| {
            let s = st.borrow();
            let Some(t) = s.current_track() else { return };
            send(Request::SeekTo { ms: (t.duration_ms as f64 * f as f64) as u64 });
        });
    }
    {
        let send = send.clone();
        p.on_set_volume(move |v| send(Request::SetVolume((v.clamp(0.0, 1.0) * 100.0).round() as u8)));
    }
    {
        let (send, st) = (send.clone(), st.clone());
        p.on_toggle_shuffle(move || send(Request::SetShuffle(!st.borrow().status.shuffle)));
    }
    {
        let (send, st) = (send.clone(), st.clone());
        p.on_cycle_repeat(move || {
            let next = match st.borrow().status.repeat {
                Repeat::Off => Repeat::All,
                Repeat::All => Repeat::One,
                Repeat::One => Repeat::Off,
            };
            send(Request::SetRepeat(next));
        });
    }
    p.on_toggle_like(|| {
        // Like/unlike arrives in phase 5 (write endpoint, only on the user's click).
    });
    {
        let (w, send) = (ui.as_weak(), send.clone());
        ui.window().on_close_requested(move || {
            let close_to_tray = STATE.with(|c| c.borrow().as_ref().map(|s| s.borrow().settings.close_to_tray)).unwrap_or(true);
            if !close_to_tray {
                send(Request::Quit);
            }
            if let Some(ui) = w.upgrade() {
                let _ = ui.hide();
            }
            let _ = slint::quit_event_loop();
            slint::CloseRequestResponse::HideWindow
        });
    }
}

impl State {
    fn current_track(&self) -> Option<&TrackRef> {
        self.now.as_ref()
    }
}

// ---- net thread --------------------------------------------------------------------------------

enum UiMsg {
    Items { page: i32, items: Vec<Item>, user: String, liked: Option<HashSet<u64>> },
    Error(i32, String),
    Image { key: String, px: media::Pixels },
    Avatar(media::Pixels),
    Daemon(Event),
}

fn post(w: &slint::Weak<AppWindow>, m: UiMsg) {
    let w = w.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = w.upgrade() {
            on_ui_msg(&ui, m);
        }
    });
}

fn net_thread(mut rx: mpsc::UnboundedReceiver<NetCmd>, w: slint::Weak<AppWindow>) {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let local = tokio::task::LocalSet::new();
    local.block_on(&rt, async move {
        let api = Api::new();
        match keystore::load_token().await {
            Ok(Some(t)) => api.set_token(Some(t)).await,
            Ok(None) => post(&w, UiMsg::Error(1, "Not signed in: run `cirrusd login --import-bsc`".into())),
            Err(e) => post(&w, UiMsg::Error(1, e.to_string())),
        }
        let http = media::reqwest_like::Client(api.clone());
        let limit = cirrus_core::settings::load().cache_limit_mb as u64;
        tokio::task::spawn_blocking(move || media::prune(limit));

        // daemon connection
        let (dtx, drx) = mpsc::unbounded_channel::<Request>();
        {
            let w = w.clone();
            tokio::task::spawn_local(async move {
                daemon::run(drx, move |e| post(&w, UiMsg::Daemon(e))).await;
            });
        }
        let _ = dtx.send(Request::RegisterUi);

        let me = std::rc::Rc::new(tokio::sync::OnceCell::<cirrus_core::models::User>::new());
        while let Some(cmd) = rx.recv().await {
            match cmd {
                NetCmd::Daemon(r) => {
                    let _ = dtx.send(r);
                }
                NetCmd::Cover { key, url, size } => {
                    let (http, w) = (http.clone(), w.clone());
                    tokio::task::spawn_local(async move {
                        if let Some(px) = media::cover(&http, &url, size).await {
                            post(&w, UiMsg::Image { key, px });
                        }
                    });
                }
                NetCmd::Wave { key, url } => {
                    let (http, w) = (http.clone(), w.clone());
                    tokio::task::spawn_local(async move {
                        if let Some(px) = media::wave(&http, &url).await {
                            post(&w, UiMsg::Image { key, px });
                        }
                    });
                }
                NetCmd::LoadLikes | NetCmd::LoadFeed => {
                    let likes = matches!(cmd, NetCmd::LoadLikes);
                    let (api, w, me) = (api.clone(), w.clone(), me.clone());
                    let http = http.clone();
                    tokio::task::spawn_local(async move {
                        let page = if likes { 1 } else { 0 };
                        let r = async {
                            let user = me.get_or_try_init(|| api.me()).await?.clone();
                            if let Some(a) = &user.avatar_url {
                                let url = cirrus_core::models::art_url(a, cirrus_core::models::ArtSize::S67);
                                if let Some(px) = media::cover(&http, &url, 60).await {
                                    post(&w, UiMsg::Avatar(px));
                                }
                            }
                            if likes {
                                let first = api.track_likes(user.id, 200).await?;
                                let all = api.all(first, 5000).await?;
                                let ids = all.iter().map(|l| l.track.id).collect();
                                Ok::<_, cirrus_core::Error>((all.iter().map(|l| item(&l.track)).collect(), user.username, Some(ids)))
                            } else {
                                let first = api.stream(100).await?;
                                let all = api.all(first, 300).await?;
                                let items = all.iter().filter_map(|s| s.track.as_ref()).map(item).collect();
                                Ok((items, user.username, None))
                            }
                        }
                        .await;
                        match r {
                            Ok((items, user, liked)) => post(&w, UiMsg::Items { page, items, user, liked }),
                            Err(e) => post(&w, UiMsg::Error(page, e.to_string())),
                        }
                    });
                }
            }
        }
    });
}

fn on_ui_msg(ui: &AppWindow, m: UiMsg) {
    let Some(st) = STATE.with(|c| c.borrow().clone()) else { return };
    let mut s = st.borrow_mut();
    match m {
        UiMsg::Items { page, items, user, liked } => {
            if page != s.page {
                return;
            }
            if let Some(l) = liked {
                s.liked_ids = l;
            }
            let playable: Vec<&Item> = items.iter().filter(|i| i.playable).collect();
            let total: u64 = playable.iter().map(|i| i.track.duration_ms).sum();
            ui.set_meta(meta_line(s.lang, &user, playable.len(), total).into());
            s.context = if page == 1 { "likes".into() } else { "feed".into() };
            s.items = items;
            s.expanded.clear();
            s.refresh_rows();
            ui.set_loading(false);
            refresh_player(ui, &s);
        }
        UiMsg::Error(page, e) => {
            if page == s.page {
                ui.set_loading(false);
                ui.set_error(e.into());
            }
        }
        UiMsg::Image { key, px } => {
            s.pending.remove(&key);
            let id: u64 = key[1..].parse().unwrap_or(0);
            let img = to_image(px);
            if key.starts_with('a') && s.current_id == Some(id) {
                let p = ui.global::<Player>();
                p.set_art(img.clone());
                p.set_has_art(true);
            }
            s.put_image(key, img);
            s.update_rows_for(id);
        }
        UiMsg::Avatar(px) => ui.set_avatar(to_image(px)),
        UiMsg::Daemon(e) => match e {
            Event::Hello { .. } => {}
            Event::Snapshot { status, queue } => {
                s.status = status;
                s.now = queue.current.and_then(|c| queue.tracks.get(c).cloned());
                set_current(ui, &mut s);
            }
            Event::Queue(queue) => {
                s.now = queue.current.and_then(|c| queue.tracks.get(c).cloned());
                set_current(ui, &mut s);
            }
            Event::Status(status) => {
                s.status = status;
                refresh_player(ui, &s);
            }
            Event::Settings(set) => s.settings = set,
            Event::Notice(n) => tracing::info!("daemon: {n}"),
            Event::Raise => {
                let _ = ui.show();
            }
        },
    }
}

fn set_current(ui: &AppWindow, s: &mut State) {
    let new_id = s.now.as_ref().map(|t| t.id);
    let old = s.current_id;
    if new_id != old {
        s.current_id = new_id;
        if let Some(o) = old {
            s.update_rows_for(o);
        }
        if let Some(n) = new_id {
            s.update_rows_for(n);
        }
        let p = ui.global::<Player>();
        match new_id.and_then(|id| s.images.get(&format!("a{id}")).cloned()) {
            Some(img) => {
                p.set_art(img);
                p.set_has_art(true);
            }
            None => {
                p.set_has_art(false);
                if let Some(t) = &s.now {
                    let url = t.artwork.replace("t500x500", "t120x120");
                    let key = format!("a{}", t.id);
                    if !url.is_empty() && s.pending.insert(key.clone()) {
                        NET.with(|n| {
                            if let Some(n) = n.borrow().as_ref() {
                                let _ = n.send(NetCmd::Cover { key, url, size: 112 });
                            }
                        });
                    }
                }
            }
        }
    }
    refresh_player(ui, s);
}

thread_local! {
    static NET: RefCell<Option<mpsc::UnboundedSender<NetCmd>>> = const { RefCell::new(None) };
}

fn refresh_player(ui: &AppWindow, s: &State) {
    let p = ui.global::<Player>();
    let st = &s.status;
    p.set_has_track(s.now.is_some());
    if let Some(t) = &s.now {
        p.set_title(t.title.clone().into());
        p.set_artist(t.artist.clone().into());
        p.set_duration(fmt_dur(t.duration_ms).into());
        p.set_liked(s.liked_ids.contains(&t.id));
    }
    p.set_playing(st.playing);
    p.set_volume(st.volume as f32 / 100.0);
    p.set_shuffle(st.shuffle);
    p.set_repeat(match st.repeat {
        Repeat::Off => 0,
        Repeat::All => 1,
        Repeat::One => 2,
    });
    update_position(ui, s);
    // 1 Hz tick only while playing.
    TICK.with(|t| {
        let Some(t) = t.borrow().clone() else { return };
        if st.playing && s.now.is_some() {
            if !t.running() {
                let w = ui.as_weak();
                t.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(1), move || {
                    if let (Some(ui), Some(st)) = (w.upgrade(), STATE.with(|c| c.borrow().clone())) {
                        update_position(&ui, &st.borrow());
                    }
                });
            }
        } else {
            t.stop();
        }
    });
}

fn update_position(ui: &AppWindow, s: &State) {
    let p = ui.global::<Player>();
    let dur = s.now.as_ref().map(|t| t.duration_ms).unwrap_or(0);
    let pos = s.status.position_now(unix_ms()).min(dur);
    p.set_position(fmt_dur(pos).into());
    p.set_progress(if dur > 0 { pos as f32 / dur as f32 } else { 0.0 });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn russian_plurals() {
        assert_eq!(ru_plural(1, "трек", "трека", "треков"), "1 трек");
        assert_eq!(ru_plural(3, "трек", "трека", "треков"), "3 трека");
        assert_eq!(ru_plural(11, "трек", "трека", "треков"), "11 треков");
        assert_eq!(ru_plural(530, "трек", "трека", "треков"), "530 треков");
        assert_eq!(ru_plural(22, "трек", "трека", "треков"), "22 трека");
    }

    #[test]
    fn counts() {
        assert_eq!(fmt_count(842), "842");
        assert_eq!(fmt_count(3100), "3.1k");
        assert_eq!(fmt_count(12_400), "12k");
        assert_eq!(fmt_count(2_000_000), "2M");
        assert_eq!(fmt_dur(221_000), "3:41");
    }
}
