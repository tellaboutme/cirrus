//! The net thread: one current-thread tokio runtime for HTTP, image decoding hand-off and the
//! daemon socket. Talks to the UI thread only through `NetCmd` in and `UiMsg` out.

use crate::media;
use crate::model::*;
use cirrus_core::models::{Track, User};
use cirrus_core::{Api, bsc_import, keystore, track_ref};
use cirrus_proto::{Event, Request};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use tokio::sync::mpsc;

pub enum NetCmd {
    Load { generation: u64, page: Page, tab: i32 },
    Suggest(String),
    Cover { key: String, url: String, size: u32 },
    Wave { key: String, url: String },
    Daemon(Request),
    LikeTrack { id: u64, on: bool },
    LikePlaylist { id: u64, on: bool },
    Follow { id: u64, on: bool },
    Repost { id: u64, on: bool },
    /// Connect the official-API app (opens the browser for sign-in).
    ConnectApp { client_id: String, secret: String },
    DisconnectApp,
    MyPlaylists,
    AddToPlaylist { playlist: u64, track: u64 },
    RemoveFromPlaylist { playlist: u64, track: u64 },
    CreatePlaylist { title: String, track: u64 },
    /// Tracks of a playlist, to play or enqueue (`mode`: 0 play, 1 shuffle, 2 enqueue).
    PlaylistTracks { id: u64, mode: u8 },
    ImportBsc,
    Logout,
    Lang(&'static str),
}

#[derive(Default)]
pub struct Header {
    pub title: String,
    pub sub: String,
    pub art_url: String,
    /// 0 none, 1 like playlist, 2 follow user.
    pub action: i32,
    pub action_on: bool,
    pub own: bool,
    /// Profiles: banner image, about text, (number, label) stats.
    pub banner_url: String,
    pub desc: String,
    pub stats: Vec<(String, String)>,
}

pub enum Content {
    Tracks(Vec<Item>),
    Cards(Vec<CardItem>),
}

pub struct Sugg {
    /// 0 query, 1 track, 2 person, 3 playlist
    pub kind: i32,
    pub title: String,
    pub sub: String,
    pub art_url: String,
    pub id: u64,
    pub item: Option<Item>,
}

pub enum UiMsg {
    /// Waveform levels of a track (`media::FINE` values, 0..=1).
    Wave { key: String, bars: Vec<f32> },
    Me { name: String, id: u64 },
    SignedOut,
    Liked(HashSet<u64>),
    Loaded { generation: u64, header: Header, content: Content },
    /// An unavailable track has another open upload.
    Alt { generation: u64, id: u64, play: cirrus_proto::TrackRef },
    Error { generation: u64, text: String },
    Suggestions { q: String, list: Vec<Sugg> },
    Image { key: String, px: media::Pixels },
    Avatar(media::Pixels),
    Daemon(Event),
    Toast(String),
    /// A like/follow failed: undo the optimistic change.
    LikeFailed { id: u64, on: bool },
    PlaylistLikeFailed { on: bool },
    FollowFailed { on: bool },
    MyPlaylists(Vec<CardItem>),
    Reposted(HashSet<u64>),
    /// "Who to follow" for the feed sidebar.
    Suggested(Vec<CardItem>),
    /// The official-API connection: Some(username) when connected.
    App(Option<String>),
    RemovedFromPlaylist { playlist: u64, track: u64 },
    PlayTracks { tracks: Vec<cirrus_proto::TrackRef>, mode: u8, context: String },
}

pub type Post = Rc<dyn Fn(UiMsg)>;

struct Net {
    api: Api,
    http: media::reqwest_like::Client,
    post: Post,
    me: RefCell<Option<User>>,
    likes: RefCell<Option<Rc<Vec<Track>>>>,
    /// One likes download at a time: a second caller waits and takes the cached result.
    likes_lock: tokio::sync::Mutex<()>,
    /// Library (/me/library/all), kept for a minute: Library tabs and the playlist page reuse it.
    library: RefCell<Option<(std::time::Instant, Rc<Vec<cirrus_core::models::LibraryItem>>)>>,
    library_lock: tokio::sync::Mutex<()>,
    following: RefCell<Option<Rc<HashSet<u64>>>>,
    lang: RefCell<&'static str>,
    /// Latest page load: background work for older pages stops.
    generation: std::cell::Cell<u64>,
}

impl Net {
    async fn me(&self) -> cirrus_core::Result<User> {
        if let Some(u) = self.me.borrow().clone() {
            return Ok(u);
        }
        let u = self.api.me().await?;
        *self.me.borrow_mut() = Some(u.clone());
        (self.post)(UiMsg::Me { name: u.username.clone(), id: u.id });
        if let Some(a) = cirrus_core::models::art_url_opt(u.avatar_url.as_deref())
            && let Some(px) = media::cover(&self.http, &a, 68).await
        {
            (self.post)(UiMsg::Avatar(px));
        }
        Ok(u)
    }

