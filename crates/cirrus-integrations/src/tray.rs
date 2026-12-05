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

/// The cirrus mark in lilac, ARGB32 big-endian as SNI expects (rendered from ui/icons/logo.svg).
fn icons() -> Vec<ksni::Icon> {
    [(24, &include_bytes!("tray-24.argb")[..]), (48, &include_bytes!("tray-48.argb")[..])]
        .into_iter()
        .map(|(n, d)| ksni::Icon { width: n, height: n, data: d.to_vec() })
        .collect()
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "cirrus".into()
    }
    fn title(&self) -> String {
        "cirrus".into()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        icons()
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: "cirrus".into(), description: self.title.clone(), ..Default::default() }
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(Request::ToggleUi);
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
