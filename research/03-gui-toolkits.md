# 03. GUI-тулкиты для cirrus (Rust, Arch + Hyprland 0.57.2, Wayland, NVIDIA proprietary)

Дата исследования: 2026-12-04. Железо и окружение проверены локально: `hyprctl version` -> Hyprland 0.57.2 (v0.57.2), NVIDIA GeForce GTX 1650, драйвер 620.73.04, `pacman -Q`: gtk4 4.24.1, libadwaita 1.10.0, cargo 1.100.0.

Правила отчёта:
- Каждое утверждение либо снабжено ссылкой на открытый мной источник (док, исходник, issue, статья), либо помечено **[не проверено]**.
- Бенчмарки сторонних людей помечены **«заявлено»**: это не мои измерения, методики у всех разные.
- Куски исходников я читал из локальных shallow-клонов (iced `280cd8f` от 2026-12-01, slint `c76e247` от 2026-12-04, egui `daf857d` от 2026-12-02, winit `733d415` от 2026-12-02, gtk `b9517a0` от 2026-12-04, Hyprland main + проверка по тегу v0.57.2). Ссылки на файлы даны в виде путей репозитория.
- Собственных замеров RSS я не делал: в `~/Projects/sc-client/prototypes/` уже лежат `proto-iced`, `proto-gtk` и `scripts/proto-measure.sh` (кто-то параллельно меряет), я не стал конкурировать за 4 ГБ свободной RAM и CPU. План замеров в конце опирается на этот скрипт.

---

## 0. Главное, что определяет выбор (поведение Hyprland)

Прежде чем сравнивать тулкиты, важно, ЧТО именно Hyprland сообщает окну, когда его закрыла игра. От этого зависит, «останавливается ли отрисовка сама».