    async fn liked_tracks(&self) -> cirrus_core::Result<Rc<Vec<Track>>> {
        if let Some(l) = self.likes.borrow().clone() {
            return Ok(l);
        }
        let _guard = self.likes_lock.lock().await;
        if let Some(l) = self.likes.borrow().clone() {
            return Ok(l);
        }
        let me = self.me().await?;
        let first = self.api.track_likes(me.id, 200).await?;
        let all: Vec<Track> = self.api.all(first, 10_000).await?.into_iter().map(|l| l.track).collect();
        let all = Rc::new(all);
        (self.post)(UiMsg::Liked(all.iter().map(|t| t.id).collect()));
        *self.likes.borrow_mut() = Some(all.clone());
        Ok(all)
    }

    fn lang(&self) -> &'static str {
        *self.lang.borrow()
    }

    async fn following(&self) -> cirrus_core::Result<Rc<HashSet<u64>>> {
        if let Some(f) = self.following.borrow().clone() {
            return Ok(f);
        }
        let me = self.me().await?;
        let f = Rc::new(self.api.following_ids(me.id).await?.into_iter().collect::<HashSet<_>>());
        *self.following.borrow_mut() = Some(f.clone());
        Ok(f)
    }

    /// The user's own playlists and the ones they liked (Library), split into playlists and albums.
    async fn library_all(&self) -> cirrus_core::Result<Rc<Vec<cirrus_core::models::LibraryItem>>> {
        let fresh = |c: &Option<(std::time::Instant, Rc<Vec<cirrus_core::models::LibraryItem>>)>| {
            c.as_ref().filter(|(at, _)| at.elapsed() < std::time::Duration::from_secs(60)).map(|(_, v)| v.clone())
        };
        if let Some(v) = fresh(&self.library.borrow()) {
            return Ok(v);
        }
        let _guard = self.library_lock.lock().await;
        if let Some(v) = fresh(&self.library.borrow()) {
            return Ok(v);
        }
        let first = self.api.library(100).await?;
        let all = Rc::new(self.api.all(first, 1000).await?);
        *self.library.borrow_mut() = Some((std::time::Instant::now(), all.clone()));
        Ok(all)
    }

    async fn library_playlists(&self, albums: bool) -> cirrus_core::Result<Vec<CardItem>> {
        let me = self.me().await?;
        let all = self.library_all().await?;
        Ok(all
            .iter()
            .filter_map(|i| i.playlist.as_ref().map(|p| (i, p)))
            .filter(|(i, p)| (i.kind.starts_with("album") || p.is_album) == albums)
            .map(|(_, p)| p)
            .map(|p| playlist_card(p, me.id, self.lang()))
            .collect())
    }

