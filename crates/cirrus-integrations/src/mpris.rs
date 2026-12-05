//! MPRIS (org.mpris.MediaPlayer2.cirrus) for playerctl, media keys and the Ryoku panel.
//! Position is computed on request from the last status: no timers.

use cirrus_proto::{Repeat, Request, Status, TrackRef, unix_ms};
use mpris_server::zbus::{Result as ZResult, fdo};
use mpris_server::{
    LocalPlayerInterface, LocalRootInterface, LocalServer, LoopStatus, Metadata, PlaybackRate, PlaybackStatus, Property,
    Signal, Time, TrackId, Volume,
};
use std::cell::RefCell;
use std::rc::Rc;
use tokio::sync::mpsc::UnboundedSender;

#[derive(Default)]
pub struct Shared {
    pub status: Status,
    pub track: Option<TrackRef>,
    pub has_next: bool,
    pub has_prev: bool,
}

pub struct Imp {
    shared: Rc<RefCell<Shared>>,
    tx: UnboundedSender<Request>,
    on_raise: Box<dyn Fn()>,
}

impl Imp {
    fn send(&self, r: Request) -> fdo::Result<()> {
        self.tx.send(r).map_err(|_| fdo::Error::Failed("daemon is shutting down".into()))
    }
}

fn playback(s: &Shared) -> PlaybackStatus {
    match (&s.track, s.status.playing) {
        (None, _) => PlaybackStatus::Stopped,
        (Some(_), true) => PlaybackStatus::Playing,
        (Some(_), false) => PlaybackStatus::Paused,
    }
}

fn track_id(t: &TrackRef) -> TrackId {
    TrackId::try_from(format!("/org/cirrus/track/{}", t.id)).unwrap_or(TrackId::NO_TRACK)
}

fn metadata(s: &Shared) -> Metadata {
    let Some(t) = &s.track else { return Metadata::new() };
    let mut b = Metadata::builder()
        .trackid(track_id(t))
        .title(t.title.clone())
        .artist([t.artist.clone()])
        .length(Time::from_millis(t.duration_ms as i64))
        .url(t.permalink_url.clone());
    if !t.artwork.is_empty() {
        b = b.art_url(t.artwork.clone());
    }
    b.build()
}

fn loop_status(r: Repeat) -> LoopStatus {
    match r {
        Repeat::Off => LoopStatus::None,
        Repeat::All => LoopStatus::Playlist,
        Repeat::One => LoopStatus::Track,
    }
}

impl LocalRootInterface for Imp {
    async fn raise(&self) -> fdo::Result<()> {
        (self.on_raise)();
        Ok(())
    }
    async fn quit(&self) -> fdo::Result<()> {
        self.send(Request::Quit)
    }
    async fn can_quit(&self) -> fdo::Result<bool> {
        Ok(true)
    }
    async fn fullscreen(&self) -> fdo::Result<bool> {
        Ok(false)
    }
    async fn set_fullscreen(&self, _: bool) -> ZResult<()> {
        Ok(())
    }
    async fn can_set_fullscreen(&self) -> fdo::Result<bool> {
        Ok(false)
    }
    async fn can_raise(&self) -> fdo::Result<bool> {
        Ok(true)
    }
    async fn has_track_list(&self) -> fdo::Result<bool> {
        Ok(false)
    }
    async fn identity(&self) -> fdo::Result<String> {
        Ok("cirrus".into())
    }
    async fn desktop_entry(&self) -> fdo::Result<String> {
        Ok("cirrus".into())
    }
    async fn supported_uri_schemes(&self) -> fdo::Result<Vec<String>> {
        Ok(vec![])
    }
    async fn supported_mime_types(&self) -> fdo::Result<Vec<String>> {
        Ok(vec![])
    }
}

