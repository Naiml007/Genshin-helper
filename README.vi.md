<div align="center">
  <img src="docs/media/logo.png" alt="Biểu tượng Genshin-Helper" width="92" height="92" />
  <h1>Genshin-Helper</h1>
  <p><strong>Trợ lý Định vị Thị giác Máy tính Thụ động 100%, Bản đồ Radar 60 fps &amp; Mini-HUD Điều hướng 360° cho HoYoLAB, Miyoushe, AppSample &amp; Kongying Tavern</strong></p>
  <p>
    <a href="README.md">English</a> | <strong>Tiếng Việt</strong> | <a href="README.ja.md">日本語</a> | <a href="README.ru.md">Русский</a> | <a href="README.zh-Hans.md">简体中文</a>
  </p>
  <p>
    <a href="https://github.com/tuanminh26596/Genshin-helper/releases"><img src="https://img.shields.io/badge/release-v5.17.1-38bdf8?style=flat-square" alt="Phiên bản v5.17.1"></a>
    <a href="https://github.com/tuanminh26596/Genshin-helper/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/tuanminh26596/Genshin-helper/ci.yml?branch=main&label=CI&style=flat-square" alt="CI"></a>
    <img src="https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0ea5e9?style=flat-square" alt="Windows 10/11 x64">
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-22c55e?style=flat-square" alt="Giấy phép MIT"></a>
    <a href="https://ko-fi.com/minmories"><img src="https://img.shields.io/badge/Ko--fi-minmories-FF5E5B?style=flat-square&logo=kofi&logoColor=white" alt="Ko-fi"></a>
  </p>
  <p>
    <a href="https://github.com/tuanminh26596/Genshin-helper/releases/latest"><img src="https://img.shields.io/badge/T%E1%BA%A3i%20App-B%E1%BB%99%20c%C3%A0i%20(%E2%89%8810%20MB)-0284c7?style=for-the-badge&logo=github&logoColor=white" alt="Tải Bộ cài v5.17.1 (~10.3 MB)" /></a>
    &nbsp;
    <a href="https://tuanminh26596.github.io/Genshin-helper/?lang=vi"><img src="https://img.shields.io/badge/B%C3%A1ch%20Khoa%20To%C3%A0n%20Th%C6%B0-14%20Video%20H%C6%B0%E1%BB%9Bng%20D%E1%BA%ABn-d97706?style=for-the-badge&logo=readthedocs&logoColor=white" alt="Bách khoa Toàn thư — 14 Video Hướng dẫn" /></a>
    &nbsp;
    <a href="https://discord.gg/DdA4qyvqH3"><img src="https://img.shields.io/badge/Discord-C%E1%BB%99ng%20%C4%91%E1%BB%93ng-5865F2?style=for-the-badge&logo=discord&logoColor=white" alt="Cộng đồng Discord" /></a>
  </p>
  <p>
    <img src="docs/media/demo-v57-vi.gif" alt="Demo Genshin-Helper v5.17.1: Đồng bộ Web Map 60 Hz, Tuyến đường trên Map M, Live Radar + Thẻ Hướng Dẫn, LAN Companion điện thoại và bằng chứng 100% CV" width="800" />
    <br/>
    <sub><em>Đồng bộ Web Map 60 Hz · Phủ tuyến lên Map (M) · Live Radar &amp; Thẻ Hướng Dẫn · LAN Companion Điện thoại · Chứng minh 100% CV (~2% CPU)</em></sub>
  </p>
  <p>
    <a href="#bản-đồ-được-hỗ-trợ">Bản đồ hỗ trợ</a>
    &nbsp;·&nbsp;
    <a href="#cài-đặt-nhanh">Cài đặt nhanh</a>
    &nbsp;·&nbsp;
    <a href="#hotkeys">Phím tắt</a>
    &nbsp;·&nbsp;
    <a href="#xử-lý-sự-cố-nhanh">Xử lý sự cố</a>
    &nbsp;·&nbsp;
    <a href="https://discord.gg/DdA4qyvqH3">Discord</a>
    &nbsp;·&nbsp;
    <a href="#ủng-hộ-tác-giả-donate">☕ Ủng hộ / Donate</a>
  </p>
</div>

