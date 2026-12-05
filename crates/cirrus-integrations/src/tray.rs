//! System tray (StatusNotifierItem via ksni): left click shows the window, menu controls playback.

use cirrus_proto::Request;
use ksni::menu::{MenuItem, StandardItem};
use tokio::sync::mpsc::UnboundedSender;

pub struct Tray {
    pub tx: UnboundedSender<Request>,
    pub title: String,
    pub playing: bool,
    pub ru: bool,
}

impl Tray {
    fn t<'a>(&self, en: &'a str, ru: &'a str) -> &'a str {
        if self.ru { ru } else { en }
    }
}

/// 22×22 lilac dot, ARGB32 big-endian as SNI expects.
fn icon() -> ksni::Icon {
    let n = 22i32;
    let mut data = Vec::with_capacity((n * n * 4) as usize);
    let c = (n as f32 - 1.0) / 2.0;
    for y in 0..n {
        for x in 0..n {
            let d = ((x as f32 - c).powi(2) + (y as f32 - c).powi(2)).sqrt();
            let a = ((7.5 - d).clamp(0.0, 1.0) * 255.0) as u8;
            data.extend_from_slice(&[a, 0xb5, 0xa0, 0xc8]);
        }
    }
    ksni::Icon { width: n, height: n, data }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "cirrus".into()
    }
    fn title(&self) -> String {
        "cirrus".into()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![icon()]
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: "cirrus".into(), description: self.title.clone(), ..Default::default() }
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(Request::ShowUi);
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let item = |label: &str, req: Request| -> MenuItem<Self> {
            StandardItem {
                label: label.into(),
                activate: Box::new(move |t: &mut Self| {
                    let _ = t.tx.send(req.clone());
                }),
                ..Default::default()
            }
            .into()
        };
        vec![
            item(self.t("Show cirrus", "Открыть cirrus"), Request::ShowUi),
            MenuItem::Separator,
            item(if self.playing { self.t("Pause", "Пауза") } else { self.t("Play", "Играть") }, Request::TogglePause),
            item(self.t("Next", "Следующий"), Request::Next),
            item(self.t("Previous", "Предыдущий"), Request::Prev),
            MenuItem::Separator,
            item(self.t("Quit", "Выйти"), Request::Quit),
        ]
    }
}
