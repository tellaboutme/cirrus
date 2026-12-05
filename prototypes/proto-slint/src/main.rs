use slint::{Model, ModelRc, SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel, Rgba8Pixel};
use std::{rc::Rc, sync::{mpsc, Arc, Mutex}, time::{Duration, Instant}};

const COVERS: &str = "/home/kill/Projects/sc-client/prototypes/assets/covers";

slint::slint! {
    import { ListView } from "std-widgets.slint";

    export struct Track { idx: int, title: string, artist: string, dur: string, cover: image, loaded: bool }

    export component App inherits Window {
        title: "proto-slint";
        preferred-width: 1000px;
        preferred-height: 700px;
        background: #121216;
        default-font-family: "Inter";
        default-font-size: 15px;

        in property <[Track]> tracks;
        callback request-cover(int);
        in-out property <length> scroll-y <=> lv.viewport-y;
        in-out property <length> view-h: lv.visible-height;

        VerticalLayout {
            lv := ListView {
                for t[i] in root.tracks : Rectangle {
                    height: 60px;
                    init => { root.request-cover(t.idx); }
                    HorizontalLayout {
                        padding-left: 12px; padding-right: 12px; padding-top: 6px; padding-bottom: 6px; spacing: 12px;
                        Rectangle {
                            width: 48px; height: 48px; background: #25252d;
                            Image { source: t.cover; width: 48px; height: 48px; visible: t.loaded; }
                        }
                        VerticalLayout {
                            alignment: center; spacing: 2px; horizontal-stretch: 1;
                            Text { text: t.title; color: #e8e8ee; font-size: 15px; overflow: elide; }
                            Text { text: t.artist; color: #9a9aa8; font-size: 12px; }
                        }
                        Text { text: t.dur; color: #9a9aa8; vertical-alignment: center; }
                    }
                }
            }
            Rectangle {
                height: 60px; background: #1c1c24;
                VerticalLayout {
                    padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 6px;
                    Text { text: "Now playing - Some Track / Some Artist"; color: #e8e8ee; }
                    Rectangle { height: 4px; background: #33333d;
                        Rectangle { x: 0; width: parent.width * 0.35; background: #ff5500; } }
                }
            }
        }
    }
}

fn main() {
    let app = App::new().unwrap();
    let model: Rc<VecModel<Track>> = Rc::new(VecModel::from(
        (0..500).map(|i| {
            let s = 90 + (i * 7) % 300;
            Track { idx: i as i32, title: SharedString::from(format!("Сквозь туман {i} — 夜の街 (extended mix) ëß")),
                artist: SharedString::from(format!("Artist {}", i % 37)),
                dur: SharedString::from(format!("{}:{:02}", s / 60, s % 60)),
                cover: Default::default(), loaded: false }
        }).collect::<Vec<_>>()));
    app.set_tracks(ModelRc::from(model.clone()));

    let (tx, rx) = mpsc::channel::<usize>();
    let rx = Arc::new(Mutex::new(rx));
    let requested = std::cell::RefCell::new(std::collections::HashSet::new());
    for _ in 0..2 {
        let rx = rx.clone();
        let weak = app.as_weak();
        std::thread::spawn(move || loop {
            let i = match rx.lock().unwrap().recv() { Ok(i) => i, Err(_) => break };
            if let Ok(img) = image::open(format!("{COVERS}/{i:03}.jpg")) {
                let t = img.thumbnail(96, 96).to_rgba8();
                let (w, h) = (t.width(), t.height());
                let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(t.as_raw(), w, h);
                let weak = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = weak.upgrade() {
                        let m = app.get_tracks();
                        if let Some(mut row) = m.row_data(i) {
                            row.cover = slint::Image::from_rgba8(buf);
                            row.loaded = true;
                            m.set_row_data(i, row);
                        }
                    }
                });
            }
        });
    }
    app.on_request_cover(move |i| {
        if requested.borrow_mut().insert(i) { let _ = tx.send(i as usize); }
    });

    let timer = Timer::default();
    let scroll_timer = Rc::new(Timer::default());
    if std::env::var("PROTO_AUTOSCROLL").is_ok() {
        let d: u64 = std::env::var("PROTO_SCROLL_DELAY").ok().and_then(|v| v.parse().ok()).unwrap_or(8);
        let weak = app.as_weak();
        let st = scroll_timer.clone();
        timer.start(TimerMode::SingleShot, Duration::from_secs(d), move || {
            let start = Instant::now();
            let weak = weak.clone();
            let st2 = st.clone();
            st.start(TimerMode::Repeated, Duration::from_millis(16), move || {
                let app = weak.unwrap();
                let f = (start.elapsed().as_secs_f32() / 10.0).min(1.0);
                let total = 500.0 * 60.0 - app.get_view_h();
                app.set_scroll_y(-(total * f));
                if f >= 1.0 { st2.stop(); }
            });
        });
    }
    app.run().unwrap();
}
