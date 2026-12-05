use iced::widget::{column, container, image, progress_bar, row, scrollable, space, text, Column};
use iced::{time, Alignment, Color, Element, Font, Length, Subscription, Task, Theme};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

const COVERS: &str = "/home/kill/Projects/sc-client/prototypes/assets/covers";
const ROW_H: f32 = 60.0;
const N: usize = 500;

fn main() -> iced::Result {
    iced::application(boot, update, view)
        .subscription(subscription)
        .theme(|_: &State| Theme::Dark)
        .default_font(Font::with_name("Inter"))
        .window_size((1000.0, 700.0))
        .title("proto-iced")
        .run()
}

struct State {
    offset: f32,
    view_h: f32,
    handles: HashMap<u32, image::Handle>,
    requested: HashSet<u32>,
    scroll_start: Option<Instant>,
}

#[derive(Clone, Debug)]
enum Msg {
    Scrolled(scrollable::Viewport),
    Loaded(u32, Option<image::Handle>),
    StartScroll,
    Tick(Instant),
}

fn scroll_id() -> &'static str { "list" }

fn boot() -> (State, Task<Msg>) {
    let mut s = State { offset: 0.0, view_h: 640.0, handles: HashMap::new(), requested: HashSet::new(), scroll_start: None };
    let mut t = vec![request_visible(&mut s)];
    if std::env::var("PROTO_AUTOSCROLL").is_ok() {
        let d: u64 = std::env::var("PROTO_SCROLL_DELAY").ok().and_then(|v| v.parse().ok()).unwrap_or(8);
        t.push(Task::perform(tokio::time::sleep(Duration::from_secs(d)), |_| Msg::StartScroll));
    }
    (s, Task::batch(t))
}

fn range(s: &State) -> (usize, usize) {
    let first = ((s.offset / ROW_H) as usize).saturating_sub(2);
    let last = (((s.offset + s.view_h) / ROW_H) as usize + 3).min(N);
    (first, last)
}

fn request_visible(s: &mut State) -> Task<Msg> {
    let (a, b) = range(s);
    let mut v = vec![];
    for i in a..b {
        let i = i as u32;
        if s.requested.insert(i) {
            v.push(Task::perform(
                async move {
                    tokio::task::spawn_blocking(move || {
                        let img = ::image::open(format!("{COVERS}/{i:03}.jpg")).ok()?;
                        let t = img.thumbnail(96, 96).to_rgba8();
                        Some(image::Handle::from_rgba(t.width(), t.height(), t.into_raw()))
                    }).await.ok().flatten()
                },
                move |h| Msg::Loaded(i, h),
            ));
        }
    }
    Task::batch(v)
}

fn update(s: &mut State, m: Msg) -> Task<Msg> {
    match m {
        Msg::Scrolled(v) => {
            s.offset = v.absolute_offset().y;
            s.view_h = v.bounds().height;
            request_visible(s)
        }
        Msg::Loaded(i, h) => { if let Some(h) = h { s.handles.insert(i, h); } Task::none() }
        Msg::StartScroll => { s.scroll_start = Some(Instant::now()); Task::none() }
        Msg::Tick(now) => {
            let Some(st) = s.scroll_start else { return Task::none() };
            let f = ((now - st).as_secs_f32() / 10.0).min(1.0);
            let y = (N as f32 * ROW_H - s.view_h) * f;
            if f >= 1.0 { s.scroll_start = None; }
            iced::widget::operation::scroll_to(scroll_id(), scrollable::AbsoluteOffset { x: Some(0.0), y: Some(y) })
        }
    }
}

fn subscription(s: &State) -> Subscription<Msg> {
    if s.scroll_start.is_some() { time::every(Duration::from_millis(16)).map(Msg::Tick) } else { Subscription::none() }
}

fn view(s: &State) -> Element<'_, Msg> {
    let (a, b) = range(s);
    let rows: Vec<Element<Msg>> = (a..b).map(|i| {
        let cover: Element<Msg> = match s.handles.get(&(i as u32)) {
            Some(h) => image(h.clone()).width(48).height(48).into(),
            None => container(space()).width(48).height(48).style(|_| container::background(Color::from_rgb8(0x25, 0x25, 0x2d))).into(),
        };
        let secs = 90 + (i * 7) % 300;
        container(row![
            cover,
            column![
                text(format!("Сквозь туман {i} — 夜の街 (extended mix) ëß")).size(15),
                text(format!("Artist {}", i % 37)).size(12).color(Color::from_rgb8(0x9a, 0x9a, 0xa8)),
            ].spacing(2).width(Length::Fill),
            text(format!("{}:{:02}", secs / 60, secs % 60)).color(Color::from_rgb8(0x9a, 0x9a, 0xa8)),
        ].spacing(12).align_y(Alignment::Center))
        .height(ROW_H).padding([6, 12]).into()
    }).collect();
    let list = column![
        space().height(a as f32 * ROW_H),
        Column::with_children(rows),
        space().height((N - b) as f32 * ROW_H),
    ];
    let bar = container(column![
        text("Now playing - Some Track / Some Artist"),
        progress_bar(0.0..=1.0, 0.35).girth(4),
    ].spacing(6)).padding([10, 16]).width(Length::Fill)
        .style(|_| container::background(Color::from_rgb8(0x1c, 0x1c, 0x24)));
    container(column![
        scrollable(list).id(scroll_id()).on_scroll(Msg::Scrolled).height(Length::Fill),
        bar,
    ]).style(|_| container::background(Color::from_rgb8(0x12, 0x12, 0x16))).into()
}