    async fn load(&self, page: &Page, tab: i32) -> cirrus_core::Result<(Header, Content, Vec<Track>)> {
        let lang = self.lang();
        let me = self.me().await?;
        let tracks = |v: &[Track]| Content::Tracks(v.iter().map(item).collect());
        let stream_tracks = |all: Vec<cirrus_core::models::StreamItem>| -> (Vec<Item>, Vec<Track>) {
            let mut seen = HashSet::new();
            let mut items = Vec::new();
            let mut raw = Vec::new();
            for s in all {
                let repost = s.is_repost();
                let by = s.user.as_ref().filter(|_| repost).map(|u| {
                    let av = cirrus_core::models::art_url(u.avatar_url.as_deref().unwrap_or(""), cirrus_core::models::ArtSize::S67);
                    (u.id, u.username.clone(), if u.avatar_url.as_deref().is_some_and(|a| !a.contains("default_avatar")) { av } else { String::new() })
                });
                if let Some(t) = s.track
                    && seen.insert(t.id)
                {
                    let mut it = item(&t);
                    it.repost = repost;
                    it.reposter = by;
                    items.push(it);
                    raw.push(t);
                }
            }
            (items, raw)
        };
        let h = Header::default();
        Ok(match page {
            Page::Likes => {
                let l = self.liked_tracks().await?;
                (h, tracks(&l), l.to_vec())
            }
            Page::Feed => {
                let first = self.api.stream(100).await?;
                let all = self.api.all(first, 300).await?;
                let (items, raw) = stream_tracks(all);
                (h, Content::Tracks(items), raw)
            }
            Page::Library => {
                let cards = match tab {
                    1 => self.library_playlists(true).await?,
                    2 => {
                        let first = self.api.liked_stations(50).await?;
                        let all = self.api.all(first, 500).await?;
                        all.iter().filter_map(|i| i.system_playlist.as_ref()).filter_map(|v| station_card(v, lang)).collect()
                    }
                    _ => self.library_playlists(false).await?,
                };
                (h, Content::Cards(cards), vec![])
            }
            Page::Station { urn, title } => {
                let first = self.api.station_tracks(urn, 50).await?;
                let v = self.api.all(first, 100).await?;
                let header = Header { title: title.clone(), sub: tr(lang, "Station", "Станция").into(), ..Header::default() };
                (header, tracks(&v), v)
            }
            Page::Playlist(id) => {
                let p = self.api.playlist(*id).await?;
                let card = playlist_card(&p, me.id, lang);
                let liked = if card.own {
                    false
                } else {
                    self.library_all().await?.iter().any(|i| i.kind.ends_with("-like") && i.playlist.as_ref().is_some_and(|x| x.id == p.id))
                };
                let header = Header {
                    title: p.title.clone(),
                    sub: card.sub.clone(),
                    art_url: card.art_url.clone(),
                    action: if card.own { 0 } else { 1 },
                    action_on: liked,
                    own: card.own,
                    ..Header::default()
                };
                (header, tracks(&p.tracks), p.tracks)
            }
            Page::User(id) => {
                let own = *id == me.id;
                let u = if own { me.clone() } else { self.api.user(*id).await? };
                let following = if own { false } else { self.following().await?.contains(id) };
                let mut stats = Vec::new();
                if let Some(n) = u.followers_count {
                    stats.push(stat(lang, n, ("follower", "followers"), ("подписчик", "подписчика", "подписчиков")));
                }
                if let Some(n) = u.followings_count {
                    stats.push(stat(lang, n, ("following", "following"), ("подписка", "подписки", "подписок")));
                }
                if let Some(n) = u.track_count {
                    stats.push(stat(lang, n, ("track", "tracks"), ("трек", "трека", "треков")));
                }
                let header = Header {
                    title: u.username.clone(),
                    sub: u.city.clone().unwrap_or_default(),
                    art_url: real_art(u.avatar_url.as_deref()).map(|a| cirrus_core::models::art_url(a, cirrus_core::models::ArtSize::S200)).unwrap_or_default(),
                    action: if own { 0 } else { 2 },
                    action_on: following,
                    own,
                    banner_url: u.banner_url().unwrap_or_default().to_string(),
                    desc: u.description.clone().unwrap_or_default().trim().to_string(),
                    stats,
                };
                let kind = UserTab::list(own).get(tab as usize).copied().unwrap_or(UserTab::Tracks);
                let playlist_cards = |v: Vec<cirrus_core::models::Playlist>| Content::Cards(v.iter().map(|p| playlist_card(p, me.id, lang)).collect());
                match kind {
                    UserTab::All => {
                        let first = self.api.user_stream(u.id, 100).await?;
                        let (items, raw) = stream_tracks(self.api.all(first, 300).await?);
                        (header, Content::Tracks(items), raw)
                    }
                    UserTab::Popular => {
                        let first = self.api.top_tracks(u.id, 50).await?;
                        let v = self.api.all(first, 50).await?;
                        (header, tracks(&v), v)
                    }
                    UserTab::Albums => {
                        let first = self.api.user_albums(u.id, 50).await?;
                        (header, playlist_cards(self.api.all(first, 500).await?), vec![])
                    }
                    UserTab::Playlists if own => (header, Content::Cards(self.library_playlists(false).await?), vec![]),
                    UserTab::Playlists => {
                        let first = self.api.user_playlists_only(u.id, 50).await?;
                        (header, playlist_cards(self.api.all(first, 500).await?), vec![])
                    }
                    UserTab::Reposts => {
                        let first = self.api.user_reposts(u.id, 100).await?;
                        let (items, raw) = stream_tracks(self.api.all(first, 500).await?);
                        (header, Content::Tracks(items), raw)
                    }
                    UserTab::Likes => {
                        let v: Vec<Track> = if own {
                            self.liked_tracks().await?.to_vec()
                        } else {
                            let first = self.api.track_likes(u.id, 200).await?;
                            self.api.all(first, 2000).await?.into_iter().map(|l| l.track).collect()
                        };
                        (header, tracks(&v), v)
                    }
                    UserTab::Following => {
                        let first = self.api.followings(u.id, 200).await?;
                        let all = self.api.all(first, 2000).await?;
                        let mine = self.following().await.unwrap_or_default();
                        (header, Content::Cards(all.iter().map(|f| CardItem { on: mine.contains(&f.id), ..user_card(f, lang) }).collect()), vec![])
                    }
                    UserTab::Tracks => {
                        let first = self.api.user_tracks(u.id, 200).await?;
                        let v = self.api.all(first, 2000).await?;
                        (header, tracks(&v), v)
                    }
                }
            }
            Page::Search(q) => {
                let header = Header { title: q.clone(), ..Header::default() };
                match tab {
                    1 => {
                        let first = self.api.search_users(q, 50).await?;
                        let all = self.api.all(first, 100).await?;
                        (header, Content::Cards(all.iter().map(|u| user_card(u, lang)).collect()), vec![])
                    }
                    2 => {
                        let first = self.api.search_playlists(q, 50).await?;
                        let all = self.api.all(first, 100).await?;
                        (header, Content::Cards(all.iter().map(|p| playlist_card(p, me.id, lang)).collect()), vec![])
                    }
                    _ => {
                        let first = self.api.search_tracks(q, 50).await?;
                        let v = self.api.all(first, 150).await?;
                        (header, tracks(&v), v)
                    }
                }
            }
            Page::Settings | Page::Queue => (h, Content::Tracks(vec![]), vec![]),
        })
    }

