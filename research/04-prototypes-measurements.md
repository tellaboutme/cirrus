# 04 — прототипы GUI: замеры на целевом ноутбуке

Ryzen 5 4600H, GTX 1650 (Hyprland на нём), Hyprland 0.57.2. Окно 1000×700, список из 500 строк
(обложка 48 px, ленивая загрузка JPEG 300×300 → даунскейл), статичная панель плеера.
Скрипты: `scripts/proto-measure.sh`, `scripts/proto-measure-all.sh`, сводка `scripts/proto-aggregate.py`.
Сырые данные: `research/proto-results.txt`. По 2 прогона, в таблице медианы. CPU — % одного ядра за 60 с.
«Скрыто» = окно перенесено на special-воркспейс (Hyprland шлёт `suspended`/не шлёт frame callbacks).

| config | n | start ms | RSS idle MB | RSS after scroll MB | PSS idle/scroll MB | CPU vis % | CPU hidden % | threads | DRI nodes | binary MB |
|---|---|---|---|---|---|---|---|---|---|---|
| iced-wgpu | 2 | 799 | 193 | 208 | 115 / 129 | 0.058 | 0.042 | 40 | renderD128 renderD129  | 19.0 |
| iced-tiny-skia | 2 | 103 | 36 | 52 | 27 / 43 | 0.100 | 0.017 | 35 | - | 19.0 |
| slint-femtovg | 2 | 273 | 125 | 154 | 68 / 91 | 0.358 | 0.009 | 8 | renderD128  | 22.5 |
| slint-software | 2 | 117 | 35 | 50 | 24 / 38 | 0.009 | 0.009 | 8 | - | 22.5 |
| gtk-gl | 2 | 649 | 178 | 206 | 96 / 116 | 1.034 | 0.009 | 8 | renderD128  | 0.9 |
| gtk-vulkan | 2 | 818 | 192 | 231 | 106 / 128 | 0.042 | 0.334 | 15 | renderD128  | 0.9 |
| gtk-cairo | 2 | 505 | 82 | 93 | 52 / 62 | 1.450 | 0.017 | 17 | - | 0.9 |

## Выводы

- **Программные рендеры выигрывают по RAM в 3–5 раз**: iced/tiny-skia и slint/software ~35 МБ RSS
  (≈25 МБ PSS) против 125–190 МБ у всего, что открывает NVIDIA (`renderD128`). GPU-рендер на NVIDIA
  стоит ~100–150 МБ RSS только за драйвер. Для списка 1000×700 GPU не нужен.
- **Простой**: slint/software — 0,009 % видно и скрыто, 8 потоков. iced/tiny-skia — 0,1 % видно,
  0,017 % скрыто, но 35 потоков (пул wgpu/tokio/cosmic-text, даже с tiny-skia).
- **GTK4 не подходит**: gl/cairo ~1–1,5 % CPU в простое с видимым окном (фоновые тики), vulkan — 0,33 % скрытым,
  RSS 82–192 МБ. Плюс только у бинарника (0,9 МБ, всё в системных .so).
- **Старт**: iced/tiny-skia 103 мс, slint/software 117 мс — оба далеко под целью < 1 с.
- **Текст**: оба корректно рисуют Inter, кириллицу, японский (fallback шрифта) и диакритику — проверено
  скриншотом (заявленное ограничение software-рендера Slint на «western scripts» не подтвердилось:
  он использует fontique/parley с fallback).
- Скриншоты: `research/proto-screens/`.

## Рекомендация

**Slint 1.19, бэкенд winit + software-рендерер.** Минимальные CPU и потоки, такой же RAM, как iced/tiny-skia,
встроенный виртуализированный `ListView`, декларативный `.slint` с анимациями свойств (удобно строго
следовать дизайн-токенам), live-preview. Риски: лицензия GPLv3 / royalty-free (для личного проекта без
публикации — не проблема), программный рендер грузит CPU во время анимаций и прокрутки на больших окнах —
замерить на реальном UI в фазе 1, запасной вариант — `winit-femtovg` на Vega iGPU (`DRI_PRIME`).
Запасной тулкит — iced 0.14 + tiny-skia.
