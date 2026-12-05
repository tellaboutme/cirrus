//! cirrus — the window. Runs only while visible; music lives in cirrusd.
//!
//! Threads: the Slint/winit UI thread (main) + one current-thread tokio runtime ("net", see net.rs)
//! for HTTP, image decoding hand-off and the daemon socket.

mod daemon;
mod media;
mod model;
mod net;

use cirrus_proto::{Event, QueueView, Repeat, Request, Settings, Status, TrackRef, unix_ms};
use model::*;
use net::{Content, NetCmd, Sugg, UiMsg};
use slint::{ComponentHandle, Model, ModelRc, SharedPixelBuffer, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;
use tokio::sync::mpsc;

slint::include_modules!();

const IMAGE_CACHE: usize = 500;
/// Decoded pixels kept at most (banners are ~2.5 MB, cards ~0.2 MB).
const IMAGE_BYTES: usize = 48 << 20;
const COVER_PX: u32 = 64;
const CARD_PX: u32 = 240;

/// What a row in the track list stands for.
#[derive(Clone, Copy, PartialEq)]
enum Slot {
    Track(usize),
    /// First item of the group, group size.
    Divider(usize, usize),
}

enum MenuTarget {
    Track(Box<Item>),
    Card(CardItem),
}

// Menu actions.
const A_PLAY_NEXT: i32 = 1;
const A_ENQUEUE: i32 = 2;
const A_LIKE: i32 = 3;
const A_ADD_TO: i32 = 4;
const A_REMOVE_FROM: i32 = 5;
const A_REPOST: i32 = 6;
const A_ARTIST: i32 = 7;
const A_OPEN: i32 = 8;
const A_COPY: i32 = 9;
const A_STATION: i32 = 10;
const A_PL_PLAY: i32 = 11;
const A_PL_SHUFFLE: i32 = 12;
const A_PL_ENQUEUE: i32 = 13;
const A_PL_LIKE: i32 = 14;
const A_FOLLOW: i32 = 21;

struct State {
    /// Tab switch on the same page: the old list fades out until then, new content waits for it.
    swap_at: Option<std::time::Instant>,
    lang: &'static str,
    ui: slint::Weak<AppWindow>,
    net: mpsc::UnboundedSender<NetCmd>,
    page: Page,
    tab: i32,
    history: Vec<(Page, i32)>,
    forward: Vec<(Page, i32)>,
    generation: u64,
    header_key: String,
    header_own: bool,
    header_action: i32,
    header_action_on: bool,
    items: Vec<Item>,
    slots: Vec<Slot>,
    expanded: HashSet<usize>,
    rows: Rc<VecModel<Row>>,
    cards: Vec<CardItem>,
    card_model: Rc<VecModel<Card>>,
    suggs: Vec<Sugg>,
    sugg_model: Rc<VecModel<Suggestion>>,
    sugg_sel: i32,
    query: String,
    images: HashMap<String, slint::Image>,
    /// Waveform levels by image key; pictures are drawn from them at the current width.
    wave_bars: HashMap<String, Vec<f32>>,
    /// On-screen waveform width (logical px) and the window scale.
    wave_w: f32,
    scale: f32,
    /// Rows folding away: the slots to show once they are gone.
    morph_to: Option<Vec<Slot>>,
    image_order: Vec<String>,
    image_bytes: usize,
    pending: HashSet<String>,
    current_id: Option<u64>,
    now: Option<TrackRef>,
    status: Status,
    queue: QueueView,
    settings: Settings,
    liked: HashSet<u64>,
    me_id: u64,
    menu_target: Option<MenuTarget>,
    menu_model: Rc<VecModel<MenuEntry>>,
    my_playlists: Vec<CardItem>,
    picker_model: Rc<VecModel<Card>>,
    picker_track: u64,
    track_users: HashMap<u64, u64>,
    /// Start playing the list of this load generation when it arrives (stations).
    autoplay_gen: Option<u64>,
    reposted: HashSet<u64>,
    side: Vec<CardItem>,
    side_model: Rc<VecModel<Card>>,
    banner_key: String,
}

thread_local! {
    static STATE: RefCell<Option<Rc<RefCell<State>>>> = const { RefCell::new(None) };
    static TICK: slint::Timer = slint::Timer::default();
    static TOAST: slint::Timer = slint::Timer::default();
    static DEBOUNCE: slint::Timer = slint::Timer::default();
    static ENTER: slint::Timer = slint::Timer::default();
    static LIST_ENTER: slint::Timer = slint::Timer::default();
    static SWIPE: slint::Timer = slint::Timer::default();
    static HOVER: slint::Timer = slint::Timer::default();
    static WAVES: slint::Timer = slint::Timer::default();
    static MORPH: slint::Timer = slint::Timer::default();
    static SETTLE: slint::Timer = slint::Timer::default();
}

/// Order of a slot in the list: a group's divider sits just before its first track.
fn slot_key(s: &Slot) -> usize {
    match s {
        Slot::Divider(first, _) => first * 2,
        Slot::Track(i) => i * 2 + 1,
    }
}

fn state() -> Option<Rc<RefCell<State>>> {
    STATE.with(|c| c.borrow().clone())
}

fn color(c: [u8; 3]) -> slint::Color {
    slint::Color::from_rgb_u8(c[0], c[1], c[2])
}

fn tints(id: u64) -> (slint::Color, slint::Color) {
    let (a, b) = tint(id);
    (color(a), color(b))
}

fn to_image(p: media::Pixels) -> slint::Image {
    slint::Image::from_rgba8(SharedPixelBuffer::clone_from_slice(&p.rgba, p.w, p.h))
}

fn small_art(url: &str) -> String {
    url.replace("t500x500", "t120x120")
}

impl State {
    fn send(&self, c: NetCmd) {
        let _ = self.net.send(c);
    }

    fn daemon(&self, r: Request) {
        self.send(NetCmd::Daemon(r));
    }

    fn tr(&self, en: &'static str, ru: &'static str) -> &'static str {
        tr(self.lang, en, ru)
    }

    /// Whether an item is listed (the feed can hide reposts).
    fn visible(&self, it: &Item) -> bool {
        !(it.repost && self.page == Page::Feed && !self.settings.feed_reposts)
    }

    /// Groups consecutive unavailable tracks behind one divider (hidden items do not count).
    fn rebuild_slots(&mut self) {
        self.slots.clear();
        let vis: Vec<usize> = (0..self.items.len()).filter(|i| self.visible(&self.items[*i])).collect();
        let mut k = 0;
        while k < vis.len() {
            let i = vis[k];
            if self.items[i].playable() {
                self.slots.push(Slot::Track(i));
                k += 1;
                continue;
            }
            let start = k;
            while k < vis.len() && !self.items[vis[k]].playable() {
                k += 1;
            }
            let first = vis[start];
            self.slots.push(Slot::Divider(first, k - start));
            if self.expanded.contains(&first) {
                self.slots.extend(vis[start..k].iter().map(|i| Slot::Track(*i)));
            }
        }
    }

    fn row(&self, slot: Slot, num: usize) -> Row {
        match slot {
            Slot::Divider(start, count) => Row {
                kind: 1,
                count: count as i32,
                expanded: self.expanded.contains(&start),
                ..Default::default()
            },
            Slot::Track(i) => {
                let it = &self.items[i];
                let id = it.track.id;
                let art = self.images.get(&format!("a{id}"));
                let wave = self.images.get(&format!("w{id}"));
                let rep_art = it.reposter.as_ref().and_then(|r| self.images.get(&format!("r{}", r.0)));
                let (c1, c2) = tints(id);
                let playing_id = it.play.as_ref().map(|p| p.id).unwrap_or(id);
                Row {
                    kind: if it.playable() { 0 } else { 2 },
                    num: if it.playable() { num as i32 } else { 0 },
                    title: it.track.title.clone().into(),
                    artist: it.track.artist.clone().into(),
                    duration: fmt_dur(it.track.duration_ms).into(),
                    likes: it.likes.map(fmt_count).unwrap_or_default().into(),
                    liked: self.liked.contains(&id),
                    art: art.cloned().unwrap_or_default(),
                    has_art: art.is_some(),
                    c1,
                    c2,
                    wave: wave.cloned().unwrap_or_default(),
                    has_wave: wave.is_some(),
                    playing: self.current_id.is_some_and(|c| c == id || c == playing_id),
                    reposter: it.reposter.as_ref().map(|r| r.1.clone()).unwrap_or_default().into(),
                    reposter_art: rep_art.cloned().unwrap_or_default(),
                    has_reposter_art: rep_art.is_some(),
                    ..Default::default()
                }
            }
        }
    }

    /// Draws a waveform picture for the current row width.
    fn wave_image(&self, bars: &[f32]) -> slint::Image {
        let w = if self.wave_w > 0.0 { self.wave_w } else { 300.0 };
        to_image(media::render_wave(bars, (w * self.scale).round() as u32, (28.0 * self.scale).round() as u32, self.scale))
    }

    /// The rows got wider or narrower: redraw the listed waveforms (others are redrawn on demand).
    fn redraw_waves(&mut self) {
        self.images.retain(|k, _| !k.starts_with('w'));
        self.image_order.retain(|k| !k.starts_with('w'));
        let ids: Vec<u64> = self.items.iter().map(|it| it.track.id).collect();
        for id in ids {
            let key = format!("w{id}");
            if let Some(b) = self.wave_bars.get(&key) {
                let img = self.wave_image(b);
                self.put_image(key, img);
            }
        }
        for r in 0..self.rows.row_count() {
            if let Some(Slot::Track(i)) = self.slots.get(r).copied()
                && let Some(mut row) = self.rows.row_data(r)
            {
                let img = self.images.get(&format!("w{}", self.items[i].track.id));
                row.has_wave = img.is_some();
                row.wave = img.cloned().unwrap_or_default();
                self.rows.set_row_data(r, row);
            }
        }
    }

    /// Like `refresh_rows`, but animated: rows that appear grow out of the list one after another,
    /// rows that go away fold up first (reposts on/off, a group of unavailable tracks opened).
    fn morph_rows(&mut self) {
        if let Some(to) = self.morph_to.take() {
            self.apply_slots(to);
        }
        let old = self.slots.clone();
        self.rebuild_slots();
        let new = std::mem::replace(&mut self.slots, old);
        let keep: HashSet<usize> = new.iter().map(slot_key).collect();
        let mut n = 0;
        for r in 0..self.slots.len() {
            if !keep.contains(&slot_key(&self.slots[r]))
                && let Some(mut row) = self.rows.row_data(r)
            {
                row.leave = true;
                row.enter = false;
                row.stagger = n.min(8);
                n += 1;
                self.rows.set_row_data(r, row);
            }
        }
        if n == 0 {
            self.apply_slots(new);
            return;
        }
        self.morph_to = Some(new);
        let wait = 470 + 28 * n.min(8) as u64;
        MORPH.with(|t| {
            t.start(slint::TimerMode::SingleShot, Duration::from_millis(wait), || {
                if let Some(st) = state() {
                    let mut s = st.borrow_mut();
                    if let Some(to) = s.morph_to.take() {
                        s.apply_slots(to);
                    }
                }
            })
        });
    }

    /// Turns the listed rows into `new` with the fewest model changes; new rows animate in.
    fn apply_slots(&mut self, new: Vec<Slot>) {
        let old = std::mem::take(&mut self.slots);
        let (mut i, mut j, mut pos, mut n) = (0, 0, 0, 0);
        while i < old.len() || j < new.len() {
            let ko = old.get(i).map(slot_key);
            let kn = new.get(j).map(slot_key);
            match (ko, kn) {
                (Some(a), Some(b)) if a == b => {
                    if matches!(new[j], Slot::Divider(..)) || old[i] != new[j] {
                        let row = self.row(new[j], 0);
                        self.rows.set_row_data(pos, row);
                    }
                    i += 1;
                    j += 1;
                    pos += 1;
                }
                (Some(a), b) if b.is_none_or(|b| a < b) => {
                    self.rows.remove(pos);
                    i += 1;
                }
                _ => {
                    let mut row = self.row(new[j], 0);
                    row.enter = true;
                    row.stagger = n.min(10);
                    n += 1;
                    self.rows.insert(pos, row);
                    j += 1;
                    pos += 1;
                }
            }
        }
        self.slots = new;
        if n > 0 {
            // forget the entrance once it has played, so scrolling back does not replay it
            SETTLE.with(|t| {
                t.start(slint::TimerMode::SingleShot, Duration::from_millis(900), || {
                    if let Some(st) = state() {
                        let s = st.borrow();
                        for r in 0..s.rows.row_count() {
                            if let Some(mut row) = s.rows.row_data(r)
                                && row.enter
                            {
                                row.enter = false;
                                s.rows.set_row_data(r, row);
                            }
                        }
                    }
                })
            });
        }
    }

    fn refresh_rows(&mut self) {
        self.morph_to = None;
        self.rebuild_slots();
        let mut n = 0;
        let rows: Vec<Row> = self
            .slots
            .iter()
            .map(|s| {
                if let Slot::Track(i) = s
                    && self.items[*i].playable()
                {
                    n += 1;
                }
                self.row(*s, n)
            })
            .collect();
        self.rows.set_vec(rows);
    }

    /// Re-renders the rows of one track (art arrived, like changed, now playing...).
    fn update_rows_for(&self, id: u64) {
        for (r, s) in self.slots.iter().enumerate() {
            if let Slot::Track(i) = s {
                let it = &self.items[*i];
                if it.track.id == id || it.play.as_ref().is_some_and(|p| p.id == id) {
                    let num = self.rows.row_data(r).map(|x| x.num).unwrap_or(0);
                    let mut row = self.row(*s, 0);
                    row.num = num;
                    self.rows.set_row_data(r, row);
                }
            }
        }
    }

    fn card(&self, c: &CardItem) -> Card {
        let art = self.images.get(&c.key());
        let (c1, c2) = tints(c.id);
        Card {
            title: c.title.clone().into(),
            sub: c.sub.clone().into(),
            art: art.cloned().unwrap_or_default(),
            has_art: art.is_some(),
            c1,
            c2,
            round: c.kind == CardKind::User,
            on: c.on,
        }
    }

    /// Follow state of a person in the "who to follow" list.
    fn set_side_follow(&mut self, id: u64, on: bool) {
        if let Some(i) = self.side.iter().position(|c| c.id == id) {
            self.side[i].on = on;
            let card = self.card(&self.side[i]);
            self.side_model.set_row_data(i, card);
        }
    }

    fn sugg(&self, s: &Sugg) -> Suggestion {
        let key = sugg_key(s);
        let art = self.images.get(&key);
        let (c1, c2) = tints(s.id);
        Suggestion {
            kind: s.kind,
            title: s.title.clone().into(),
            sub: s.sub.clone().into(),
            art: art.cloned().unwrap_or_default(),
            has_art: art.is_some(),
            c1,
            c2,
        }
    }

    fn put_image(&mut self, key: String, img: slint::Image) {
        let bytes = |i: &slint::Image| (i.size().width * i.size().height * 4) as usize;
        self.image_bytes += bytes(&img);
        match self.images.insert(key.clone(), img) {
            Some(old) => self.image_bytes -= bytes(&old),
            None => self.image_order.push(key),
        }
        // oldest first, until both the count and the byte budget fit (on-screen ones are re-requested)
        let mut n = 0;
        while n < self.image_order.len() && (self.image_order.len() - n > IMAGE_CACHE || self.image_bytes > IMAGE_BYTES) {
            if let Some(old) = self.images.remove(&self.image_order[n]) {
                self.image_bytes -= bytes(&old);
            }
            n += 1;
        }
        self.image_order.drain(..n);
    }

    fn want(&mut self, key: String, url: &str, size: u32) {
        if !url.is_empty() && !self.images.contains_key(&key) && self.pending.insert(key.clone()) {
            self.send(NetCmd::Cover { key, url: url.to_string(), size });
        }
    }

    /// Playable tracks of the current list, as the daemon should play them.
    fn play_list(&self) -> Vec<TrackRef> {
        self.items.iter().filter(|i| self.visible(i)).filter_map(|i| i.play.clone().map(|mut p| {
            // Show the original's name and art even when another upload plays.
            p.title = i.track.title.clone();
            p.artist = i.track.artist.clone();
            if !i.track.artwork.is_empty() {
                p.artwork = i.track.artwork.clone();
            }
            p
        })).collect()
    }

    fn context(&self, ui: &AppWindow) -> String {
        match &self.page {
            Page::Likes => "likes".into(),
            Page::Feed => "feed".into(),
            Page::Search(q) => format!("search: {q}"),
            Page::Station { title, .. } => format!("station: {title}"),
            _ => ui.get_page_title().to_string(),
        }
    }
}