    /// Feed extras: who-to-follow.
    async fn feed_extras(&self) {
        let lang = self.lang();
        if let Ok(users) = self.api.who_to_follow(12).await {
            let cards = users.iter().map(|u| user_card(u, lang)).collect();
            (self.post)(UiMsg::Suggested(cards));
        }
    }

    async fn suggest(&self, q: &str) -> Vec<Sugg> {
        let lang = self.lang();
        let (sq, st, su) = tokio::join!(self.api.suggest(q), self.api.search_tracks(q, 4), self.api.search_users(q, 3));
        let mut out = Vec::new();
        for s in sq.map(|v| v.into_iter().take(4).collect::<Vec<_>>()).unwrap_or_default() {
            out.push(Sugg { kind: 0, title: s.output, sub: String::new(), art_url: String::new(), id: 0, item: None });
        }
        for u in su.map(|p| p.collection).unwrap_or_default().iter().filter(|u| u.followers_count.unwrap_or(0) >= 50).take(2) {
            let c = user_card(u, lang);
            out.push(Sugg { kind: 2, title: c.title, sub: c.sub, art_url: c.art_url, id: u.id, item: None });
        }
        for t in st.map(|p| p.collection).unwrap_or_default().iter().take(4) {
            let it = item(t);
            out.push(Sugg { kind: 1, title: it.track.title.clone(), sub: it.track.artist.clone(), art_url: it.art_url.clone(), id: t.id, item: Some(it) });
        }
        out
    }
}

/// Toast text for a failed write: says what to do when the app connection is missing.
fn fail(lang: &str, e: &cirrus_core::Error, en: &str, ru: &str) -> String {
    match e {
        cirrus_core::Error::NeedsApp => tr(lang, "Connect SoundCloud in Settings to like and repost", "Чтобы ставить лайки и репосты, подключите SoundCloud в настройках").into(),
        cirrus_core::Error::TokenRejected => tr(lang, "SoundCloud connection expired: reconnect in Settings", "Подключение SoundCloud истекло: переподключите в настройках").into(),
        _ => tr(lang, en, ru).into(),
    }
}

