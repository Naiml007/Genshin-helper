<div align="center">
  <img src="docs/media/logo.png" alt="Genshin-Helper Icon" width="92" height="92" />
  <h1>Genshin-Helper</h1>
  <p><strong>100% Passive Computer Vision Map Sync, 60 fps Live Radar &amp; 360° Navigation Overlay for HoYoLAB, Miyoushe, AppSample &amp; Kongying Tavern</strong></p>
  <p>
    <strong>English</strong> | <a href="README.vi.md">Tiếng Việt</a> | <a href="README.ja.md">日本語</a> | <a href="README.ru.md">Русский</a> | <a href="README.zh-Hans.md">简体中文</a>
  </p>
  <p>
    <a href="https://github.com/tuanminh26596/Genshin-helper/releases"><img src="https://img.shields.io/badge/release-v5.17.1-38bdf8?style=flat-square" alt="Release v5.17.1"></a>
    <a href="https://github.com/tuanminh26596/Genshin-helper/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/tuanminh26596/Genshin-helper/ci.yml?branch=main&label=CI&style=flat-square" alt="CI"></a>
    <img src="https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0ea5e9?style=flat-square" alt="Windows 10/11 x64">
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-22c55e?style=flat-square" alt="MIT License"></a>
    <a href="https://ko-fi.com/minmories"><img src="https://img.shields.io/badge/Ko--fi-minmories-FF5E5B?style=flat-square&logo=kofi&logoColor=white" alt="Ko-fi"></a>
  </p>
  <p>
    <a href="https://github.com/tuanminh26596/Genshin-helper/releases/latest"><img src="https://img.shields.io/badge/Download-Setup%20(%E2%89%8810%20MB)-0284c7?style=for-the-badge&logo=github&logoColor=white" alt="Download Setup v5.17.1 (~10.3 MB)" /></a>
    &nbsp;
    <a href="https://tuanminh26596.github.io/Genshin-helper/?lang=en"><img src="https://img.shields.io/badge/Illustrated%20Encyclopedia-14%20Video%20Guides-d97706?style=for-the-badge&logo=readthedocs&logoColor=white" alt="Illustrated Encyclopedia — 14 Interactive Video Guides" /></a>
    &nbsp;
    <a href="https://discord.gg/DdA4qyvqH3"><img src="https://img.shields.io/badge/Discord-Community-5865F2?style=for-the-badge&logo=discord&logoColor=white" alt="Discord Community" /></a>
  </p>
  <p>
    <img src="docs/media/demo-v57-en.gif" alt="Genshin-Helper v5.17.1 demo: 60 Hz Web Map Sync, M-Map Route Overlay, Live Radar + Guide Card, Mobile LAN Companion, and 100% Passive CV proof" width="800" />
    <br/>
    <sub><em>60 Hz Web Map Sync · M-Map Route Overlay · Live Radar &amp; Guide Card · Mobile LAN Companion · ~2% CPU 100% Passive CV</em></sub>
  </p>
  <p>
    <a href="#supported-interactive-maps">Supported Maps</a>
    &nbsp;·&nbsp;
    <a href="#quick-start">Quick Start</a>
    &nbsp;·&nbsp;
    <a href="#hotkeys">Hotkeys</a>
    &nbsp;·&nbsp;
    <a href="#quick-troubleshooting">Troubleshooting</a>
    &nbsp;·&nbsp;
    <a href="https://discord.gg/DdA4qyvqH3">Discord</a>
    &nbsp;·&nbsp;
    <a href="#support-the-project">☕ Support / Donate</a>
  </p>
</div>