fn sugg_key(s: &Sugg) -> String {
    match s.kind {
        1 => format!("a{}", s.id),
        2 => format!("u{}", s.id),
        3 => format!("p{}", s.id),
        _ => String::new(),
    }
}

fn main() {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_writer(std::io::stderr).init();
    if let Err(e) = slint::BackendSelector::new().backend_name("winit".into()).renderer_name("software".into()).select() {
        eprintln!("cirrus: {e}");
        std::process::exit(1);
    }
    // Wayland app_id: matches cirrus.desktop and lets Hyprland rules target the window.
    let _ = slint::set_xdg_app_id("cirrus");
    let settings = cirrus_core::settings::load();
    let lang = settings.lang();
    let _ = slint::select_bundled_translation(lang);
    let ui = AppWindow::new().expect("window");
    let rows = Rc::new(VecModel::<Row>::default());
    let card_model = Rc::new(VecModel::<Card>::default());
    let sugg_model = Rc::new(VecModel::<Suggestion>::default());
    let menu_model = Rc::new(VecModel::<MenuEntry>::default());
    let picker_model = Rc::new(VecModel::<Card>::default());
    let side_model = Rc::new(VecModel::<Card>::default());
    ui.set_side(ModelRc::from(side_model.clone()));
    ui.set_rows(ModelRc::from(rows.clone()));
    ui.set_cards(ModelRc::from(card_model.clone()));
    ui.set_suggestions(ModelRc::from(sugg_model.clone()));
    ui.set_menu_items(ModelRc::from(menu_model.clone()));
    ui.set_picker_items(ModelRc::from(picker_model.clone()));
    set_prefs(&ui, &settings);

    let (net_tx, net_rx) = mpsc::unbounded_channel::<NetCmd>();
    let st = Rc::new(RefCell::new(State {
        swap_at: None,
        lang,
        ui: ui.as_weak(),
        net: net_tx,
        page: Page::Likes,
        tab: 0,
        history: Vec::new(),
        forward: Vec::new(),
        generation: 0,
        header_key: String::new(),
        header_own: false,
        header_action: 0,
        header_action_on: false,
        items: Vec::new(),
        slots: Vec::new(),
        expanded: HashSet::new(),
        rows,
        cards: Vec::new(),
        card_model,
        suggs: Vec::new(),
        sugg_model,
        sugg_sel: -1,
        query: String::new(),
        images: HashMap::new(),
        image_order: Vec::new(),
        image_bytes: 0,
        wave_bars: HashMap::new(),
        wave_w: 0.0,
        scale: 1.0,
        morph_to: None,
        pending: HashSet::new(),
        current_id: None,
        now: None,
        status: Status::default(),
        queue: QueueView::default(),
        settings,
        liked: HashSet::new(),
        me_id: 0,
        menu_target: None,
        menu_model,
        my_playlists: Vec::new(),
        picker_model,
        picker_track: 0,
        track_users: HashMap::new(),
        autoplay_gen: None,
        reposted: HashSet::new(),
        side: Vec::new(),
        side_model: side_model.clone(),
        banner_key: String::new(),
    }));
    STATE.with(|c| *c.borrow_mut() = Some(st.clone()));

    let weak = ui.as_weak();
    std::thread::Builder::new()
        .name("net".into())
        .spawn(move || {
            net::run(
                net_rx,
                move |m| {
                    let w = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            on_msg(&ui, m);
                        }
                    });
                },
                lang,
            )
        })
        .expect("net thread");

    wire(&ui);
    hook_winit(&ui);
    // CIRRUS_START opens another first page (used for screenshots/tests): feed, library, settings, queue, search:<q>.
    let start = match std::env::var("CIRRUS_START").unwrap_or_default().as_str() {
        "feed" => Page::Feed,
        "library" => Page::Library,
        "settings" => Page::Settings,
        "queue" => Page::Queue,
        s if s.starts_with("search:") => Page::Search(s[7..].to_string()),
        s if s.starts_with("user:") => Page::User(s[5..].parse().unwrap_or(0)),
        s if s.starts_with("playlist:") => Page::Playlist(s[9..].parse().unwrap_or(0)),
        s if s.starts_with("station:") => Page::Station { urn: format!("soundcloud:track-stations:{}", &s[8..]), title: "Station".into() },
        _ => Page::Likes,
    };
    let tab = std::env::var("CIRRUS_TAB").ok().and_then(|t| t.parse().ok()).unwrap_or(0);
    show(&ui, start, tab, false);
    // CIRRUS_DEMO_TOGGLE=<ms>: flips the feed's reposts filter after <ms> (screenshots of the animation).
    let demo = std::env::var("CIRRUS_DEMO_TOGGLE").ok().and_then(|v| v.parse::<u64>().ok());
    let demo_timer = slint::Timer::default();
    if let Some(ms) = demo {
        let w = ui.as_weak();
        demo_timer.start(slint::TimerMode::Repeated, Duration::from_millis(ms), move || {
            if let Some(ui) = w.upgrade() {
                ui.invoke_toggle_reposts();
            }
        });
    }
    ui.run().expect("event loop");
    // Window closed: the UI process ends; cirrusd keeps playing.
    std::process::exit(0);
}

