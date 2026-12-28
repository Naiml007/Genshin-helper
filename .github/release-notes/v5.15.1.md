## Genshin-Helper v5.15.1 — Live Minimap Fixes on Snowy Maps, AppSample Import & Smoother Pin Sync

> **100% Passive Computer Vision · Pure Rust (`0` External DLLs, `~9.7 MB` Setup EXE) · Windows 10/11 64-bit**
> **Illustrated Encyclopedia:** [English Guide](https://tuanminh26596.github.io/Genshin-helper/?lang=en) · [Tiếng Việt](https://tuanminh26596.github.io/Genshin-helper/?lang=vi) · [日本語](https://tuanminh26596.github.io/Genshin-helper/?lang=ja) · [Русский](https://tuanminh26596.github.io/Genshin-helper/?lang=ru) · [简体中文](https://tuanminh26596.github.io/Genshin-helper/?lang=zh-hans)
> **Discord Community (Support, Bugs & Early Updates):** https://discord.gg/DdA4qyvqH3

After installing, open your browser's extensions page (`chrome://extensions`, `edge://extensions`, or `brave://extensions`) and press **Reload (↻)** on Genshin Helper (once per browser profile) so the extension picks up `v5.15.1`. On **Firefox 140+**, install `GenshinHelper-Firefox-v5.15.1.xpi` directly (or update from `v5.15.0`).

---

### English

**🛠️ Bug Fixes**
- **Live Minimap & Radar Disappearing:** Fixed the Live Minimap and Radar turning off on snowy or icy Snezhnaya terrain or when the top-left Paimon icon is hidden (during story quests or with UI mods). The app also stops saving background scenery as the Paimon icon while standing still, recovers automatically if the saved Paimon snapshot gets corrupted, stops switching to the controller layout while playing with keyboard & mouse, and keeps the Radar steady through brief frame hiccups.
- **AppSample Progress Import & Cross-Map Sync:** Fixed AppSample failing to recognize your signed-in account after their recent website update. Syncing now covers pins across all maps (even maps not currently open), waits for your existing marks to finish loading before changing anything, and **Undo** now unmarks only the pins newly added by that sync.
- **HoYoLAB Pin Loading on Unstable Connections:** Map pin lists now download in a smaller compressed format, retry automatically on dropped requests, and fall back to previously saved map data so slow or flaky internet stops interrupting map sync or progress import.
- **Cleaner Chrome, Edge & Brave Extension Setup:** Removed the extra warning shown when loading the extension in Chrome, Edge, or Brave. Firefox keeps its own `.xpi` package as before.

---

### Tiếng Việt

Sau khi cài đặt, hãy mở trang tiện ích của trình duyệt (`chrome://extensions`, `edge://extensions`, hoặc `brave://extensions`) và bấm **Tải lại (↻)** cho Genshin Helper (mỗi profile trình duyệt một lần) để tiện ích lên `v5.15.1`. Trên **Firefox 140+**, cài trực tiếp file `GenshinHelper-Firefox-v5.15.1.xpi` (hoặc cập nhật từ `v5.15.0`).

**🛠️ Sửa lỗi**
- **Minimap Sống & Radar Tự Biến Mất:** Khắc phục lỗi Minimap sống và Radar tự tắt trên nền tuyết băng Snezhnaya hoặc khi icon Paimon góc trên-trái bị ẩn (lúc làm nhiệm vụ cốt truyện hoặc dùng mod giao diện). App cũng không còn chụp nhầm cảnh nền làm icon Paimon khi đứng yên, tự phục hồi nếu ảnh lưu Paimon bị hỏng, không còn tự nhảy sang bố cục tay cầm khi chơi bằng bàn phím & chuột, và giữ Radar ổn định khi khung hình khựng nhẹ.
- **Nhập Tiến Độ AppSample & Đồng Bộ Đa Bản Đồ:** Khắc phục lỗi AppSample không nhận ra tài khoản đang đăng nhập sau đợt cập nhật gần đây của trang. Giờ việc đồng bộ hỗ trợ ghim trên tất cả các bản đồ (kể cả bản đồ không đang mở), chờ tải xong các dấu hiện có trước khi thay đổi, và nút **Hoàn tác** chỉ bỏ đánh dấu đúng những ghim vừa được thêm mới.
- **Tải Ghim HoYoLAB Khi Mạng Chập Chờn:** Danh sách ghim giờ được tải gọn hơn, tự thử lại khi rớt mạng và dùng lại dữ liệu bản đồ đã lưu trước đó để mạng chậm hay không ổn định không còn làm gián đoạn việc đồng bộ hay nhập tiến độ.
- **Cài Tiện Ích Gọn Hơn Trên Chrome, Edge & Brave:** Bỏ cảnh báo dư thừa khi nạp tiện ích trên Chrome, Edge hoặc Brave. Firefox vẫn dùng gói `.xpi` riêng như trước.

---

**Full Changelog**: https://github.com/tuanminh26596/Genshin-helper/compare/v5.15.0...v5.15.1