### 0.1. Hyprland выставляет `xdg_toplevel.suspended` только для скрытых окон и невидимых воркспейсов
Исходник [`src/desktop/state/GlobalWindowController.cpp`](https://github.com/hyprwm/Hyprland/blob/v0.57.2/src/desktop/state/GlobalWindowController.cpp) (тег v0.57.2):
`w->setSuspended(w->isHidden() || !w->m_workspace || !w->m_workspace->visible());`
Реализация состояния: [`src/protocols/XDGShell.cpp`](https://github.com/hyprwm/Hyprland/blob/main/src/protocols/XDGShell.cpp) (`setSuspeneded`, нужна версия xdg_shell >= 6).
Вывод: окно, **перекрытое фулскрин-окном на том же воркспейсе, НЕ получает suspended** (по этому коду). Окно на другом воркспейсе / в special workspace / скрытое — получает.

### 0.2. Frame callbacks (`wl_surface.frame`)
В [`src/render/Renderer.cpp`](https://github.com/hyprwm/Hyprland/blob/main/src/render/Renderer.cpp) функция `sendFrameEventsToWorkspace` (строки ~2848-2860) шлёт `frame(now)` **всем** mapped-вью активного воркспейса монитора (и активного special workspace), без проверки перекрытия; вызывается в `renderMonitor` после композитной отрисовки (~строки 2476-2480).
В ветке direct scanout (`attemptDirectScanout`, [`src/output/Monitor.cpp`](https://github.com/hyprwm/Hyprland/blob/main/src/output/Monitor.cpp), ~строки 2053, 2121) `presentFeedback` отдаётся только сканируемой поверхности, а `renderMonitor` делает `return` раньше — то есть, пока игра идёт через direct scanout, окна позади, видимо, колбэков не получают. Это вывод из чтения кода main, на живом Hyprland не проверялся **[не проверено]**.
Окна на невидимых воркспейсах колбэков нет, кроме опции `render_unfocused`: таймер на `misc:render_unfocused_fps` вызывает `presentFeedback` для окон из `m_renderUnfocused` ([Renderer.cpp, конструктор, строки ~200-215](https://github.com/hyprwm/Hyprland/blob/main/src/render/Renderer.cpp)). Пользователи на форуме сообщают про окна на скрытом воркспейсе «примерно 1 кадр в 5 секунд» без этого правила ([forum.hypr.land](https://forum.hypr.land/t/forcing-window-rendering-at-high-framerate-on-hidden-workspace/999.md)).
Практика: wayland-спека прямо допускает, что композитор не шлёт колбэки скрытым поверхностям; Mozilla-баг фиксирует, что GDK может «зависнуть», ожидая колбэк от не-эмитящего композитора ([bugzilla 2063202 / 1794983, обсуждение в Discourse](https://discourse.gnome.org/t/how-to-see-if-a-window-is-minimised-in-gtk4-on-wayland/9280)) — для нашей цели это как раз желаемое поведение.

### 0.3. Декорации
[`src/protocols/XDGDecoration.cpp`](https://github.com/hyprwm/Hyprland/blob/v0.57.2/src/protocols/XDGDecoration.cpp): `xdgDefaultModeCSD()`, `xdgModeOnRequestCSD()` и `xdgModeOnReleaseCSD()` всегда возвращают `MODE_SERVER_SIDE`, то есть Hyprland на любой запрос отвечает «server-side». Заголовка Hyprland при этом не рисует (граница/тень — да). Поэтому: тулкит, послушно уважающий xdg-decoration (winit/sctk), **сам ничего не нарисует**; заголовок надо делать самому внутри окна (кастомный drag-region) или жить без него. winit по умолчанию просит server-side ([`winit-wayland/src/window/mod.rs` строки 151-160](https://github.com/rust-windowing/winit/blob/master/winit-wayland/src/window/mod.rs): `RequestServer` если `decorations`, иначе `RequestClient`).

### 0.4. Что из этого следует
1. На Wayland **ни один из winit-тулкитов не получает Occluded/suspended**: winit docs для `WindowEvent::Occluded` — «Android / Wayland / Windows / Orbital: Unsupported» ([docs.rs winit 0.30.13](https://docs.rs/winit/latest/winit/event/enum.WindowEvent.html)); в master `winit-wayland` флаг `SUSPENDED` явно игнорируется при сравнении состояний ([`window/state/configure.rs` ~214-216](https://github.com/rust-windowing/winit/blob/master/winit-wayland/src/window/state/configure.rs)).
2. Единственный механизм остановки у iced/slint/egui на Hyprland — **отсутствие frame callback** (они в winit вызывают `pre_present_notify`, и следующий `RedrawRequested` не придёт без колбэка) + отсутствие собственных запросов перерисовки. Подробности и риски: в Fission PR описано, что колбэк, установленный `pre_present_notify`, при недоставке может навсегда заблокировать последующие `RedrawRequested` ([fission-ui/fission#156](https://github.com/fission-ui/fission/pull/156), цитирует winit 0.30.13 docs) — для нас это плюс (спит), но пробуждение при возврате надо проверить.
3. **GTK4 — единственный, у кого есть нативный `GtkWindow:suspended`** (c 4.12; в исходнике [`gtk/gtkwindow.c` ~1419-1440](https://github.com/GNOME/gtk/blob/main/gtk/gtkwindow.c): «A window being suspended means it's currently not visible to the user, for example by being on a inactive workspace, minimized, obstructed»). Приложение может по `notify::suspended` остановить свои таймеры/анимации/декодеры.
4. Для остальных надёжный вариант: слушать Hyprland IPC socket2 (`$XDG_RUNTIME_DIR/hypr/$HIS/.socket2.sock`, события `workspacev2`, `activewindowv2`, `fullscreen` с 0/1 — [wiki.hypr.land/IPC](https://wiki.hypr.land/IPC/)) и вручную: ставить `player UI = paused`, останавливать анимации, а при полном скрытии в трей — **уничтожать окно и рендерер** (RSS GPU-контекста уходит; это моё предложение, нигде не измерено **[не проверено]**).

Важно: самый дешёвый способ «0% CPU/GPU когда скрыто» — не полагаться на колбэки, а: (а) не делать ни одного таймера/анимации без видимого окна; (б) играть Dota 2 на отдельном воркспейсе (тогда `suspended`/нет колбэков гарантированы кодом 0.1-0.2).

---

## 1. iced

### Версия и активность
- Последний релиз **0.14.0 — 2025-12-07** ([GitHub releases](https://github.com/iced-rs/iced/releases/tag/0.14.0), через API); с тех пор релизов нет (на 2026-12-04, то есть ~12 месяцев). Репозиторий живой: последний коммит master 2026-12-01 (локальный клон), 32 тыс. звёзд.
- master уже `0.15.0-dev`: в [Cargo.toml](https://github.com/iced-rs/iced/blob/master/Cargo.toml) default-фичи `["wgpu", "vello-cpu", ...]`, есть крейт `vello_cpu`, **tiny-skia в master заменяется на vello-cpu** (в README ещё tiny-skia). Значит, программный рендерер, который лежит в 0.14 (tiny-skia), на ближайший релиз поменяется. Для cirrus на 0.14 это значит: tiny-skia зафиксирован, но поддержка уходит.

### Рендереры
- 0.14: default features: `crisp, linux-theme-detection, thread-pool, tiny-skia, wayland, web-colors, wgpu, x11` ([docs.rs features](https://docs.rs/crate/iced/0.14.0/features)). Выбор в рантайме: `ICED_BACKEND=wgpu|tiny-skia` ([core/src/backend.rs](https://github.com/iced-rs/iced/blob/master/core/src/backend.rs)). В `iced_renderer` по умолчанию fallback wgpu -> software.
- wgpu: `PowerPreference` по умолчанию `HighPerformance` (changelog #2813) — на гибридном ноутбуке выберется **GTX 1650**. Переопределяется `WGPU_POWER_PREF` ([wgpu/src/window/compositor.rs:92](https://github.com/iced-rs/iced/blob/master/wgpu/src/window/compositor.rs)), `WGPU_BACKEND` ([там же :287](https://github.com/iced-rs/iced/blob/master/wgpu/src/window/compositor.rs)), `ICED_PRESENT_MODE` (:426-435).
- Чтобы выкинуть wgpu из бинарника: `default-features = false, features = ["tiny-skia", "wayland", ...]` (названия фич из docs.rs выше).

### Idle / «перерисовка только при изменении»
- 0.14 changelog: «Reactive rendering» ([#2662](https://github.com/iced-rs/iced/pull/2662)). Описание PR: раньше iced «renders all the time unconditionally on every runtime event», теперь перерисовка только если случился `update` или виджет явно запросил (`Shell::request_redraw`); отключается фичей `unconditional-rendering`.
- Event loop реально спит: в [`winit/src/lib.rs`](https://github.com/iced-rs/iced/blob/master/winit/src/lib.rs) ~строки 700-705 и 1195-1198 управление потоком `ControlFlow::WaitUntil(redraw_at)` либо `ControlFlow::Wait`; `window_manager.is_idle()` = у всех окон нет `redraw_at` ([`winit/src/window.rs:113`](https://github.com/iced-rs/iced/blob/master/winit/src/window.rs)).
- Present: `current_compositor.present(..., || window.raw.pre_present_notify())` (lib.rs ~944); при `SurfaceError::Occluded` — «Do nothing and wait for window to become visible again» (~954); `WindowEvent::Occluded(false)` -> `request_redraw` (~1017). Но (см. 0.4) на Wayland `Occluded` не приходит, значит работает только механика frame-callback.
- Анимации: `core::animation::Animation`, виджет `transition` (`widget/src/transition.rs`, `is_animating(now)`), `RedrawRequest::NextFrame`/`At(Instant)`. Идея: пока анимация идёт — перерисовки на каждый кадр, потом `Wait`. [проверено по коду, не по замерам]
- Независимого замера idle CPU у iced в открытых источниках я не нашёл; в статье Michael Blaess: iced 0.14 «CPU when idle below 1%», при воспроизведении плеера 1.9% (Windows 11, wgpu) — **заявлено** ([blog](https://www.michaelblaess.de/en/blog/egui-vs-iced/)).

### Память
- Заявлено (старое, iced 0.x, 2022, Windows): простой счётчик, wgpu: **76-90 МБ** RAM, exe 3-14 МБ; с `glow`: **27 МБ**, 1.5 МБ ([discussion #1531](https://github.com/iced-rs/iced/discussions/1531), BlackSharkfr). Мейнтейнер ответил, что причина — wgpu-буферы. Сейчас glow-бэкенда в iced нет.
- Заявлено (2026, Windows 11): iced 0.14 wgpu — **143 МБ idle**, бинарь 15.9 МБ, компиляция с нуля 53 с; egui 0.36.2 (OpenGL) — 72 МБ, 11.0 МБ, 43 с ([Blaess](https://www.michaelblaess.de/en/blog/egui-vs-iced/); автор оговаривает, что бэкенды разные).
- Заявлено (macOS M1, 1280x800 «Gallery»): iced пик **167 МБ**, после GC-паузы 119 МБ ([Zenn](https://zenn.dev/mizugeeks/articles/1019cf2353d343?locale=en)); автор отмечает, что egui и iced не видят системные шрифты и грузят CJK-шрифт (+~25 МБ).
- Для tiny-skia и NVIDIA-Vulkan я конкретных RSS-цифр не нашёл. Поиск по «hello world RSS tiny-skia vs wgpu» ничего измеренного не дал **[не найдено]**.
- Тренд из всех источников: GPU-стек (Vulkan/EGL-драйвер, контексты, атласы) — основной вклад. NVIDIA-драйверные библиотеки сами по себе ~20 МБ ([статья Trystan Sarrade](https://trystan-sarrade.com/article/rust-gui-135mb-to-30mb-egui-to-slint/): «GPU pipeline… largest single factor», 135 -> 30 МБ при переходе egui(GPU) -> Slint(software)).

### Картинки
- Виджет `image` + `image::Handle`; wgpu-кэш растров: [`wgpu/src/image/raster.rs`](https://docs.rs/crate/iced_wgpu/latest/source/src/image/raster.rs): хост-копия `Memory::Host` или слот в атласе `Memory::Device`; `trim()` выкидывает записи, не использованные с прошлой обрезки (`hits`) — кэш самоочищается.
- Атлас: `MAX_SIZE = 2048` слой ([`wgpu/src/image/atlas.rs:14`](https://github.com/iced-rs/iced/blob/master/wgpu/src/image/atlas.rs)). Практический вывод: декодить обложки заранее в нужный размер (например 150-300px) и отдавать `Handle::from_rgba`, а не большие JPEG. 0.14: «Concurrent image decoding and uploading» ([#3092](https://github.com/iced-rs/iced/pull/3092)).

### Виртуализация списков
- Готового виртуального списка/грида в `iced_widget` нет (список виджетов: `column, row, grid, table, scrollable, lazy, sticky, keyed…` — каталог `widget/src`). `column` лишь пропускает отрисовку невидимых детей (`primitive culling`, [#2611](https://github.com/iced-rs/iced/pull/2611)), но `view()` по-прежнему строит все элементы и считает layout. Для сотен обложек это приемлемо, для тысяч нужна своя реализация (рисовать только видимый диапазон внутри `scrollable`/кастомного виджета). [вывод по коду]

### Текст
- cosmic-text (в workspace `cosmic-text = { git = ".../hecrj/cosmic-text.git", rev = ... }`, см. Cargo.toml). Шейпинг через rustybuzz, растеризация swash — для Inter ok. Кастомные шрифты через `Settings::fonts`. [не проверял качество рендера субпикселей]

### Декорации
- `wayland-decorations = ["winit/wayland-csd-adwaita"]` — CSD-fallback winit; на Hyprland не включится (сервер ответил SSD). Свой заголовок: `window::Settings { decorations: false }` и свой drag. Поддержки нативных «окно без рамки + resize edge» нужно проверить **[не проверено]**.

### Доступность
- В workspace-Cargo.toml `accesskit` не найден (grep по `Cargo.toml`) — доступности нет **[по grep Cargo.toml]**.

### Кастомный дизайн
- Сильная сторона: полностью свой стиль (`Theme`/`Style` классы с 0.13, «class-based theming» из релиза 0.13.0 [releases](https://github.com/iced-rs/iced/releases)), shadows/gradients; всё рисуется самим iced, «родного» вида нет.

### Итог по iced
Плюсы: реактивный рендер, нормальный event loop, дёшево делать кастомные виджеты. Минусы: нет виртуализации, нет a11y, 12 месяцев без релиза и смена рендерера в master, wgpu = дорогой по RSS на NVIDIA (заявлено).

---

## 2. Slint

### Версия
- **1.19.1 — 2026-11-24** (1.19.0 — 2026-11-16) ([releases](https://github.com/slint-ui/slint/releases)); репозиторий очень активный (коммит 2026-12-04, 24.8 тыс. звёзд, API).
- Лицензия: GPLv3 / royalty-free / коммерческая — для личного проекта GPL-3 — нужно учитывать **[не проверял условия, смотреть https://slint.dev/terms-and-conditions]**.

### Бэкенды и рендереры ([официальная страница](https://docs.slint.dev/latest/docs/slint/guide/backends-and-renderers/backends_and_renderers/))
- Бэкенды: `winit` (по умолчанию), `qt`, `linuxkms`. Рендереры: **software** (CPU, partial/line-by-line rendering), **femtovg** (OpenGL; вариант `renderer-femtovg-wgpu`), **skia** (OpenGL/Vulkan, «heavy disk-footprint»), **vello** (экспериментальный, compute на wgpu).
- Выбор в рантайме: `SLINT_BACKEND=winit-software`, `winit-femtovg`, `winit-skia` (формула «backend-renderer»).
- Default features крейта `slint` 1.19.1: `accessibility, backend-default, compat-1-2, renderer-femtovg, renderer-software, std, system-tray` ([docs.rs](https://docs.rs/crate/slint/1.19.1/features)); `renderer-skia` — отдельная фича.
- Ограничения software-рендерера (из той же страницы, `.mdx`: [docs source](https://github.com/slint-ui/slint/blob/master/docs/astro/src/content/docs/guide/backends-and-renderers/backends_and_renderers.mdx)): нет вращения/масштабирования, нет `inner-shadow`, «Text rendering currently limited to western scripts». **Для SoundCloud (названия на кириллице/CJK) это надо проверить руками** — не ясно, считается ли кириллица «western». FemtoVG: «Text and path rendering quality sometimes sub-optimal».
- Текстовый стек: parley + fontique + skrifa (`internal/core/Cargo.toml` feature `shared-parley`).

### Idle и невидимость
- Winit-бэкенд: event loop в `ControlFlow::Wait` с `wait_duration(next_timer)`; пока нет активных анимаций, перерисовок нет; при `has_active_animations && !is_minimized_on_screen()` запрашивается `request_redraw` ([`internal/backends/winit/event_loop.rs`](https://github.com/slint-ui/slint/blob/master/internal/backends/winit/event_loop.rs) ~234, ~266-282). `WindowEvent::Occluded` пробрасывается рендереру (`winitwindowadapter.rs:1808`), но на Wayland не приходит (см. 0.4).
- Значит, поведение на Hyprland: нет анимаций и таймеров -> 0 перерисовок; прячем окно (`Window::hide()`) -> рендерер можно «suspend»-нуть (`suspend()` есть в `WinitCompatibleRenderer`, [lib.rs ~93](https://github.com/slint-ui/slint/blob/master/internal/backends/winit/lib.rs)).
- Побочный фактор: анимации Slint (`animate`) считаются «активными» и будут давать 60 перерисовок/с на каждое анимированное свойство, пока идут — это дёшево на software только при малой площади. [вывод по коду]

### Память (все цифры **заявлены**)
| Источник | Условия | Slint | Другие |
|---|---|---|---|
| [HeyVasily/rust-desktop-comparison](https://github.com/HeyVasily/rust-desktop-comparison) (серия 2026-11-09, Linux PSS, **Xvfb + llvmpipe, не Wayland, не GPU**) | UI-only idle, 960x640, одинаковое приложение | **17.5 МиБ** (software) | egui 96.4, GTK4(gtk4-rs) 211.7, Qt Widgets 23.0 |
| тот же репозиторий, Ubuntu 24.04, X11 vs Wayland RSS | | 22.8 / 23.3 МиБ | egui 117/119, GTK4(C) 181/186 |
| [HN, комментарий ogoffart (сотрудник Slint)](https://news.ycombinator.com/item?id=50593737) | hello world 400x200, PSS Linux, GPU-строки на Mesa software | software **13.5**; Skia Vulkan **75.7** | egui wgpu/Vulkan 98.3; Qt Widgets 33.6; QML 125 |
| [Trystan Sarrade](https://trystan-sarrade.com/article/rust-gui-135mb-to-30mb-egui-to-slint/) | реальное приложение (системный монитор), NVIDIA proprietary | ~30 МБ (software) | egui GPU ~135 МБ |
| [Zenn](https://zenn.dev/mizugeeks/articles/1019cf2353d343?locale=en) (macOS M1, пик) | сложное приложение, галерея | Gallery **124 МБ** (пик), 103 после паузы | iced 167, egui 157, GTK4 140 |

Оговорки: в первых двух строках GPU не задействован вообще; в Zenn Slint-рендерер не указан. Разница между software (13-30 МБ) и GPU-вариантами (75-135 МБ) в двух независимых источниках одного порядка; GTK4 и egui в тех же замерах выше.

### Картинки и списки
- `Image::from_rgba8(SharedPixelBuffer)`; `Image` не `Send`, клоны дешёвые (общие данные), «uses internal cache that are local to the Slint thread»; для фоновой загрузки — собирать `SharedPixelBuffer` в рабочем потоке и `slint::invoke_from_event_loop` ([docs Image](https://docs.slint.dev/latest/docs/rust/slint/struct.Image.html)). `load_from_path`: SVG, PNG, JPEG.
- `ListView`: «elements are only instantiated if they are visible, which guarantees stable performance with a practically unlimited number of items» ([док ListView](https://docs.slint.dev/latest/docs/slint/reference/std-widgets/views/listview/)). Это одномерный список; сетку обложек придётся собирать как список строк по N ячеек [вывод, готового GridView в std-widgets нет — не проверял, есть ли в 1.19].

### Прочее
- Доступность: фича `accessibility` (AccessKit) включена по умолчанию.
- Декорации: winit-бэкенд, Hyprland отвечает SSD -> ничего не рисуется; frameless через `no-frame: true` [не проверено на 1.19].
- Кастомный дизайн: свой DSL, `.slint`-файлы, легко делать полностью кастомные компоненты; стили по умолчанию (fluent/material/cosmic) можно не использовать [частично из практики, не проверял по доке].
- Компиляция: `.slint` компилируется в Rust; время сборки в открытых источниках не нашёл **[не найдено]**. Skia требует скачивания prebuilt-бинарников (rust-skia) и тяжёлая по диску.

### Итог
Самый низкий RSS среди всех (заявлено), software-рендерер без GPU-стека, виртуализация, a11y. Риски: качество текста software/femtovg (проверить кириллицу и Inter), GPL-лицензия, CPU-стоимость software-рендера при скролле сетки с сотнями обложек (на Ryzen 4600H 12 потоков; замеров CPU в источниках нет).

---

## 3. GTK4 (gtk4-rs, relm4, libadwaita)

### Версии
- gtk4-rs **0.11.5 — 2026-09-20** ([releases](https://github.com/gtk-rs/gtk4-rs/releases)); crate `libadwaita` 0.9.2 (2026-07-07); `relm4` 0.11.0 (2026-04-08) — данные crates.io API. GTK C: стабильная 4.24.1 (NEWS: 4.24.0 — 2026-09-11, 4.24.1 — 2026-10-01), разработка 4.25.x. У пользователя 4.24.1/libadwaita 1.10.0.

### Рендереры GSK
- Значения `GSK_RENDERER`: `cairo`, `opengl`/`gl`, `vulkan` ([docs.gtk.org/gtk4/running.html](https://docs.gtk.org/gtk4/running.html)). В исходнике: `ngl` теперь «renamed to gl», старый GL-рендерер удалён в 4.18 (`gsk/gskrenderer.c` ~500-506, ~520-535). То есть в твоих формулировках «ngl» читай как `gl`.
- **По умолчанию на Wayland GTK пробует Vulkan первым**: список `renderer_possibilities` (display, env, backend, vulkan, gl, vulkan-fallback, gl-fallback, cairo) и `gdk_display_set_prefer_vulkan(display, TRUE)` в `gdk/wayland/gdkdisplay-wayland.c:1200`; NEWS 4.16.0: «This release changes the default GSK renderer to be Vulkan, on Wayland» ([NEWS](https://github.com/GNOME/gtk/blob/main/NEWS)).
- Это важно для NVIDIA: открытая ветка на форуме NVIDIA «GTK4 apps background CPU usage with Vulkan renderer» — 2-3% CPU у «простаивающих» фоновых окон, воспроизводилась на 560.35.03, 565.57.01, 565.77, 570.86.16, 570.124.04; обходной путь — GL-рендерер; фикса в доступной части ветки нет ([forum.nvidia.com](https://forums.developer.nvidia.com/t/560-35-03-gtk4-apps-background-cpu-usage-with-vulkan-renderer/311721)). На драйвере 620.73.04 (у пользователя) состояние **[не проверено]** -> мерять обязательно, в плане стоит `GSK_RENDERER=gl|vulkan|cairo`.
- Кэш GSK: `GSK_CACHE_TIMEOUT` по умолчанию 15 с (docs running.html). `GDK_DEBUG=no-vsync` = «uses 100% CPU with animations» (не использовать).

### Idle и невидимость
- Frame clock: «A frame clock is idle until someone requests a frame with gdk_frame_clock_request_phase()… can also automatically stop painting when it knows the frames will not be visible» ([GdkFrameClock](https://docs.gtk.org/gdk4/class.FrameClock.html)). Wayland-бэкенд привязывает цикл к `wl_surface.frame` (`gdk/wayland/gdksurface-wayland.c` ~298-383, 516-518 — `wl_surface_frame` + listener); frame clock замораживается до прихода колбэка (`gdkframeclockidle.c`: `freeze_time`, `paint_is_thaw`).
- `GtkWindow:suspended` (since 4.12): Wayland-бэкенд ставит `GDK_TOPLEVEL_STATE_SUSPENDED` из `xdg_toplevel` состояния (`gdktoplevel-wayland.c:774`). Hyprland шлёт это состояние (0.1). Приложение по `notify::suspended` отключает свои GLib-таймеры (прогресс, спектр, обложка плеера). Это ровно та функция, которой нет у winit-тулкитов.
- Есть сторонние проблемы с «зависанием в ожидании колбэка» у GL/EGL для скрытых окон (старый GTK-баг про EGL swap interval, [bugzilla.gnome.org 769835](https://bugzilla.gnome.org/show_bug.cgi?id=769835) — только как индикатор класса проблем).

### Память (**заявлено**)
- Серия HeyVasily (Linux PSS, **Xvfb + llvmpipe**): GTK4/gtk4-rs **211.7 МиБ**; пересчёт той же серии для GTK 4.14 C: RSS 238.4 МиБ с GL (llvmpipe) против **97.9 МиБ с `GSK_RENDERER=cairo`**; на Debian X11/Cairo с отключёнными GL/Vulkan — **31.7 МиБ**; GTK4 4.18.6 C с Cairo: RSS 120.8, PSS 95.3 ([репо](https://github.com/HeyVasily/rust-desktop-comparison)). Вывод автора-исследователя: основная часть — GL/Vulkan-инициализация. Это не наши условия (софтовый GL на Mesa), но направление ясно.
- Zenn macOS: GTK4 Gallery 139.8 МБ, split-screen 186.3 МБ.
- Реальных измерений GTK4 + NVIDIA proprietary + Wayland в открытых источниках я не нашёл **[не найдено]** -> измерить самим.

### Виртуализация и картинки
- `GtkListView`/`GtkGridView`: «uses its factory to generate one row widget for each visible item» ([`gtk/gtklistview.c` ~47](https://github.com/GNOME/gtk/blob/main/gtk/gtklistview.c); [docs GridView](https://docs.gtk.org/gtk4/class.GridView.html)). Для сетки обложек это готовый, зрелый механизм с переиспользованием виджетов. Статья-обзор тоже называет GTK4 единственным вариантом «production-ready virtualized grid recycling out of the box» (мнение автора, без замеров: [dev.to](https://dev.to/serbyte/migrating-media-gallery-from-electron-to-native-rust-gui-to-reduce-overhead-and-improve-scrolling-2ogf)).
- Картинки: `gdk::Texture` (из `MemoryTexture` с уже уменьшенными пикселями) + `GtkPicture`; декодить в рабочем потоке (glib/tokio), в UI только текстуры. [практика, не измерялась]

### Текст, дизайн, декорации, a11y
- Pango + HarfBuzz + fontconfig: лучший в этом списке шейпинг/субпиксели/CJK/fallback (общее знание, замеров нет). Inter подхватывается из системных шрифтов.
- Темизация: полноценный CSS (`GtkCssProvider`), libadwaita даёт тёмную схему и `adw::StyleManager`; полностью кастомный вид делается CSS, но «стоковый» вид виден без работы **[не проверено на 1.10]**.
- Декорации: GTK при SSD-ответе Hyprland не рисует CSD-рамку; `AdwHeaderBar` — это обычный виджет внутри окна, его можно не использовать.
- a11y: AT-SPI (нативно, GTK4 >= 4.?, не проверено).
- relm4 — Elm-подобная обёртка над gtk4-rs; не влияет на рендеринг/RSS, добавляет tokio/async; возможное лишнее.

### Итог
Лучшая виртуализация и текст, нативный `suspended`, зрелость. Минусы: RSS (заявлено, 100-240 МБ в тестах на софтовом GL; на NVIDIA неизвестно), Vulkan-по-умолчанию + NVIDIA-баг, тяжёлая динамическая библиотека (shared libs в RSS), стилизация «из-под GTK».

---

## 4. egui / eframe

### Версия
- **egui/eframe 0.38.0 — 2026-12-01** (0.37.0 — 2026-10-15, 0.36.2 — 2026-09-08) ([releases](https://github.com/emilk/egui/releases)); очень активный (32.6 тыс. звёзд).

### Рендереры
- eframe default features: `accesskit, clipboard, default_fonts, links, system_fonts, wayland, web_screen_reader, wgpu, winit/default, x11` ([`crates/eframe/Cargo.toml` 28-38](https://github.com/emilk/egui/blob/main/crates/eframe/Cargo.toml)). То есть **wgpu по умолчанию**; `glow` — отдельная фича (`glow = [...]`, строка 69). Вариант: `default-features = false, features = ["glow","wayland","default_fonts"...]`.

### Перерисовка по требованию
- Это immediate mode, но eframe не крутит цикл: `ControlFlow::Wait` или `WaitUntil(next_repaint_time)` ([`native/run.rs` 143, 293-304](https://github.com/emilk/egui/blob/main/crates/eframe/src/native/run.rs)); `ctx.request_repaint()` / `request_repaint_after(d)`; каждый запрос даёт два прохода («Each request results in two repaints, just to give some things time to settle», [context.rs:140-143](https://github.com/emilk/egui/blob/main/crates/egui/src/context.rs)). События ввода вызывают перерисовку.
- `WindowEvent::Occluded` только записывается в `viewport.info.occluded` (wgpu_integration.rs:1039-1045) — приложению надо самому проверять; на Wayland не приходит.
- В glow-ветке `window.pre_present_notify()` вызывается (glow_integration.rs:967), то есть то же поведение frame-callback, что у iced.
- Замеры idle у HeyVasily (Linux/Xvfb, glow): egui visible idle CPU 0.008% vs minimized 0.017% (заявлено) — окно и без нагрузки почти не потребляет.
- Аномалия из блога: egui при воспроизведении плеера ~8% CPU одного ядра против 1.9% у iced, ограничение 30 FPS не помогло — автор причину не нашёл ([Blaess](https://www.michaelblaess.de/en/blog/egui-vs-iced/)). Для плеера с прогресс-баром это красный флаг (нужно мерять).

### Память (заявлено)
- HeyVasily (Linux/Xvfb/software): 96.4 МиБ PSS; на Ubuntu X11 117/Wayland 119 RSS; серия 2026-11-07 с Glow: RSS 135.5, PSS 116.3.
- HN ogoffart: egui wgpu/Vulkan 98.3 МиБ PSS hello world (Mesa software).
- Blaess (Windows, OpenGL): 72 МБ idle, бинарь 11 МБ, сборка 43 с.
- Zenn macOS: egui 157 МБ Gallery.
- Trystan: ~135 МБ, GPU-стек основной вклад.

### Списки, картинки, текст, a11y, дизайн
- `ScrollArea::show_rows(ui, row_height, total_rows, ...)` — виртуализация по фиксированной высоте строки ([scroll_area.rs:1062-1087](https://github.com/emilk/egui/blob/main/crates/egui/src/containers/scroll_area.rs)); для сетки — вручную через `show_viewport`/расчёт строк.
- Картинки: `egui_extras::install_image_loaders`, текстуры в `TextureHandle`; управление кэшем (`forget_image`) вручную [не проверено]. Каждый кадр перестраивается весь UI (но кадров нет без событий).
- Текст: epaint на **skrifa + harfrust** (HarfBuzz-порт) (`Cargo.toml`: `harfrust = "0.15.0"`, `skrifa = "0.49.0"`); 0.37: «Rendering of any system-supported glyph, including color emoji and non-Latin scripts» ([release](https://github.com/emilk/egui/releases)).
- a11y: AccessKit включён по умолчанию (feature `accesskit`).
- Дизайн: возможен, но «egui-вид» узнаваемый; 0.37 добавил экспериментальный `StyleProvider`; сложная анимация/красивые сетки с тенями — больше ручной работы. Скругление, градиенты, тени ограничены.
- Декорации/CSD: через winit (как iced).

### Итог
Дёшево по idle CPU в коде и заявленным замерам; быстро писать; но immediate mode даёт CPU-стоимость каждого кадра скролла сотен обложек, дизайн «из коробки» грубее, wgpu по умолчанию.

---

## 5. Остальные кандидаты (коротко)

Данные о версиях: GitHub API / crates.io на 2026-12-04.

| Тулкит | Версия / дата | Рендер | Статус |
|---|---|---|---|
| **Freya** | 0.5 stable (README), 0.6.0-alpha.3 на crates.io (2026-11-29), GitHub release v0.5.4 (2026-11-22) | Skia ([README](https://github.com/marc2332/freya)) | Активный (3.5 тыс. звёзд), быстро ломающийся API; Skia тянет prebuilt-бинарники |
| **dioxus-native / Blitz** | 0.8.0-alpha.4 (2026-11-27) | Vello (wgpu) через `blitz-renderer-vello` ([README Blitz](https://github.com/DioxusLabs/blitz)) | Блитц: «currently in a beta state… usable… if you are an early adopter»; AccessKit есть |
| **Floem** | 0.2.0 — 2024-11-14; репозиторий не пушился с 2026-09-24 | wgpu (vger / vello), Skia, tiny-skia fallback ([README](https://github.com/lapce/floem)) | Релиз >2 лет назад — рискованно |
| **Xilem / Masonry** | 0.5.0 — 2026-12-03 | Vello + wgpu ([README](https://github.com/linebender/xilem)) | «An experimental Rust architecture for reactive UI» |
| **Vizia** | 0.4.0 — 2026-04-23 | Skia, AccessKit ([README](https://github.com/vizia/vizia)) | Небольшой, стабильно живой |
| **Makepad** | нет релизов GitHub; активен (коммит 2026-12-03) | собственный GPU-рендер (шейдеры) | Своя экосистема/DSL, сильный отход от Rust-стандартных практик **[не изучал глубоко]** |

Все эти (кроме freya/vizia на Skia и floem-tiny-skia) тянут GPU-стек, то есть RSS-класс wgpu/Skia; **ни для одного из них не нашёл опубликованных замеров RSS** **[не найдено]**. Для cirrus не рекомендую: либо pre-alpha (freya 0.6, dioxus-native, xilem), либо риск заброшенности (floem).

---

## 6. Сводная таблица

(Цифры памяти — только заявленные, методики разные; «–» = нет данных. Колонка «останов без видимости» — что даёт на Hyprland по анализу в разделе 0.)

| | iced 0.14 | Slint 1.19.1 | GTK4 (gtk4-rs 0.11.5) | egui 0.38 |
|---|---|---|---|---|
| Дата релиза | 2025-12-07 (master 0.15-dev) | 2026-11-24 | gtk4-rs 2026-09-20; GTK 4.24.1 2026-10-01 | 2026-12-01 |
| Рендереры | wgpu, tiny-skia (в master -> vello-cpu) | software, femtovg(GL), skia, vello(эксп.) | GSK: vulkan (дефолт на Wayland), gl, cairo | wgpu (дефолт), glow |
| Выбор в рантайме | `ICED_BACKEND` | `SLINT_BACKEND=winit-software` и т.д. | `GSK_RENDERER` | только на этапе сборки (фичи) |
| Idle redraw | реактивный, `ControlFlow::Wait` | Wait + таймеры, redraw только при анимациях | frame clock простаивает без запросов | Wait/WaitUntil, перерисовка по запросу |
| Останов при скрытии на Hyprland | только через frame-callback (`pre_present_notify`) | через frame-callback | **frame clock + `GtkWindow:suspended`** | через frame-callback (+ `viewport.info.occluded`, не на Wayland) |
| Виртуализация | нет готовой (cull отрисовки) | `ListView` (список) | `ListView`/`GridView` | `show_rows` (список) |
| Текст | cosmic-text | parley + skrifa | Pango/HarfBuzz | skrifa + harfrust |
| Заявл. RSS idle, лучший CPU-режим | – | **13.5-17.5 МиБ** (software, Mesa) | 98 МиБ (cairo, GTK 4.14, llvmpipe), 31.7 (cairo без GL/VK), 212 (дефолт) | 72 (GL, Windows) – 135 (Glow, Linux) |
| Заявл. RSS idle, GPU-режим | 143 (wgpu, Windows); 76-90 (wgpu 2022) | 75.7 (Skia Vulkan, Mesa) | 238 (GL, 4.14, llvmpipe) | 98.3 (wgpu, Mesa) |
| NVIDIA-специфика | wgpu выбирает dGPU по умолчанию | software — без GPU вообще | Vulkan-дефолт + баг CPU на NVIDIA (форум) | wgpu дефолт |
| a11y | нет (в Cargo.toml не найдено) | AccessKit по умолчанию | AT-SPI нативно | AccessKit по умолчанию |
| Декорации | свои (SSD не рисуется) | свои / frameless | HeaderBar по желанию | свои |
| Кастомный дизайн | отлично | отлично (DSL) | CSS, но «GTK-вид» | средне |
| Сборка/бинарь (заявл.) | 53 с / 15.9 МБ (Win) | – | – (C-библиотеки, динамически) | 43 с / 11 МБ (Win, GL) |

---

## 7. Рекомендации для cirrus

### 7.1. Выбор трёх кандидатов для локальных прототипов

**1. Slint, winit + software-рендерер** (и вариант femtovg для сравнения).
- Запуск: `SLINT_BACKEND=winit-software ./proto-slint` (software) и `SLINT_BACKEND=winit-femtovg ./proto-slint` (GL). Фичи: `default-features=false, features=["std","backend-winit","backend-winit-wayland","renderer-software","renderer-femtovg","compat-1-2"]` (имена фич проверены по docs.rs 1.19.1; `backend-winit-wayland` — по той же странице).
- Обоснование: самый низкий заявленный RSS и нет GPU-стека (на NVIDIA это основной вклад в RSS). `ListView` виртуализирует. Риск: текст software-рендера «western scripts» и CPU-стоимость скролла; GPL.
- Что проверить: Inter + кириллица/CJK/эмодзи в заголовках, скролл 500 обложек при 144 Гц (CPU%), partial rendering, потребление при `hide()`.

**2. GTK4 (gtk4-rs, без relm4 в первом прототипе), GridView/ListView.**
- Запуск трёх режимов: `GSK_RENDERER=gl`, `GSK_RENDERER=cairo`, `GSK_RENDERER=vulkan` (последний — как «базовая линия», чтобы увидеть проблему NVIDIA с фоновым CPU). Дополнительно `GDK_DEBUG=frames` для трассировки frame clock.
- Обоснование: лучшие виртуализация и текст, нативный `suspended`, зрелая a11y. Риск: RSS на GL/Vulkan (в заявленных замерах ~240 МиБ против ~98 МиБ для cairo на программном GL); cairo может плохо скроллить сетку 300px (CPU).
- В приложении обязательно: `window.connect_suspended_notify(...)` — отключить таймеры/анимации и декодирование; при `suspended` — отпустить `Texture`-кэш за пределами видимой области.

**3. iced 0.14, tiny-skia против wgpu** (прототип `proto-iced` уже лежит в репозитории).
- Запуск: `ICED_BACKEND=tiny-skia` и `ICED_BACKEND=wgpu` с `WGPU_BACKEND=vulkan` (NVIDIA), затем `WGPU_POWER_PREF=low` (Vega iGPU, чтобы не будить GTX 1650) и `WGPU_BACKEND=gl`.
- Сборка для tiny-skia-only: `default-features=false, features=["tiny-skia","wayland","image","tokio"]` (имена из docs.rs). Сравнить с дефолтной сборкой (wgpu).
- Риски: нет виртуализации (нужна своя), нет a11y, tiny-skia заменяется vello-cpu в master, `Occluded` не приходит.
- Запасной вариант вместо iced: **egui + glow** (`show_rows`, glow вместо wgpu), если iced окажется тяжёл; решить после замеров.

Не прототипировать: freya/dioxus-native/xilem (pre-alpha, GPU-стек), floem (релиз 2024), makepad.

### 7.2. План измерений (под скрипт `~/Projects/sc-client/scripts/proto-measure.sh`)
Скрипт уже умеет: время старта до mapped, RSS/PSS (smaps_rollup) всего дерева процессов, потоки, CPU видимого окна и окна на `special:protohide`, DRM-ноды, `nvidia-smi`. Дополнить:

1. **Единая нагрузка**: 500 обложек (`prototypes/assets/covers/000..499.jpg`, 500 штук), предобработанных до одного размера (например 150 px грид + 300 px шапка), ленивая загрузка по видимому диапазону. Один и тот же сценарий во всех прототипах.
2. **Метрики**: PSS (главная, т.к. RSS включает общие библиотеки GTK/Mesa), RSS, VRAM (`nvidia-smi --query-compute-apps=pid,used_memory --format=csv`; для графических (не compute) процессов использовать `nvidia-smi pmon` — как в скрипте), число потоков, время старта, CPU% при (а) idle видимом, (б) автоскролле, (в) на скрытом воркспейсе.
3. **Сценарии скрытия** (то, что скрипт пока меряет только для special workspace):
   - `special:protohide` (это достаточно для `suspended`);
   - полный фулскрин-клиент поверх на том же воркспейсе (оконный/borderless, **без** direct scanout) и в направлении direct scanout (реальная игра/`mpv --fs` на отдельном мониторе — по сценарию игры);
   - окно на соседнем воркспейсе (аналог игры на отдельном воркспейсе).
   Для каждого — число frame callbacks в секунду: `WAYLAND_DEBUG=client ./proto 2>&1 | grep -c 'wl_callback#.*done'` за 30 с, плюс CPU%.
4. **Idle с анимациями**: включить прогресс-бар плеера (обновление раз в секунду) и вращение/пульсацию (1 анимированный элемент) — убедиться, что CPU не растёт больше ожидаемого и останавливается при скрытии.
5. **Рендеры/окружение**: GTK `GSK_RENDERER={gl,cairo,vulkan}`, iced `ICED_BACKEND={wgpu,tiny-skia}` x `WGPU_POWER_PREF={high,low}`, Slint `SLINT_BACKEND={winit-software,winit-femtovg}`. Перед каждым запуском — `pgrep dota2` (скрипт уже отказывается стартовать при запущенной Dota).
6. **Утечки/рост**: 10 минут автоскролла вверх-вниз по 500 обложкам, снимать PSS каждые 30 с; проверка возврата памяти после `window hide` (для рендереров — после `destroy`/пересоздания окна).
7. **Критерии выбора** (предложение): idle visible < 0.5% одного ядра, hidden/suspended ≈ 0.0%, PSS после скролла < ~120 МиБ (GTK — цель < ~150), старт < 300 мс, кириллица/CJK без «тофу», автоскролл без дропов кадров при 500 обложках.

### 7.3. Архитектурные советы (из разбора выше)
- **Окно скрыто в трей = уничтожить окно** (и рендерер), хранить состояние отдельно: у GPU-тулкитов это возвращает VRAM/RSS, у software — минимальную выгоду. [мой вывод, не измерено]
- Любой прогресс-бар плеера — по таймеру 1 Гц (а не каждый кадр), останавливать по `suspended` (GTK) или по Hyprland IPC `workspacev2`/`fullscreen`/`activewindowv2` (все остальные).
- Игру на отдельный воркспейс: иначе окно cirrus на том же воркспейсе остаётся `visible` и (если игра не идёт через direct scanout) продолжает получать frame callbacks; любая анимация будет жечь ресурсы.
- Предобрабатывать обложки в рабочем потоке в маленький размер (как делает автор Slint-статьи: иконки 20 px вместо полного размера; [источник](https://trystan-sarrade.com/article/rust-gui-135mb-to-30mb-egui-to-slint/)), хранить LRU-кэш декодированных миниатюр ограниченного размера, а оригиналы — в дисковом кэше.
- Allocator: источник сообщает, что аллокатор держал освобождённую память (`malloc_trim`/mimalloc — стоит проверить в замерах) [из той же статьи Trystan Sarrade; решение не проверялось].
- Заявленные цифры в этом документе сравнивать между собой нельзя без оговорок: разные ОС (Linux/Windows/macOS), метрики (RSS/PSS/private WS/peak), рендереры и «железо» (в самых цитируемых Linux-замерах — Mesa llvmpipe, а не NVIDIA). Реально значимые числа — только те, что даст прототип на этой машине.

### 7.4. Предварительный вердикт (до замеров)
- Если замеры подтвердят порядок «software Slint ≈ 20-40 МБ, GPU-тулкиты 100+ МБ», то при условии нормального текста — **Slint software** (или femtovg, если CPU скролл не тянет).
- Если важнее зрелые виртуализированный грид и нативный `suspended`, а RSS ~100-150 МБ приемлем — **GTK4 с `GSK_RENDERER=gl`** (на NVIDIA избегать дефолтного Vulkan до проверки).
- iced — вариант, если нужна полная кастомная отрисовка и допустима своя виртуализация; wgpu в его случае, скорее всего, самый дорогой по RSS (заявлено).

---

## Приложение: список источников (все открыты в ходе исследования)

Релизы/версии: [iced releases](https://github.com/iced-rs/iced/releases), [iced CHANGELOG](https://raw.githubusercontent.com/iced-rs/iced/master/CHANGELOG.md), [iced PR #2662](https://github.com/iced-rs/iced/pull/2662), [slint releases](https://github.com/slint-ui/slint/releases), [egui releases](https://github.com/emilk/egui/releases), [gtk4-rs releases](https://github.com/gtk-rs/gtk4-rs/releases), crates.io (relm4, libadwaita, freya, dioxus-native, floem, xilem, vizia).

Документация: [docs.rs iced features](https://docs.rs/crate/iced/0.14.0/features), [docs.rs slint features](https://docs.rs/crate/slint/1.19.1/features), [Slint backends/renderers](https://docs.slint.dev/latest/docs/slint/guide/backends-and-renderers/backends_and_renderers/), [Slint ListView](https://docs.slint.dev/latest/docs/slint/reference/std-widgets/views/listview/), [Slint Image](https://docs.slint.dev/latest/docs/rust/slint/struct.Image.html), [GTK4 running](https://docs.gtk.org/gtk4/running.html), [GdkFrameClock](https://docs.gtk.org/gdk4/class.FrameClock.html), [GtkGridView](https://docs.gtk.org/gtk4/class.GridView.html), [winit WindowEvent](https://docs.rs/winit/latest/winit/event/enum.WindowEvent.html), [Hyprland IPC](https://wiki.hypr.land/IPC/).

Исходники: Hyprland ([Renderer.cpp](https://github.com/hyprwm/Hyprland/blob/main/src/render/Renderer.cpp), [Monitor.cpp](https://github.com/hyprwm/Hyprland/blob/main/src/output/Monitor.cpp), [XDGShell.cpp](https://github.com/hyprwm/Hyprland/blob/main/src/protocols/XDGShell.cpp), [XDGDecoration.cpp](https://github.com/hyprwm/Hyprland/blob/v0.57.2/src/protocols/XDGDecoration.cpp), [GlobalWindowController.cpp](https://github.com/hyprwm/Hyprland/blob/v0.57.2/src/desktop/state/GlobalWindowController.cpp)), [iced winit/src/lib.rs](https://github.com/iced-rs/iced/blob/master/winit/src/lib.rs), [slint event_loop.rs](https://github.com/slint-ui/slint/blob/master/internal/backends/winit/event_loop.rs), [eframe run.rs](https://github.com/emilk/egui/blob/main/crates/eframe/src/native/run.rs), [GTK gskrenderer.c](https://github.com/GNOME/gtk/blob/main/gsk/gskrenderer.c), [GTK NEWS](https://github.com/GNOME/gtk/blob/main/NEWS), winit-wayland.

Замеры/статьи (все — **заявлено**): [HeyVasily/rust-desktop-comparison](https://github.com/HeyVasily/rust-desktop-comparison), [HN, комментарий ogoffart](https://news.ycombinator.com/item?id=50593737), [Trystan Sarrade: 135 -> 30 МБ](https://trystan-sarrade.com/article/rust-gui-135mb-to-30mb-egui-to-slint/), [Blaess: egui vs iced](https://www.michaelblaess.de/en/blog/egui-vs-iced/), [Zenn: 15 UI-фреймворков, macOS](https://zenn.dev/mizugeeks/articles/1019cf2353d343?locale=en), [iced discussion #1531](https://github.com/iced-rs/iced/discussions/1531), [dev.to: Electron -> Rust GUI](https://dev.to/serbyte/migrating-media-gallery-from-electron-to-native-rust-gui-to-reduce-overhead-and-improve-scrolling-2ogf) (без цифр).

Баги/обсуждения: [NVIDIA forum: GTK4 background CPU with Vulkan](https://forums.developer.nvidia.com/t/560-35-03-gtk4-apps-background-cpu-usage-with-vulkan-renderer/311721), [Fission PR #156 (winit pre_present_notify)](https://github.com/fission-ui/fission/pull/156), [GNOME Discourse: minimized on Wayland](https://discourse.gnome.org/t/how-to-see-if-a-window-is-minimised-in-gtk4-on-wayland/9280), [Hyprland forum: hidden workspace fps](https://forum.hypr.land/t/forcing-window-rendering-at-high-framerate-on-hidden-workspace/999.md), [wgpu #3561](https://github.com/gfx-rs/wgpu/issues/3561) (рост памяти на Wayland, причина не установлена; к NVIDIA напрямую не относится).