fn set_prefs(ui: &AppWindow, s: &Settings) {
    let p = ui.global::<Prefs>();
    p.set_language(match s.language.as_str() {
        "en" => 1,
        "ru" => 2,
        _ => 0,
    });
    p.set_discord(s.discord);
    p.set_notifications(s.notifications);
    p.set_autoplay(s.autoplay);
    p.set_youtube(s.youtube_fallback);
    p.set_youtube_ok(true);
    cirrus_core::models::set_fallback(s.youtube_fallback);
    p.set_close_to_tray(s.close_to_tray);
    p.set_redirect_uri(cirrus_core::official::REDIRECT.into());
    ui.set_feed_reposts(s.feed_reposts);
    p.set_cache(match s.cache_limit_mb {
        0..=200 => 0,
        201..=400 => 1,
        _ => 2,
    });
}

/// Opens a page. `push` keeps the current one for Back.
fn show(ui: &AppWindow, page: Page, tab: i32, push: bool) {
    show_dir(ui, page, tab, push, false);
}

/// Like `show`; `from_left` slides the new page in from the left (going back).
fn show_dir(ui: &AppWindow, page: Page, tab: i32, push: bool, from_left: bool) {
    let Some(st) = state() else { return };
    let mut s = st.borrow_mut();
    let same_page = s.page == page;
    if push && !(same_page && s.tab == tab) {
        let cur = (s.page.clone(), s.tab);
        s.history.push(cur);
        if s.history.len() > 40 {
            s.history.remove(0);
        }
        s.forward.clear();
    }
    let own = matches!(page, Page::User(id) if id == s.me_id);
    s.page = page.clone();
    s.tab = tab;
    s.generation += 1;
    // Another tab of the same page: keep the old list while it fades out, swap when data comes.
    let tab_swap = same_page && !matches!(page, Page::Settings | Page::Queue);
    if tab_swap {
        s.swap_at = Some(std::time::Instant::now() + Duration::from_millis(150));
    } else {
        s.swap_at = None;
        s.items.clear();
        s.cards.clear();
        s.expanded.clear();
        s.refresh_rows();
        s.card_model.set_vec(Vec::new());
    }
    ui.set_page(page.index());
    ui.set_can_back(!s.history.is_empty());
    ui.set_error(SharedString::new());
    ui.set_chip(tab);
    ui.set_menu_open(false);
    ui.set_suggest_open(false);
    // The list fades in when its content arrives.
    ui.set_list_entered(false);
    if !same_page {
        // A new page: reset the header to what is known now, so it does not jump when data comes.
        s.header_key.clear();
        s.banner_key.clear();
        s.header_action = 0;
        ui.set_page_title(match &page {
            Page::Search(q) => q.clone().into(),
            Page::Station { title, .. } => title.clone().into(),
            _ => SharedString::new(),
        });
        ui.set_sub(match &page {
            Page::Station { .. } => s.tr("Station", "Станция").into(),
            _ => SharedString::new(),
        });
        ui.set_action(match &page {
            Page::User(_) if !own => 2,
            _ => 0,
        });
        ui.set_action_on(false);
        ui.set_desc(SharedString::new());
        ui.set_stats(ModelRc::default());
        ui.set_has_banner(false);
        ui.set_banner(slint::Image::default());
        let id = match page {
            Page::Playlist(i) | Page::User(i) => i,
            _ => 0,
        };
        let (c1, c2) = tints(id);
        ui.set_header_c1(c1);
        ui.set_header_c2(c2);
        ui.set_header_round(matches!(page, Page::User(_)));
        ui.set_show_header_art(matches!(page, Page::Playlist(_) | Page::User(_)));
        let key = match page {
            Page::Playlist(i) => format!("p{i}"),
            Page::User(i) => format!("u{i}"),
            _ => String::new(),
        };
        match s.images.get(&key).cloned() {
            Some(img) => {
                ui.set_header_art(img);
                ui.set_has_header_art(true);
            }
            None => {
                ui.set_header_art(slint::Image::default());
                ui.set_has_header_art(false);
            }
        }
        s.header_key = key;
        let chips: Vec<SharedString> = page_tabs(&page, own, s.lang).into_iter().map(Into::into).collect();
        ui.set_chips(if chips.is_empty() { ModelRc::default() } else { ModelRc::new(VecModel::from(chips)) });
    }
    // Page transition only for another page; tabs of one page swap just the list (see swap_at).
    // A finished swipe is reset here.
    ui.set_swiping(false);
    ui.set_swipe(0.0);
    if !same_page {
        ui.set_enter_back(from_left);
        ui.set_entered(false);
        let w = ui.as_weak();
        ENTER.with(|t| {
            t.start(slint::TimerMode::SingleShot, Duration::from_millis(16), move || {
                if let Some(ui) = w.upgrade() {
                    ui.set_entered(true);
                }
            })
        });
    }
    match &page {
        Page::Settings => {
            ui.set_view(2);
            ui.set_loading(false);
        }
        Page::Queue => {
            ui.set_view(0);
            ui.set_loading(false);
            fill_queue(&mut s);
            list_enter(ui);
        }
        _ => {
            if !tab_swap {
                ui.set_view(if tab_is_cards(&page, own, tab) { 1 } else { 0 });
            }
            ui.set_loading(true);
        }
    }
    if !matches!(page, Page::Settings | Page::Queue) {
        let generation = s.generation;
        s.send(NetCmd::Load { generation, page, tab });
    }
}

/// Fades the list in (content arrived).
fn list_enter(ui: &AppWindow) {
    ui.set_list_entered(false);
    let w = ui.as_weak();
    LIST_ENTER.with(|t| {
        t.start(slint::TimerMode::SingleShot, Duration::from_millis(16), move || {
            if let Some(ui) = w.upgrade() {
                ui.set_list_entered(true);
            }
        })
    });
}

