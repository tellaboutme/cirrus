# cirrus — журнал работы

## 2026-12-04 — пауза (пользователь ушёл играть в Dota)

Сделано:
- Изучены scplay, BetterSoundCloud 0.9.0 (asar: настройки, Discord RPC), экстрактор yt-dlp.
- Решения пользователя: имя `cirrus`; вход — импорт cookie `oauth_token` из BSC (v11, ключ
  «BetterSoundCloud Safe Storage» в keyring) → keyring; Discord App ID 1578447383786946630;
  headless-режим в MVP; каркас — верхняя навигация + плеер снизу, строки 72 px;
  дефолты: RPC на паузе показывать, автоплей похожих вкл, закрытие = в трей, уведомления выкл.
- Ресёрч готов: research/01 (SC клиенты/API), 02 (плееры, аудио, интеграции), 03 (GUI-тулкиты).
- Прототипы iced / slint / gtk собраны (prototypes/), замер прерван на slint-software, round 1.
  Частичные цифры: research/proto-results.txt, скриншоты: research/proto-screens/.

Осталось (по порядку):
1. Дозамерить slint-software, gtk (gl/cairo/vulkan), round 2 → research/04-prototypes-measurements.md.
   Скрипт: scripts/proto-measure.sh. Перед запуском — `pgrep -x dota2`.
2. Резюме и выбор тулкита/аудио-стека с пользователем.
3. Дизайн: 2–3 направления (шрифты, акцент #b5a0c8 / #e0563b / новый) картинками.
4. docs/architecture.md, docs/plan.md, затем фазы реализации.
