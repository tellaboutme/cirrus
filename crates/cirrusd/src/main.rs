//! cirrusd — the cirrus player daemon (audio, queue, MPRIS, Discord, tray) and debug commands.

use cirrus_core::{Api, Secret, bsc_import, keystore};
use std::io::Read;

fn usage() -> ! {
    eprintln!(
        "usage: cirrusd <command>\n  login --import-bsc     import the SoundCloud login from BetterSoundCloud into the keyring\n  login --paste          read an OAuth token from stdin into the keyring\n  logout                 remove the token from the keyring\n  whoami                 show the signed-in user\n  likes                  count your liked tracks (all pages)"
    );
    std::process::exit(2)
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_writer(std::io::stderr).init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["login", "--import-bsc"] => login_bsc().await,
        ["login", "--paste"] => login_paste().await,
        ["logout"] => keystore::delete_token().await.map(|_| println!("signed out")),
        ["whoami"] => whoami().await,
        ["likes"] => likes().await,
        _ => usage(),
    };
    if let Err(e) = r {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

async fn verify_and_store(token: Secret) -> cirrus_core::Result<()> {
    let api = Api::new();
    api.set_token(Some(token.clone())).await;
    let me = api.me().await?;
    keystore::store_token(&token).await?;
    println!("signed in as {} — token saved in the keyring", me.username);
    Ok(())
}

async fn login_bsc() -> cirrus_core::Result<()> {
    let db = bsc_import::default_cookie_db().ok_or_else(|| cirrus_core::Error::Import("~/.config/BetterSoundCloud/Cookies not found".into()))?;
    verify_and_store(bsc_import::import_bsc_token(&db).await?).await
}

async fn login_paste() -> cirrus_core::Result<()> {
    let mut s = String::new();
    std::io::stdin().read_to_string(&mut s).map_err(|e| cirrus_core::Error::Import(e.to_string()))?;
    verify_and_store(Secret::new(s.trim())).await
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