/// The queue page shows what is playing now and what comes next.
fn fill_queue(s: &mut State) {
    let from = s.queue.current.unwrap_or(0);
    s.items = s
        .queue
        .tracks
        .iter()
        .skip(from)
        .map(|t| Item {
            track: t.clone(),
            play: Some(t.clone()),
            likes: None,
            art_url: small_art(&t.artwork),
            wave_url: String::new(),
            user_id: s.track_users.get(&t.id).copied().unwrap_or(0),
            repost: false,
            reposter: None,
        })
        .collect();
    s.refresh_rows();
}

fn back(ui: &AppWindow) {
    let Some(st) = state() else { return };
    let prev = {
        let mut s = st.borrow_mut();
        let prev = s.history.pop();
        if prev.is_some() {
            let cur = (s.page.clone(), s.tab);
            s.forward.push(cur);
        }
        prev
    };
    match prev {
        Some((p, t)) => show_dir(ui, p, t, false, true),
        None => {
            ui.set_swiping(false);
            ui.set_swipe(0.0);
        }
    }
}

fn forward(ui: &AppWindow) {
    let Some(st) = state() else { return };
    let next = {
        let mut s = st.borrow_mut();
        let next = s.forward.pop();
        if next.is_some() {
            let cur = (s.page.clone(), s.tab);
            s.history.push(cur);
        }
        next
    };
    if let Some((p, t)) = next {
        show_dir(ui, p, t, false, false);
    }
}

/// Mouse side buttons and layout-independent hotkeys (by physical key, so they work on any
/// keyboard layout). Runs before Slint sees the event.
fn hook_winit(ui: &AppWindow) {
    use slint::winit_030::winit::event::{ElementState, MouseButton, WindowEvent};
    use slint::winit_030::winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
    use slint::winit_030::{EventResult, WinitWindowAccessor};
    let w = ui.as_weak();
    let mods = std::cell::Cell::new(ModifiersState::empty());
    ui.window().on_winit_window_event(move |_win, ev| {
        let Some(ui) = w.upgrade() else { return EventResult::Propagate };
        match ev {
            WindowEvent::ModifiersChanged(m) => mods.set(m.state()),
            // Glide animations only for someone looking: unfocused (e.g. in a game) = 1 redraw/s.
            WindowEvent::Focused(f) => ui.set_window_focused(*f),
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Back, .. } => {
                back(&ui);
                return EventResult::PreventDefault;
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Forward, .. } => {
                forward(&ui);
                return EventResult::PreventDefault;
            }
            WindowEvent::KeyboardInput { event, is_synthetic: false, .. } if event.state == ElementState::Pressed => {
                let PhysicalKey::Code(code) = event.physical_key else { return EventResult::Propagate };
                let m = mods.get();
                if ui.global::<Edit>().get_typing() {
                    // Text fields match Ctrl shortcuts by the produced letter, so on the Russian
                    // layout Ctrl+A arrives as Ctrl+ф. Re-send it as the Latin letter of that key.
                    let latin = match code {
                        KeyCode::KeyA => "a",
                        KeyCode::KeyC => "c",
                        KeyCode::KeyV => "v",
                        KeyCode::KeyX => "x",
                        KeyCode::KeyZ => "z",
                        KeyCode::KeyY => "y",
                        _ => return EventResult::Propagate,
                    };
                    let produced = event.logical_key.to_text().unwrap_or("").to_lowercase();
                    if m.control_key() && !m.alt_key() && produced != latin {
                        let text: SharedString = latin.into();
                        let win = ui.window();
                        win.dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
                        win.dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
                        return EventResult::PreventDefault;
                    }
                    return EventResult::Propagate;
                }
                if m.alt_key() || m.super_key() {
                    return EventResult::Propagate;
                }
                let ctrl = m.control_key();
                let p = ui.global::<Player>();
                let handled = match (code, ctrl) {
                    (KeyCode::Slash | KeyCode::Period, false) | (KeyCode::KeyF | KeyCode::KeyK, true) => {
                        ui.invoke_focus_search();
                        true
                    }
                    (KeyCode::KeyN, true) => {
                        p.invoke_next();
                        true
                    }
                    (KeyCode::KeyP, true) => {
                        p.invoke_prev();
                        true
                    }
                    _ if event.repeat || ctrl => false,
                    (KeyCode::KeyL, _) => {
                        p.invoke_toggle_like();
                        true
                    }
                    (KeyCode::KeyS, _) => {
                        p.invoke_toggle_shuffle();
                        true
                    }
                    (KeyCode::KeyR, _) => {
                        p.invoke_cycle_repeat();
                        true
                    }
                    (KeyCode::KeyQ, _) => {
                        p.invoke_open_queue();
                        true
                    }
                    _ => false,
                };
                if handled {
                    return EventResult::PreventDefault;
                }
            }
            _ => {}
        }
        EventResult::Propagate
    });
}

