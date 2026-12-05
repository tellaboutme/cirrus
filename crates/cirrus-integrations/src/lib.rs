//! cirrus-integrations: MPRIS, tray, notifications, Discord Rich Presence.

pub mod discord;
pub mod mpris;
pub mod tray;

/// Desktop notification on track change (off by default). Replaces the previous one.
pub async fn notify_track(title: &str, artist: &str, replace_id: u32) -> Option<u32> {
    let h = notify_rust::Notification::new()
        .appname("cirrus")
        .summary(title)
        .body(artist)
        .icon("audio-x-generic")
        .id(replace_id)
        .timeout(notify_rust::Timeout::Milliseconds(4000))
        .show_async()
        .await
        .ok()?;
    Some(h.id())
}
pub use ksni;
