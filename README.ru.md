<div align="center">
  <img src="docs/media/logo.png" alt="Значок Genshin-Helper" width="92" height="92" />
  <h1>Genshin-Helper</h1>
  <p><strong>100% пассивное компьютерное зрение для карты, живой радар 60 fps и оверлей 360° для HoYoLAB, Miyoushe, AppSample и Kongying Tavern</strong></p>
  <p>
    <a href="README.md">English</a> | <a href="README.vi.md">Tiếng Việt</a> | <a href="README.ja.md">日本語</a> | <strong>Русский</strong> | <a href="README.zh-Hans.md">简体中文</a>
  </p>
  <p>
    <a href="https://github.com/tuanminh26596/Genshin-helper/releases"><img src="https://img.shields.io/badge/release-v5.16.1-38bdf8?style=flat-square" alt="Релиз v5.16.1"></a>
    <a href="https://github.com/tuanminh26596/Genshin-helper/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/tuanminh26596/Genshin-helper/ci.yml?branch=main&label=CI&style=flat-square" alt="CI"></a>
    <img src="https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0ea5e9?style=flat-square" alt="Windows 10/11 x64">
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-22c55e?style=flat-square" alt="Лицензия MIT"></a>
    <a href="https://ko-fi.com/minmories"><img src="https://img.shields.io/badge/Ko--fi-minmories-FF5E5B?style=flat-square&logo=kofi&logoColor=white" alt="Ko-fi"></a>
  </p>
  <p>
    <a href="https://github.com/tuanminh26596/Genshin-helper/releases/latest"><img src="https://img.shields.io/badge/%D0%A1%D0%BA%D0%B0%D1%87%D0%B0%D1%82%D1%8C-%D0%A3%D1%81%D1%82%D0%B0%D0%BD%D0%BE%D0%B2%D1%89%D0%B8%D0%BA%20(%E2%89%888%20%D0%9C%D0%91)-0284c7?style=for-the-badge&logo=github&logoColor=white" alt="Скачать установщик v5.16.1 (~8.1 МБ)" /></a>
    &nbsp;
    <a href="https://tuanminh26596.github.io/Genshin-helper/?lang=ru"><img src="https://img.shields.io/badge/%D0%AD%D0%BD%D1%86%D0%B8%D0%BA%D0%BB%D0%BE%D0%BF%D0%B5%D0%B4%D0%B8%D1%8F-14%20%D0%B2%D0%B8%D0%B4%D0%B5%D0%BE%D0%B3%D0%B8%D0%B4%D0%BE%D0%B2-d97706?style=for-the-badge&logo=readthedocs&logoColor=white" alt="Иллюстрированная Энциклопедия — 14 видеогидов" /></a>
    &nbsp;
    <a href="https://discord.gg/DdA4qyvqH3"><img src="https://img.shields.io/badge/Discord-%D0%A1%D0%BE%D0%BE%D0%B1%D1%89%D0%B5%D1%81%D1%82%D0%B2%D0%BE-5865F2?style=for-the-badge&logo=discord&logoColor=white" alt="Сообщество Discord" /></a>
  </p>
  <p>
    <img src="docs/media/demo-v57-en.gif" alt="Демо Genshin-Helper v5.16.1: синхронизация веб-карты 60 Гц, оверлей маршрутов на карте M, живой радар + карточка-гид, мобильный LAN-компаньон и 100% пассивное CV" width="800" />
    <br/>
    <sub><em>Синхр. веб-карты 60 Гц · Оверлей маршрута (M) · Радар и карточка-гид · LAN-компаньон на телефоне · ~2% CPU, 100% пассивное CV</em></sub>
  </p>
  <p>
    <a href="#поддерживаемые-карты">Поддерживаемые карты</a>
    &nbsp;·&nbsp;
    <a href="#быстрый-старт">Быстрый старт</a>
    &nbsp;·&nbsp;
    <a href="#hotkeys">Клавиши</a>
    &nbsp;·&nbsp;
    <a href="#частые-вопросы">Частые вопросы</a>
    &nbsp;·&nbsp;
    <a href="https://discord.gg/DdA4qyvqH3">Discord</a>
    &nbsp;·&nbsp;
    <a href="#поддержать-проект">☕ Поддержать</a>
  </p>
</div>

