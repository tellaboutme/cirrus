use gtk4 as gtk;
use gtk::{gdk, glib, prelude::*};
use std::{cell::RefCell, collections::HashMap, rc::Rc, sync::{mpsc, Arc, Mutex}};

const COVERS: &str = "/home/kill/Projects/sc-client/prototypes/assets/covers";

fn main() -> glib::ExitCode {
    let app = gtk::Application::builder().application_id("dev.cirrus.protogtk").build();
    app.connect_activate(build);
    app.run()
}

fn build(app: &gtk::Application) {
    if let Some(s) = gtk::Settings::default() {
        s.set_gtk_application_prefer_dark_theme(true);
        s.set_gtk_font_name(Some("Inter 11"));
    }
    let css = gtk::CssProvider::new();
    css.load_from_string("window,.bg{background:#121216;color:#e8e8ee;} listview{background:#121216;} .artist{color:#9a9aa8;font-size:12px;} .dur{color:#9a9aa8;} .bar{background:#1c1c24;padding:10px 16px;} progressbar trough{min-height:4px;}");
    gtk::style_context_add_provider_for_display(&gdk::Display::default().unwrap(), &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);

    // image workers
    let (req_tx, req_rx) = mpsc::channel::<u32>();
    let req_rx = Arc::new(Mutex::new(req_rx));
    let (res_tx, res_rx) = async_channel::unbounded::<(u32, Vec<u8>, i32)>();
    for _ in 0..2 {
        let rx = req_rx.clone();
        let tx = res_tx.clone();
        std::thread::spawn(move || loop {
            let i = match rx.lock().unwrap().recv() { Ok(i) => i, Err(_) => break };
            if let Ok(img) = image::open(format!("{COVERS}/{i:03}.jpg")) {
                let t = img.thumbnail(96, 96).to_rgba8();
                let w = t.width() as i32;
                let _ = tx.send_blocking((i, t.into_raw(), w));
            }
        });
    }

    let cache: Rc<RefCell<HashMap<u32, gdk::Texture>>> = Default::default();
    let pending: Rc<RefCell<std::collections::HashSet<u32>>> = Default::default();
    let bound: Rc<RefCell<HashMap<u32, gtk::Picture>>> = Default::default();
    {
        let (cache, pending, bound) = (cache.clone(), pending.clone(), bound.clone());
        glib::spawn_future_local(async move {
            while let Ok((i, data, w)) = res_rx.recv().await {
                let tex: gdk::Texture = gdk::MemoryTexture::new(w, w, gdk::MemoryFormat::R8g8b8a8, &glib::Bytes::from_owned(data), (w * 4) as usize).upcast();
                pending.borrow_mut().remove(&i);
                if let Some(p) = bound.borrow().get(&i) { p.set_paintable(Some(&tex)); }
                cache.borrow_mut().insert(i, tex);
            }
        });
    }

    let model = gtk::StringList::new(&[]);
    for i in 0..500 { model.append(&i.to_string()); }

    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().unwrap();
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.set_margin_top(6); row.set_margin_bottom(6); row.set_margin_start(12); row.set_margin_end(12);
        let pic = gtk::Picture::new();
        pic.set_size_request(48, 48);
        pic.set_content_fit(gtk::ContentFit::Cover);
        pic.set_can_shrink(true);
        pic.set_halign(gtk::Align::Center); pic.set_valign(gtk::Align::Center);
        let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
        col.set_hexpand(true); col.set_valign(gtk::Align::Center);
        let title = gtk::Label::new(None); title.set_xalign(0.0);
        let artist = gtk::Label::new(None); artist.set_xalign(0.0); artist.add_css_class("artist");
        col.append(&title); col.append(&artist);
        let dur = gtk::Label::new(None); dur.add_css_class("dur");
        row.append(&pic); row.append(&col); row.append(&dur);
        item.set_child(Some(&row));
    });
    {
        let (cache, pending, bound, req_tx) = (cache.clone(), pending.clone(), bound.clone(), req_tx.clone());
        factory.connect_bind(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().unwrap();
            let i: u32 = item.item().and_downcast::<gtk::StringObject>().unwrap().string().parse().unwrap();
            let row = item.child().and_downcast::<gtk::Box>().unwrap();
            let pic = row.first_child().and_downcast::<gtk::Picture>().unwrap();
            let col = pic.next_sibling().and_downcast::<gtk::Box>().unwrap();
            let dur = col.next_sibling().and_downcast::<gtk::Label>().unwrap();
            let title = col.first_child().and_downcast::<gtk::Label>().unwrap();
            let artist = title.next_sibling().and_downcast::<gtk::Label>().unwrap();
            title.set_text(&format!("Track title number {i} (extended mix)"));
            artist.set_text(&format!("Artist {}", i % 37));
            let s = 90 + (i * 7) % 300;
            dur.set_text(&format!("{}:{:02}", s / 60, s % 60));
            if let Some(t) = cache.borrow().get(&i) { pic.set_paintable(Some(t)); }
            else {
                pic.set_paintable(gdk::Paintable::NONE);
                if pending.borrow_mut().insert(i) { let _ = req_tx.send(i); }
            }
            bound.borrow_mut().insert(i, pic);
        });
    }
    {
        let bound = bound.clone();
        factory.connect_unbind(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().unwrap();
            if let Some(o) = item.item().and_downcast::<gtk::StringObject>() {
                bound.borrow_mut().remove(&o.string().parse::<u32>().unwrap());
            }
        });
    }
    let list = gtk::ListView::new(Some(gtk::NoSelection::new(Some(model))), Some(factory));
    let sw = gtk::ScrolledWindow::builder().child(&list).vexpand(true).build();

    let bar = gtk::Box::new(gtk::Orientation::Vertical, 6);
    bar.add_css_class("bar");
    let t = gtk::Label::new(Some("Now playing - Some Track / Some Artist")); t.set_xalign(0.0);
    let pb = gtk::ProgressBar::new(); pb.set_fraction(0.35);
    bar.append(&t); bar.append(&pb);
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.append(&sw); root.append(&bar);

    let win = gtk::ApplicationWindow::builder().application(app).title("proto-gtk").default_width(1000).default_height(700).child(&root).build();
    win.present();

    if std::env::var("PROTO_AUTOSCROLL").is_ok() {
        let delay: u64 = std::env::var("PROTO_SCROLL_DELAY").ok().and_then(|v| v.parse().ok()).unwrap_or(8);
        let adj = sw.vadjustment();
        glib::timeout_add_seconds_local_once(delay as u32, move || {
            let start = std::time::Instant::now();
            list.add_tick_callback(move |_, _| {
                let f = (start.elapsed().as_secs_f64() / 10.0).min(1.0);
                adj.set_value((adj.upper() - adj.page_size()) * f);
                if f >= 1.0 { glib::ControlFlow::Break } else { glib::ControlFlow::Continue }
            });
        });
    }
}