> [!TIP]
> **Skip the wall of text — watch the [Illustrated Web Encyclopedia (14 Video Guides · VI / EN / JA / RU / 简)](https://tuanminh26596.github.io/Genshin-helper/?lang=en)!**
> Every feature has a 10–20s clip with clickable step captions, instant search, and 1-click setup links.

| Topic | Jump Straight to the Video Guide |
| --- | --- |
| **Step-by-Step A–Z Setup & Extension** | [▶ Full A–Z Install Video & Load `extension` (`Chrome / Edge / Brave / Firefox`)](https://tuanminh26596.github.io/Genshin-helper/?lang=en#sec-install) |
| **`M` Auto-Sync vs `Alt+F` Mark** | [▶ Why `M` only syncs position + AppSample auto-skip & 360° tracking](https://tuanminh26596.github.io/Genshin-helper/?lang=en#sec-sync) |
| **Mini-HUD, Guide Cards & Live Radar** | [▶ `Alt+H` Guide Cards, <code>Alt+`</code> Radar (+2.8× zoom) & Borderless tip](https://tuanminh26596.github.io/Genshin-helper/?lang=en#sec-hud-radar) |
| **Farming Routes & `M`-Map Overlay** | [▶ 4-Tab Route Center, `#gh-route-drawer`, Filter-OFF `Alt+F` & Detour `Alt+V`](https://tuanminh26596.github.io/Genshin-helper/?lang=en#sec-routes) · [Create & Export `.ghroute.json`](https://tuanminh26596.github.io/Genshin-helper/?lang=en#sec-route-export) |
| **12-Way Cross-Map & 1-Tap Paimon.moe** | [▶ Migrate pins (`HoYoLAB ↔ Miyoushe ↔ AppSample ↔ Kongying`) + 1-Tap Wish Import](https://tuanminh26596.github.io/Genshin-helper/?lang=en#sec-crossmap) |
| **17 Hotkeys, Gamepad & Bug Report** | [▶ Rebind keys / Safe Gamepad Preset + UID-safe `Alt+F12` `.zip`](https://tuanminh26596.github.io/Genshin-helper/?lang=en#sec-hotkeys) |

---

<a id="supported-interactive-maps"></a>

## Supported Interactive Maps

**Genshin-Helper** works natively across **all four major interactive maps** — and includes a built-in **12-Direction Cross-Map Progress Importer** (`HoYoLAB ↔ Miyoushe ↔ AppSample ↔ Kongying`) with **1-click Undo Rollback** inside **Extension Popup → Tab 2 (Tools)**:

| Interactive Map | Live 60 Hz Sync & Radar | Built-in Farming Routes | Mark & Guide Tips (`Alt+F` / `Alt+H` / `Alt+N`) | 12-Way Progress Sync |
| --- | :---: | :---: | :---: | :---: |
| [**HoYoLAB Interactive Map**](https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2) | ✅ Full | ✅ Full | ✅ Official + Community | ✅ Source & Target |
| [**Miyoushe Map (米游社)**](https://act.mihoyo.com/ys/app/interactive-map/index.html#/map/2) *(CN)* | ✅ Full | ✅ Full | ✅ Official Chinese tips + Community | ✅ Source & Target |
| [**AppSample Genshin Map**](https://genshin-impact-map.appsample.com/#/) | ✅ Full | ✅ Native Routes | ✅ Auto-synced + Comments | ✅ Source & Target |
| [**Kongying Tavern v3**](https://v3.yuanshen.site/#/) *(yuanshen.site)* | ✅ Full | ➖ Via Web Map | ✅ Auto-synced + Images | ✅ Source & Target |

> **Tip (Overwolf Travel Guide import):** In the Importer's **Appsample** panel, drop the `.ldb` and `.log` files from `%LOCALAPPDATA%\Overwolf\CefBrowserCache\Default\Local Storage\leveldb` (built-in step-by-step guide included in the UI) — or a `{ collected: { "<id>": <timestamp> } }` `.json` backup — while any **AppSample** tab is open (guest mode works, no login needed). The extension parses only Travel Guide's `genshin-collected` key locally in your browser, resolves coordinates via AppSample, and syncs to **HoYoLAB** or **Kongying** (and to AppSample via `HoYoLAB → AppSample`).

---

## Key Features (`v5.17.1`)

**Genshin-Helper** is a local-only, **100% passive Computer Vision** companion for **Genshin Impact (Windows 10/11 x64)** — pure Rust (`0` external DLLs, `~2%` CPU, `0%` in Standby) that tracks your real-time position & 360° camera without reading game memory, injecting DLLs, or sending fake inputs.

- **Multi-Map 60 Hz Sync (`VI / EN / JA / RU / 简`), Temple of Space & Manual Floor Lock:** Instant sync across HoYoLAB, Miyoushe, AppSample & Kongying (including Temple of Space / Map 37) with full localization, smooth 60 fps tracking + HDR tonemapping, automatic map-data recovery, teleport-destination recognition (the web map switches during the loading screen), and `Alt + B` / `Shift + Right-Click` underground floor lock.
- **Dynamic Focus Mode (`★` Stars) & 4K Live Radar (``Alt + ` ``):** Star categories inside the web map filter panel so Mini-HUD & Live Radar guide strictly to focused targets (other visible pins stay reachable with `Alt + V`); default-OFF 60 fps radar scales cleanly for 4K/HiDPI with snow contrast casing, official icons, `▲`/`▼`/`↕` floor badges, and fullscreen Map (`M`) route projection.
- **Pin Videos Inside the Game (`Alt + H`, opt-in):** Watch how to get a chest or solve a puzzle right on the Mini-HUD: the video plays only the part for the pin you are heading to and repeats it, with pause, seek bar and sound while you hold `Alt` (videos come from AppSample comments and Kongying).
- **Follow a Guide Video (Video Follow-Play, experimental, opt-in):** Open an all-chests video on YouTube or Bilibili: the app reads the video's minimap, shows where the guide is on the Radar and Map, pauses the video when you fall behind and resumes when you catch up. It can also float above the game as a click-through window (`Alt` for controls). While you fight, the Mini-HUD, Radar and video fade by themselves.
- **Route Center (16 Oculi Packs & Character Search), 12-Way Sync & Paimon.moe:** 16 one-click auto-ordered Oculi/Offering packs (skipping marked HoYoLAB / Miyoushe pins, Surface/Underground preview), expanded BetterGI catalogs (Ingredients, Wood, Fishing + 6 curated packs), character-name search (`Furina`, `Mavuika`, `Neuvillette`…), pagination, farm spots that check themselves off as you reach them, sections that restart once respawned (`12h`/`24h`/`48h`/`72h`), 12-way pin migrator (+ Overwolf Travel Guide `.ldb`/`.log`/`.json`), one-click export of all your own HoYoLAB / Miyoushe / AppSample pins (`.ghpins.json`), and Paimon.moe wish import without PowerShell.
- **Built-In World Map (`Alt + M` — No-Browser Mode):** Open an interactive Genshin map right inside the app without keeping a browser open — full pin filters, pin guides, farming routes, settings, silky 144 Hz scrolling, instant teleport jumps, and automatic zero-login two-way sync whenever you open HoYoLAB, Miyoushe, Kongying, or AppSample later.
- **Control Center, Minimal Tray, Start with Windows, OBS Alerts & Gamepad:** Zero-scroll Popup with a language dropdown, Auto-Save for Keyboard & Gamepad hotkeys, a clean 5-item System Tray (Status, World Map, Launch Genshin, Pause/Resume, Quit; double-click opens World Map), a synced **Start with Windows** toggle in both Popup (Tools tab) and World Map Settings, OBS-respecting toast alerts + `Esc` to exit `Alt + F3` edit mode, Mini-HUD wheel resize (80–200%), live minimap crop preview in Bug Report, and read-only `XInput` + HID (`DualSense`, `DualShock 4`, `Switch Pro`).
- **Mobile LAN Companion (`:8766`), Signed `.xpi` & Verified Updates:** Wi-Fi QR mobile map with 6-digit PIN auto-submit, bottom-sheet Floor Picker & thumb-zone action dock, Mozilla-signed Firefox `.xpi`, `SHA256SUMS.txt` + GitHub build provenance, silent auto-update recovery, and zero-UAC Scheduled Task (`GenshinHelper_Elevated`).

> Full technical breakdown & screenshots: see the **[Illustrated Encyclopedia](https://tuanminh26596.github.io/Genshin-helper/?lang=en#sec-popup)**.

| In-Game Mini-HUD, Guide Card & Live Radar Route | 100% Passive CV Proof (~2% CPU · 181 MB RAM) |
| :---: | :---: |
| <img src="docs/media/v57-radar-guide-en.jpg" alt="In-game Mini-HUD, Guide Card, and Floating Live Radar with Route Overlay" width="100%" /><br/><sub>360° Mini-HUD, Guide Card (<code>Alt + H</code>) &amp; colored Route Path on Live Radar</sub> | <img src="docs/media/v57-cv-proof-en.jpg" alt="Task Manager proving ~2% CPU, 181 MB RAM, and passive CV working even on video playback" width="100%" /><br/><sub>Tracks even on recorded video playback with zero game process / memory access</sub> |

<details>
<summary><strong>📸 More screenshots: M-Map Route Overlay, Mobile LAN Companion &amp; Extension Control Center</strong></summary>
<br/>

| Route Overlay Drawn Directly on Map (`M`) | Mobile LAN Companion (Route + Pin Guides) |
| :---: | :---: |
| <img src="docs/media/v57-mmap-route-en.jpg" alt="HoYoLAB farming route overlaid directly onto fullscreen in-game Map M" width="100%" /><br/><sub>Active farming route &amp; nearest teleport highlighted right on Map (<code>M</code>)</sub> | <img src="docs/media/v57-lan-mobile-en.jpg" alt="Mobile LAN Companion showing synced route map and interactive pin guide sheet" width="100%" /><br/><sub>Scan local Wi-Fi QR on phone/tablet for 1:1 live map, pin guides &amp; quick mark</sub> |

<p align="center">
  <img src="docs/media/extension-popup.jpg" alt="Clean HoYoLAB Interactive Map with Extension Control Center Popup" width="88%" />
  <br/>
  <sub><em>MV3 Extension Control Center Popup over a clutter-free Interactive Map</em></sub>
</p>
</details>

---

<a id="quick-start"></a>

## Quick Start

> ▶ **Prefer watching?** Follow the **[Step-by-Step A–Z Install Video Guide](https://tuanminh26596.github.io/Genshin-helper/?lang=en#sec-install)** (includes 1-click copy buttons for `chrome://extensions` / `about:addons`).

1. **Install Desktop App:** Download **`GenshinHelper-Setup-v5.17.1.exe`** (`~10.3 MB`) from [**GitHub Releases**](https://github.com/tuanminh26596/Genshin-helper/releases/latest) and run as **Administrator** *(no main window — runs quietly in the System Tray `^`, downloads ~15 MB public map metadata on first run)*.
2. **Load Extension (1-Time):** Setup opens the Setup Guide automatically:
   - **Chrome / Edge / Brave:** Open `chrome://extensions` → **Developer mode** → **Load unpacked** → pick the **`extension` folder** inside your install folder (`C:\Program Files\Genshin Helper\extension`, NOT `manifest.json`) → pin the icon.
   - **Firefox 140+:** Drag Mozilla-signed **`GenshinHelper-Firefox-v5.17.1.xpi`** from Releases onto Firefox / `about:addons`.
3. **Open a Map & Verify `ON`:** Open **HoYoLAB**, **Miyoushe (CN)**, **AppSample**, or **Kongying v3** (`F5` if open) and confirm green **`ON`** in the Popup.
4. **Borderless + Press `M`:** Set Genshin to **Borderless Windowed** *(or click **Launch Borderless** in Tab 2)* → press **`M`** once (~1s) → explore! *(Updating? Re-run Setup EXE and click **Reload ↻** in `chrome://extensions`.)*

<details>
<summary><strong>🛠️ Build from Source (Rust 1.92+ / Edition 2024), CLI Flags &amp; Config</strong></summary>
<br/>

Prerequisites: [Rustup (`msvc` stable)](https://rustup.rs/) and Visual Studio Build Tools (C++ workload).

```powershell
git clone https://github.com/tuanminh26596/Genshin-helper.git
cd Genshin-helper

Copy-Item config.example.json config.json
cargo build --manifest-path rust/Cargo.toml --release -p gh-app -p gh-host
# Optional pre-hydration (also runs automatically on first launch):
cargo run --manifest-path rust/Cargo.toml --release -p gh-app -- --sync-data
# Register dev Native Messaging host for unpacked extension/:
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/register_dev_native_host.ps1
```

Launch `GenshinHelper.exe` directly (auto-prompts UAC; pass `--no-elevate` or `GH_NO_ELEVATE=1` to skip; run `installer/build_release.ps1` with Inno Setup 6 to build `dist/installer/GenshinHelper-Setup-v5.17.1.exe`).

- **CLI Flags:** `--sync-data`, `--no-tray`, `--standby`, `--minimized`, `--record-minimap <SECONDS>`, `--port <PORT>`, `--lan-port <LAN_PORT>`, `--config <PATH>`, `--no-mutex`, `--no-elevate`.
- **`hoyolab_sync` (`config.json`):** Auto-checks HoYoLAB `map_version` on startup (`"auto_check_on_startup": true`, `"auto_update_mode": "notify_only"` | `"auto_download"` | `"off"`).

</details>

> 🐧 **Linux (experimental, community-maintained, best effort; the maintainer tests on Windows only):** The desktop app also runs on Linux with the game under Proton/Wine (XWayland) and a Wayland compositor with layer-shell (tested on Hyprland, with Firefox). Build and install with `scripts/install_linux.sh`; see [**docs/linux.md**](docs/linux.md) for setup and current limits.

---

<a id="hotkeys"></a>

## Default Hotkeys (`v5.17.1`)

Shift/Ctrl-free left-hand `Alt` combos — fully customizable (plus **Controller / Gamepad** combos) in **Extension Popup → Tab 4 (Hotkeys)**:

| Action | Default | Purpose |
| --- | --- | --- |
| **Built-In World Map (No Browser)** | `Alt + M` | Opens or closes the built-in interactive World Map inside the app (no browser needed; zero-login two-way sync with web maps). |
| **Mark / Undo HUD Target** | `Alt + F` / `Alt + T` | Marks active target on Desktop & Web Map (>25 m asks double-tap) / reverts last mark. |
| **Guide Card / Cycle Tips** | `Alt + H` / `Alt + N` | Toggles the guide card with community tips, screenshots or the pin's video / cycles to the next tip or photo on any map. |
| **Lock Target / Cancel Lock** | `Alt + E` / `Alt + F2` | Locks navigation on the pin shown, like the web map's Navigate; held until you mark it. Press again to move the lock: pins in front of the camera first (near to far), then the pins around. Turn the camera between presses to aim; each pin comes up once per round / clears the lock and returns to the nearest pin. |
| **Prev / Next Route Section** | `Alt + F5` / `Alt + F6` | Switches to the previous or next section in the active farming route (wraps around). |
| **Detour Nearby Pin / Stop Route** | `Alt + V` / `Alt + F7` | Temporarily locks/cycles nearby off-route chests or oculi without losing route progress / clears active route immediately. |
| **Live Radar / Mini-HUD** | ``Alt + ` `` / `Alt + X` | Toggles 60 fps Floating Live Radar (default OFF) / shows or hides Mini-HUD. |
| **Edit Layout / Switch Window** | `Alt + F3` / `Alt + Q` | Drag Mini-HUD & Radar; scroll over the Mini-HUD to resize it (80–200%), drag Radar edges to resize it (works even before first sync) / switches focus Game ↔ Map tab. |
| **Cycle Cave Floor / Bug Report (`.zip`)** | `Alt + B` / `Alt + F12` | Cycles overlapping cave floors → Surface (`G`) → Auto unlock without Alt-Tab / creates a UID-blurred diagnostic `.zip` bundle for Discord `#report-a-bug`. (Map `M` auto-syncs position & cave floor.) |

- **All 17 hotkeys + Gamepad safe presets & live conflict advisor:** see **[Encyclopedia §9](https://tuanminh26596.github.io/Genshin-helper/?lang=en#sec-hotkeys)** (`M` syncs position only — `Alt + F` marks collectible pins).

<details>
<summary><strong>⚙️ Game-Key Protection, Manual Floor Lock &amp; OBS / NVIDIA Capture Tips</strong></summary>
<br/>

- **Game keys stay safe:** `Alt + F2` / `Alt + F3` / `Alt + F5` / `Alt + F6` share F2 (Co-op), F3 (Wish), F5 (Events), and F6 (Miliastra Wonderland) with Genshin, but while the game is in front the app swallows the key, so no menu opens, even while you hold `Shift` to sprint. If another program (NVIDIA / AMD overlay, Discord, Steam, or any app with a global shortcut) uses one of your hotkeys, the Hotkeys tab warns you and suggests a free one. Updating keeps the hotkeys you set yourself.
- **Manual Position & Floor Lock:** Press **`Alt + B`** in-game to cycle overlapping underground cave floors → Surface (`G`) → Auto unlock without Alt-Tab, or **`Shift + Right-Click`** anywhere on the web map (or use the **Set location** toolbar button) to manually snap your character position and lock a floor.
- **Recording Tip:** Enable **Show HUD in screenshots & video** in Popup Control tab for OBS / `Win+Shift+S` / Share Screen. For NVIDIA `Alt + F9`, also enable **Desktop Capture** in NVIDIA Overlay (`Alt + Z`) → Settings → Privacy Control.

</details>

---

## Quick Troubleshooting

<details id="quick-troubleshooting">
<summary><strong>❓ Common Setup Questions &amp; Fixes (Extension Folder, Missing HUD, Underground Floors, Cloud Gaming)</strong></summary>
<br/>

1. **"Which extension do I upload / load in Chrome?"**
   You do **not** download anything separately from the Chrome Web Store. Setup already copied the extension into `C:\Program Files\Genshin Helper\extension`. On `chrome://extensions`, enable **Developer mode** → **Load unpacked** → select that **`extension` folder itself** (not a file inside it). Need the path again? Open **Start Menu → Genshin Helper → Browser Extension Setup Guide**.
2. **"Nothing opens when I launch GenshinHelper.exe!"**
   By design, `GenshinHelper.exe` has **no main window** at launch — look for the Genshin Helper cat icon in the **Windows System Tray** (`^` arrow next to the clock). Press **`Alt + M`** or double-click the tray icon to open the built-in World Map (no browser needed), or control web map sync from the pinned **Browser Extension Popup**.
3. **"Mini-HUD or Live Radar does not appear over Genshin"**
   - Make sure Genshin Impact is set to **Borderless Windowed** (Exclusive Fullscreen blocks Windows layered overlays; use **Launch Borderless** in the Popup).
   - Remember **Live Radar** is **OFF by default** — press ``Alt + ` `` (or toggle it in Popup), and verify Mini-HUD isn't hidden via `Alt + X`.
   - Ensure `GenshinHelper.exe` runs as **Administrator** (UIPI requirement).
4. **"Underground / multi-floor position got out of sync"**
   Press **`M`** briefly to re-anchor, or **`Shift + Right-Click`** on the web map to set your exact location and lock the active floor.
5. **"Does it work with GeForce NOW / recorded video?" & Reporting Bugs**
   Yes — because CV only reads screen pixels, it tracks on **GeForce NOW** / stream / video playback as long as the minimap is clear and unobstructed. If anything misbehaves, press **`Alt + F12`** (or click **Report Bug** in Popup) to generate a UID-blurred `.zip` and open a private 1-on-1 ticket in Discord [#report-a-bug](https://discord.gg/FSG2untYs5).

</details>

---

## How It Works, Privacy & Risks

- **100% Passive Design — Honest Risk Notice:** Built and used daily by the author with **zero game memory reads/writes**, **zero DLL injection**, **zero DirectX hooks**, and **zero `SendInput`** sent to the game. Still, this is an **unofficial third-party tool** not affiliated with HoYoverse — nobody can guarantee 0% ban risk; **use at your own discretion and responsibility.**
- **Zero Login / Zero Telemetry:** Never reads HoYoLAB/AppSample/Kongying passwords or browser cookies outside explicit user-triggered map actions; binds locally to `127.0.0.1:8765`; diagnostic bundles (`Alt + F12`) auto-blur the UID corner.
- **Zero Bundled Game Assets & Attribution:** Strictly free, open-source, and non-commercial. Bundles zero HoYoverse map tiles, icons, or pin databases (the user's machine caches public map and guide data locally on demand). Not affiliated with HoYoverse / COGNOSPHERE PTE. LTD., AppSample, or Kongying Tavern; community routes credit [BetterGI (`babalae/bettergi-scripts-list`)](https://github.com/babalae/bettergi-scripts-list). See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for full notices and takedown contact.
- **Open Build, Code Signing & SmartScreen:** Open-source binaries with global hotkeys (`WH_KEYBOARD_LL`) may trigger Windows SmartScreen or Defender heuristics while unsigned. Official releases include `SHA256SUMS.txt` + GitHub build provenance attestations and can be audited or built cleanly from source. See [CODE_SIGNING_POLICY.md](CODE_SIGNING_POLICY.md) for signing scope, team roles, and privacy policy.

<details>
<summary><strong>📋 Full Compatibility Matrix, Disclaimer Details &amp; System Architecture</strong></summary>
<br/>

| Setting / Environment | Status | Behavior & Recommended Setup |
| --- | --- | --- |
| **Borderless Windowed / Windowed** | Full support | Recommended for Mini-HUD, Live Radar, M-Map Route Overlay & single-monitor play. |
| **Exclusive Fullscreen** *(OS Limit)* | No overlay | Windows DWM blocks layered HUDs. Use the built-in **Launch Borderless** button (`-popupwindow -screen-fullscreen 0`). |
| **Admin / UIPI** *(Windows Limit)* | Matching Admin | Setup creates `GenshinHelper_Elevated` Scheduled Task for UAC-free wakes (cleanly removed on uninstall). |
| **Windows HDR / Auto-HDR** | Full support *(Auto WGC)* | Auto-detects HDR via DXGI (`IDXGIOutput6`), captures 16-bit float WGC with tonemapping, falls back to GDI `SRCCOPY` on SDR. |
| **Aspect Ratios / DPI / Input / Rotation** | Full support | Supports `16:9`, `16:10`, `21:9`, `4:3`, `100%–200%` DPI, KB+M & Gamepad (XInput + HID), Lock & Follow-View minimap. |

- **NVIDIA Overlay Remap:** Opt-in only after explicit confirmation in Popup, with automatic backup and 1-click restore.
- **Scope & License:** Windows 10/11 64-bit PC client (Linux: experimental, see [docs/linux.md](docs/linux.md)); released under the [MIT License](LICENSE) **AS IS**.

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

- **Community (Discord):** [Join Discord Server](https://discord.gg/DdA4qyvqH3)
- **Docs:** [extension/README.md](extension/README.md) · [CONTRIBUTING.md](CONTRIBUTING.md) · [SECURITY.md](SECURITY.md) · [CODE_SIGNING_POLICY.md](CODE_SIGNING_POLICY.md) · [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)

</details>

---

<a id="support-the-project"></a>

## Support the Project

Genshin-Helper is **100% free, open-source, and ad-free**. Every feature is open to everyone, whether or not you donate. If you find the software useful, you can buy me a coffee to support the time spent coding and maintaining it. Donations are entirely voluntary and do not pay for the software or for any Genshin Impact content:

| International Supporters | Supporters in Vietnam (MoMo / VietQR) |
| :---: | :---: |
| <a href="https://ko-fi.com/minmories"><img src="https://img.shields.io/badge/Support%20on%20Ko--fi-minmories-FF5E5B?style=for-the-badge&logo=kofi&logoColor=white" alt="Support on Ko-fi" /></a><br/><br/><strong>Ko-fi:</strong> <https://ko-fi.com/minmories><br/><strong>GitHub Sponsors:</strong> <code>@tuanminh26596</code> <em>(pending review)</em><br/><strong>Discord:</strong> <https://discord.gg/DdA4qyvqH3><br/><br/><sub>100% voluntary tip — thank you for keeping this project alive!</sub> | <img src="assets/donate/momo_qr.jpg" alt="MoMo VietQR Support" width="180" /><br/><sub>Scan with MoMo or any VN banking app</sub> |