> [!TIP]
> **Не читайте длинный текст — откройте [Иллюстрированную Энциклопедию (14 видеогидов · VI / EN / JA / RU / 简)](https://tuanminh26596.github.io/Genshin-helper/?lang=ru)!**
> Для каждой функции есть клип на 10–20 секунд с кликабельными шагами на русском, мгновенным поиском и кнопками копирования ссылок.

| Что нужно сейчас? | Перейти сразу к видеогиду |
| --- | --- |
| **Установка от А до Я и `extension`** | [▶ Полное видео установки от А до Я (`Chrome / Edge / Brave / Firefox`)](https://tuanminh26596.github.io/Genshin-helper/?lang=ru#sec-install) |
| **Разница между `M` и `Alt+F`** | [▶ Почему `M` только выравнивает позицию + автопропуск NPC на AppSample](https://tuanminh26596.github.io/Genshin-helper/?lang=ru#sec-sync) |
| **Мини-HUD, подсказки и Живой радар** | [▶ Фото `Alt+H`, Радар (+2.8× зум) и совет по режиму «Без рамок»](https://tuanminh26596.github.io/Genshin-helper/?lang=ru#sec-hud-radar) |
| **Маршруты фарма и оверлей на карте `M`** | [▶ 4 вкладки Центра маршрутов, `#gh-route-drawer`, Filter-OFF `Alt+F` и `Alt+V`](https://tuanminh26596.github.io/Genshin-helper/?lang=ru#sec-routes) · [Создать и экспортировать `.ghroute.json`](https://tuanminh26596.github.io/Genshin-helper/?lang=ru#sec-route-export) |
| **Импорт 12 направлений и Paimon.moe** | [▶ Перенос меток (`HoYoLAB ↔ Miyoushe ↔ AppSample ↔ Kongying`) + Молитвы в 1 клик](https://tuanminh26596.github.io/Genshin-helper/?lang=ru#sec-crossmap) |
| **17 клавиш, геймпад и баг-репорт** | [▶ Переназначение / пресет геймпада + `Alt+F12` архив без UID](https://tuanminh26596.github.io/Genshin-helper/?lang=ru#sec-hotkeys) |

---

<a id="поддерживаемые-карты"></a>

## Поддерживаемые интерактивные карты

**Genshin-Helper** нативно работает со **всеми четырьмя крупнейшими интерактивными картами** и включает **12-стороннюю межкарточную синхронизацию прогресса** (`HoYoLAB ↔ Miyoushe ↔ AppSample ↔ Kongying`) с **откатом в 1 клик** внутри **Окна расширения → Утилиты (Tab 2)**:

| Интерактивная карта | Синхр. 60 Гц и Радар | Встроенные маршруты | Отметка и гиды (`Alt+F` / `Alt+H` / `Alt+N`) | Синхронизация в 12 направлений |
| --- | :---: | :---: | :---: | :---: |
| [**HoYoLAB Interactive Map**](https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2) | ✅ Полная | ✅ Полная | ✅ Официальные + сообщество | ✅ Источник и цель |
| [**Miyoushe Map (米游社)**](https://act.mihoyo.com/ys/app/interactive-map/index.html#/map/2) *(Китай)* | ✅ Полная | ✅ Полная | ✅ Официальные (на китайском) + сообщество | ✅ Источник и цель |
| [**AppSample Genshin Map**](https://genshin-impact-map.appsample.com/#/) | ✅ Полная | ✅ Нативные маршруты | ✅ Автосинхронизация + комментарии | ✅ Источник и цель |
| [**Kongying Tavern v3**](https://v3.yuanshen.site/#/) *(yuanshen.site)* | ✅ Полная | ➖ Через веб-карту | ✅ Автосинхронизация + фото | ✅ Источник и цель |

> **Совет (импорт из Overwolf Travel Guide):** На панели **Appsample** в импортёре перетащите файлы `.ldb` и `.log` из `%LOCALAPPDATA%\Overwolf\CefBrowserCache\Default\Local Storage\leveldb` (пошаговая инструкция есть прямо в интерфейсе) — либо резервную копию `.json` формата `{ collected: { "<id>": <timestamp> } }` — при открытой вкладке **AppSample** (подойдёт даже гостевой режим). Расширение локально читает только ключ `genshin-collected` в браузере, сопоставляет координаты через AppSample и переносит прогресс в **HoYoLAB** или **Kongying** (в AppSample — через `HoYoLAB → AppSample`).

---

## Ключевые возможности (`v5.16.1`)

**Genshin-Helper** — полностью локальный помощник на базе **100% пассивного компьютерного зрения** для **Genshin Impact (Windows 10/11 x64)** на чистом Rust (`0` сторонних DLL, `~2%` CPU, `0%` в режиме ожидания): не читает память игры, не внедряет DLL и не отправляет фальшивый ввод.

- **Мультикарточная синхронизация (`VI / EN / JA / RU / 简`), Храм пространства и ручной этаж:** HoYoLAB, Miyoushe, AppSample и Kongying (включая Храм пространства / Карту 37), плавный трекинг 60 fps + HDR, автовосстановление данных карт, распознавание выбранного телепорта (веб-карта переключается ещё на экране загрузки) и **`Alt + B`** / **`Shift + ПКМ`** для фиксации этажа.
- **Режим фокуса (звёзды `★`) и 4K живой радар (``Alt + ` ``):** Отметьте звёздочкой `★` категории в фильтрах веб-карты, чтобы Мини-HUD и Радар вели только к ним (остальные метки доступны через `Alt + V`); радар 60 fps по умолчанию ВЫКЛ (`0%`), масштабируется для 4K/HiDPI с контрастной обводкой, официальными иконками, стрелками этажей `▲`/`▼`/`↕` и маршрутом на карте `M`.
- **Видео к метке прямо в игре (`Alt + H`, по желанию):** Смотрите на Мини-HUD, как открыть сундук или решить головоломку: играет и повторяется только отрывок для вашей метки; удерживая `Alt`, можно поставить паузу, перемотать или включить звук (видео из комментариев AppSample и из Kongying).
- **Центр маршрутов (16 паков окулов и поиск по персонажам), импорт 12 направлений и Paimon.moe:** 16 авто-маршрутов окулов и подношений (пропуск отмеченных меток, превью поверхности/подземелий), расширенный BetterGI (ингредиенты, дерево, рыбалка + 6 подборок), поиск по именам персонажей (`Furina`, `Mavuika`, `Neuvillette`…), пагинация, точки фарма засчитываются сами, когда вы к ним подошли, а возродившиеся сегменты начинаются заново (`12ч`/`24ч`/`48ч`/`72ч`), перенос 12 направлений (+ Overwolf Travel Guide), экспорт всех своих меток HoYoLAB / Miyoushe / AppSample (`.ghpins.json`) и импорт Молитв без PowerShell.
- **Встроенная карта мира (`Alt + M` — режим без браузера):** Открывайте интерактивную карту прямо внутри приложения без открытого браузера — фильтры меток, гайды, маршруты, настройки, плавная прокрутка 144 Гц, мгновенный переход при телепорте и автоматическая двусторонняя синхронизация без входа при следующем открытии HoYoLAB, Miyoushe, Kongying или AppSample.
- **Новый Popup, компактный трей, автозапуск, приватность уведомлений и геймпады:** Панель без прокрутки с выбором языка и автосохранением клавиш, компактный трей из 4 пунктов (Статус, Карта мира, Пауза/Возобновить, Выход; двойной клик открывает карту мира), общий переключатель **Запуск с Windows** в Popup (вкладка Инструменты) и настройках карты мира, уведомления с учётом OBS и выход из `Alt + F3` по `Esc`, размер Мини-HUD колесом мыши (80–200%), предпросмотр миникарты в баг-репорте, `XInput` + HID (`DualSense`, `DualShock 4`, `Switch Pro`).
- **Мобильный LAN (`:8766`), подписанный `.xpi` и SHA-256 автообновление:** Автоотправка 6-значного PIN, нижний выбор этажа и панель под большой палец на телефоне, Firefox `.xpi` с подписью Mozilla, проверка `SHA256SUMS.txt` + GitHub provenance и запуск без UAC.

> Подробный разбор и видео каждой функции — в **[Иллюстрированной Энциклопедии](https://tuanminh26596.github.io/Genshin-helper/?lang=ru#sec-popup)**.

| Мини-HUD, карточка-гид и маршрут на Радаре | Доказательство 100% пассивного CV (~2% CPU · 181 МБ RAM) |
| :---: | :---: |
| <img src="docs/media/v57-radar-guide-en.jpg" alt="Внутриигровой Мини-HUD, карточка-гид и живая радар-карта с маршрутом" width="100%" /><br/><sub>Мини-HUD 360°, карточка-гид (<code>Alt + H</code>) и цветной маршрут на Радаре</sub> | <img src="docs/media/v57-cv-proof-en.jpg" alt="Диспетчер задач доказывает ~2% CPU, 181 МБ ОЗУ и работу даже по записи видео" width="100%" /><br/><sub>Отслеживает даже по воспроизведению видео без доступа к процессу и памяти игры</sub> |

<details>
<summary><strong>📸 Ещё скриншоты: Оверлей на карте (M), LAN-компаньон и Центр управления</strong></summary>
<br/>

| Оверлей маршрута прямо на карте (`M`) | Мобильный LAN-компаньон (маршрут + подсказки) |
| :---: | :---: |
| <img src="docs/media/v57-mmap-route-en.jpg" alt="Маршрут фарма HoYoLAB прямо поверх полноэкранной карты M в игре" width="100%" /><br/><sub>Активный маршрут фарма и ближайший телепорт прямо на карте (<code>M</code>)</sub> | <img src="docs/media/v57-lan-mobile-en.jpg" alt="Мобильный LAN-компаньон с синхронной картой маршрута и карточкой подсказок" width="100%" /><br/><sub>QR-код в Wi-Fi открывает карту 1:1 на телефоне/планшете с гайдами и отметкой</sub> |

<p align="center">
  <img src="docs/media/extension-popup.jpg" alt="Чистая карта HoYoLAB и окно Центра управления расширения" width="88%" />
  <br/>
  <sub><em>Окно Центра управления MV3 поверх очищенной интерактивной карты</em></sub>
</p>
</details>

---

<a id="быстрый-старт"></a>

## Быстрый старт

> ▶ **Удобнее по видео?** Откройте **[пошаговую видеоинструкцию по установке от А до Я](https://tuanminh26596.github.io/Genshin-helper/?lang=ru#sec-install)** (с кнопками копирования `chrome://extensions` / `about:addons`).

1. **Установите приложение:** Скачайте **`GenshinHelper-Setup-v5.16.1.exe`** (`~8.1 МБ`) с [**GitHub Releases**](https://github.com/tuanminh26596/Genshin-helper/releases/latest) и запустите от имени **Администратора** *(без главного окна — тихо висит в трее `^` и при первом запуске загружает ~15 МБ публичных данных карт)*.
2. **Подключите расширение (1 раз):** Мастер откроет страницу настройки автоматически:
   - **Chrome / Edge / Brave:** `chrome://extensions` → **Режим разработчика** → **Загрузить распакованное расширение** → выберите саму **папку `extension`** (`C:\Program Files\Genshin Helper\extension`, НЕ `manifest.json`) → закрепите значок.
   - **Firefox 140+:** Перетащите подписанный **`GenshinHelper-Firefox-v5.16.1.xpi`** из Releases в окно Firefox / `about:addons`.
3. **Откройте карту и проверьте `ON`:** Откройте **HoYoLAB**, **Miyoushe (Китай)**, **AppSample** или **Kongying v3** (`F5` при необходимости) и убедитесь, что горит зелёный **`ON`**.
4. **Без рамок + клавиша `M`:** Выберите **В окне без рамки** *(или **Запуск без рамок** в Tab 2)* → нажмите **`M`** в игре (~1с) → готово! *(При обновлении поверх запустите новый Setup EXE и нажмите **Обновить ↻** в `chrome://extensions`.)*

<details>
<summary><strong>🛠️ Сборка из исходников (Rust 1.92+ / Edition 2024), флаги CLI и конфиг</strong></summary>
<br/>

Требования: [Rustup (`msvc` stable)](https://rustup.rs/) и Visual Studio Build Tools (набор C++).

```powershell
git clone https://github.com/tuanminh26596/Genshin-helper.git
cd Genshin-helper

Copy-Item config.example.json config.json
cargo build --manifest-path rust/Cargo.toml --release -p gh-app -p gh-host
# Предзагрузка карт (опционально, также запускается при первом старте):
cargo run --manifest-path rust/Cargo.toml --release -p gh-app -- --sync-data
# Регистрация dev-хоста Native Messaging для распакованной extension/:
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/register_dev_native_host.ps1
```

Запускайте `GenshinHelper.exe` напрямую (сам запросит UAC; передайте `--no-elevate` или `GH_NO_ELEVATE=1` для пропуска; запустите `installer/build_release.ps1` с Inno Setup 6 для сборки `dist/installer/GenshinHelper-Setup-v5.16.1.exe`).

- **Флаги CLI:** `--sync-data`, `--no-tray`, `--standby`, `--minimized`, `--record-minimap <SECONDS>`, `--port <PORT>`, `--lan-port <LAN_PORT>`, `--config <PATH>`, `--no-mutex`, `--no-elevate`.
- **`hoyolab_sync` (`config.json`):** Автопроверка `map_version` при запуске (`"auto_check_on_startup": true`, `"auto_update_mode": "notify_only"` | `"auto_download"` | `"off"`).

> 🐧 **Linux (экспериментально, поддерживает сообщество; автор тестирует только на Windows):** Приложение работает и на Linux, если игра запущена через Proton/Wine (XWayland) в Wayland-композиторе с layer-shell (проверено на Hyprland с Firefox). Сборка и установка: `scripts/install_linux.sh`; настройка и ограничения: [**docs/linux.md**](docs/linux.md) (на английском).

</details>

---

<a id="hotkeys"></a>

## Горячие клавиши по умолчанию (`v5.16.1`)

Леворучные комбинации `Alt` без `Shift/Ctrl` — полностью настраиваются (плюс комбинации **Геймпада**) в **Окно расширения → Клавиши (Tab 4)**:

| Действие | По умолчанию | Назначение |
| --- | --- | --- |
| **Встроенная карта мира (без браузера)** | `Alt + M` | Открывает/закрывает встроенную интерактивную карту мира (без браузера; двусторонняя синхронизация с веб-картами). |
| **Отметить / Отменить метку HUD** | `Alt + F` / `Alt + T` | Отмечает цель на клиенте и веб-карте (>25 м просит двойное нажатие) / отменяет отметку. |
| **Карточка-гид / След. подсказка** | `Alt + H` / `Alt + N` | Показывает карточку с советами, фото или видео метки / листает подсказки и скриншоты на любой карте. |
| **Выбрать цель / Снять фиксацию** | `Alt + E` / `Alt + F2` | Фиксирует наведение на показанной метке до её сбора; повторное нажатие перебирает метки перед камерой (с ближних), затем вокруг, по одной за круг / снимает фиксацию и возвращает к ближайшей. |
| **Пред. / След. этап маршрута** | `Alt + F5` / `Alt + F6` | Переключает предыдущий или следующий этап активного маршрута фарма (по кругу). |
| **Крюк к метке / Стоп маршрут** | `Alt + V` / `Alt + F7` | Временно наводится на близкие сундуки или окулы вне маршрута, не сбивая прогресс / сразу останавливает маршрут. |
| **Радар-карта / Мини-HUD** | ``Alt + ` `` / `Alt + X` | Включает/выключает живой радар 60 fps (по умолчанию ВЫКЛ) / скрывает или показывает Мини-HUD. |
| **Двигать HUD / Смена окна** | `Alt + F3` / `Alt + Q` | Перетаскивание Мини-HUD и Радара; колесо над Мини-HUD меняет его размер (80–200%), края Радара — размер Радара (работает даже до первой синхронизации) / переключение Игра ↔ Карта. |
| **Этаж пещеры / Баг-репорт (`.zip`)** | `Alt + B` / `Alt + F12` | Переключает перекрывающиеся этажи пещер → Поверхность (`G`) → Авто без Alt-Tab / создаёт диагностический архив `.zip` со скрытым UID для тикета Discord `#report-a-bug`. (Карта `M` синхронизирует позицию автоматически.) |

- **Все 17 клавиш, пресет геймпада и детектор конфликтов:** см. **[Энциклопедию §9](https://tuanminh26596.github.io/Genshin-helper/?lang=ru#sec-hotkeys)** (`M` только синхронизирует позицию — `Alt + F` отмечает метки).

<details>
<summary><strong>⚙️ Защита игровых меню, ручная фиксация этажа и советы для OBS / NVIDIA</strong></summary>
<br/>

- **Безопасность игровых меню:** `Alt + F2` / `Alt + F3` / `Alt + F5` / `Alt + F6` делят клавиши с F2 (Совместный режим), F3 (Молитвы), F5 (События) и F6 (Астральный предел) в Genshin, но пока игра на переднем плане, программа подавляет саму клавишу — меню не откроется даже при зажатом `Shift` во время спринта. При конфликте с NVIDIA / AMD, Discord, Steam и др. вкладка «Клавиши» предупредит и предложит свободную комбинацию.
- **Ручная позиция и фиксация этажа:** Нажмите **`Alt + B`** в игре для переключения этажей пещеры → Поверхность (`G`) → Авто без Alt-Tab, либо **`Shift + ПКМ`** в любой точке веб-карты (или кнопку **Указать точку** на панели карты) для точной привязки и фиксации уровня.
- **Совет по записи:** Включите **Виден в записи и OBS** во вкладке Обзор для OBS / `Win+Shift+S` / демонстрации экрана. Для NVIDIA `Alt + F9` включите также **Захват рабочего стола** в NVIDIA Overlay (`Alt + Z`) → Настройки → Контроль конфиденциальности.

</details>

---

<a id="частые-вопросы"></a>

## Частые вопросы и устранение неполадок

<details>
<summary><strong>❓ Частые вопросы (папка расширения, не видно HUD, подземные уровни, Cloud Gaming)</strong></summary>
<br/>

1. **«Какое расширение нужно загружать в Chrome?»**
   Отдельно в Chrome Web Store ничего скачивать не нужно. Установщик уже скопировал расширение в `C:\Program Files\Genshin Helper\extension`. На странице `chrome://extensions` включите **Режим разработчика** → **Загрузить распакованное расширение** → выберите саму **папку `extension`** (не файл внутри неё). Открыть памятку снова: **Пуск → Genshin Helper → Руководство по настройке расширения**.
2. **«Запускаю GenshinHelper.exe — окно не открывается!»**
   Это задумано: при запуске у приложения **нет главного окна** — ищите значок кота Genshin Helper в **системном трее Windows** (стрелка `^` у часов). Нажмите **`Alt + M`** или дважды кликните значок в трее, чтобы открыть встроенную карту мира (без браузера), а синхронизацией веб-карт управляйте из **окна расширения браузера**.
3. **«Мини-HUD или Радар не отображаются поверх Genshin»**
   - Убедитесь, что игра в режиме **В окне без рамки** (эксклюзивный полный экран блокирует оверлеи Windows; кнопка **Запуск без рамок** есть в окне расширения).
   - Помните, что **Радар-карта** по умолчанию **ВЫКЛ** — нажмите ``Alt + ` `` (или включите в окне расширения), и проверьте `Alt + X` для Мини-HUD.
   - Убедитесь, что `GenshinHelper.exe` запущен с правами **Администратора** (требование Windows UIPI).
4. **«Позиция в пещере / на этаже сбилась»**
   Нажмите **`M`** на ~1 секунду для перепривязки или используйте **`Shift + ПКМ`** на веб-карте для ручного указания точки и уровня.
5. **«Работает ли с GeForce NOW / на видео?» и как сообщить об ошибке**
   Да — поскольку компьютерное зрение читает только пиксели экрана, всё работает на **GeForce NOW**, стримах и записях видео при чёткой мини-карте. При ошибке нажмите **`Alt + F12`** (или **Баг-репорт** в расширении), чтобы создать `.zip` со скрытым UID и отправить его в приватный тикет Discord [#report-a-bug](https://discord.gg/FSG2untYs5).

</details>

---

## Как это работает, приватность и риски

- **100% пассивный дизайн — честное предупреждение:** Автор сам ежедневно использует инструмент на основном аккаунте с принципом **0 чтения/записи памяти**, **0 инъекций DLL**, **0 хуков DirectX** и **0 `SendInput`**. Тем не менее это **неофициальный сторонний инструмент**, не связанный с HoYoverse — 0% риска никто гарантировать не может; **используйте на свой страх и риск.**
- **Без логинов и телеметрии:** Никогда не читает пароли или лишние cookie; локальный сервер слушает только `127.0.0.1:8765`; пакеты диагностики (`Alt + F12`) автоматически размывают угол с UID.
- **Открытая сборка и SmartScreen:** Неподписанные open-source `.exe` с глобальными клавишами (`WH_KEYBOARD_LL`) могут вызывать предупреждение Windows SmartScreen. Официальные релизы содержат `SHA256SUMS.txt` + GitHub build provenance, а весь код можно проверить и собрать из исходников.

<details>
<summary><strong>📋 Матрица совместимости, отказ от ответственности и архитектура</strong></summary>
<br/>

| Параметр / Среда | Статус | Поведение и рекомендации |
| --- | --- | --- |
| **В окне без рамки / Оконный** | Полная | Рекомендуется для Мини-HUD, Радара, оверлея карты `M` и игры на одном мониторе. |
| **Эксклюзивный полный экран** *(лимит ОС)* | Нет оверлея | Windows DWM блокирует наложенный HUD. Используйте **Запуск без рамок** (`-popupwindow -screen-fullscreen 0`). |
| **Admin / UIPI** *(лимит Windows)* | Совпад. Admin | Установщик создаёт задачу `GenshinHelper_Elevated` для запуска без UAC (удаляется при деинсталляции). |
| **Windows HDR / Auto-HDR** | Полная *(Авто WGC)* | Автоопределение через DXGI (`IDXGIOutput6`), 16-bit WGC + тонемаппинг; на SDR откат к GDI `SRCCOPY`. |
| **Соотношения / DPI / Ввод / Поворот** | Полная | `16:9`, `16:10`, `21:9`, `4:3`, DPI `100%–200%`, KB+M и геймпад (XInput + HID), фиксированная и вращающаяся мини-карта. |

- **Переназначение NVIDIA Overlay:** Выполняется только с явного подтверждения в окне расширения, с резервной копией и откатом в 1 клик.
- **Лицензия и область:** Только ПК-версия для Windows 10/11 64-bit; распространяется под [лицензией MIT](LICENSE) **AS IS**.

```text
+----------------------------------+          localhost:8765 (HTTP)         +-----------------------------------------+
| Genshin-Helper Pure-Rust (Win64) | <====================================> | Chrome / Edge / Brave / Firefox (140+)  |
|  GenshinHelper.exe (0 ext DLLs)  |   Lossless /poll?since=<seq> ring buf  |  Extension (MV3 + Signed Firefox .xpi)  |
|  - Passive WGC HDR / GDI SRCCOPY |                                        |  - HoYoLAB/Miyoushe/AppSample/Kongying  |
|  - Pure-Rust Map M + Minimap CV  |        Native Messaging (stdio)        |  - 12-Way Cross-Map Sync & Undo Rollback|
|  - Mini-HUD, Live Radar & M-Map  | <------------------------------------> |  - Zero-Throttle Sync & Pin Exporter    |
|  - Local Cache (%LOCALAPPDATA%)  |    GenshinHelperHost.exe (pinned ID)   +-----------------------------------------+
+----------------------------------+
```

- **Сообщество (Discord):** [Присоединиться к серверу Discord](https://discord.gg/DdA4qyvqH3)
- **Документация:** [extension/README.md](extension/README.md) · [CONTRIBUTING.md](CONTRIBUTING.md) · [SECURITY.md](SECURITY.md) · [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)

</details>

---

<a id="поддержать-проект"></a>

## Поддержать проект

Genshin-Helper **на 100% бесплатен, с открытым кодом и без рекламы**. Все функции доступны всем, независимо от поддержки. Если программа вам полезна, можете угостить автора кофе и поддержать труд по её разработке и сопровождению. Поддержка полностью добровольна и не является платой за программу или материалы Genshin Impact:

| Международная поддержка | Поддержка во Вьетнаме (MoMo / VietQR) |
| :---: | :---: |
| <a href="https://ko-fi.com/minmories"><img src="https://img.shields.io/badge/Support%20on%20Ko--fi-minmories-FF5E5B?style=for-the-badge&logo=kofi&logoColor=white" alt="Support on Ko-fi" /></a><br/><br/><strong>Ko-fi:</strong> <https://ko-fi.com/minmories><br/><strong>GitHub Sponsors:</strong> <code>@tuanminh26596</code> <em>(на рассмотрении)</em><br/><strong>Discord:</strong> <https://discord.gg/DdA4qyvqH3><br/><br/><sub>100% добровольно — спасибо за поддержку проекта!</sub> | <img src="assets/donate/momo_qr.jpg" alt="MoMo VietQR Support" width="180" /><br/><sub>Сканируйте через MoMo или банковское приложение Вьетнама</sub> |
