# Genshin Helper — Browser Extension Control Center (MV3, v5.17.0)

*Bilingual Guide: **English** below · **Tiếng Việt** further down.*

---

## English

Manifest V3 extension (`VI | EN | JA | RU | 简`) for **Google Chrome**, **Microsoft Edge**, **Brave**, and **Firefox** (`140+` signed `.xpi`). Acts as the Control Center, **Route Center**, **1-Tap Paimon.moe Wish Importer**, **12-Way Cross-Map Progress Importer** (`HoYoLAB ↔ Miyoushe ↔ AppSample ↔ Kongying`), and live bridge across **HoYoLAB Interactive Map**, **Miyoushe Map**, **AppSample Genshin Map**, and **Kongying Tavern v3**:

- **Zero-Clutter Map Surface:** All controls (including the **Start with Windows** toggle in Tab 2 synced with Built-in World Map Settings, paired with a clean 5-item System Tray), a language dropdown, auto-saving keyboard + controller hotkey customization, Route Center (16 auto-TSP Oculi/Offering packs, expanded BetterGI catalogs, character-name search, pagination, smart `12h/24h/48h/72h` respawn, export of all your own HoYoLAB / Miyoushe / AppSample pins as `.ghpins.json`), 1-tap Paimon.moe wish import, 12-way cross-map importer (plus browser-local Overwolf Travel Guide `.ldb`/`.log`/`.json` import), and diagnostics live inside the **Extension Popup**. Only the dual-rotation player arrow, 4-corner target reticle, in-panel Focus Mode stars (`★`), manual location controls, auto-fading mini-toasts, and diagnostic modal render over the map.
- **Zero-Throttle Background Sync:** `/poll?since=<seq>` runs inside the MV3 background context (`background.js`; a Service Worker in Chromium and a non-persistent event page in Firefox), keeping position sync and Mini-HUD updates responsive even when the browser tab is hidden behind the game.
- **Video Follow-Play (Experimental, off by default):** On YouTube and Bilibili video pages (optional site access, asked for when you turn it on) `video_follow.js` sends only the small minimap crop of the playing video to the local app, which finds the guide's position and pauses or resumes the video. The floating in-game video window uses Chromium's `tabCapture` permission to keep the video tab playing smoothly behind the game; nothing is recorded or sent anywhere. Chrome therefore lists "Read and change all your data on all websites" on the extension's details page. The Firefox build has no `tabCapture`.
- **Power Badge States:**
  - `ON` (Green): Desktop engine active.
  - `ZZZ` (Amber): Engine paused in Standby (0% CPU); click **ON** in Popup to resume immediately.
  - `OFF` (Red): Desktop App exited; click **ON** in Popup to wake automatically via Native Messaging (`com.genshinhelper.host` — pre-registered by the Windows Setup Installer for Chrome, Edge, Brave, and Firefox, or via `scripts/register_dev_native_host.ps1` for dev builds).
- **Off-Store Installation on Chrome / Edge / Brave (`extension/`):**
  1. Open `chrome://extensions` (or `edge://extensions` / `brave://extensions`).
  2. Enable **Developer mode**, click **Load unpacked**, and select the **`extension/` folder itself** (default `C:\Program Files\Genshin Helper\extension`; pinned Extension ID: `nfkijdoblmphmdljfogooajhbldkeojh`). Do **not** pick an individual file inside it.
  3. Pin the **Genshin Helper cat icon** to your toolbar and refresh any open interactive map tabs (`F5`).

### Firefox (`140+`)