> [!TIP]
> **Không cần đọc hết README dài dòng — hãy mở ngay [Bách Khoa Toàn Thư (14 Video Hướng Dẫn · VI / EN / JA / RU / 简)](https://tuanminh26596.github.io/Genshin-helper/?lang=vi)!**
> Mỗi tính năng đều có clip 10–20 giây kèm dải bước bấm để tua, tìm kiếm nhanh và nút copy sẵn link cài đặt.

| Bạn đang cần xem gì? | Mở thẳng Video Hướng Dẫn (10–20 giây) |
| --- | --- |
| **Cài đặt A–Z & nạp thư mục `extension`** | [▶ Video cài đặt A–Z & Nạp Extension (`Chrome / Edge / Brave / Firefox`)](https://tuanminh26596.github.io/Genshin-helper/?lang=vi#sec-install) |
| **Phân biệt `M` đồng bộ vs `Alt+F` đánh dấu** | [▶ Vì sao `M` chỉ khớp vị trí + AppSample tự bỏ qua ghim NPC](https://tuanminh26596.github.io/Genshin-helper/?lang=vi#sec-sync) |
| **Mini-HUD, Thẻ ảnh & Live Radar 60 fps** | [▶ Bật `Alt+H` ảnh gợi ý, Radar (+2.8× zoom) & mẹo Borderless](https://tuanminh26596.github.io/Genshin-helper/?lang=vi#sec-hud-radar) |
| **Chạy Route & Phủ Tuyến lên Map (`M`)** | [▶ Trung tâm Route 4 Tab, `#gh-route-drawer`, Filter-OFF `Alt+F` & `Alt+V`](https://tuanminh26596.github.io/Genshin-helper/?lang=vi#sec-routes) · [Tạo & Xuất `.ghroute.json`](https://tuanminh26596.github.io/Genshin-helper/?lang=vi#sec-route-export) |
| **Đồng bộ 12 chiều & Cầu nguyện Paimon.moe** | [▶ Chuyển ghim (`HoYoLAB ↔ Miyoushe ↔ AppSample ↔ Kongying`) + Nhập Wish 1 chạm](https://tuanminh26596.github.io/Genshin-helper/?lang=vi#sec-crossmap) |
| **17 Phím tắt, Tay cầm & Báo lỗi `.zip`** | [▶ Đổi phím / Bộ an toàn Tay cầm + Chụp `Alt+F12` sạch UID](https://tuanminh26596.github.io/Genshin-helper/?lang=vi#sec-hotkeys) |

---

<a id="bản-đồ-được-hỗ-trợ"></a>

## Bản đồ được hỗ trợ

**Genshin-Helper** chạy trực tiếp trên **cả 4 trang bản đồ tương tác phổ biến nhất** — kèm công cụ **Đồng bộ Tiến độ Đa bản đồ 12 chiều** (`HoYoLAB ↔ Miyoushe ↔ AppSample ↔ Kongying`) có **Hoàn tác 1-click** ngay trong **Extension Popup → Tab 2 (Công cụ)**:

| Bản đồ tương tác | Đồng bộ Live 60 Hz & Radar | Tuyến đường có sẵn (Routes) | Đánh dấu & Thẻ hướng dẫn (`Alt+F` / `Alt+H` / `Alt+N`) | Đồng bộ tiến độ 12 chiều |
| --- | :---: | :---: | :---: | :---: |
| [**HoYoLAB Interactive Map**](https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2) | ✅ Đầy đủ | ✅ Đầy đủ | ✅ Chính chủ + Cộng đồng | ✅ Nguồn & Đích |
| [**Miyoushe Map (米游社)**](https://act.mihoyo.com/ys/app/interactive-map/index.html#/map/2) *(Trung Quốc)* | ✅ Đầy đủ | ✅ Đầy đủ | ✅ Chính chủ (tiếng Trung) + Cộng đồng | ✅ Nguồn & Đích |
| [**AppSample Genshin Map**](https://genshin-impact-map.appsample.com/#/) | ✅ Đầy đủ | ✅ Route tích hợp sẵn | ✅ Tự đồng bộ + Bình luận | ✅ Nguồn & Đích |
| [**Kongying Tavern v3**](https://v3.yuanshen.site/#/) *(yuanshen.site)* | ✅ Đầy đủ | ➖ Theo Web Map | ✅ Tự đồng bộ + Ảnh | ✅ Nguồn & Đích |

> **Mẹo (Nhập từ Overwolf Travel Guide):** Trong bảng **Appsample** của công cụ Đồng bộ, kéo thả các file `.ldb` và `.log` từ `%LOCALAPPDATA%\Overwolf\CefBrowserCache\Default\Local Storage\leveldb` (có sẵn hướng dẫn từng bước ngay trong giao diện) — hoặc file `.json` `{ collected: { "<id>": <timestamp> } }` — khi mở sẵn một tab **AppSample** (chế độ khách cũng được, không cần đăng nhập). Extension chỉ đọc cục bộ khóa `genshin-collected` của Travel Guide ngay trên trình duyệt, tra tọa độ qua AppSample và đồng bộ sang **HoYoLAB** hoặc **Kongying** (muốn sang AppSample thì đồng bộ `Travel Guide → HoYoLAB → AppSample`).

---

## Tính năng nổi bật (`v5.17.1`)

**Genshin-Helper** là công cụ đồng bộ bản đồ chạy cục bộ hoàn toàn bằng **Thị giác Máy tính (Computer Vision) thụ động 100%** cho **Genshin Impact (Windows 10/11 64-bit)** — viết thuần Rust (`0` DLL ngoài, `~2%` CPU, `0%` khi Standby), không đọc RAM, không inject DLL và không gửi phím giả vào game.

- **Đa bản đồ 60 Hz (`VI / EN / JA / RU / 简`), Thần Điện Không Gian & Khóa tầng:** Đồng bộ HoYoLAB, Miyoushe, AppSample & Kongying (gồm cả Thần Điện Không Gian / Map 37) kèm tên ghim đủ 5 ngôn ngữ, bám 60 fps mượt + HDR, tự khôi phục dữ liệu bản đồ, nhận nơi dịch chuyển ngay khi chọn trên `M` (web chuyển map trong lúc tải) và **`Alt + B`** / **`Shift + Chuột phải`** để khóa tầng hang ngầm.
- **Chế độ Tập trung động (`★` gắn sao) & Live Radar 4K (``Alt + ` ``):** Gắn sao `★` cạnh loại ghim ngay trong bảng lọc web để Mini-HUD & Radar chỉ dẫn tới mục tiêu đã chọn (ghim khác vẫn rẽ nhanh bằng `Alt + V`); Radar 60 fps mặc định TẮT (`0%` tải), scale sắc nét 4K/HiDPI, viền tương phản tuyết, icon chính chủ và phủ tuyến lên bản đồ `M`.
- **Video hướng dẫn ngay trong game (`Alt + H`, tự chọn bật):** Xem cách lấy rương hay giải câu đố ngay trên Mini-HUD: video chỉ phát đúng đoạn của ghim bạn đang tới rồi lặp lại; giữ `Alt` để tạm dừng, tua hoặc bật tiếng (video lấy từ bình luận AppSample và Kongying).
- **Đi theo video hướng dẫn (Video Follow-Play, thử nghiệm, tự chọn bật):** Mở video nhặt hết rương trên YouTube hoặc Bilibili: app đọc minimap trong video, hiện vị trí người hướng dẫn trên Radar và Bản đồ, dừng video khi bạn bị bỏ lại và phát tiếp khi bạn đuổi kịp. Video có thể nổi ngay trên game, chuột bấm xuyên qua (giữ `Alt` để điều khiển). Khi bạn đánh quái, Mini-HUD, Radar và video tự mờ đi.
- **Trung tâm Route (16 gói Thần Đồng & Tìm theo nhân vật), Đồng bộ 12 chiều & Paimon.moe:** 16 gói Thần Đồng & vật phẩm hiến tế tự sắp đường ngắn nhất (tự bỏ qua ghim đã nhặt, xem trước Mặt đất/Hang ngầm), kho BetterGI mở rộng (Nấu ăn, Gỗ, Câu cá + 6 gói tuyển chọn), tìm theo tên nhân vật (`Furina`, `Mavuika`, `Neuvillette`…), phân trang, tới điểm farm là tự tính xong, chặng đã hồi sinh tự chạy lại từ đầu (`12h`/`24h`/`48h`/`72h`), đồng bộ 12 chiều (+ Overwolf Travel Guide `.ldb`/`.log`/`.json`), xuất toàn bộ ghim tự tạo trên HoYoLAB / Miyoushe / AppSample (`.ghpins.json`) và nhập Wish không cần PowerShell.
- **Bản đồ lớn tích hợp sẵn (`Alt + M` — Không cần trình duyệt):** Mở bản đồ tương tác ngay trong app mà không cần giữ trình duyệt chạy nền — đủ bộ lọc ghim, hướng dẫn, tuyến farm, cài đặt, kéo mượt 144 Hz, nhảy ngay khi dịch chuyển và tự đồng bộ 2 chiều không cần đăng nhập khi bạn mở lại HoYoLAB, Miyoushe, Kongying hoặc AppSample.
- **Control Center, Khay hệ thống gọn, Khởi động cùng Windows, Toast OBS & Tay cầm:** Popup không cuộn (menu chọn ngôn ngữ, tự động lưu phím bàn phím & tay cầm), Khay hệ thống gọn 5 mục (Trạng thái, Bản đồ lớn, Mở Genshin, Tạm dừng/Bật lại, Thoát; nhấp đúp mở Bản đồ lớn), công tắc **Khởi động cùng Windows** đồng bộ ở cả Popup (Tab Công cụ) lẫn Cài đặt Bản đồ lớn, Toast theo công tắc OBS + `Esc` thoát chỉnh bố cục `Alt + F3`, lăn chuột đổi cỡ Mini-HUD (80–200%), xem trước Minimap trong Báo lỗi và hỗ trợ `XInput` + HID (`DualSense`, `DualShock 4`, `Switch Pro`).
- **LAN Companion (`:8766`), Firefox `.xpi` đã ký & Tự cập nhật SHA-256:** Bản đồ điện thoại qua QR với tự gửi PIN 6 số, chọn tầng bottom-sheet & thanh thao tác ngón cái, gói `.xpi` ký bởi Mozilla, xác thực `SHA256SUMS.txt` + GitHub provenance và chạy nền không hiện UAC.

> Chi tiết & hình minh họa từng tính năng: xem **[Bách khoa Toàn thư](https://tuanminh26596.github.io/Genshin-helper/?lang=vi#sec-popup)**.

| Mini-HUD, Thẻ Hướng Dẫn & Live Radar theo Tuyến | Bằng chứng 100% CV Thụ động (~2% CPU · 181 MB RAM) |
| :---: | :---: |
| <img src="docs/media/v57-radar-guide-vi.jpg" alt="Mini-HUD, Thẻ Hướng Dẫn và Bản đồ nổi Live Radar vẽ tuyến đường ngay trong game" width="100%" /><br/><sub>Mini-HUD 360°, Thẻ Hướng Dẫn (<code>Alt + H</code>) &amp; đường nối tuyến trên Live Radar</sub> | <img src="docs/media/v57-cv-proof-vi.jpg" alt="Task Manager chứng minh chỉ dùng ~2% CPU, 181 MB RAM và chạy được ngay trên video phát lại" width="100%" /><br/><sub>Theo dõi mượt ngay cả trên video phát lại mà không cần mở game hay đọc RAM</sub> |

<details>
<summary><strong>📸 Xem thêm ảnh minh họa: Phủ tuyến Map (M), LAN Companion Điện thoại &amp; Extension Popup</strong></summary>
<br/>

| Phủ Tuyến đường trực tiếp lên Map (`M`) | LAN Companion trên Điện thoại (Tuyến & Hướng dẫn) |
| :---: | :---: |
| <img src="docs/media/v57-mmap-route-vi.jpg" alt="Tuyến đường HoYoLAB phủ trực tiếp lên bản đồ toàn màn hình M trong game" width="100%" /><br/><sub>Hiển thị từng chặng tuyến đường &amp; điểm dịch chuyển gần nhất ngay trên Map (<code>M</code>)</sub> | <img src="docs/media/v57-lan-mobile-vi.jpg" alt="LAN Companion trên điện thoại đồng bộ tuyến đường và xem ảnh hướng dẫn ghim" width="100%" /><br/><sub>Quét QR Wi-Fi cục bộ mở bản đồ 1:1 trên điện thoại, bấm ghim xem hướng dẫn &amp; đánh dấu nhanh</sub> |

<p align="center">
  <img src="docs/media/extension-popup.jpg" alt="Bản đồ HoYoLAB gọn gàng cùng bảng điều khiển Extension Popup" width="88%" />
  <br/>
  <sub><em>Bảng điều khiển Extension Control Center (MV3) trên nền Interactive Map gọn sạch</em></sub>
</p>
</details>

---

<a id="cài-đặt-nhanh"></a>

## Cài đặt nhanh

> ▶ **Muốn xem thao tác trực quan?** Mở ngay **[Video hướng dẫn cài đặt từ A–Z](https://tuanminh26596.github.io/Genshin-helper/?lang=vi#sec-install)** (có sẵn nút copy 1-click `chrome://extensions` / `about:addons`).

1. **Cài Desktop App:** Tải **`GenshinHelper-Setup-v5.17.1.exe`** (`~10.3 MB`) từ [**GitHub Releases**](https://github.com/tuanminh26596/Genshin-helper/releases/latest) và chạy quyền **Administrator** *(app chạy ngầm ở Khay hệ thống `^`, không có cửa sổ chính, lần đầu tự tải ~15 MB dữ liệu bản đồ công khai)*.
2. **Nạp Extension (Chỉ làm 1 lần):** Bộ cài tự mở trang hướng dẫn sau khi xong:
   - **Chrome / Edge / Brave:** Mở `chrome://extensions` → bật **Developer mode** → **Load unpacked** → chọn đúng **thư mục `extension`** trong thư mục cài (`C:\Program Files\Genshin Helper\extension`, KHÔNG chọn `manifest.json`) → ghim icon lên thanh trình duyệt.
   - **Firefox 140+:** Kéo thả file **`GenshinHelper-Firefox-v5.17.1.xpi`** đã được Mozilla ký từ Releases vào Firefox / `about:addons`.
3. **Mở Map & kiểm tra `ON`:** Mở **HoYoLAB**, **Miyoushe (Trung Quốc)**, **AppSample** hoặc **Kongying v3** (`F5` nếu mở sẵn) và kiểm tra Popup hiện **`ON`** xanh lá.
4. **Không viền + bấm `M`:** Đặt game ở **Không viền (Borderless)** *(hoặc bấm **Mở Borderless** trong Tab Công cụ)* → nhấn **`M`** một lần (~1s) → bắt đầu thám hiểm! *(Cập nhật bản mới: chạy đè Setup EXE rồi bấm **Tải lại ↻** trên `chrome://extensions`.)*

<details>
<summary><strong>🛠️ Dành cho Dev: Build từ mã nguồn Rust (1.92+ / Edition 2024), Cờ CLI &amp; Cấu hình</strong></summary>
<br/>

Yêu cầu: [Rustup (`msvc` stable)](https://rustup.rs/) và Visual Studio Build Tools (C++ workload).

```powershell
git clone https://github.com/tuanminh26596/Genshin-helper.git
cd Genshin-helper

Copy-Item config.example.json config.json
cargo build --manifest-path rust/Cargo.toml --release -p gh-app -p gh-host
# (Tùy chọn) Tải trước dữ liệu bản đồ (mặc định cũng tự tải ở lần chạy đầu):
cargo run --manifest-path rust/Cargo.toml --release -p gh-app -- --sync-data
# Đăng ký Native Messaging Host cho thư mục extension/ dev:
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/register_dev_native_host.ps1
```

Chạy thẳng `GenshinHelper.exe` (tự xin quyền Admin; truyền `--no-elevate` hoặc `GH_NO_ELEVATE=1` nếu không muốn; dùng `installer/build_release.ps1` cùng Inno Setup 6 để đóng gói `dist/installer/GenshinHelper-Setup-v5.17.1.exe`).

- **Cờ CLI:** `--sync-data`, `--no-tray`, `--standby`, `--minimized`, `--record-minimap <GIÂY>`, `--port <PORT>`, `--lan-port <LAN_PORT>`, `--config <PATH>`, `--no-mutex`, `--no-elevate`.
- **`hoyolab_sync` (`config.json`):** Tự kiểm tra `map_version` khi khởi động (`"auto_check_on_startup": true`, `"auto_update_mode": "notify_only"` | `"auto_download"` | `"off"`).

</details>

> 🐧 **Linux (thử nghiệm, do cộng đồng duy trì theo khả năng; tác giả chỉ kiểm thử trên Windows):** Ứng dụng desktop cũng chạy được trên Linux khi game chạy qua Proton/Wine (XWayland) cùng một Wayland compositor hỗ trợ layer-shell (đã thử trên Hyprland với Firefox). Build và cài đặt bằng `scripts/install_linux.sh`; xem [**docs/linux.md**](docs/linux.md) (tiếng Anh) để biết cách thiết lập và các giới hạn hiện tại.

---

<a id="hotkeys"></a>

## Bảng phím tắt mặc định (`v5.17.1`)

Tổ hợp `Alt` tay trái không dùng `Shift/Ctrl` — tùy chỉnh trực tiếp (kèm tổ hợp **Tay cầm / Gamepad**) trong **Extension Popup → Tab 4 (Phím tắt)**:

| Chức năng | Mặc định | Công dụng |
| --- | --- | --- |
| **Bản đồ lớn tích hợp (Không cần trình duyệt)** | `Alt + M` | Mở/đóng bản đồ tương tác ngay trong app (không cần trình duyệt; tự đồng bộ 2 chiều với bản đồ web). |
| **Ghim / Hoàn tác mục tiêu HUD** | `Alt + F` / `Alt + T` | Đánh dấu mục tiêu trên cả App & Web Map (>25 m nhắc bấm xác nhận) / hoàn tác ghim nhầm. |
| **Thẻ Hướng Dẫn / Đổi mẹo** | `Alt + H` / `Alt + N` | Bật/tắt thẻ hướng dẫn có ghi chú, ảnh hoặc video của ghim / lướt sang bài & ảnh khác trên mọi bản đồ. |
| **Khóa mục tiêu / Hủy khóa** | `Alt + E` / `Alt + F2` | Khóa dẫn đường vào ghim đang hiện như nút Dẫn đường trên web, giữ khóa tới khi ghim xong. Bấm tiếp để chuyển khóa: ghim phía trước camera trước (gần → xa), rồi tới ghim xung quanh. Xoay camera giữa các lần bấm để nhắm; mỗi vòng mỗi ghim chỉ gặp một lần / bỏ khóa và quay về ghim gần nhất. |
| **Chặng Route trước / sau** | `Alt + F5` / `Alt + F6` | Chuyển sang đoạn trước hoặc đoạn kế tiếp trong tuyến farm đang chạy (tự quay vòng). |
| **Rẽ ngang ghim gần / Tắt Route** | `Alt + V` / `Alt + F7` | Khóa/chuyển nhanh rương hoặc Thần Đồng gần ngoài tuyến (không mất tiến độ route) / tắt và xóa gọn tuyến đang chạy. |
| **Live Radar / Mini-HUD** | ``Alt + ` `` / `Alt + X` | Bật/tắt Bản đồ nổi Live Radar 60 fps (mặc định TẮT) / ẩn hoặc hiện Mini-HUD. |
| **Chỉnh bố cục / Đảo cửa sổ** | `Alt + F3` / `Alt + Q` | Kéo Mini-HUD & Radar; lăn chuột trên Mini-HUD để đổi cỡ (80–200%), kéo cạnh Radar để đổi cỡ (dùng được ngay cả khi chưa có vị trí) / đảo nhanh Game ↔ Web Map. |
| **Đổi tầng hang / Báo lỗi nhanh (`.zip`)** | `Alt + B` / `Alt + F12` | Xoay các tầng hang chồng nhau → Mặt đất (`G`) → mở khóa Tự động không cần Alt-Tab / tạo gói chẩn đoán `.zip` đã che UID để gửi ticket Discord `#report-a-bug`. (Mở Map `M` tự đồng bộ vị trí & tầng hang.) |

- **Đủ 17 phím tắt + Bộ an toàn Tay cầm & kiểm tra xung đột:** xem chi tiết tại **[Bách khoa §9](https://tuanminh26596.github.io/Genshin-helper/?lang=vi#sec-hotkeys)** (`M` chỉ đồng bộ vị trí — `Alt + F` mới đánh dấu ghim).

<details>
<summary><strong>⚙️ Chống bật nhầm menu game, Khóa tầng thủ công &amp; Mẹo quay OBS / NVIDIA</strong></summary>
<br/>

- **Phím game không bị bật nhầm:** `Alt + F2` / `Alt + F3` / `Alt + F5` / `Alt + F6` trùng phím F2 (Co-op), F3 (Cầu Nguyện), F5 (Sự kiện) và F6 (Thiên Tinh Kỳ Vực) của Genshin, nhưng khi game đang ở trước app tự chặn phím nên menu không mở, kể cả khi đang giữ `Shift` chạy nhanh. Nếu phần mềm khác (overlay NVIDIA / AMD, Discord, Steam hay bất kỳ ứng dụng có phím tắt toàn cục) dùng trùng phím, tab Phím tắt sẽ cảnh báo và gợi ý phím trống. Khi cập nhật, phím bạn tự đặt được giữ nguyên.
- **Đặt vị trí & Khóa tầng thủ công:** Bấm **`Alt + B`** trong game để xoay qua các tầng hang chồng nhau → Mặt đất (`G`) → mở khóa Tự động không cần Alt-Tab, hoặc **`Shift + Chuột phải`** bất kỳ chỗ nào trên web map (hoặc bấm nút **Đặt vị trí** trên thanh công cụ) để đặt lại vị trí nhân vật và khóa tầng hang ngầm.
- **Mẹo quay video:** Bật **Hiện HUD khi chụp ảnh / quay phim** trong Tab Điều khiển cho OBS / `Win+Shift+S` / Share Screen. Với NVIDIA `Alt + F9`, bật thêm **Desktop Capture** trong NVIDIA Overlay (`Alt + Z`) → Cài đặt → Quyền riêng tư.

</details>

---

## Xử lý sự cố nhanh

<details id="xử-lý-sự-cố-nhanh">
<summary><strong>❓ Giải đáp nhanh khi cài đặt (Chọn thư mục Extension, Không thấy HUD, Lệch tầng hang, Cloud Gaming)</strong></summary>
<br/>

1. **"Cài xong rồi thì nạp extension nào vào Chrome?"**
   Bạn **không** cần tìm trên Chrome Web Store. Bộ cài đã chép sẵn extension vào `C:\Program Files\Genshin Helper\extension`. Ở trang `chrome://extensions`, bật **Developer mode** → **Load unpacked** → chọn đúng **thư mục `extension`** (không chọn file lẻ bên trong). Nếu lỡ tắt trang hướng dẫn, mở lại qua **Start Menu → Genshin Helper → Hướng dẫn cài đặt Extension trình duyệt**.
2. **"Mở GenshinHelper.exe mà không thấy cửa sổ app đâu!"**
   App **không có cửa sổ chính** lúc mới mở — hãy bấm mũi tên `^` ở góc phải thanh Taskbar (**Khay hệ thống**) để thấy biểu tượng chú mèo Genshin Helper. Nhấn **`Alt + M`** hoặc nhấp đúp biểu tượng khay để mở Bản đồ lớn tích hợp sẵn (không cần trình duyệt), hoặc điều khiển đồng bộ web map qua **Extension Popup**.
3. **"Không thấy Mini-HUD hoặc Live Radar hiện trong game"**
   - Đảm bảo Genshin Impact đang để **Không viền (Borderless Windowed)** (Toàn màn hình độc quyền bị Windows chặn overlay — có nút **Mở Borderless** ngay trong Popup).
   - Lưu ý **Live Radar** mặc định **TẮT** — bấm ``Alt + ` `` (hoặc bật trong Popup), và kiểm tra Mini-HUD có đang bị ẩn bởi `Alt + X` không.
   - Đảm bảo app đang chạy quyền **Administrator** (yêu cầu Windows UIPI).
4. **"Vị trí hang ngầm bị lệch tầng"**
   Bấm **`M`** khoảng 1 giây để khóa lại, hoặc **`Shift + Chuột phải`** trên bản đồ web để đặt đúng vị trí & khóa tầng đang đi.
5. **"Có dùng được trên GeForce NOW / video phát lại không?" & Báo lỗi nhanh**
   Có — vì CV chỉ đọc điểm ảnh màn hình, app chạy được cả trên **GeForce NOW** / stream / video miễn sao minimap hiển thị rõ nét. Nếu gặp lỗi, bấm **`Alt + F12`** (hoặc **Báo lỗi** trong Popup) để tạo file `.zip` đã tự động che UID rồi mở ticket riêng tư 1-1 tại [#report-a-bug](https://discord.gg/FSG2untYs5) trên Discord.

</details>

---

## Cách app hoạt động, Quyền riêng tư & Rủi ro

- **Thụ động 100% — Nói thẳng về rủi ro:** Chính tác giả dùng hằng ngày trên tài khoản cá nhân với nguyên tắc **0 đọc/ghi RAM**, **0 inject DLL**, **0 hook DirectX** và **0 `SendInput`**. Dù vậy, đây vẫn là **phần mềm bên thứ ba không chính thức** không liên kết với HoYoverse — không ai cam kết 0% rủi ro; **bạn tự cân nhắc và chịu trách nhiệm khi sử dụng.**
- **Không thu thập tài khoản / Không telemetry:** Không bao giờ đọc mật khẩu hay cookie ngoài thao tác đồng bộ bản đồ do bạn kích hoạt; chỉ mở server cục bộ `127.0.0.1:8765`; gói chẩn đoán (`Alt + F12`) tự động làm mờ góc UID.
- **Mã nguồn mở, Ký số & SmartScreen:** File `.exe` mã nguồn mở có dùng phím tắt toàn cục (`WH_KEYBOARD_LL`) có thể gặp cảnh báo SmartScreen hoặc nhận diện nhầm từ Defender khi chưa ký số. Mọi bản phát hành đều kèm `SHA256SUMS.txt` + chứng thực build GitHub và có thể tự kiểm tra / build từ nguồn. Xem [CODE_SIGNING_POLICY.md](CODE_SIGNING_POLICY.md) để biết chính sách ký số, vai trò đội ngũ và quyền riêng tư.

<details>
<summary><strong>📋 Bảng tương thích chi tiết, Miễn trừ đầy đủ &amp; Kiến trúc hệ thống</strong></summary>
<br/>

| Cài đặt / Môi trường | Mức hỗ trợ | Hành vi & Khuyến nghị |
| --- | --- | --- |
| **Borderless Windowed / Windowed** | Hỗ trợ đầy đủ | Khuyên dùng cho Mini-HUD, Live Radar, Tuyến đường Map (`M`) & chơi 1 màn hình. |
| **Exclusive Fullscreen** *(Giới hạn OS)* | Không hiện overlay | Windows DWM chặn lớp phủ. Dùng nút **Mở Borderless 1-click** tích hợp (`-popupwindow -screen-fullscreen 0`). |
| **Quyền Admin / UIPI** *(Giới hạn Windows)* | Cần quyền Admin | Bộ cài tạo tác vụ `GenshinHelper_Elevated` bật không hiện lại UAC (tự dọn sạch khi gỡ cài đặt). |
| **Windows HDR / Auto-HDR** | Hỗ trợ đầy đủ *(Tự động WGC)* | Tự nhận diện HDR qua DXGI (`IDXGIOutput6`), chụp WGC 16-bit float kèm tone-map, tự lùi về GDI `SRCCOPY` trên SDR. |
| **Tỷ lệ màn / DPI / Tay cầm / Xoay Minimap** | Hỗ trợ đầy đủ | Hỗ trợ `16:9`, `16:10`, `21:9`, `4:3`, DPI `100%–200%`, Phím/Chuột & Tay cầm (XInput + HID), khóa hướng Bắc & xoay theo góc nhìn. |

- **Đổi phím NVIDIA Overlay:** Chỉ thay đổi khi bạn bấm xác nhận trong Popup, luôn sao lưu tự động để hoàn tác 1 chạm.
- **Phạm vi & Giấy phép:** Hỗ trợ Genshin Impact PC trên Windows 10/11 64-bit (Linux: thử nghiệm, xem [docs/linux.md](docs/linux.md)); phát hành theo [Giấy phép MIT](LICENSE) nguyên trạng (**AS IS**).

```text
+----------------------------------+          localhost:8765 (HTTP)         +-----------------------------------------+
|  Genshin-Helper Thuần Rust (x64) | <====================================> | Chrome / Edge / Brave / Firefox (140+)  |
|  GenshinHelper.exe (0 DLL ngoài) |  Ring buffer /poll?since=<seq> lossless|  Extension (MV3 + Firefox .xpi đã ký)   |
|  - Chụp WGC HDR / GDI SRCCOPY    |                                        |  - HoYoLAB/Miyoushe/AppSample/Kongying  |
|  - Định vị Map M & Minimap Rust  |        Native Messaging (stdio)        |  - Đồng bộ tiến độ 12 chiều & Hoàn tác  |
|  - Mini-HUD, Live Radar & Map M  | <------------------------------------> |  - Đồng bộ nền không giảm nhịp & Export |
|  - Cache cục bộ (%LOCALAPPDATA%) |   GenshinHelperHost.exe (ID cố định)   +-----------------------------------------+
+----------------------------------+
```

- **Cộng đồng (Discord):** [Tham gia Server Discord](https://discord.gg/DdA4qyvqH3)
- **Tài liệu:** [extension/README.md](extension/README.md) · [CONTRIBUTING.md](CONTRIBUTING.md) · [SECURITY.md](SECURITY.md) · [CODE_SIGNING_POLICY.md](CODE_SIGNING_POLICY.md) · [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)

</details>

---

<a id="ủng-hộ-tác-giả-donate"></a>

## Ủng hộ tác giả (Donate)

Genshin-Helper **miễn phí 100%, mã nguồn mở và không quảng cáo**. Mọi tính năng đều mở cho tất cả mọi người, dù có ủng hộ hay không. Nếu thấy phần mềm hữu ích, bạn có thể mời mình một ly cà phê để ủng hộ công sức lập trình và bảo trì. Khoản ủng hộ hoàn toàn tự nguyện, không phải tiền mua phần mềm hay nội dung của Genshin Impact:

| Ủng hộ Quốc tế | Ủng hộ tại Việt Nam (MoMo / VietQR) |
| :---: | :---: |
| <a href="https://ko-fi.com/minmories"><img src="https://img.shields.io/badge/Support%20on%20Ko--fi-minmories-FF5E5B?style=for-the-badge&logo=kofi&logoColor=white" alt="Ủng hộ qua Ko-fi" /></a><br/><br/><strong>Ko-fi:</strong> <https://ko-fi.com/minmories><br/><strong>GitHub Sponsors:</strong> <code>@tuanminh26596</code> <em>(đang chờ duyệt)</em><br/><strong>Discord:</strong> <https://discord.gg/DdA4qyvqH3><br/><br/><sub>Hoàn toàn tự nguyện — cảm ơn bạn đã đồng hành cùng dự án!</sub> | <img src="assets/donate/momo_qr.jpg" alt="QR MoMo ủng hộ Genshin-Helper" width="180" /><br/><sub>Quét bằng MoMo hoặc app ngân hàng (VietQR)</sub> |