fn wire(ui: &AppWindow) {
    {
        let w = ui.as_weak();
        ui.on_nav(move |p| {
            let Some(ui) = w.upgrade() else { return };
            let Some(st) = state() else { return };
            let me = st.borrow().me_id;
            let page = match p {
                0 => Page::Feed,
                1 => Page::Likes,
                2 => Page::Library,
                3 => Page::User(me),
                6 => Page::Settings,
                _ => Page::Queue,
            };
            let top = matches!(page, Page::Feed | Page::Likes | Page::Library);
            if top {
                let mut s = st.borrow_mut();
                s.history.clear();
                s.forward.clear();
            }
            if st.borrow().page == page && top {
                return;
            }
            show(&ui, page, 0, !top);
        });
    }
    {
        let w = ui.as_weak();
        ui.on_back(move || {
            if let Some(ui) = w.upgrade() {
                back(&ui);
            }
        });
    }
    {
        let w = ui.as_weak();
        ui.on_swipe_back(move || {
            let Some(ui) = w.upgrade() else { return };
            // Let the page slide off to the right, then show the previous one sliding in.
            ui.set_swipe(ui.window().size().width as f32 / ui.window().scale_factor());
            let w2 = ui.as_weak();
            SWIPE.with(|t| {
                t.start(slint::TimerMode::SingleShot, Duration::from_millis(170), move || {
                    if let Some(ui) = w2.upgrade() {
                        back(&ui);
                    }
                })
            });
        });
    }
    {
        let w = ui.as_weak();
        ui.on_query_edited(move |q| {
            let Some(st) = state() else { return };
            let q = q.trim().to_string();
            st.borrow_mut().query = q.clone();
            if q.is_empty() {
                if let Some(ui) = w.upgrade() {
                    ui.set_suggest_open(false);
                }
                DEBOUNCE.with(|t| t.stop());
                return;
            }
            DEBOUNCE.with(|t| {
                t.start(slint::TimerMode::SingleShot, Duration::from_millis(200), move || {
                    if let Some(st) = state() {
                        let s = st.borrow();
                        s.send(NetCmd::Suggest(s.query.clone()));
                    }
                })
            });
        });
    }
    {
        let w = ui.as_weak();
        ui.on_search_key(move |k| {
            let Some(ui) = w.upgrade() else { return };
            let Some(st) = state() else { return };
            if k == 0 {
                let sel = st.borrow().sugg_sel;
                if ui.get_suggest_open() && sel >= 0 {
                    choose_suggestion(&ui, sel as usize);
                } else {
                    let q = st.borrow().query.clone();
                    if !q.is_empty() {
                        ui.set_suggest_open(false);
                        DEBOUNCE.with(|t| t.stop());
                        show(&ui, Page::Search(q), 0, true);
                        ui.invoke_refocus();
                    }
                }
                return;
            }
            let mut s = st.borrow_mut();
            let n = s.suggs.len() as i32;
            if n == 0 {
                return;
            }
            ui.set_suggest_open(true);
            s.sugg_sel = (s.sugg_sel + k).clamp(-1, n - 1);
            ui.set_suggestion(s.sugg_sel);
        });
    }
    {
        let w = ui.as_weak();
        ui.on_suggestion_chosen(move |i| {
            if let Some(ui) = w.upgrade() {
                choose_suggestion(&ui, i as usize);
            }
        });
    }
    {
        let w = ui.as_weak();
        ui.on_row_needs_art(move |i| {
            let Some(st) = state() else { return };
            let mut s = st.borrow_mut();
            let Some(Slot::Track(idx)) = s.slots.get(i as usize).copied() else { return };
            let it = s.items[idx].clone();
            s.want(format!("a{}", it.track.id), &it.art_url, COVER_PX);
            if let Some((rid, _, url)) = &it.reposter {
                s.want(format!("r{rid}"), url, 28);
            }
            let wk = format!("w{}", it.track.id);
            if !s.images.contains_key(&wk)
                && let Some(b) = s.wave_bars.get(&wk)
            {
                let img = s.wave_image(b);
                s.put_image(wk.clone(), img);
                s.update_rows_for(it.track.id);
                return;
            }
            if !it.wave_url.is_empty() && !s.images.contains_key(&wk) && s.pending.insert(wk.clone()) {
                s.send(NetCmd::Wave { key: wk, url: it.wave_url.clone() });
            }
            let _ = &w;
        });
    }
    {
        let w = ui.as_weak();
        ui.on_row_clicked(move |i| {
            let Some(ui) = w.upgrade() else { return };
            let Some(st) = state() else { return };
            let mut s = st.borrow_mut();
            match s.slots.get(i as usize).copied() {
                Some(Slot::Divider(start, _)) => {
                    if !s.expanded.remove(&start) {
                        s.expanded.insert(start);
                    }
                    s.morph_rows();
                }
                Some(Slot::Track(idx)) => {
                    if s.page == Page::Queue {
                        let from = s.queue.current.unwrap_or(0);
                        s.daemon(Request::JumpTo(from + idx));
                        return;
                    }
                    let it = s.items[idx].clone();
                    let Some(play) = it.play else {
                        open_url(&it.track.permalink_url);
                        return;
                    };
                    let q = s.play_list();
                    let start = q.iter().position(|t| t.id == play.id).unwrap_or(0);
                    let context = s.context(&ui);
                    // keep the user's shuffle setting
                    let shuffle = s.status.shuffle;
                    s.daemon(Request::Play { tracks: q, start, context, shuffle });
                }
                None => {}
            }
        });
    }
    {
        // Waveforms are drawn at the exact width the rows give them (never stretched).
        let w = ui.as_weak();
        ui.on_wave_width(move |px| {
            let Some(ui) = w.upgrade() else { return };
            let Some(st) = state() else { return };
            let mut s = st.borrow_mut();
            let scale = ui.window().scale_factor();
            if (px - s.wave_w).abs() < 0.5 && scale == s.scale {
                return;
            }
            let first = s.wave_w == 0.0;
            s.wave_w = px;
            s.scale = scale;
            if first {
                s.redraw_waves();
                return;
            }
            // while the window is being dragged the old pictures stretch; redraw once it rests
            WAVES.with(|t| {
                t.start(slint::TimerMode::SingleShot, Duration::from_millis(120), || {
                    if let Some(st) = state() {
                        st.borrow_mut().redraw_waves();
                    }
                })
            });
        });
    }
    {
        // Resting on a row for a moment resolves its stream in the daemon: the click then starts
        // playback without the network round trips (YouTube-backed tracks: ~4 s saved).
        ui.on_row_hover(move |i| {
            let Some(st) = state() else { return };
            let s = st.borrow();
            let Some(Slot::Track(idx)) = s.slots.get(i as usize).copied() else { return };
            let Some(id) = s.items[idx].play.as_ref().map(|t| t.id) else { return };
            drop(s);
            HOVER.with(|t| {
                t.start(slint::TimerMode::SingleShot, Duration::from_millis(220), move || {
                    if let Some(st) = state() {
                        st.borrow().daemon(Request::Warm(id));
                    }
                })
            });
        });
        ui.on_row_like(move |i| {
            let Some(st) = state() else { return };
            let s = st.borrow();
            let Some(Slot::Track(idx)) = s.slots.get(i as usize).copied() else { return };
            let id = s.items[idx].track.id;
            drop(s);
            toggle_like(id);
        });
    }
    {
        let w = ui.as_weak();
        ui.on_row_menu(move |i, x, y| {
            let Some(ui) = w.upgrade() else { return };
            let Some(st) = state() else { return };
            let s = st.borrow();
            let Some(Slot::Track(idx)) = s.slots.get(i as usize).copied() else { return };
            let it = s.items[idx].clone();
            drop(s);
            open_track_menu(&ui, it, x, y);
        });
    }
    {
        let w = ui.as_weak();
        ui.on_card_clicked(move |i| {
            let Some(ui) = w.upgrade() else { return };
            let Some(st) = state() else { return };
            let c = st.borrow().cards.get(i as usize).cloned();
            match c {
                Some(c) if c.kind == CardKind::Playlist => show(&ui, Page::Playlist(c.id), 0, true),
                Some(c) if c.kind == CardKind::Station => open_station(&ui, c.url.clone(), c.title.clone(), false),
                Some(c) => show(&ui, Page::User(c.id), 0, true),
                None => {}
            }
        });
    }
    ui.on_card_needs_art(move |i| {
        let Some(st) = state() else { return };
        let mut s = st.borrow_mut();
        if let Some(c) = s.cards.get(i as usize).cloned() {
            s.want(c.key(), &c.art_url, CARD_PX);
        }
    });
    {
        let w = ui.as_weak();
        ui.on_card_menu(move |i, x, y| {
            let Some(ui) = w.upgrade() else { return };
            let Some(st) = state() else { return };
            let c = st.borrow().cards.get(i as usize).cloned();
            if let Some(c) = c {
                open_card_menu(&ui, c, x, y);
            }
        });
    }
    {
        let w = ui.as_weak();
        ui.on_chip_clicked(move |i| {
            let Some(ui) = w.upgrade() else { return };
            let Some(st) = state() else { return };
            let page = st.borrow().page.clone();
            // A tab is a step in history (mouse back returns to it), but not a page transition.
            show(&ui, page, i, true);
        });
    }
    {
        let w = ui.as_weak();
        ui.on_play_all(move |shuffle| {
            let Some(ui) = w.upgrade() else { return };
            let Some(st) = state() else { return };
            let s = st.borrow();
            let q = s.play_list();
            if q.is_empty() {
                return;
            }
            let start = if shuffle { (unix_ms() as usize) % q.len() } else { 0 };
            s.daemon(Request::Play { tracks: q, start, context: s.context(&ui), shuffle });
        });
    }
    {
        let w = ui.as_weak();
        ui.on_header_action(move || {
            let Some(ui) = w.upgrade() else { return };
            let Some(st) = state() else { return };
            let mut s = st.borrow_mut();
            let on = !s.header_action_on;
            match (s.header_action, s.page.clone()) {
                (1, Page::Playlist(id)) => s.send(NetCmd::LikePlaylist { id, on }),
                (2, Page::User(id)) => {
                    s.send(NetCmd::Follow { id, on });
                    s.set_side_follow(id, on);
                }
                _ => return,
            }
            s.header_action_on = on;
            ui.set_action_on(on);
        });
    }
    {
        let w = ui.as_weak();
        ui.on_hero_station(move || {
            let Some(ui) = w.upgrade() else { return };
            let Some(st) = state() else { return };
            let page = st.borrow().page.clone();
            if let Page::User(id) = page {
                let name = ui.get_page_title().to_string();
                open_station(&ui, format!("soundcloud:artist-stations:{id}"), name, true);
            }
        });
    }
    ui.on_side_needs_art(move |i| {
        let Some(st) = state() else { return };
        let mut s = st.borrow_mut();
        if let Some(c) = s.side.get(i as usize).cloned() {
            s.want(c.key(), &c.art_url, COVER_PX * 2);
        }
    });
    {
        let w = ui.as_weak();
        ui.on_row_reposter(move |i| {
            let Some(ui) = w.upgrade() else { return };
            let Some(st) = state() else { return };
            let id = {
                let s = st.borrow();
                match s.slots.get(i as usize) {
                    Some(Slot::Track(k)) => s.items[*k].reposter.as_ref().map(|r| r.0),
                    _ => None,
                }
            };
            if let Some(id) = id {
                show(&ui, Page::User(id), 0, true);
            }
        });
    }
    {
        let w = ui.as_weak();
        ui.on_side_clicked(move |i| {
            let Some(ui) = w.upgrade() else { return };
            let Some(st) = state() else { return };
            let id = st.borrow().side.get(i as usize).map(|c| c.id);
            if let Some(id) = id {
                show(&ui, Page::User(id), 0, true);
            }
        });
    }
    ui.on_side_follow(move |i| {
        let Some(st) = state() else { return };
        let mut s = st.borrow_mut();
        let Some(c) = s.side.get(i as usize).cloned() else { return };
        s.send(NetCmd::Follow { id: c.id, on: !c.on });
        s.set_side_follow(c.id, !c.on);
    });
    {
        let w = ui.as_weak();
        ui.on_toggle_reposts(move || {
            let Some(ui) = w.upgrade() else { return };
            let Some(st) = state() else { return };
            let mut s = st.borrow_mut();
            let mut set = s.settings.clone();
            set.feed_reposts = !set.feed_reposts;
            ui.set_feed_reposts(set.feed_reposts);
            s.settings = set.clone();
            s.daemon(Request::SetSettings(set));
            s.morph_rows();
        });
    }
    {
        let w = ui.as_weak();
        ui.on_menu_action(move |a| {
            if let Some(ui) = w.upgrade() {
                menu_action(&ui, a);
            }
        });
    }
    {
        let w = ui.as_weak();
        ui.on_picker_chosen(move |i| {
            let Some(ui) = w.upgrade() else { return };
            let Some(st) = state() else { return };
            let s = st.borrow();
            if let Some(p) = s.my_playlists.get(i as usize) {
                s.send(NetCmd::AddToPlaylist { playlist: p.id, track: s.picker_track });
            }
            ui.set_picker_open(false);
            ui.invoke_refocus();
        });
    }
    {
        let w = ui.as_weak();
        ui.on_picker_create(move |name| {
            let Some(ui) = w.upgrade() else { return };
            let Some(st) = state() else { return };
            let s = st.borrow();
            s.send(NetCmd::CreatePlaylist { title: name.to_string(), track: s.picker_track });
            ui.set_picker_open(false);
            ui.set_picker_name(SharedString::new());
            ui.invoke_refocus();
        });
    }

    let send = |r: Request| {
        if let Some(st) = state() {
            st.borrow().daemon(r);
        }
    };
    let p = ui.global::<Player>();
    p.on_toggle(move || send(Request::TogglePause));
    p.on_next(move || send(Request::Next));
    p.on_prev(move || send(Request::Prev));
    p.on_seek(move |f| {
        let Some(st) = state() else { return };
        let s = st.borrow();
        if let Some(t) = &s.now {
            s.daemon(Request::SeekTo { ms: (t.duration_ms as f64 * f as f64) as u64 });
        }
    });
    p.on_seek_by(move |d| {
        let Some(st) = state() else { return };
        let s = st.borrow();
        if let Some(t) = &s.now {
            let pos = s.status.position_now(unix_ms()) as i64 + d as i64;
            s.daemon(Request::SeekTo { ms: pos.clamp(0, t.duration_ms.saturating_sub(1000) as i64) as u64 });
        }
    });
    p.on_set_volume(move |v| send(Request::SetVolume((v.clamp(0.0, 1.0) * 100.0).round() as u8)));
    p.on_toggle_shuffle(move || {
        if let Some(st) = state() {
            let on = !st.borrow().status.shuffle;
            send(Request::SetShuffle(on));
        }
    });
    p.on_cycle_repeat(move || {
        if let Some(st) = state() {
            let next = match st.borrow().status.repeat {
                Repeat::Off => Repeat::All,
                Repeat::All => Repeat::One,
                Repeat::One => Repeat::Off,
            };
            send(Request::SetRepeat(next));
        }
    });
    p.on_toggle_like(move || {
        let id = state().and_then(|st| st.borrow().now.as_ref().map(|t| t.id));
        if let Some(id) = id {
            toggle_like(id);
        }
    });
    {
        let w = ui.as_weak();
        p.on_open_queue(move || {
            let Some(ui) = w.upgrade() else { return };
            let Some(st) = state() else { return };
            if st.borrow().page == Page::Queue {
                back(&ui);
            } else {
                show(&ui, Page::Queue, 0, true);
            }
        });
    }
    {
        let w = ui.as_weak();
        p.on_open_artist(move || {
            let Some(ui) = w.upgrade() else { return };
            let Some(st) = state() else { return };
            let user = st.borrow().now.as_ref().and_then(|t| st.borrow().track_users.get(&t.id).copied());
            if let Some(u) = user.filter(|u| *u != 0) {
                show(&ui, Page::User(u), 0, true);
            }
        });
    }

    let prefs = ui.global::<Prefs>();
    {
        let w = ui.as_weak();
        prefs.on_changed(move || {
            let Some(ui) = w.upgrade() else { return };
            let Some(st) = state() else { return };
            let p = ui.global::<Prefs>();
            let mut s = st.borrow_mut();
            let mut set = s.settings.clone();
            set.language = ["auto", "en", "ru"][p.get_language().clamp(0, 2) as usize].into();
            set.discord = p.get_discord();
            set.notifications = p.get_notifications();
            set.autoplay = p.get_autoplay();
            set.youtube_fallback = p.get_youtube();
            cirrus_core::models::set_fallback(set.youtube_fallback);
            set.close_to_tray = p.get_close_to_tray();
            set.cache_limit_mb = [150, 300, 600][p.get_cache().clamp(0, 2) as usize];
            let lang = set.lang();
            if lang != s.lang {
                s.lang = lang;
                let _ = slint::select_bundled_translation(lang);
                s.send(NetCmd::Lang(lang));
            }
            s.settings = set.clone();
            s.daemon(Request::SetSettings(set));
        });
    }
    prefs.on_import_bsc(move || {
        if let Some(st) = state() {
            st.borrow().send(NetCmd::ImportBsc);
        }
    });
    prefs.on_logout(move || {
        if let Some(st) = state() {
            st.borrow().send(NetCmd::Logout);
        }
    });
    {
        let w = ui.as_weak();
        prefs.on_connect_app(move |id, secret| {
            let Some(ui) = w.upgrade() else { return };
            if let Some(st) = state() {
                ui.global::<Prefs>().set_app_busy(true);
                st.borrow().send(NetCmd::ConnectApp { client_id: id.trim().to_string(), secret: secret.trim().to_string() });
            }
        });
    }
    prefs.on_disconnect_app(move || {
        if let Some(st) = state() {
            st.borrow().send(NetCmd::DisconnectApp);
        }
    });
    prefs.on_open_apps(move || open_url("https://soundcloud.com/you/apps"));
    {
        let w = ui.as_weak();
        prefs.on_copy_redirect(move || {
            let Some(ui) = w.upgrade() else { return };
            if copy_text(cirrus_core::official::REDIRECT)
                && let Some(st) = state()
            {
                toast(&ui, st.borrow().tr("Copied", "Скопировано"));
            }
        });
    }

    {
        let w = ui.as_weak();
        ui.window().on_close_requested(move || {
            let close_to_tray = state().map(|s| s.borrow().settings.close_to_tray).unwrap_or(true);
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

fn open_url(url: &str) {
    if !url.is_empty() {
        let _ = std::process::Command::new("xdg-open").arg(url).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
    }
}

fn copy_text(text: &str) -> bool {
    use std::io::Write;
    let Ok(mut c) = std::process::Command::new("wl-copy").stdin(std::process::Stdio::piped()).spawn() else { return false };
    let ok = c.stdin.take().is_some_and(|mut i| i.write_all(text.as_bytes()).is_ok());
    std::thread::spawn(move || c.wait());
    ok
}

fn toast(ui: &AppWindow, text: &str) {
    ui.set_toast(text.into());
    let w = ui.as_weak();
    TOAST.with(|t| {
        t.start(slint::TimerMode::SingleShot, Duration::from_millis(2600), move || {
            if let Some(ui) = w.upgrade() {
                ui.set_toast(SharedString::new());
            }
        })
    });
}

fn toggle_like(id: u64) {
    let Some(st) = state() else { return };
    let mut s = st.borrow_mut();
    let on = !s.liked.contains(&id);
    if on {
        s.liked.insert(id);
    } else {
        s.liked.remove(&id);
    }
    s.send(NetCmd::LikeTrack { id, on });
    s.update_rows_for(id);
    if let Some(ui) = s.ui.upgrade() {
        refresh_player(&ui, &s);
    }
}

fn choose_suggestion(ui: &AppWindow, i: usize) {
    let Some(st) = state() else { return };
    let mut s = st.borrow_mut();
    let Some(sg) = s.suggs.get(i).map(|x| Sugg { kind: x.kind, title: x.title.clone(), sub: String::new(), art_url: String::new(), id: x.id, item: x.item.clone() }) else { return };
    ui.set_suggest_open(false);
    DEBOUNCE.with(|t| t.stop());
    match sg.kind {
        1 => {
            if let Some(it) = &sg.item {
                s.track_users.insert(it.track.id, it.user_id);
                if let Some(p) = it.play.clone() {
                    // One track; autoplay continues with similar ones when it ends.
                    s.daemon(Request::Play { tracks: vec![p], start: 0, context: it.track.title.clone(), shuffle: false });
                } else {
                    toast(ui, s.tr("This track is not available here", "Этот трек здесь недоступен"));
                }
            }
        }
        2 => {
            let id = sg.id;
            drop(s);
            show(ui, Page::User(id), 0, true);
        }
        3 => {
            let id = sg.id;
            drop(s);
            show(ui, Page::Playlist(id), 0, true);
        }
        _ => {
            let q = sg.title.clone();
            s.query = q.clone();
            ui.set_query(q.clone().into());
            drop(s);
            show(ui, Page::Search(q), 0, true);
        }
    }
}

/// Opens a station page; `play` starts it as soon as its tracks are loaded.
fn open_station(ui: &AppWindow, urn: String, title: String, play: bool) {
    show(ui, Page::Station { urn, title }, 0, true);
    if play && let Some(st) = state() {
        let mut s = st.borrow_mut();
        s.autoplay_gen = Some(s.generation);
    }
}

fn entry(icon: slint::Image, text: &str, action: i32, danger: bool) -> MenuEntry {
    MenuEntry { icon, text: text.into(), action, danger }
}

fn icon(name: &str) -> slint::Image {
    // Icons are compiled into the binary by Slint; load the same SVGs at runtime from the embedded set.
    let svg: &[u8] = match name {
        "play-next" => include_bytes!("../ui/icons/play-next.svg"),
        "queue" => include_bytes!("../ui/icons/add-list.svg"),
        "heart" => include_bytes!("../ui/icons/heart.svg"),
        "heart-fill" => include_bytes!("../ui/icons/heart-fill.svg"),
        "plus" => include_bytes!("../ui/icons/plus.svg"),
        "trash" => include_bytes!("../ui/icons/trash.svg"),
        "repost" => include_bytes!("../ui/icons/repost.svg"),
        "user" => include_bytes!("../ui/icons/user.svg"),
        "external" => include_bytes!("../ui/icons/external.svg"),
        "link" => include_bytes!("../ui/icons/link.svg"),
        "play" => include_bytes!("../ui/icons/play.svg"),
        "shuffle" => include_bytes!("../ui/icons/shuffle.svg"),
        "station" => include_bytes!("../ui/icons/station.svg"),
        _ => include_bytes!("../ui/icons/more.svg"),
    };
    slint::Image::load_from_svg_data(svg).unwrap_or_default()
}

fn open_track_menu(ui: &AppWindow, it: Item, x: f32, y: f32) {
    let Some(st) = state() else { return };
    let mut s = st.borrow_mut();
    let liked = s.liked.contains(&it.track.id);
    let mut m = Vec::new();
    if it.playable() {
        m.push(entry(icon("play-next"), s.tr("Play next", "Играть следующим"), A_PLAY_NEXT, false));
        m.push(entry(icon("queue"), s.tr("Add to queue", "Добавить в очередь"), A_ENQUEUE, false));
    }
    m.push(entry(icon(if liked { "heart-fill" } else { "heart" }), if liked { s.tr("Remove from likes", "Убрать из лайков") } else { s.tr("Like", "Лайкнуть") }, A_LIKE, false));
    m.push(entry(icon("plus"), s.tr("Add to playlist…", "Добавить в плейлист…"), A_ADD_TO, false));
    if s.header_own && matches!(s.page, Page::Playlist(_)) {
        m.push(entry(icon("trash"), s.tr("Remove from this playlist", "Убрать из плейлиста"), A_REMOVE_FROM, true));
    }
    let reposted = s.reposted.contains(&it.track.id);
    m.push(entry(icon("repost"), if reposted { s.tr("Remove repost", "Убрать репост") } else { s.tr("Repost", "Репост") }, A_REPOST, false));
    m.push(entry(icon("station"), s.tr("Track station", "Станция по треку"), A_STATION, false));
    if it.user_id != 0 {
        m.push(entry(icon("user"), s.tr("Go to artist", "Перейти к автору"), A_ARTIST, false));
    }
    m.push(entry(icon("link"), s.tr("Copy link", "Скопировать ссылку"), A_COPY, false));
    s.menu_model.set_vec(m);
    s.menu_target = Some(MenuTarget::Track(Box::new(it)));
    ui.set_menu_x(x);
    ui.set_menu_y(y);
    ui.set_menu_open(true);
}

fn open_card_menu(ui: &AppWindow, c: CardItem, x: f32, y: f32) {
    let Some(st) = state() else { return };
    let mut s = st.borrow_mut();
    let mut m = Vec::new();
    match c.kind {
        CardKind::Playlist => {
            m.push(entry(icon("play"), s.tr("Play", "Слушать"), A_PL_PLAY, false));
            m.push(entry(icon("shuffle"), s.tr("Shuffle", "Перемешать"), A_PL_SHUFFLE, false));
            m.push(entry(icon("queue"), s.tr("Add to queue", "Добавить в очередь"), A_PL_ENQUEUE, false));
            if !c.own {
                m.push(entry(icon("heart"), s.tr("Like / remove like", "Лайк / убрать лайк"), A_PL_LIKE, false));
            }
        }
        CardKind::User => {
            m.push(entry(icon("user"), s.tr("Follow / unfollow", "Подписаться / отписаться"), A_FOLLOW, false));
        }
        CardKind::Station => {
            m.push(entry(icon("play"), s.tr("Play", "Слушать"), A_PL_PLAY, false));
        }
    }
    m.push(entry(icon("external"), s.tr("Open on SoundCloud", "Открыть на SoundCloud"), A_OPEN, false));
    m.push(entry(icon("link"), s.tr("Copy link", "Скопировать ссылку"), A_COPY, false));
    s.menu_model.set_vec(m);
    s.menu_target = Some(MenuTarget::Card(c));
    ui.set_menu_x(x);
    ui.set_menu_y(y);
    ui.set_menu_open(true);
}

fn menu_action(ui: &AppWindow, a: i32) {
    let Some(st) = state() else { return };
    let mut s = st.borrow_mut();
    let Some(target) = s.menu_target.take() else { return };
    match target {
        MenuTarget::Track(it) => match a {
            A_PLAY_NEXT | A_ENQUEUE => {
                if let Some(p) = it.play.clone() {
                    s.daemon(if a == A_PLAY_NEXT { Request::PlayNext(vec![p]) } else { Request::Enqueue(vec![p]) });
                    toast(ui, if a == A_PLAY_NEXT { s.tr("Plays next", "Будет следующим") } else { s.tr("Added to the queue", "Добавлено в очередь") });
                }
            }
            A_LIKE => {
                drop(s);
                toggle_like(it.track.id);
            }
            A_ADD_TO => {
                s.picker_track = it.track.id;
                s.send(NetCmd::MyPlaylists);
                let cards: Vec<Card> = s.my_playlists.iter().map(|c| s.card(c)).collect();
                s.picker_model.set_vec(cards);
                ui.set_picker_open(true);
            }
            A_REMOVE_FROM => {
                if let Page::Playlist(pl) = s.page {
                    s.send(NetCmd::RemoveFromPlaylist { playlist: pl, track: it.track.id });
                }
            }
            A_REPOST => {
                let id = it.track.id;
                let on = !s.reposted.contains(&id);
                if on {
                    s.reposted.insert(id);
                } else {
                    s.reposted.remove(&id);
                }
                s.send(NetCmd::Repost { id, on });
            }
            A_STATION => {
                drop(s);
                open_station(ui, format!("soundcloud:track-stations:{}", it.track.id), it.track.title.clone(), true);
            }
            A_ARTIST => {
                drop(s);
                show(ui, Page::User(it.user_id), 0, true);
            }
            A_OPEN => open_url(&it.track.permalink_url),
            A_COPY if copy_text(&it.track.permalink_url) => toast(ui, s.tr("Link copied", "Ссылка скопирована")),
            _ => {}
        },
        MenuTarget::Card(c) => match a {
            A_PL_PLAY if c.kind == CardKind::Station => {
                drop(s);
                open_station(ui, c.url.clone(), c.title.clone(), true);
            }
            A_PL_PLAY => s.send(NetCmd::PlaylistTracks { id: c.id, mode: 0 }),
            A_PL_SHUFFLE => s.send(NetCmd::PlaylistTracks { id: c.id, mode: 1 }),
            A_PL_ENQUEUE => s.send(NetCmd::PlaylistTracks { id: c.id, mode: 2 }),
            A_PL_LIKE => {
                // Card menus do not know the current state: open the playlist, where the header shows it.
                drop(s);
                show(ui, Page::Playlist(c.id), 0, true);
            }
            A_FOLLOW => {
                drop(s);
                show(ui, Page::User(c.id), 0, true);
            }
            A_OPEN => open_url(&c.url),
            A_COPY if copy_text(&c.url) => toast(ui, s.tr("Link copied", "Ссылка скопирована")),
            _ => {}
        },
    }
}

fn on_msg(ui: &AppWindow, m: UiMsg) {
    let Some(st) = state() else { return };
    let mut s = st.borrow_mut();
    match m {
        UiMsg::Me { name, id } => {
            s.me_id = id;
            ui.global::<Prefs>().set_account(name.into());
        }
        UiMsg::SignedOut => {
            s.me_id = 0;
            ui.global::<Prefs>().set_account(SharedString::new());
            ui.set_has_avatar(false);
            ui.set_avatar(slint::Image::default());
            ui.set_loading(false);
            if s.page != Page::Settings {
                ui.set_error(s.tr("Sign in: Settings → Import from BetterSoundCloud", "Войдите: Настройки → Импорт из BetterSoundCloud").into());
            }
        }
        UiMsg::Liked(set) => {
            s.liked = set;
            s.refresh_rows();
            refresh_player(ui, &s);
        }
        UiMsg::Loaded { generation, header, content } => {
            if generation != s.generation {
                return;
            }
            // Let the old tab finish fading out first.
            if let Some(wait) = s.swap_at.and_then(|t| t.checked_duration_since(std::time::Instant::now())) {
                let w = ui.as_weak();
                slint::Timer::single_shot(wait, move || {
                    if let Some(ui) = w.upgrade() {
                        on_msg(&ui, UiMsg::Loaded { generation, header, content });
                    }
                });
                return;
            }
            s.swap_at = None;
            ui.set_loading(false);
            if !header.title.is_empty() {
                ui.set_page_title(header.title.into());
            }
            if !header.sub.is_empty() || matches!(s.page, Page::Playlist(_) | Page::User(_)) {
                ui.set_sub(header.sub.into());
            }
            s.header_own = header.own;
            s.header_action = header.action;
            s.header_action_on = header.action_on;
            ui.set_action(header.action);
            ui.set_action_on(header.action_on);
            if let Page::User(id) = s.page {
                // Own or someone else's profile decides the tabs (not known before the first load).
                let chips: Vec<SharedString> = page_tabs(&s.page, header.own, s.lang).into_iter().map(Into::into).collect();
                if ui.get_chips().row_count() != chips.len() {
                    ui.set_chips(ModelRc::new(VecModel::from(chips)));
                }
                let stats: Vec<Stat> = header.stats.into_iter().map(|(value, label)| Stat { value: value.into(), label: label.into() }).collect();
                ui.set_stats(ModelRc::new(VecModel::from(stats)));
                ui.set_desc(header.desc.into());
                let bkey = format!("b{id}");
                if let Some(img) = s.images.get(&bkey).cloned() {
                    ui.set_banner(img);
                    ui.set_has_banner(true);
                } else if !header.banner_url.is_empty() {
                    s.want(bkey.clone(), &header.banner_url, 0);
                }
                s.banner_key = bkey;
            }
            if !s.header_key.is_empty() && !s.images.contains_key(&s.header_key) {
                let key = s.header_key.clone();
                s.want(key, &header.art_url, 192);
            }
            match content {
                Content::Tracks(items) => {
                    for it in &items {
                        s.track_users.insert(it.track.id, it.user_id);
                    }
                    s.items = items;
                    s.expanded.clear();
                    s.refresh_rows();
                    s.cards.clear();
                    s.card_model.set_vec(Vec::new());
                    ui.set_view(0);
                }
                Content::Cards(cards) => {
                    let v: Vec<Card> = cards.iter().map(|c| s.card(c)).collect();
                    s.cards = cards;
                    s.card_model.set_vec(v);
                    s.items.clear();
                    s.expanded.clear();
                    s.refresh_rows();
                    ui.set_view(1);
                }
            }
            list_enter(ui);
            if s.autoplay_gen.take() == Some(generation) {
                let q = s.play_list();
                if !q.is_empty() {
                    let context = s.context(ui);
                    s.daemon(Request::Play { tracks: q, start: 0, context, shuffle: false });
                }
            }
            refresh_player(ui, &s);
        }
        UiMsg::Alt { generation, id, play } => {
            if generation != s.generation {
                return;
            }
            if let Some(it) = s.items.iter_mut().find(|i| i.track.id == id) {
                it.play = Some(play);
                s.refresh_rows();
            }
        }
        UiMsg::Error { generation, text } => {
            if generation == s.generation {
                ui.set_loading(false);
                ui.set_error(text.into());
            }
        }
        UiMsg::Suggestions { q, list } => {
            if q != s.query {
                return;
            }
            for sg in &list {
                let key = sugg_key(sg);
                if !key.is_empty() {
                    let url = sg.art_url.clone();
                    s.want(key, &url, COVER_PX);
                }
            }
            let v: Vec<Suggestion> = list.iter().map(|x| s.sugg(x)).collect();
            s.suggs = list;
            s.sugg_sel = -1;
            ui.set_suggestion(-1);
            s.sugg_model.set_vec(v);
            ui.set_suggest_open(!s.suggs.is_empty());
        }
        UiMsg::Image { key, px } => {
            s.pending.remove(&key);
            let img = to_image(px);
            let id: u64 = key[1..].parse().unwrap_or(0);
            if key == s.header_key {
                ui.set_header_art(img.clone());
                ui.set_has_header_art(true);
            }
            if key == s.banner_key {
                ui.set_banner(img.clone());
                ui.set_has_banner(true);
            }
            if key.starts_with('a') && s.current_id == Some(id) {
                let p = ui.global::<Player>();
                p.set_art(img.clone());
                p.set_has_art(true);
            }
            s.put_image(key.clone(), img);
            for i in 0..s.side.len() {
                if s.side[i].key() == key {
                    let c = s.card(&s.side[i]);
                    s.side_model.set_row_data(i, c);
                }
            }
            if key.starts_with('a') || key.starts_with('w') {
                s.update_rows_for(id);
            }
            if key.starts_with('r') {
                for r in 0..s.slots.len() {
                    if let Slot::Track(i) = s.slots[r]
                        && s.items[i].reposter.as_ref().is_some_and(|x| x.0 == id)
                    {
                        let mut row = s.row(s.slots[r], 0);
                        row.enter = false;
                        s.rows.set_row_data(r, row);
                    }
                }
            }
            for (i, c) in s.cards.iter().enumerate() {
                if c.key() == key {
                    s.card_model.set_row_data(i, s.card(c));
                }
            }
            for (i, sg) in s.suggs.iter().enumerate() {
                if sugg_key(sg) == key {
                    s.sugg_model.set_row_data(i, s.sugg(sg));
                }
            }
        }
        UiMsg::Wave { key, bars } => {
            s.pending.remove(&key);
            let img = s.wave_image(&bars);
            if s.wave_bars.len() > 3000 {
                s.wave_bars.clear();
            }
            s.wave_bars.insert(key.clone(), bars);
            s.put_image(key.clone(), img);
            s.update_rows_for(key[1..].parse().unwrap_or(0));
        }
        UiMsg::Avatar(px) => {
            ui.set_avatar(to_image(px));
            ui.set_has_avatar(true);
        }
        UiMsg::Toast(t) => toast(ui, &t),
        UiMsg::LikeFailed { id, on } => {
            if on {
                s.liked.remove(&id);
            } else {
                s.liked.insert(id);
            }
            s.update_rows_for(id);
            refresh_player(ui, &s);
        }
        UiMsg::PlaylistLikeFailed { on } | UiMsg::FollowFailed { on } => {
            s.header_action_on = !on;
            ui.set_action_on(!on);
        }
        UiMsg::MyPlaylists(v) => {
            for c in &v {
                let url = c.art_url.clone();
                s.want(c.key(), &url, CARD_PX);
            }
            let cards: Vec<Card> = v.iter().map(|c| s.card(c)).collect();
            s.my_playlists = v;
            s.picker_model.set_vec(cards);
        }
        UiMsg::Reposted(set) => s.reposted = set,
        UiMsg::Suggested(v) => {
            let cards: Vec<Card> = v.iter().map(|c| s.card(c)).collect();
            s.side = v;
            s.side_model.set_vec(cards);
        }
        UiMsg::App(user) => {
            let p = ui.global::<Prefs>();
            p.set_app_busy(false);
            p.set_app_user(user.unwrap_or_default().into());
        }
        UiMsg::RemovedFromPlaylist { playlist, track } => {
            if s.page == Page::Playlist(playlist) {
                s.items.retain(|i| i.track.id != track);
                s.refresh_rows();
            }
            toast(ui, s.tr("Removed from the playlist", "Убрано из плейлиста"));
        }
        UiMsg::PlayTracks { tracks, mode, context } => {
            if tracks.is_empty() {
                return;
            }
            match mode {
                2 => {
                    s.daemon(Request::Enqueue(tracks));
                    toast(ui, s.tr("Added to the queue", "Добавлено в очередь"));
                }
                _ => {
                    let shuffle = mode == 1;
                    let start = if shuffle { (unix_ms() as usize) % tracks.len() } else { 0 };
                    s.daemon(Request::Play { tracks, start, context, shuffle });
                }
            }
        }
        UiMsg::Daemon(e) => match e {
            Event::Hello { .. } => {}
            Event::Snapshot { status, queue } => {
                s.status = status;
                s.now = queue.current.and_then(|c| queue.tracks.get(c).cloned());
                s.queue = queue;
                if s.page == Page::Queue {
                    fill_queue(&mut s);
                }
                set_current(ui, &mut s);
            }
            Event::Queue(queue) => {
                s.now = queue.current.and_then(|c| queue.tracks.get(c).cloned());
                s.queue = queue;
                if s.page == Page::Queue {
                    fill_queue(&mut s);
                }
                set_current(ui, &mut s);
            }
            Event::Status(status) => {
                s.status = status;
                refresh_player(ui, &s);
            }
            Event::Settings(set) => {
                set_prefs(ui, &set);
                s.settings = set;
            }
            Event::Notice(n) => tracing::info!("daemon: {n}"),
            Event::Raise => {
                let _ = ui.show();
            }
            // In front: off to the tray (the UI process ends; music goes on). Elsewhere: bring it up.
            Event::Toggle => {
                if ui.get_window_focused() {
                    let _ = ui.hide();
                } else {
                    let _ = ui.show();
                }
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
        if let Some(id) = new_id {
            let (c1, c2) = tints(id);
            p.set_c1(c1);
            p.set_c2(c2);
        }
        match new_id.and_then(|id| s.images.get(&format!("a{id}")).cloned()) {
            Some(img) => {
                p.set_art(img);
                p.set_has_art(true);
            }
            None => {
                p.set_has_art(false);
                if let Some(t) = s.now.clone() {
                    s.want(format!("a{}", t.id), &small_art(&t.artwork), COVER_PX);
                }
            }
        }
    }
    refresh_player(ui, s);
}

fn refresh_player(ui: &AppWindow, s: &State) {
    let p = ui.global::<Player>();
    let st = &s.status;
    p.set_has_track(s.now.is_some());
    if let Some(t) = &s.now {
        p.set_title(t.title.clone().into());
        p.set_artist(t.artist.clone().into());
        p.set_duration(fmt_dur(t.duration_ms).into());
        p.set_liked(s.liked.contains(&t.id));
    }
    p.set_playing(st.playing);
    p.set_buffering(st.buffering);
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
        if st.playing && s.now.is_some() {
            if !t.running() {
                let w = ui.as_weak();
                t.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
                    if let (Some(ui), Some(st)) = (w.upgrade(), state()) {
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
    // Glide only on the regular forward step of playback; seeks, new tracks and pauses jump.
    thread_local!(static LAST: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) });
    let id = s.now.as_ref().map(|t| t.id).unwrap_or(0);
    let (lid, lpos) = LAST.with(|l| l.replace((id, pos)));
    p.set_smooth(ui.get_window_focused() && s.status.playing && id == lid && pos > lpos && pos - lpos < 2500);
    p.set_progress(if dur > 0 { pos as f32 / dur as f32 } else { 0.0 });
}