1. **Recommended (Permanent Signed `.xpi`):** Download `GenshinHelper-Firefox-v5.17.0.xpi` from [GitHub Releases](https://github.com/tuanminh26596/Genshin-helper/releases/latest) and drag it onto Firefox (or open `about:addons` → gear icon → **Install Add-on From File...**). The Windows Setup Installer already registers `com.genshinhelper.host` for Firefox (`genshin-helper@tuanminh26596.github.io`), so the Popup **ON/OFF** button works out of the box.
2. **Temporary Dev Fallback (`128+`):** Run `python scripts/build_firefox_xpi.py --stage-dir scratch/firefox-stage`, then open `about:debugging#/runtime/this-firefox`, click **Load Temporary Add-on**, and select `scratch/firefox-stage/manifest.json`.
3. Open HoYoLAB, Miyoushe, AppSample, or Kongying Tavern and pin the extension to your toolbar.

Firefox MV3 treats `host_permissions` as optional. After loading, check the add-on's permissions and allow access to the map sites if sync does not start. `activeTab` is used only for diagnostic viewport capture.

The Firefox add-on ID is `genshin-helper@tuanminh26596.github.io` (declared in `browser_specific_settings.gecko.id`). `extension/manifest.json` stays Chromium-clean (`background.service_worker` only, with no Chromium manifest warnings), and `scripts/build_firefox_xpi.py` generates Firefox's `background.scripts` manifest when staging or packaging the `.xpi`.

---

## Tiếng Việt

Tiện ích mở rộng Manifest V3 (`VI | EN | JA | RU | 简`) cho **Google Chrome**, **Microsoft Edge**, **Brave** và **Firefox** (`140+` bản `.xpi` đã ký), đóng vai trò trung tâm điều khiển (**Control Center**), **Trung tâm Tuyến đường**, **Nhập Cầu Nguyện Paimon.moe 1 chạm**, **Đồng bộ tiến độ 12 chiều** (`HoYoLAB ↔ Miyoushe ↔ AppSample ↔ Kongying`) và cầu nối trực tiếp cho **HoYoLAB Interactive Map**, **Miyoushe Map**, **AppSample Genshin Map** & **Kongying Tavern v3**:

- **Bề mặt bản đồ sạch 100%:** Toàn bộ công tắc (gồm **Khởi động cùng Windows** ở Tab 2 đồng bộ với Cài đặt Bản đồ lớn, song hành cùng Khay hệ thống gọn 5 mục), menu thả xuống để chọn ngôn ngữ, phím tắt bàn phím + tay cầm tự động lưu, Trung tâm Tuyến (16 gói Thần Đồng/hiến tế tự sắp đường ngắn nhất, kho BetterGI mở rộng, tìm theo tên nhân vật, phân trang, hồi sinh thông minh `12h/24h/48h/72h`), nhập Cầu Nguyện Paimon.moe, công cụ đồng bộ 12 chiều (gồm nhập Overwolf Travel Guide `.ldb`/`.log`/`.json` ngay trên trình duyệt) và chẩn đoán đều nằm gọn trong **Extension Popup**. Trên mặt bản đồ chỉ hiện mũi tên nhân vật, khung tâm, nút sao **Focus Mode (`★`)** trong bảng lọc, công cụ đặt vị trí thủ công và thông báo nhỏ tự ẩn.
- **Chạy ngầm không giảm nhịp:** Vòng lặp `/poll?since=<seq>` chạy trong background MV3 (`background.js`; Service Worker trên Chromium và event page trên Firefox), nên vẫn đồng bộ tức thời ngay cả khi tab bản đồ bị cửa sổ game che khuất trên 1 màn hình.
- **Các trạng thái nguồn trên thanh công cụ:**
  - `ON` (Xanh lá): Desktop Engine đang chạy bình thường.
  - `ZZZ` (Vàng hổ phách): Đang tạm nghỉ Standby (0% CPU) — bấm **BẬT** trong Popup để bật lại tức thì.
  - `OFF` (Đỏ): Desktop App đã thoát hẳn — bấm **BẬT** để tự khởi chạy qua Native Messaging (`com.genshinhelper.host`, được bộ cài Windows đăng ký sẵn cho cả Chrome, Edge, Brave và Firefox, hoặc qua `scripts/register_dev_native_host.ps1`).
- **Cài đặt trên Chrome / Edge / Brave (`extension/`):**
  1. Mở `chrome://extensions` (hoặc `edge://extensions` / `brave://extensions`).
  2. Bật **Developer mode** → nhấn **Load unpacked** → chọn đúng **thư mục `extension/`** (mặc định `C:\Program Files\Genshin Helper\extension`; giữ nguyên ID cố định `nfkijdoblmphmdljfogooajhbldkeojh`). Không chọn file lẻ bên trong.
  3. Ghim **biểu tượng chú mèo Genshin Helper** lên thanh công cụ và bấm **F5** tải lại các tab bản đồ đang mở.

### Firefox (`140+`)

1. **Khuyên dùng (Bản `.xpi` đã ký cài cố định):** Tải `GenshinHelper-Firefox-v5.17.0.xpi` từ [GitHub Releases](https://github.com/tuanminh26596/Genshin-helper/releases/latest) rồi kéo thả vào Firefox (hoặc mở `about:addons` → biểu tượng bánh răng → **Install Add-on From File...**). Bộ cài Windows đã đăng ký sẵn Native Messaging (`com.genshinhelper.host`) cho Firefox (`genshin-helper@tuanminh26596.github.io`), nên nút **BẬT/TẮT** trong Popup hoạt động ngay.
2. **Nạp tạm để test/dev (`128+`):** Chạy `python scripts/build_firefox_xpi.py --stage-dir scratch/firefox-stage`, rồi mở `about:debugging#/runtime/this-firefox`, chọn **Load Temporary Add-on** và trỏ tới `scratch/firefox-stage/manifest.json`.
3. Mở HoYoLAB, Miyoushe, AppSample hoặc Kongying Tavern và ghim extension lên thanh công cụ.

Firefox MV3 xem `host_permissions` là tùy chọn. Sau khi tải extension, kiểm tra quyền của add-on và cho phép truy cập các trang bản đồ nếu đồng bộ không tự chạy. `activeTab` chỉ dùng để chụp viewport chẩn đoán.

Firefox dùng add-on ID `genshin-helper@tuanminh26596.github.io` (khai báo trong `browser_specific_settings.gecko.id`). `extension/manifest.json` giữ sạch cho Chromium (chỉ khai báo `background.service_worker`, không hiện cảnh báo trên Chrome/Edge), còn `scripts/build_firefox_xpi.py` tự tạo `background.scripts` cho Firefox khi đóng gói `.xpi` hoặc xuất thư mục nạp tạm.
