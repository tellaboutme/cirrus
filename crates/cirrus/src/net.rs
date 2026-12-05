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
    Repost(u64),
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

pub struct Header {
    pub title: String,
    pub sub: String,
    pub art_url: String,
    pub round: bool,
    /// 0 none, 1 like playlist, 2 follow user.
    pub action: i32,
    pub action_on: bool,
    pub own: bool,
    pub chips: Vec<String>,
    /// The tab actually shown, when it differs from the one asked for (empty profile → likes).
    pub tab: Option<i32>,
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
    lang: RefCell<&'static str>,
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

    async fn load(&self, page: &Page, tab: i32) -> cirrus_core::Result<(Header, Content, Vec<Track>)> {
        let lang = self.lang();
        let me = self.me().await?;
        let plain = |content| (Header { title: String::new(), sub: String::new(), art_url: String::new(), round: false, action: 0, action_on: false, own: false, chips: vec![], tab: None }, content);
        let tracks = |v: &[Track]| Content::Tracks(v.iter().map(item).collect());
        Ok(match page {
            Page::Likes => {
                let l = self.liked_tracks().await?;
                let (h, c) = plain(tracks(&l));
                (h, c, l.to_vec())
            }
            Page::Feed => {
                let first = self.api.stream(100).await?;
                let all = self.api.all(first, 300).await?;
                let mut seen = HashSet::new();
                let v: Vec<Track> = all.into_iter().filter_map(|s| s.track).filter(|t| seen.insert(t.id)).collect();
                let (h, c) = plain(tracks(&v));
                (h, c, v)
            }
            Page::Library => {
                let first = self.api.library(100).await?;
                let all = self.api.all(first, 1000).await?;
                let cards = all.iter().filter_map(|i| i.playlist.as_ref()).map(|p| playlist_card(p, me.id, lang)).collect();
                let (h, c) = plain(Content::Cards(cards));
                (h, c, vec![])
            }
            Page::Playlist(id) => {
                let p = self.api.playlist(*id).await?;
                let card = playlist_card(&p, me.id, lang);
                let liked = if card.own {
                    false
                } else {
                    let first = self.api.library(100).await?;
                    self.api.all(first, 1000).await?.iter().any(|i| i.kind.ends_with("-like") && i.playlist.as_ref().is_some_and(|x| x.id == p.id))
                };
                let header = Header {
                    title: p.title.clone(),
                    sub: card.sub.clone(),
                    art_url: card.art_url.clone(),
                    round: false,
                    action: if card.own { 0 } else { 1 },
                    action_on: liked,
                    own: card.own,
                    chips: vec![],
                    tab: None,
                };
                (header, tracks(&p.tracks), p.tracks)
            }
            Page::User(id) => {
                let u = if *id == me.id { me.clone() } else { self.api.user(*id).await? };
                let chips = vec![
                    tr(lang, "Tracks", "Треки").to_string(),
                    tr(lang, "Playlists", "Плейлисты").to_string(),
                    tr(lang, "Likes", "Лайки").to_string(),
                    tr(lang, "Following", "Подписки").to_string(),
                ];
                let following = if *id == me.id {
                    false
                } else {
                    let first = self.api.followings(me.id, 200).await?;
                    self.api.all(first, 5000).await?.iter().any(|f| f.id == *id)
                };
                let header = Header {
                    title: u.username.clone(),
                    sub: u.followers_count.map(|n| followers(lang, n)).unwrap_or_default(),
                    art_url: real_art(u.avatar_url.as_deref()).map(|a| cirrus_core::models::art_url(a, cirrus_core::models::ArtSize::S200)).unwrap_or_default(),
                    round: true,
                    action: if *id == me.id { 0 } else { 2 },
                    action_on: following,
                    own: *id == me.id,
                    chips,
                    tab: None,
                };
                let mut header = header;
                let tab = if tab == 0 && u.track_count == Some(0) {
                    header.tab = Some(2);
                    2
                } else {
                    tab
                };
                match tab {
                    1 => {
                        let first = self.api.user_playlists(u.id, 50).await?;
                        let all = self.api.all(first, 500).await?;
                        (header, Content::Cards(all.iter().map(|p| playlist_card(p, me.id, lang)).collect()), vec![])
                    }
                    2 => {
                        let v: Vec<Track> = if u.id == me.id {
                            self.liked_tracks().await?.to_vec()
                        } else {
                            let first = self.api.track_likes(u.id, 200).await?;
                            self.api.all(first, 2000).await?.into_iter().map(|l| l.track).collect()
                        };
                        (header, tracks(&v), v)
                    }
                    3 => {
                        let first = self.api.followings(u.id, 200).await?;
                        let all = self.api.all(first, 2000).await?;
                        (header, Content::Cards(all.iter().map(|f| user_card(f, lang)).collect()), vec![])
                    }
                    _ => {
                        let first = self.api.user_tracks(u.id, 200).await?;
                        let v = self.api.all(first, 2000).await?;
                        (header, tracks(&v), v)
                    }
                }
            }
            Page::Search(q) => {
                let chips = vec![
                    tr(lang, "Tracks", "Треки").to_string(),
                    tr(lang, "People", "Люди").to_string(),
                    tr(lang, "Playlists", "Плейлисты").to_string(),
                ];
                let header = Header { title: q.clone(), sub: String::new(), art_url: String::new(), round: false, action: 0, action_on: false, own: false, chips, tab: None };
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
            Page::Settings | Page::Queue => {
                let (h, c) = plain(Content::Tracks(vec![]));
                (h, c, vec![])
            }
        })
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

/// Writes (likes, reposts, playlists) pass SoundCloud's anti-bot layer only with the user's browser
/// session cookie; take it from BetterSoundCloud if it is there. Never logged.
async fn load_web_session(api: &Api) {
    let Some(db) = bsc_import::default_cookie_db() else { return };
    match bsc_import::import_bsc_cookie(&db, "datadome").await {
        Ok(dd) => {
            let ua = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/148.0.0.0 Safari/537.36".to_string();
            api.set_web_session(Some(cirrus_core::api::WebSession { datadome: dd, user_agent: ua })).await;
        }
        Err(e) => tracing::warn!("no browser session for writes: {e}"),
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
        load_web_session(&api).await;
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

        let net = Rc::new(Net { api, http, post, me: RefCell::new(None), likes: RefCell::new(None), lang: RefCell::new(lang) });
        if signed {
            let n = net.clone();
            tokio::task::spawn_local(async move {
                let _ = n.liked_tracks().await;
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
                        if let Some(px) = media::wave(&n.http, &url).await {
                            (n.post)(UiMsg::Image { key, px });
                        }
                    });
                }
                NetCmd::Load { generation, page, tab } => {
                    tokio::task::spawn_local(async move {
                        match n.load(&page, tab).await {
                            Ok((header, content, raw)) => {
                                (n.post)(UiMsg::Loaded { generation, header, content });
                                // Unavailable here (DRM-only, preview, blocked): look for an open upload.
                                for t in raw.iter().filter(|t| t.playability() != cirrus_core::models::Playability::Playable).take(30) {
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
                        let r = async {
                            let me = n.me().await?;
                            n.api.like_track(me.id, id, on).await
                        }
                        .await;
                        *n.likes.borrow_mut() = None;
                        if let Err(e) = r {
                            tracing::warn!("like {id}: {e}");
                            (n.post)(UiMsg::LikeFailed { id, on });
                            (n.post)(UiMsg::Toast(tr(n.lang(), "Could not change the like", "Не удалось изменить лайк").into()));
                        }
                    });
                }
                NetCmd::LikePlaylist { id, on } => {
                    tokio::task::spawn_local(async move {
                        let r = async {
                            let me = n.me().await?;
                            n.api.like_playlist(me.id, id, on).await
                        }
                        .await;
                        if let Err(e) = r {
                            tracing::warn!("like playlist {id}: {e}");
                            (n.post)(UiMsg::PlaylistLikeFailed { on });
                            (n.post)(UiMsg::Toast(tr(n.lang(), "Could not change the like", "Не удалось изменить лайк").into()));
                        }
                    });
                }
                NetCmd::Follow { id, on } => {
                    tokio::task::spawn_local(async move {
                        if let Err(e) = n.api.follow(id, on).await {
                            tracing::warn!("follow {id}: {e}");
                            (n.post)(UiMsg::FollowFailed { on });
                            (n.post)(UiMsg::Toast(tr(n.lang(), "Could not change the subscription", "Не удалось изменить подписку").into()));
                        }
                    });
                }
                NetCmd::Repost(id) => {
                    tokio::task::spawn_local(async move {
                        let msg = match n.api.repost_track(id, true).await {
                            Ok(()) => tr(n.lang(), "Reposted", "Репост сделан"),
                            Err(e) => {
                                tracing::warn!("repost {id}: {e}");
                                tr(n.lang(), "Could not repost", "Не удалось сделать репост")
                            }
                        };
                        (n.post)(UiMsg::Toast(msg.into()));
                    });
                }
                NetCmd::MyPlaylists => {
                    tokio::task::spawn_local(async move {
                        let r = async {
                            let me = n.me().await?;
                            let first = n.api.user_playlists(me.id, 50).await?;
                            let all = n.api.all(first, 500).await?;
                            Ok::<_, cirrus_core::Error>(all.iter().map(|p| {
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
                            n.api.set_playlist_tracks(playlist, &ids).await?;
                            Ok::<_, cirrus_core::Error>(format!("{} «{}»", tr(lang, "Added to", "Добавлено в"), p.title))
                        }
                        .await;
                        (n.post)(UiMsg::Toast(r.unwrap_or_else(|e| {
                            tracing::warn!("add to playlist: {e}");
                            tr(lang, "Could not add to the playlist", "Не удалось добавить в плейлист").into()
                        })));
                    });
                }
                NetCmd::RemoveFromPlaylist { playlist, track } => {
                    tokio::task::spawn_local(async move {
                        let r = async {
                            let p = n.api.playlist_raw(playlist).await?;
                            let ids: Vec<u64> = p.tracks.iter().map(|t| t.id).filter(|i| *i != track).collect();
                            n.api.set_playlist_tracks(playlist, &ids).await
                        }
                        .await;
                        match r {
                            Ok(()) => (n.post)(UiMsg::RemovedFromPlaylist { playlist, track }),
                            Err(e) => {
                                tracing::warn!("remove from playlist: {e}");
                                (n.post)(UiMsg::Toast(tr(n.lang(), "Could not remove the track", "Не удалось убрать трек").into()));
                            }
                        }
                    });
                }
                NetCmd::CreatePlaylist { title, track } => {
                    tokio::task::spawn_local(async move {
                        let lang = n.lang();
                        let msg = match n.api.create_playlist(&title, &[track]).await {
                            Ok(p) => format!("{} «{}»", tr(lang, "Created", "Создан плейлист"), p.title),
                            Err(e) => {
                                tracing::warn!("create playlist: {e}");
                                tr(lang, "Could not create the playlist", "Не удалось создать плейлист").into()
                            }
                        };
                        (n.post)(UiMsg::Toast(msg));
                    });
                }
                NetCmd::PlaylistTracks { id, mode } => {
                    tokio::task::spawn_local(async move {
                        match n.api.playlist(id).await {
                            Ok(p) => {
                                let tracks = p.tracks.iter().filter(|t| t.playability() == cirrus_core::models::Playability::Playable).map(track_ref).collect();
                                (n.post)(UiMsg::PlayTracks { tracks, mode, context: p.title });
                            }
                            Err(e) => (n.post)(UiMsg::Toast(e.to_string())),
                        }
                    });
                }
                NetCmd::ImportBsc => {
                    tokio::task::spawn_local(async move {
                        let r = async {
                            let db = bsc_import::default_cookie_db().ok_or_else(|| cirrus_core::Error::Import("BetterSoundCloud cookies not found".into()))?;
                            let t = bsc_import::import_bsc_token(&db).await?;
                            n.api.set_token(Some(t.clone())).await;
                            load_web_session(&n.api).await;
                            *n.me.borrow_mut() = None;
                            *n.likes.borrow_mut() = None;
                            n.me().await?;
                            keystore::store_token(&t).await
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
                    tokio::task::spawn_local(async move {
                        let _ = keystore::delete_token().await;
                        n.api.set_token(None).await;
                        *n.me.borrow_mut() = None;
                        *n.likes.borrow_mut() = None;
                        (n.post)(UiMsg::SignedOut);
                    });
                }
            }
        }
    });
}