impl LocalPlayerInterface for Imp {
    async fn next(&self) -> fdo::Result<()> {
        self.send(Request::Next)
    }
    async fn previous(&self) -> fdo::Result<()> {
        self.send(Request::Prev)
    }
    async fn pause(&self) -> fdo::Result<()> {
        self.send(Request::SetPaused(true))
    }
    async fn play_pause(&self) -> fdo::Result<()> {
        self.send(Request::TogglePause)
    }
    async fn stop(&self) -> fdo::Result<()> {
        self.send(Request::SetPaused(true))
    }
    async fn play(&self) -> fdo::Result<()> {
        self.send(Request::SetPaused(false))
    }
    async fn seek(&self, offset: Time) -> fdo::Result<()> {
        let s = self.shared.borrow();
        let now = s.status.position_now(unix_ms()) as i64;
        let ms = (now + offset.as_millis()).max(0) as u64;
        drop(s);
        self.send(Request::SeekTo { ms })
    }
    async fn set_position(&self, id: TrackId, position: Time) -> fdo::Result<()> {
        let cur = self.shared.borrow().track.as_ref().map(track_id);
        if cur.as_ref() == Some(&id) && position.as_millis() >= 0 {
            self.send(Request::SeekTo { ms: position.as_millis() as u64 })?;
        }
        Ok(())
    }
    async fn open_uri(&self, _: String) -> fdo::Result<()> {
        Err(fdo::Error::NotSupported("open_uri".into()))
    }
    async fn playback_status(&self) -> fdo::Result<PlaybackStatus> {
        Ok(playback(&self.shared.borrow()))
    }
    async fn loop_status(&self) -> fdo::Result<LoopStatus> {
        Ok(loop_status(self.shared.borrow().status.repeat))
    }
    async fn set_loop_status(&self, l: LoopStatus) -> ZResult<()> {
        let r = match l {
            LoopStatus::None => Repeat::Off,
            LoopStatus::Track => Repeat::One,
            LoopStatus::Playlist => Repeat::All,
        };
        let _ = self.tx.send(Request::SetRepeat(r));
        Ok(())
    }
    async fn rate(&self) -> fdo::Result<PlaybackRate> {
        Ok(1.0)
    }
    async fn set_rate(&self, _: PlaybackRate) -> ZResult<()> {
        Ok(())
    }
    async fn shuffle(&self) -> fdo::Result<bool> {
        Ok(self.shared.borrow().status.shuffle)
    }
    async fn set_shuffle(&self, on: bool) -> ZResult<()> {
        let _ = self.tx.send(Request::SetShuffle(on));
        Ok(())
    }
    async fn metadata(&self) -> fdo::Result<Metadata> {
        Ok(metadata(&self.shared.borrow()))
    }
    async fn volume(&self) -> fdo::Result<Volume> {
        Ok(self.shared.borrow().status.volume as f64 / 100.0)
    }
    async fn set_volume(&self, v: Volume) -> ZResult<()> {
        let _ = self.tx.send(Request::SetVolume((v.clamp(0.0, 1.0) * 100.0).round() as u8));
        Ok(())
    }
    async fn position(&self) -> fdo::Result<Time> {
        Ok(Time::from_millis(self.shared.borrow().status.position_now(unix_ms()) as i64))
    }
    async fn minimum_rate(&self) -> fdo::Result<PlaybackRate> {
        Ok(1.0)
    }
    async fn maximum_rate(&self) -> fdo::Result<PlaybackRate> {
        Ok(1.0)
    }
    async fn can_go_next(&self) -> fdo::Result<bool> {
        Ok(self.shared.borrow().has_next)
    }
    async fn can_go_previous(&self) -> fdo::Result<bool> {
        Ok(self.shared.borrow().has_prev)
    }
    async fn can_play(&self) -> fdo::Result<bool> {
        Ok(self.shared.borrow().track.is_some())
    }
    async fn can_pause(&self) -> fdo::Result<bool> {
        Ok(self.shared.borrow().track.is_some())
    }
    async fn can_seek(&self) -> fdo::Result<bool> {
        Ok(self.shared.borrow().track.is_some())
    }
    async fn can_control(&self) -> fdo::Result<bool> {
        Ok(true)
    }
}

/// The MPRIS endpoint. Call [`Mpris::update`] after every state change.
pub struct Mpris {
    server: LocalServer<Imp>,
    last: RefCell<Option<Snapshot>>,
}

#[derive(Clone, PartialEq)]
struct Snapshot {
    status: PlaybackStatus,
    track: Option<u64>,
    volume: u8,
    shuffle: bool,
    repeat: Repeat,
    has_next: bool,
    has_prev: bool,
}

impl Mpris {
    /// Registers `org.mpris.MediaPlayer2.cirrus`. The returned future must be spawned on a LocalSet.
    pub async fn new(
        shared: Rc<RefCell<Shared>>,
        tx: UnboundedSender<Request>,
        on_raise: impl Fn() + 'static,
    ) -> ZResult<(Rc<Self>, mpris_server::LocalServerRunTask)> {
        let server = LocalServer::new("cirrus", Imp { shared, tx, on_raise: Box::new(on_raise) }).await?;
        let task = server.run();
        Ok((Rc::new(Self { server, last: RefCell::new(None) }), task))
    }

    /// Emits PropertiesChanged only for what changed; `seeked` emits the Seeked signal.
    pub async fn update(&self, seeked: bool) {
        let (snap, meta, pos) = {
            let s = self.server.imp().shared.borrow();
            (
                Snapshot {
                    status: playback(&s),
                    track: s.track.as_ref().map(|t| t.id),
                    volume: s.status.volume,
                    shuffle: s.status.shuffle,
                    repeat: s.status.repeat,
                    has_next: s.has_next,
                    has_prev: s.has_prev,
                },
                metadata(&s),
                s.status.position_now(unix_ms()),
            )
        };
        let prev = self.last.borrow().clone();
        let mut props = Vec::new();
        let p = prev.as_ref();
        if p.map(|p| p.track) != Some(snap.track) {
            props.push(Property::Metadata(meta));
            props.push(Property::CanPlay(snap.track.is_some()));
            props.push(Property::CanPause(snap.track.is_some()));
            props.push(Property::CanSeek(snap.track.is_some()));
        }
        if p.map(|p| p.status) != Some(snap.status) {
            props.push(Property::PlaybackStatus(snap.status));
        }
        if p.map(|p| p.volume) != Some(snap.volume) {
            props.push(Property::Volume(snap.volume as f64 / 100.0));
        }
        if p.map(|p| p.shuffle) != Some(snap.shuffle) {
            props.push(Property::Shuffle(snap.shuffle));
        }
        if p.map(|p| p.repeat) != Some(snap.repeat) {
            props.push(Property::LoopStatus(loop_status(snap.repeat)));
        }
        if p.map(|p| (p.has_next, p.has_prev)) != Some((snap.has_next, snap.has_prev)) {
            props.push(Property::CanGoNext(snap.has_next));
            props.push(Property::CanGoPrevious(snap.has_prev));
        }
        *self.last.borrow_mut() = Some(snap);
        if !props.is_empty()
            && let Err(e) = self.server.properties_changed(props).await
        {
            tracing::warn!("mpris: {e}");
        }
        if seeked && let Err(e) = self.server.emit(Signal::Seeked { position: Time::from_millis(pos as i64) }).await {
            tracing::warn!("mpris: {e}");
        }
    }
}