pub fn run(mut rx: mpsc::UnboundedReceiver<NetCmd>, post: impl Fn(UiMsg) + 'static, lang: &'static str) {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let local = tokio::task::LocalSet::new();
    local.block_on(&rt, async move {
        let post: Post = Rc::new(post);
        let api = Api::new();
        let signed = match keystore::load_token().await {
            Ok(Some(t)) => {
                api.set_token(Some(t)).await;
                true
            }
            Ok(None) => false,
            Err(e) => {
                tracing::warn!("keyring: {e}");
                false
            }
        };
        if !signed {
            post(UiMsg::SignedOut);
        }
        api.set_official(cirrus_core::official::Official::load().await).await;
        let http = media::reqwest_like::Client(api.clone());
        let limit = cirrus_core::settings::load().cache_limit_mb as u64;
        tokio::task::spawn_blocking(move || media::prune(limit));

        let (dtx, drx) = mpsc::unbounded_channel::<Request>();
        {
            let post = post.clone();
            tokio::task::spawn_local(async move {
                crate::daemon::run(drx, move |e| post(UiMsg::Daemon(e))).await;
            });
        }
        let _ = dtx.send(Request::RegisterUi);

        let net = Rc::new(Net { api, http, post, me: RefCell::new(None), likes: RefCell::new(None),
            likes_lock: Default::default(),
            library: RefCell::new(None),
            library_lock: Default::default(),
            following: RefCell::new(None),
            lang: RefCell::new(lang),
            generation: Default::default(),
        });
        if signed {
            let n = net.clone();
            tokio::task::spawn_local(async move {
                let _ = n.liked_tracks().await;
                if let Ok(ids) = n.api.reposted_track_ids().await {
                    (n.post)(UiMsg::Reposted(ids.into_iter().collect()));
                }
                let connected = match n.api.official().await {
                    Some(o) => Some(o.whoami().await.unwrap_or_else(|_| "?".into())),
                    None => None,
                };
                (n.post)(UiMsg::App(connected));
            });
        }
        while let Some(cmd) = rx.recv().await {
            let n = net.clone();
            match cmd {
                NetCmd::Daemon(r) => {
                    let _ = dtx.send(r);
                }
                NetCmd::Lang(l) => *n.lang.borrow_mut() = l,
                NetCmd::Cover { key, url, size } => {
                    tokio::task::spawn_local(async move {
                        if let Some(px) = media::cover(&n.http, &url, size).await {
                            (n.post)(UiMsg::Image { key, px });
                        }
                    });
                }
                NetCmd::Wave { key, url } => {
                    tokio::task::spawn_local(async move {
                        if let Some(bars) = media::wave(&n.http, &url).await {
                            (n.post)(UiMsg::Wave { key, bars });
                        }
                    });
                }
                NetCmd::Load { generation, page, tab } => {
                    n.generation.set(generation);
                    tokio::task::spawn_local(async move {
                        match n.load(&page, tab).await {
                            Ok((header, content, raw)) => {
                                (n.post)(UiMsg::Loaded { generation, header, content });
                                if page == Page::Feed {
                                    n.feed_extras().await;
                                }
                                // Unavailable here (DRM-only, preview, blocked): look for an open upload.
                                // With the YouTube fallback on, the daemon does this when it plays.
                                let fallback = cirrus_core::models::FALLBACK.load(std::sync::atomic::Ordering::Relaxed);
                                for t in raw.iter().filter(|t| !fallback && t.playability() != cirrus_core::models::Playability::Playable).take(30) {
                                    if n.generation.get() != generation {
                                        break;
                                    }
                                    if let Ok(Some(alt)) = n.api.find_alternative(t).await {
                                        (n.post)(UiMsg::Alt { generation, id: t.id, play: track_ref(&alt) });
                                    }
                                }
                            }
                            Err(e) => (n.post)(UiMsg::Error { generation, text: e.to_string() }),
                        }
                    });
                }
                NetCmd::Suggest(q) => {
                    tokio::task::spawn_local(async move {
                        let list = n.suggest(&q).await;
                        (n.post)(UiMsg::Suggestions { q, list });
                    });
                }
                NetCmd::LikeTrack { id, on } => {
                    tokio::task::spawn_local(async move {
                        let r = n.api.like_track(id, on).await;
                        *n.likes.borrow_mut() = None;
                        if let Err(e) = r {
                            tracing::warn!("like {id}: {e}");
                            (n.post)(UiMsg::LikeFailed { id, on });
                            (n.post)(UiMsg::Toast(fail(n.lang(), &e, "Could not change the like", "Не удалось изменить лайк")));
                        }
                    });
                }
                NetCmd::LikePlaylist { id, on } => {
                    tokio::task::spawn_local(async move {
                        *n.library.borrow_mut() = None;
                        if let Err(e) = n.api.like_playlist(id, on).await {
                            tracing::warn!("like playlist {id}: {e}");
                            (n.post)(UiMsg::PlaylistLikeFailed { on });
                            (n.post)(UiMsg::Toast(fail(n.lang(), &e, "Could not change the like", "Не удалось изменить лайк")));
                        }
                    });
                }
                NetCmd::Follow { id, on } => {
                    tokio::task::spawn_local(async move {
                        let r = n.api.follow(id, on).await;
                        *n.following.borrow_mut() = None;
                        if let Err(e) = r {
                            tracing::warn!("follow {id}: {e}");
                            (n.post)(UiMsg::FollowFailed { on });
                            (n.post)(UiMsg::Toast(fail(n.lang(), &e, "Could not change the subscription", "Не удалось изменить подписку")));
                        }
                    });
                }
                NetCmd::ConnectApp { client_id, secret } => {
                    tokio::task::spawn_local(async move {
                        let lang = n.lang();
                        let r = async {
                            cirrus_core::official::login(&client_id, &secret).await?;
                            let o = cirrus_core::official::Official::load().await.ok_or(cirrus_core::Error::NeedsApp)?;
                            let name = o.whoami().await?;
                            n.api.set_official(Some(o)).await;
                            Ok::<_, cirrus_core::Error>(name)
                        }
                        .await;
                        match r {
                            Ok(name) => {
                                (n.post)(UiMsg::App(Some(name)));
                                (n.post)(UiMsg::Toast(tr(lang, "SoundCloud connected", "SoundCloud подключён").into()));
                            }
                            Err(e) => {
                                tracing::warn!("connect app: {e}");
                                (n.post)(UiMsg::App(None));
                                (n.post)(UiMsg::Toast(format!("{}: {e}", tr(lang, "Could not connect", "Не удалось подключить"))));
                            }
                        }
                    });
                }
                NetCmd::DisconnectApp => {
                    tokio::task::spawn_local(async move {
                        let _ = cirrus_core::official::logout().await;
                        n.api.set_official(None).await;
                        (n.post)(UiMsg::App(None));
                    });
                }
                NetCmd::Repost { id, on } => {
                    tokio::task::spawn_local(async move {
                        let msg = match n.api.repost_track(id, on).await {
                            Ok(()) if on => tr(n.lang(), "Reposted", "Репост сделан").to_string(),
                            Ok(()) => tr(n.lang(), "Repost removed", "Репост убран").to_string(),
                            Err(e) => {
                                tracing::warn!("repost {id}: {e}");
                                fail(n.lang(), &e, "Could not repost", "Не удалось сделать репост")
                            }
                        };
                        (n.post)(UiMsg::Toast(msg));
                    });
                }
                NetCmd::MyPlaylists => {
                    tokio::task::spawn_local(async move {
                        let r = async {
                            let me = n.me().await?;
                            let all = n.library_all().await?;
                            // Only the user's own playlists can be edited.
                            Ok::<_, cirrus_core::Error>(all.iter().filter_map(|i| i.playlist.as_ref()).filter(|p| p.user.as_ref().is_some_and(|u| u.id == me.id)).map(|p| {
                                let mut c = playlist_card(p, me.id, n.lang());
                                c.sub = tracks_count(n.lang(), p.track_count);
                                c
                            }).collect())
                        }
                        .await;
                        match r {
                            Ok(v) => (n.post)(UiMsg::MyPlaylists(v)),
                            Err(e) => (n.post)(UiMsg::Toast(e.to_string())),
                        }
                    });
                }
                NetCmd::AddToPlaylist { playlist, track } => {
                    tokio::task::spawn_local(async move {
                        let lang = n.lang();
                        let r = async {
                            let p = n.api.playlist_raw(playlist).await?;
                            let mut ids: Vec<u64> = p.tracks.iter().map(|t| t.id).collect();
                            if ids.contains(&track) {
                                return Ok(format!("{} «{}»", tr(lang, "Already in", "Уже в"), p.title));
                            }
                            ids.push(track);
                            *n.library.borrow_mut() = None;
                            n.api.set_playlist_tracks(playlist, &ids).await?;
                            Ok::<_, cirrus_core::Error>(format!("{} «{}»", tr(lang, "Added to", "Добавлено в"), p.title))
                        }
                        .await;
                        (n.post)(UiMsg::Toast(r.unwrap_or_else(|e| {
                            tracing::warn!("add to playlist: {e}");
                            fail(lang, &e, "Could not add to the playlist", "Не удалось добавить в плейлист")
                        })));
                    });
                }
                NetCmd::RemoveFromPlaylist { playlist, track } => {
                    tokio::task::spawn_local(async move {
                        let r = async {
                            let p = n.api.playlist_raw(playlist).await?;
                            let ids: Vec<u64> = p.tracks.iter().map(|t| t.id).filter(|i| *i != track).collect();
                            *n.library.borrow_mut() = None;
                            n.api.set_playlist_tracks(playlist, &ids).await
                        }
                        .await;
                        match r {
                            Ok(()) => (n.post)(UiMsg::RemovedFromPlaylist { playlist, track }),
                            Err(e) => {
                                tracing::warn!("remove from playlist: {e}");
                                (n.post)(UiMsg::Toast(fail(n.lang(), &e, "Could not remove the track", "Не удалось убрать трек")));
                            }
                        }
                    });
                }
                NetCmd::CreatePlaylist { title, track } => {
                    tokio::task::spawn_local(async move {
                        let lang = n.lang();
                        *n.library.borrow_mut() = None;
                        let msg = match n.api.create_playlist(&title, &[track]).await {
                            Ok(_) => format!("{} «{title}»", tr(lang, "Created", "Создан плейлист")),
                            Err(e) => {
                                tracing::warn!("create playlist: {e}");
                                fail(lang, &e, "Could not create the playlist", "Не удалось создать плейлист")
                            }
                        };
                        (n.post)(UiMsg::Toast(msg));
                    });
                }
                NetCmd::PlaylistTracks { id, mode } => {
                    tokio::task::spawn_local(async move {
                        match n.api.playlist(id).await {
                            Ok(p) => {
                                let tracks = p.tracks.iter().filter(|t| t.streamable()).map(track_ref).collect();
                                (n.post)(UiMsg::PlayTracks { tracks, mode, context: p.title });
                            }
                            Err(e) => (n.post)(UiMsg::Toast(e.to_string())),
                        }
                    });
                }
                NetCmd::ImportBsc => {
                    let dtx = dtx.clone();
                    tokio::task::spawn_local(async move {
                        let r = async {
                            let db = bsc_import::default_cookie_db().ok_or_else(|| cirrus_core::Error::Import("BetterSoundCloud cookies not found".into()))?;
                            let (t, refresh) = bsc_import::import_bsc_login(&db).await?;
                            // Stored first: an already expired token is renewed from the keyring.
                            keystore::store_token(&t).await?;
                            match &refresh {
                                Some(r) => keystore::store_refresh(r).await?,
                                None => keystore::delete(keystore::KIND_REFRESH).await?,
                            }
                            n.api.set_token(Some(t.clone())).await;
                            *n.me.borrow_mut() = None;
                            *n.likes.borrow_mut() = None;
                            *n.following.borrow_mut() = None;
                            *n.library.borrow_mut() = None;
                            *n.me.borrow_mut() = None;
                            let _ = dtx.send(Request::ReloadToken);
                            n.me().await.map(|_| ())
                        }
                        .await;
                        match r {
                            Ok(()) => {
                                let _ = n.liked_tracks().await;
                                (n.post)(UiMsg::Toast(tr(n.lang(), "Signed in", "Вход выполнен").into()));
                            }
                            Err(e) => (n.post)(UiMsg::Toast(e.to_string())),
                        }
                    });
                }
                NetCmd::Logout => {
                    let dtx = dtx.clone();
                    tokio::task::spawn_local(async move {
                        let _ = keystore::delete_token().await;
                        n.api.set_token(None).await;
                        *n.me.borrow_mut() = None;
                        *n.likes.borrow_mut() = None;
                        *n.following.borrow_mut() = None;
                        *n.library.borrow_mut() = None;
                        *n.me.borrow_mut() = None;
                        let _ = dtx.send(Request::ReloadToken);
                        (n.post)(UiMsg::SignedOut);
                    });
                }
            }
        }
    });
}
