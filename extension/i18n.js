(function (globalScope) {
  'use strict';

  const PINNED_EXT_ID = 'nfkijdoblmphmdljfogooajhbldkeojh';
  // Language source of truth: chrome.storage.local[gh_lang], written ONLY when the user picks
  // VI | EN | JA | RU | ZH-HANS (popup toggle, or a language change pushed by the desktop app). Without it
  // the desktop app's language applies, then the browser's. localStorage[gh_lang_cache] (popup
  // and HoYoLAB page) is only a start-up cache and never counts as a preference.
  const STORAGE_KEY_LANG = 'gh_lang';
  const STORAGE_KEY_LANG_CACHE = 'gh_lang_cache';
  // Pre-5.5.0-r6 localStorage key: it also held browser-detected defaults marked as explicit
  // (which pinned the HoYoLAB page to English over the app's Vietnamese); dropped on load.
  const LEGACY_LOCAL_KEY_LANG = 'gh_lang';
  const STORAGE_KEY_COMPACT = 'gh_compact_ui';
  const SUPPORTED_LANGS = ['vi', 'en', 'ja', 'ru', 'zh-hans'];
  const DEFAULT_LANG = 'en';

  function normalizeLang(raw) {
    if (!raw || typeof raw !== 'string') return null;
    const cleaned = raw.trim().toLowerCase().replace(/_/g, '-');
    if (!cleaned || cleaned === 'auto' || cleaned === 'system' || cleaned === 'default') {
      return null;
    }
    if (cleaned === 'vi' || cleaned.startsWith('vi-') || cleaned.startsWith('vietnamese')) {
      return 'vi';
    }
    if (cleaned === 'ja' || cleaned.startsWith('ja-') || cleaned === 'jp' || cleaned.startsWith('japanese')) {
      return 'ja';
    }
    if (cleaned === 'ru' || cleaned.startsWith('ru-') || cleaned.startsWith('russian')) {
      return 'ru';
    }
    // Simplified Chinese only: zh-TW / zh-HK / zh-Hant are Traditional and must not match.
    if (/^(zh|chs|chinese|zh-(hans|chs|cn|sg|my)(-.*)?)$/.test(cleaned)) {
      return 'zh-hans';
    }
    if (cleaned === 'en' || cleaned.startsWith('en-') || cleaned.startsWith('english')) {
      return 'en';
    }
    return null;
  }

  function detectBrowserLang() {
    try {
      if (typeof navigator !== 'undefined') {
        const list = Array.isArray(navigator.languages) && navigator.languages.length > 0
          ? navigator.languages
          : [navigator.language || ''];
        for (const item of list) {
          const norm = normalizeLang(item);
          if (norm) return norm;
        }
      }
    } catch (e) {}
    return DEFAULT_LANG;
  }

  function resolveLanguage(setting) {
    const explicit = normalizeLang(setting);
    if (explicit) return explicit;
    return detectBrowserLang();
  }

  function interpolate(template, params) {
    if (!params || typeof params !== 'object') return template;
    return String(template).replace(/\{(\w+)\}/g, (match, name) => {
      if (Object.prototype.hasOwnProperty.call(params, name) && params[name] !== undefined && params[name] !== null) {
        return String(params[name]);
      }
      return match;
    });
  }

  function initBundleMap(initialBundles) {
    const out = {};
    for (const lang of SUPPORTED_LANGS) {
      out[lang] = (initialBundles && initialBundles[lang] && typeof initialBundles[lang] === 'object')
        ? { ...initialBundles[lang] }
        : {};
    }
    return out;
  }

  function hasAnyBundleEntries(bundleMap) {
    return Boolean(
      bundleMap && SUPPORTED_LANGS.some((lang) => Object.keys(bundleMap[lang] || {}).length > 0)
    );
  }

  function createI18n(initialBundles, initialLang, sharedListeners) {
    let bundles = initBundleMap(initialBundles);
    let currentLang = resolveLanguage(initialLang);
    let ready = hasAnyBundleEntries(bundles);
    // A shared Set lets listeners survive a re-run of this script (see the MAIN-world core below).
    const listeners = sharedListeners instanceof Set ? sharedListeners : new Set();

    function notify() {
      for (const fn of Array.from(listeners)) {
        try {
          fn(currentLang);
        } catch (e) {}
      }
    }

    function setBundles(nextBundles) {
      if (!nextBundles || typeof nextBundles !== 'object') return;
      for (const lang of SUPPORTED_LANGS) {
        if (nextBundles[lang] && typeof nextBundles[lang] === 'object') {
          bundles[lang] = { ...nextBundles[lang] };
        }
      }
      ready = hasAnyBundleEntries(bundles);
      notify();
    }

    function t(key, params, overrideLang) {
      if (typeof key !== 'string') return String(key);
      const lang = overrideLang ? resolveLanguage(overrideLang) : currentLang;
      const primary = bundles[lang] || {};
      const fallback = bundles[DEFAULT_LANG] || {};

      let val = primary[key];
      if (typeof val !== 'string' || val.trim() === '') {
        val = fallback[key];
      }
      if (typeof val !== 'string' || val.trim() === '') {
        val = key;
      }
      return interpolate(val, params);
    }

    function getLang() {
      return currentLang;
    }

    function setLangSync(nextLang) {
      const resolved = resolveLanguage(nextLang);
      const changed = resolved !== currentLang;
      currentLang = resolved;
      if (changed) notify();
      return currentLang;
    }

    function applyDom(root) {
      if (!ready) return;
      const target = root || (typeof document !== 'undefined' ? document : null);
      if (!target || typeof target.querySelectorAll !== 'function') return;

      const textEls = target.querySelectorAll('[data-i18n]');
      for (const el of textEls) {
        const key = el.getAttribute('data-i18n');
        if (key) {
          el.textContent = t(key);
        }
      }
      const titleEls = target.querySelectorAll('[data-i18n-title]');
      for (const el of titleEls) {
        const key = el.getAttribute('data-i18n-title');
        if (key) {
          el.setAttribute('title', t(key));
        }
      }
      const placeholderEls = target.querySelectorAll('[data-i18n-placeholder]');
      for (const el of placeholderEls) {
        const key = el.getAttribute('data-i18n-placeholder');
        if (key) {
          el.setAttribute('placeholder', t(key));
        }
      }
      const ariaEls = target.querySelectorAll('[data-i18n-aria-label]');
      for (const el of ariaEls) {
        const key = el.getAttribute('data-i18n-aria-label');
        if (key) {
          el.setAttribute('aria-label', t(key));
        }
      }
    }

    function onChange(fn) {
      if (typeof fn !== 'function') return () => {};
      listeners.add(fn);
      return () => listeners.delete(fn);
    }

    return {
      resolveLanguage,
      normalizeLang,
      setBundles,
      t,
      getLang,
      setLangSync,
      applyDom,
      onChange,
      isReady: () => ready
    };
  }

  const EMBEDDED_PAGE_BUNDLES = {
    "vi": {
      "page.area.fallback": "Vùng {id}",
      "page.area.switched": "🗺️ Tự động chuyển khu vực sang: [{name}]!",
      "page.autosync.off": "⏸️ Tự đồng bộ Map (M): TẮT",
      "page.autosync.on": "⚡ Tự đồng bộ Map (M): BẬT",
      "page.compact.disabled": "✨ Giao diện {site} gọn: TẮT",
      "page.compact.enabled": "✨ Giao diện {site} gọn: BẬT",
      "page.diag.captured_ok": "📸 Đã chụp chẩn đoán: [{folder}]! Hãy nhập ghi chú lỗi vào hộp thoại.",
      "page.diag.captured_warn": "📸 Đã chụp chẩn đoán: [{folder}]! {reason}",
      "page.diag.modal.badge_ok": "Đã định vị tọa độ",
      "page.diag.modal.badge_warn": "Chưa đủ mốc / Ngoại màn hình",
      "page.diag.modal.bundle_prefix": "Bundle: {folder}",
      "page.diag.modal.close": "Đóng",
      "page.diag.modal.copied_discord": "Đã chép mẫu Discord — mở ticket kín tại #report-a-bug rồi kéo .zip và dán vào.",
      "page.diag.modal.copy_discord": "Chép mẫu Discord",
      "page.diag.modal.discord_footer": "Đính kèm file {zip} (đã ẩn UID & thông tin cá nhân)",
      "page.diag.modal.discord_hint": "Ảnh & log đã lưu sẵn vào thư mục (chưa nén .zip để tránh thừa). Bấm \"Lưu ghi chú\" để ghi nhanh, hoặc \"Lưu & Mở .zip\" khi muốn xuất gói gửi Discord.",
      "page.diag.modal.folder_error": "Không thể mở thư mục (kiểm tra Desktop App đang chạy).",
      "page.diag.modal.folder_opened": "Đã mở thư mục trên Windows Explorer.",
      "page.diag.modal.offline_error": "Không thể kết nối server desktop (127.0.0.1:8765)!",
      "page.diag.modal.open_discord": "Mở #report-a-bug",
      "page.diag.modal.open_folder": "Mở thư mục",
      "page.diag.modal.placeholder": "Nhập ghi chú lỗi cụ thể tại đây (vd: kéo map sang Fontaine nhưng browser vẫn nhảy theo)...",
      "page.diag.modal.save": "Lưu & Mở .zip",
      "page.diag.modal.save_error": "Không lưu được ghi chú.",
      "page.diag.modal.save_only": "Lưu ghi chú",
      "page.diag.modal.saved_inline": "Đã nén {zip}, mở thư mục chứa file & chép sẵn mẫu Discord!",
      "page.diag.modal.saved_only_inline": "Đã lưu ghi chú vào {folder}/05_user_note.txt (không tạo .zip).",
      "page.diag.modal.saved_toast": "📝 Đã lưu ghi chú lỗi vào [{folder}]/05_user_note.txt",
      "page.diag.modal.saving": "Đang lưu...",
      "page.diag.modal.shortcut_hint": "Ctrl + Enter: lưu ghi chú nhanh • Esc: đóng (ảnh & log đã lưu)",
      "page.diag.modal.skip": "Đóng (đã lưu)",
      "page.diag.modal.title": "📸 Chụp Chẩn Đoán Thành Công",
      "page.diag.tag.no_cave_img": "[Web không hiện ảnh hang]",
      "page.diag.tag.other": "[Khác]",
      "page.diag.tag.panning_no_arrow": "[Đang kéo map / Không có mũi tên]",
      "page.diag.tag.wrong_floor": "[Sai phân tầng]",
      "page.diag.tag.wrong_pos": "[Sai vị trí]",
      "page.engine.resumed": "⚡ Server đã hoạt động trở lại!",
      "page.engine.standby": "💤 Server đang tạm nghỉ (Standby — 0% CPU)",
      "page.export.done": "✅ Đã xuất [{format}]: {matched} khớp • {unmatched} chưa khớp • {missing} thiếu metadata",
      "page.export.error": "❌ Lỗi xuất ghim: {error}",
      "page.export.err_download_blocked": "Trình duyệt không thể bắt đầu tải xuống file xuất.",
      "page.export.err_format_unavailable": "Định dạng xuất [{format}] không được hỗ trợ cho bản đồ này.",
      "page.export.err_kongying_offline": "Không thể tải danh mục Kongying Tavern (mất mạng hoặc máy chủ bận). Chưa tạo file trống.",
      "page.export.fetching": "📦 Đang tải đầy đủ danh sách điểm & ghim {site} ({format})...",
      "page.export.login_required": "⚠️ Bạn cần đăng nhập tài khoản {site} trên trang Map để xuất ghim.",
      "page.hotkey.updated": "⚙️ Phím tắt [{action}] đã đổi thành: [{name}]",
      "page.layer.activated_floor": "✅ Đã kích hoạt phân tầng: [{label}]!",
      "page.layer.activating": "🗺️ Đang kích hoạt [Thám Hiểm Phân Tầng]...",
      "page.layer.default_underground": "Tầng ngầm",
      "page.layer.enter_explore": "🗺️ Tự động mở thám hiểm phân tầng: [{label}]!",
      "page.layer.exit_surface": "🌤️ Đã tự động thoát phân tầng về mặt đất!",
      "page.layer.floor_fallback": "Tầng {idx}",
      "page.layer.layered_label": "Phân tầng",
      "page.layer.selected_floor": "✅ Đã chọn tầng phân tầng: [{label}]!",
      "page.layer.surface_label": "Mặt đất",
      "page.layer.switch_floor": "🗺️ Chuyển tầng phân tầng: [{label}]!",
      "page.manual.banner_pick": "📍 Chọn tầng trên bản đồ rồi bấm vào vị trí nhân vật (Esc để hủy)",
      "page.manual.btn_cancel": "Hủy chọn",
      "page.manual.btn_set": "Đặt vị trí",
      "page.manual.btn_set_title": "Bấm rồi chọn một điểm trên bản đồ để đặt lại vị trí & tầng (hoặc Shift + Chuột phải)",
      "page.manual.ctx_set_here": "📍 Đặt vị trí ở đây ({layer})",
      "page.manual.ctx_set_lock": "🔒 Đặt vị trí & khóa tầng ({layer})",
      "page.manual.ctx_unlock": "🔓 Mở khóa tầng thủ công",
      "page.manual.lock_floor": "Khóa tầng",
      "page.manual.toast_failed": "❌ Không thể đặt vị trí thủ công — kiểm tra ứng dụng desktop",
      "page.manual.toast_set": "📍 Đã đặt vị trí thủ công ({layer})",
      "page.manual.toast_set_locked": "🔒 Đã đặt vị trí & khóa tầng ({layer})",
      "page.manual.toast_unlocked": "🔓 Đã mở khóa tầng — bật lại tự động nhận diện",
      "page.manual.unlock_floor_title": "Mở khóa tầng thủ công (bật lại tự động nhận diện tầng)",
      "page.marker.title": "Người chơi ({lat}, {lng}){floor}",
      "page.nav.lock_pill_cancel": "Hủy",
      "page.nav.marked": "Đã ghim từ trong game: {name}",
      "page.nav.marked_direct": "Đã ghim trực tiếp lên {site}: {name} (không cần bật bộ lọc)",
      "page.nav.navigate_btn": "Dẫn đường",
      "page.nav.navigate_err": "Không thể khóa mục tiêu — kiểm tra Desktop App đang chạy.",
      "page.nav.navigate_locked": "🧭 Đang dẫn đường tới: {name}",
      "page.nav.navigate_title": "Khóa mục tiêu ghim này trên Mini-HUD & quay lại game",
      "page.nav.pin_not_found": "Không tìm thấy ghim \"{name}\" trên bản đồ web — hãy bật bộ lọc loại ghim này.",
      "page.nav.route_local_login": "Đã hoàn thành điểm tuyến \"{name}\" trên app (chưa đăng nhập {site}).",
      "page.nav.route_local_only": "Đã hoàn thành điểm tuyến \"{name}\" trên app (ghim tùy chỉnh/cục bộ).",
      "page.nav.unlock_btn": "Hủy dẫn đường",
      "page.nav.unlock_title": "Hủy khóa dẫn đường cho ghim này",
      "page.nav.unlocked": "Đã hủy khóa dẫn đường.",
      "page.nav.unmarked": "Đã bỏ ghim từ trong game: {name}",
      "page.local_sync.adopt_offline_btn": "Đồng bộ {count} ghim",
      "page.local_sync.adopt_offline_discard_btn": "Bỏ qua",
      "page.local_sync.adopt_offline_prompt": "Có {count} ghim đã đánh dấu cục bộ khi chưa mở trình duyệt. Bạn có muốn đồng bộ lên tài khoản {provider} này?",
      "page.local_sync.confirm_btn": "Đồng bộ {count} ghim",
      "page.local_sync.confirm_large": "Có {count} thay đổi chờ đồng bộ lên {provider}. Bấm xác nhận để tiếp tục.",
      "page.local_sync.dismiss_btn": "Để sau",
      "page.local_sync.login_required": "Có {count} thay đổi chờ đồng bộ lên {provider}. Hãy đăng nhập trên trang này để đồng bộ.",
      "page.local_sync.mismatch_keep_btn": "Giữ chờ",
      "page.local_sync.mismatch_warn": "Phát hiện lệch tài khoản {provider}: {count} thay đổi đang giữ lại cho tài khoản cũ (chưa ghi).",
      "page.local_sync.retry_btn": "Thử lại",
      "page.local_sync.retry_warn": "Chưa đồng bộ xong {count} thay đổi lên {provider}. Sẽ tự thử lại hoặc bấm Thử lại.",
      "page.local_sync.synced_toast": "Đã đồng bộ {count} ghim lên {provider}.",
      "page.local_sync.syncing_progress": "Đang đồng bộ {done}/{total} ghim lên {provider}...",
      "page.local_sync.undo_btn": "Hoàn tác",
      "page.local_sync.undo_failed": "Chưa hoàn tác hết trên {provider} — hãy kiểm tra trực tiếp trên bản đồ.",
      "page.local_sync.undone_toast": "Đã hoàn tác {count} ghim trên {provider}.",
      "page.nav.unmarked_direct": "Đã bỏ ghim trực tiếp trên {site}: {name}",
      "page.route.age_day": "{n}n",
      "page.route.age_hour": "{n}h",
      "page.route.age_min": "{n}p",
      "page.route.captured": "🧭 Đã đồng bộ tuyến Web: {title} ({sections} chặng)",
      "page.route.captured_hint": "🧭 Đã đồng bộ: {title} ({sections} chặng) — Vào game bấm M để xem hướng dẫn",
      "page.route.cleared": "🧹 Đã dừng dẫn đường tuyến.",
      "page.route.drawer_close": "Đóng bảng chặng",
      "page.route.drawer_count": "{enabled}/{total} chặng bật",
      "page.route.drawer_disabled_hint": "Đã tắt {count} chặng (HUD & Radar tự bỏ qua)",
      "page.route.drawer_disabled_tag": "Tắt",
      "page.route.drawer_empty": "Không có chặng nào khớp bộ lọc.",
      "page.route.drawer_export_enabled": "Xuất {count} chặng đã chọn",
      "page.route.drawer_fit_all": "Xem toàn bộ",
      "page.route.drawer_hide_done": "Ẩn đã xong",
      "page.route.drawer_only_active": "Chỉ chặng này",
      "page.route.drawer_open_hint": "Mở bảng chọn chặng trên bản đồ",
      "page.route.drawer_reset_sec_title": "Đặt lại chặng S{sec}",
      "page.route.drawer_search": "Tìm tên chặng...",
      "page.route.drawer_select_all": "Bật hết",
      "page.route.drawer_title": "Danh sách chặng tuyến",
      "page.route.export_btn": "Xuất",
      "page.route.focus_btn": "Xem tuyến",
      "page.route.last_completed_title": "Hoàn thành lần cuối: {time}",
      "page.route.next_sec_title": "Chặng tiếp",
      "page.route.prev_sec_title": "Chặng trước",
      "page.route.reattach_btn": "Về nhân vật",
      "page.route.reattached": "📍 Đã bám lại vị trí nhân vật",
      "page.route.reclick_hint": "🧭 Phát hiện bảng tuyến đang mở — Hãy bấm chọn lại 1 tuyến hoặc tải lại trang để đồng bộ",
      "page.route.reset_all_opt": "Đặt lại toàn bộ ({count} chặng)",
      "page.route.reset_btn": "Đặt lại",
      "page.route.reset_done": "↺ Đã đặt lại tiến độ tuyến về đầu chặng 1!",
      "page.route.reset_section_done": "↺ Đã đặt lại tiến độ chặng S{sec}!",
      "page.route.reset_section_opt": "Đặt lại chặng này (S{sec})",
      "page.route.reset_title": "Đi lại tuyến từ đầu (không đụng ghim đã đánh dấu trên {site})",
      "page.route.section_picker_title": "Chọn nhanh đoạn route",
      "page.route.stop_btn": "Dừng",
      "page.sync.default_pin_title": "Điểm đánh dấu",
      "page.sync.error_toast": "❌ Lỗi: {error}",
      "page.sync.low_landmarks": "⚠️ Không đủ mốc định vị thế giới! (Hãy thu nhỏ hoặc kéo bản đồ thấy rõ mốc dịch chuyển)",
      "page.sync.map_not_found": "❌ Chưa tìm thấy Leaflet Map! Hãy chắc chắn map đã tải xong.",
      "page.sync.map_opened": "✅ Đã mở bản đồ [{name}]! Đang trượt tới vị trí...",
      "page.sync.no_mark_btn": "⚠️ Không thấy nút Ghim trên điểm gần nhất.",
      "page.sync.switching_map": "🔄 Tự động chuyển sang bản đồ [{name}]...",
      "page.sync.synced_pos": "✅ Đã đồng bộ vị trí{floor}!",
      "page.tsp.cleared": "🧹 Đã xóa tuyến đường TSP khỏi bản đồ.",
      "page.tsp.error": "❌ Lỗi lập tuyến TSP: {error}",
      "page.tsp.no_pins": "⚠️ Không có điểm chưa ghim nào hiển thị để lập tuyến TSP.",
      "page.tsp.planned": "🧭 Đã tạo tuyến TSP: {count} điểm ({teleports} lượt dịch chuyển)!",
      "page.tsp.planning": "🧭 Đang tối ưu tuyến đường farm (TSP)...",
      "page.unpin.recenter_btn": "Bám lại vị trí",
      "page.unpin.recenter_title": "Bật lại tự động bám vị trí người chơi",
      "page.unpin.resumed_toast": "🎯 Đã bật lại tự động bám vị trí người chơi",
      "page.focus.tooltip": "Gắn sao để HUD chỉ dẫn đường tới loại này; các loại còn lại dùng Alt+V để rẽ ngang đánh dấu",
      "page.focus.star_add": "Gắn sao ưu tiên loại này cho HUD (các loại khác dùng Alt+V)",
      "page.focus.star_remove": "Bỏ ưu tiên loại này",
      "page.focus.clear_title": "Đang ưu tiên {count} loại ghim — Bấm để bỏ tất cả",
      "page.unpin.toast": "✋ Đã tạm ngưng bám vị trí — Nhấn nút để căn giữa lại"
    },
    "en": {
      "page.area.fallback": "Area {id}",
      "page.area.switched": "🗺️ Auto-switched area to: [{name}]!",
      "page.autosync.off": "⏸️ Auto-Sync Map (M): OFF",
      "page.autosync.on": "⚡ Auto-Sync Map (M): ON",
      "page.compact.disabled": "✨ Compact {site} UI: OFF",
      "page.compact.enabled": "✨ Compact {site} UI: ON",
      "page.diag.captured_ok": "📸 Diagnostic captured: [{folder}]! Enter a bug note in the dialog.",
      "page.diag.captured_warn": "📸 Diagnostic captured: [{folder}]! {reason}",
      "page.diag.modal.badge_ok": "World Coords Locked",
      "page.diag.modal.badge_warn": "Low Landmarks / Off-Screen",
      "page.diag.modal.bundle_prefix": "Bundle: {folder}",
      "page.diag.modal.close": "Close",
      "page.diag.modal.copied_discord": "Discord template copied — open a private ticket in #report-a-bug, drag the .zip and paste.",
      "page.diag.modal.copy_discord": "Copy Discord Form",
      "page.diag.modal.discord_footer": "Attach {zip} (UID & personal data masked)",
      "page.diag.modal.discord_hint": "Screenshots & logs are saved to the folder (no .zip yet). Click \"Save Note\" for a quick note, or \"Save & Open .zip\" when ready to share on Discord.",
      "page.diag.modal.folder_error": "Could not open folder (check if Desktop App is running).",
      "page.diag.modal.folder_opened": "Opened Diagnostics folder in Explorer.",
      "page.diag.modal.offline_error": "Cannot connect to desktop server (127.0.0.1:8765)!",
      "page.diag.modal.open_discord": "Open #report-a-bug",
      "page.diag.modal.open_folder": "Open Folder",
      "page.diag.modal.placeholder": "Describe the issue here (e.g., dragged map to Fontaine but browser snapped back)...",
      "page.diag.modal.save": "Save & Open .zip",
      "page.diag.modal.save_error": "Could not save note.",
      "page.diag.modal.save_only": "Save Note",
      "page.diag.modal.saved_inline": "Packaged {zip}, opened folder & copied Discord template!",
      "page.diag.modal.saved_only_inline": "Saved note to {folder}/05_user_note.txt (no .zip created).",
      "page.diag.modal.saved_toast": "📝 Saved diagnostic note to [{folder}]/05_user_note.txt",
      "page.diag.modal.saving": "Saving...",
      "page.diag.modal.shortcut_hint": "Ctrl + Enter: save note only • Esc: close (capture saved)",
      "page.diag.modal.skip": "Close (saved)",
      "page.diag.modal.title": "📸 Diagnostic Capture Saved",
      "page.diag.tag.no_cave_img": "[Cave Layer Missing]",
      "page.diag.tag.other": "[Other]",
      "page.diag.tag.panning_no_arrow": "[Dragging Map / No Arrow]",
      "page.diag.tag.wrong_floor": "[Wrong Floor]",
      "page.diag.tag.wrong_pos": "[Wrong Position]",
      "page.engine.resumed": "⚡ Server engine resumed!",
      "page.engine.standby": "💤 Server engine paused (Standby — 0% CPU)",
      "page.export.done": "✅ Exported [{format}]: {matched} matched • {unmatched} unmatched • {missing} missing metadata",
      "page.export.error": "❌ Export failed: {error}",
      "page.export.err_download_blocked": "The browser could not start saving the exported file.",
      "page.export.err_format_unavailable": "Quick export format [{format}] is not available for this map.",
      "page.export.err_kongying_offline": "Could not load the Kongying Tavern catalog (offline or server unavailable). No empty file was saved.",
      "page.export.fetching": "📦 Fetching full {site} point list & marks ({format})...",
      "page.export.login_required": "⚠️ Please sign in to {site} on the Map page to export marked pins.",
      "page.hotkey.updated": "⚙️ Hotkey [{action}] updated to: [{name}]",
      "page.layer.activated_floor": "✅ Activated layered floor: [{label}]!",
      "page.layer.activating": "🗺️ Activating [Layered Exploration]...",
      "page.layer.default_underground": "Underground",
      "page.layer.enter_explore": "🗺️ Entered layered exploration: [{label}]!",
      "page.layer.exit_surface": "🌤️ Returned to surface layer!",
      "page.layer.floor_fallback": "Floor {idx}",
      "page.layer.layered_label": "Layered",
      "page.layer.selected_floor": "✅ Selected layered floor: [{label}]!",
      "page.layer.surface_label": "Surface",
      "page.layer.switch_floor": "🗺️ Switched underground floor: [{label}]!",
      "page.manual.banner_pick": "📍 Select floor on the map, then click your character's location (Esc to cancel)",
      "page.manual.btn_cancel": "Cancel",
      "page.manual.btn_set": "Set location",
      "page.manual.btn_set_title": "Click then pick a point on the map to set position & floor (or Shift + Right-Click)",
      "page.manual.ctx_set_here": "📍 Set location here ({layer})",
      "page.manual.ctx_set_lock": "🔒 Set location & lock floor ({layer})",
      "page.manual.ctx_unlock": "🔓 Unlock manual floor",
      "page.manual.lock_floor": "Lock floor",
      "page.manual.toast_failed": "❌ Could not set manual location — check Desktop App",
      "page.manual.toast_set": "📍 Manual position set ({layer})",
      "page.manual.toast_set_locked": "🔒 Position set & floor locked ({layer})",
      "page.manual.toast_unlocked": "🔓 Floor unlocked — auto detection resumed",
      "page.manual.unlock_floor_title": "Unlock manual floor (re-enable auto floor detection)",
      "page.marker.title": "Player ({lat}, {lng}){floor}",
      "page.nav.lock_pill_cancel": "Cancel",
      "page.nav.marked": "Marked from in-game: {name}",
      "page.nav.marked_direct": "Marked directly on {site}: {name} (no filter needed)",
      "page.nav.navigate_btn": "Navigate",
      "page.nav.navigate_err": "Could not lock target — check if Desktop App is running.",
      "page.nav.navigate_locked": "🧭 Navigating to: {name}",
      "page.nav.navigate_title": "Lock this pin on the in-game Mini-HUD & switch back to game",
      "page.nav.pin_not_found": "Pin \"{name}\" not found on the web map — enable this pin category filter.",
      "page.nav.route_local_login": "Completed route stop \"{name}\" in app (not signed in on {site}).",
      "page.nav.route_local_only": "Completed route stop \"{name}\" in app (custom/local stop).",
      "page.nav.unlock_btn": "Cancel Nav",
      "page.nav.unlock_title": "Clear the locked navigation target",
      "page.nav.unlocked": "Navigation target lock cleared.",
      "page.nav.unmarked": "Unmarked from in-game: {name}",
      "page.local_sync.adopt_offline_btn": "Sync {count} pin(s)",
      "page.local_sync.adopt_offline_discard_btn": "Discard",
      "page.local_sync.adopt_offline_prompt": "Found {count} pin(s) marked locally before opening the browser. Sync them to this {provider} account?",
      "page.local_sync.confirm_btn": "Sync {count} pins",
      "page.local_sync.confirm_large": "{count} pending offline changes are ready for {provider}. Confirm to sync them now.",
      "page.local_sync.dismiss_btn": "Later",
      "page.local_sync.login_required": "{count} offline changes are waiting for {provider}. Sign in on this page to sync.",
      "page.local_sync.mismatch_keep_btn": "Keep pending",
      "page.local_sync.mismatch_warn": "{provider} account mismatch: {count} pending changes are kept safely for the previous account.",
      "page.local_sync.retry_btn": "Retry",
      "page.local_sync.retry_warn": "Could not finish syncing {count} changes to {provider}. Retrying soon or click Retry.",
      "page.local_sync.synced_toast": "Synced {count} pins to {provider}.",
      "page.local_sync.syncing_progress": "Syncing {done}/{total} pins to {provider}...",
      "page.local_sync.undo_btn": "Undo",
      "page.local_sync.undo_failed": "Could not fully undo on {provider} — please check the map directly.",
      "page.local_sync.undone_toast": "Undid {count} pins on {provider}.",
      "page.nav.unmarked_direct": "Unmarked directly on {site}: {name}",
      "page.route.age_day": "{n}d",
      "page.route.age_hour": "{n}h",
      "page.route.age_min": "{n}m",
      "page.route.captured": "🧭 Synced Web Route: {title} ({sections} sections)",
      "page.route.captured_hint": "🧭 Synced route: {title} ({sections} sections) — Press M in-game for overlay",
      "page.route.cleared": "🧹 Web route stopped.",
      "page.route.drawer_close": "Close section drawer",
      "page.route.drawer_count": "{enabled}/{total} enabled",
      "page.route.drawer_disabled_hint": "{count} disabled (skipped on HUD & Radar)",
      "page.route.drawer_disabled_tag": "Off",
      "page.route.drawer_empty": "No sections match this filter.",
      "page.route.drawer_export_enabled": "Export {count} selected",
      "page.route.drawer_fit_all": "Fit All",
      "page.route.drawer_hide_done": "Hide Done",
      "page.route.drawer_only_active": "Active Only",
      "page.route.drawer_open_hint": "Toggle route section drawer",
      "page.route.drawer_reset_sec_title": "Reset section S{sec}",
      "page.route.drawer_search": "Filter sections...",
      "page.route.drawer_select_all": "Enable All",
      "page.route.drawer_title": "Route Sections",
      "page.route.export_btn": "Export",
      "page.route.focus_btn": "View Route",
      "page.route.last_completed_title": "Last completed: {time}",
      "page.route.next_sec_title": "Next section",
      "page.route.prev_sec_title": "Previous section",
      "page.route.reattach_btn": "To Player",
      "page.route.reattached": "📍 Re-attached camera to player",
      "page.route.reclick_hint": "🧭 Route drawer already open — Click a route once or reload page to sync",
      "page.route.reset_all_opt": "Reset entire route ({count} sections)",
      "page.route.reset_btn": "Reset",
      "page.route.reset_done": "↺ Route progress reset to section 1!",
      "page.route.reset_section_done": "↺ Reset section S{sec} progress!",
      "page.route.reset_section_opt": "Reset this section (S{sec})",
      "page.route.reset_title": "Restart route from section 1 (does not change {site} marks)",
      "page.route.section_picker_title": "Jump to route section",
      "page.route.stop_btn": "Stop",
      "page.sync.default_pin_title": "Map Pin",
      "page.sync.error_toast": "❌ Error: {error}",
      "page.sync.low_landmarks": "⚠️ Not enough world landmarks! (Zoom out or pan until teleport waypoints are visible)",
      "page.sync.map_not_found": "❌ Leaflet Map not found! Make sure the map has finished loading.",
      "page.sync.map_opened": "✅ Opened map [{name}]! Panning to position...",
      "page.sync.no_mark_btn": "⚠️ Mark button not found on nearest pin.",
      "page.sync.switching_map": "🔄 Auto-switching to map [{name}]...",
      "page.sync.synced_pos": "✅ Synced position{floor}!",
      "page.tsp.cleared": "🧹 Cleared TSP route from map.",
      "page.tsp.error": "❌ TSP route error: {error}",
      "page.tsp.no_pins": "⚠️ No visible uncollected pins available to plan a TSP route.",
      "page.tsp.planned": "🧭 TSP route planned: {count} pins ({teleports} teleports)!",
      "page.tsp.planning": "🧭 Optimizing farming route (TSP)...",
      "page.unpin.recenter_btn": "Re-center",
      "page.unpin.recenter_title": "Resume auto-following player position",
      "page.unpin.resumed_toast": "🎯 Resumed auto-following player position",
      "page.focus.tooltip": "Star categories to keep the HUD focused on them; use Alt+V to quick-mark other visible pins",
      "page.focus.star_add": "Star to focus HUD on this category (use Alt+V for others)",
      "page.focus.star_remove": "Remove HUD focus from this category",
      "page.focus.clear_title": "Focusing {count} categories — Click to clear all",
      "page.unpin.toast": "✋ Auto-follow paused — Click button to re-center"
    },
    "ja": {
      "page.area.fallback": "エリア {id}",
      "page.area.switched": "🗺️ エリアを自動切替: [{name}]",
      "page.autosync.off": "⏸️ 自動マップ同期 (M): OFF",
      "page.autosync.on": "⚡ 自動マップ同期 (M): ON",
      "page.compact.disabled": "✨ {site}簡易UI: OFF",
      "page.compact.enabled": "✨ {site}簡易UI: ON",
      "page.diag.captured_ok": "📸 診断データを取得: [{folder}]。詳細メモを入力してください。",
      "page.diag.captured_warn": "📸 診断データを取得: [{folder}]。{reason}",
      "page.diag.modal.badge_ok": "ワールド座標ロック済",
      "page.diag.modal.badge_warn": "ランドマーク不足 / 画面外",
      "page.diag.modal.bundle_prefix": "フォルダ: {folder}",
      "page.diag.modal.close": "閉じる",
      "page.diag.modal.copied_discord": "定型文をコピーしました — #report-a-bug で非公開チケットを開き、.zip をドロップして貼り付けてください。",
      "page.diag.modal.copy_discord": "Discord定型文コピー",
      "page.diag.modal.discord_footer": "{zip} を添付 (UID・個人情報は消去済)",
      "page.diag.modal.discord_hint": "スクリーンショットとログをフォルダに保存しました (.zipは未作成)。簡易メモは「メモを保存」、Discord共有時は「保存＆.zipを開く」を押してください。",
      "page.diag.modal.folder_error": "フォルダを開けません (デスクトップアプリを起動してください)。",
      "page.diag.modal.folder_opened": "エクスプローラーで診断フォルダを開きました。",
      "page.diag.modal.offline_error": "デスクトップサーバー (127.0.0.1:8765) に接続できません！",
      "page.diag.modal.open_discord": "#report-a-bug を開く",
      "page.diag.modal.open_folder": "フォルダを開く",
      "page.diag.modal.placeholder": "状況を入力 (例: フォンテーヌへドラッグしても元の位置に戻る)...",
      "page.diag.modal.save": "保存＆.zipを開く",
      "page.diag.modal.save_error": "メモを保存できませんでした。",
      "page.diag.modal.save_only": "メモを保存",
      "page.diag.modal.saved_inline": "{zip} を作成し、フォルダ表示＆テンプレートをコピーしました！",
      "page.diag.modal.saved_only_inline": "{folder}/05_user_note.txt にメモを保存しました (.zip未作成)。",
      "page.diag.modal.saved_toast": "📝 診断メモを [{folder}]/05_user_note.txt に保存しました",
      "page.diag.modal.saving": "保存中...",
      "page.diag.modal.shortcut_hint": "Ctrl + Enter: メモのみ保存 • Esc: 閉じる (キャプチャ保存済)",
      "page.diag.modal.skip": "閉じる (保存済)",
      "page.diag.modal.title": "📸 診断キャプチャ保存完了",
      "page.diag.tag.no_cave_img": "[地下画像なし]",
      "page.diag.tag.other": "[その他]",
      "page.diag.tag.panning_no_arrow": "[マップ操作中/矢印なし]",
      "page.diag.tag.wrong_floor": "[階層誤判定]",
      "page.diag.tag.wrong_pos": "[位置ずれ]",
      "page.engine.resumed": "⚡ エンジンを再開しました！",
      "page.engine.standby": "💤 エンジンを待機状態にしました (CPU 0%)",
      "page.export.done": "✅ [{format}] 出力完了: 一致 {matched} • 不一致 {unmatched} • 情報不足 {missing}",
      "page.export.error": "❌ 出力失敗: {error}",
      "page.export.err_download_blocked": "エクスポートしたファイルのダウンロードを開始できませんでした。",
      "page.export.err_format_unavailable": "出力形式 [{format}] はこのマップでは利用できません。",
      "page.export.err_kongying_offline": "Kongying Tavern のカタログを読み込めませんでした（オフラインまたはサーバー応答なし）。空のファイルは保存されていません。",
      "page.export.fetching": "📦 {site}の全ピンと標記状態を取得中 ({format})...",
      "page.export.login_required": "⚠️ 標記済みピンを出力するには{site}マップ側でログインしてください。",
      "page.hotkey.updated": "⚙️ ホットキー [{action}] を変更: [{name}]",
      "page.layer.activated_floor": "✅ 階層別フロアを有効化: [{label}]",
      "page.layer.activating": "🗺️ [階層別マップ] を有効化中...",
      "page.layer.default_underground": "地下",
      "page.layer.enter_explore": "🗺️ 階層別マップへ移行: [{label}]",
      "page.layer.exit_surface": "🌤️ 地上階層へ戻りました！",
      "page.layer.floor_fallback": "第{idx}層",
      "page.layer.layered_label": "階層別",
      "page.layer.selected_floor": "✅ 階層別フロアを選択: [{label}]",
      "page.layer.surface_label": "地上",
      "page.layer.switch_floor": "🗺️ 地下階層を切替: [{label}]",
      "page.manual.banner_pick": "📍 マップで階層を選び、キャラの位置をクリックしてください (Escでキャンセル)",
      "page.manual.btn_cancel": "キャンセル",
      "page.manual.btn_set": "位置設定",
      "page.manual.btn_set_title": "クリック後、マップ上の地点を選んで現在地と階層を設定 (Shift + 右クリックでも可)",
      "page.manual.ctx_set_here": "📍 ここを現在地に設定 ({layer})",
      "page.manual.ctx_set_lock": "🔒 現在地を設定＆階層固定 ({layer})",
      "page.manual.ctx_unlock": "🔓 階層固定を解除",
      "page.manual.lock_floor": "階層を固定",
      "page.manual.toast_failed": "❌ 手動位置を設定できません — デスクトップアプリを確認してください",
      "page.manual.toast_set": "📍 手動位置を設定しました ({layer})",
      "page.manual.toast_set_locked": "🔒 位置設定＆階層を固定しました ({layer})",
      "page.manual.toast_unlocked": "🔓 階層固定を解除 — 自動判定を再開",
      "page.manual.unlock_floor_title": "手動階層の固定を解除 (自動階層判定を再開)",
      "page.marker.title": "現在地 ({lat}, {lng}){floor}",
      "page.nav.lock_pill_cancel": "解除",
      "page.nav.marked": "ゲーム内操作で標記: {name}",
      "page.nav.marked_direct": "{site}上で直接標記: {name} (フィルター不要)",
      "page.nav.navigate_btn": "ここへ誘導",
      "page.nav.navigate_err": "誘導設定に失敗しました — デスクトップアプリが起動中か確認してください。",
      "page.nav.navigate_locked": "🧭 誘導ターゲット設定: {name}",
      "page.nav.navigate_title": "このピンをゲーム内ミニHUDへ固定してゲームに戻る",
      "page.nav.pin_not_found": "Webマップ上でピン「{name}」が見つかりません — 該当カテゴリーのフィルターをONにしてください。",
      "page.nav.route_local_login": "ルート地点「{name}」をアプリ内で完了 ({site}未ログイン)。",
      "page.nav.route_local_only": "ルート地点「{name}」をアプリ内で完了 (ローカル地点)。",
      "page.nav.unlock_btn": "誘導解除",
      "page.nav.unlock_title": "固定中の誘導ターゲットを解除",
      "page.nav.unlocked": "誘導ターゲットの固定を解除しました。",
      "page.nav.unmarked": "ゲーム内操作で標記解除: {name}",
      "page.local_sync.adopt_offline_btn": "{count} 件を同期",
      "page.local_sync.adopt_offline_discard_btn": "破棄",
      "page.local_sync.adopt_offline_prompt": "ブラウザ未接続時にローカルで記録したピンが {count} 件あります。この {provider} アカウントに同期しますか？",
      "page.local_sync.confirm_btn": "{count}件を同期",
      "page.local_sync.confirm_large": "{provider} へ同期待ちのオフライン変更が {count} 件あります。確認して同期してください。",
      "page.local_sync.dismiss_btn": "後で",
      "page.local_sync.login_required": "{provider} への同期待ち変更が {count} 件あります。このページでログインすると同期できます。",
      "page.local_sync.mismatch_keep_btn": "保留のままにする",
      "page.local_sync.mismatch_warn": "{provider} のアカウントが一致しません。以前のアカウントの {count} 件の変更は書き込まずに保護されています。",
      "page.local_sync.retry_btn": "再試行",
      "page.local_sync.retry_warn": "{provider} への {count} 件の同期が完了しませんでした。まもなく再試行するか「再試行」を押してください。",
      "page.local_sync.synced_toast": "{provider} へ {count} 件のピンを同期しました。",
      "page.local_sync.syncing_progress": "{provider} へ同期中 ({done}/{total})...",
      "page.local_sync.undo_btn": "元に戻す",
      "page.local_sync.undo_failed": "{provider} 上ですべて元に戻せませんでした — マップ上で直接確認してください。",
      "page.local_sync.undone_toast": "{provider} の {count} 件のピンを元に戻しました。",
      "page.nav.unmarked_direct": "{site}上で直接標記解除: {name}",
      "page.route.age_day": "{n}日",
      "page.route.age_hour": "{n}時間",
      "page.route.age_min": "{n}分",
      "page.route.captured": "🧭 Webルート同期: {title} (全{sections}区間)",
      "page.route.captured_hint": "🧭 ルート同期: {title} ({sections}区間) — ゲーム内 M キーでオーバーレイ表示",
      "page.route.cleared": "🧹 Webルートを停止しました。",
      "page.route.drawer_close": "区間パネルを閉じる",
      "page.route.drawer_count": "{enabled}/{total} 区間有効",
      "page.route.drawer_disabled_hint": "{count}区間を無効化中 (HUD・レーダーから除外)",
      "page.route.drawer_disabled_tag": "OFF",
      "page.route.drawer_empty": "一致する区間がありません。",
      "page.route.drawer_export_enabled": "選択した{count}区間を書出",
      "page.route.drawer_fit_all": "全体表示",
      "page.route.drawer_hide_done": "完了を隠す",
      "page.route.drawer_only_active": "現在のみ",
      "page.route.drawer_open_hint": "ルート区間パネルを開閉",
      "page.route.drawer_reset_sec_title": "区間 S{sec} をリセット",
      "page.route.drawer_search": "区間名で検索...",
      "page.route.drawer_select_all": "全有効",
      "page.route.drawer_title": "ルート区間一覧",
      "page.route.export_btn": "書出",
      "page.route.focus_btn": "ルート全体",
      "page.route.last_completed_title": "最終完了: {time}",
      "page.route.next_sec_title": "次の区間",
      "page.route.prev_sec_title": "前の区間",
      "page.route.reattach_btn": "現在地へ",
      "page.route.reattached": "📍 カメラを現在地へ再追従しました",
      "page.route.reclick_hint": "🧭 ルート欄が開いています — ルートを1回クリックするか再読込で同期します",
      "page.route.reset_all_opt": "ルート全体をリセット ({count}区間)",
      "page.route.reset_btn": "リセット",
      "page.route.reset_done": "↺ ルート進捗を区間1へリセットしました！",
      "page.route.reset_section_done": "↺ 区間 S{sec} の進捗をリセットしました！",
      "page.route.reset_section_opt": "この区間のみリセット (S{sec})",
      "page.route.reset_title": "ルート進捗を区間1に戻す ({site}の標記は変更しません)",
      "page.route.section_picker_title": "区間を直接選択",
      "page.route.stop_btn": "停止",
      "page.sync.default_pin_title": "マップピン",
      "page.sync.error_toast": "❌ エラー: {error}",
      "page.sync.low_landmarks": "⚠️ ランドマーク不足！ワープポイントが映るまで少し縮小/移動してください",
      "page.sync.map_not_found": "❌ Leafletマップが見つかりません。ページの読み込み完了をお待ちください。",
      "page.sync.map_opened": "✅ マップ [{name}] を開きました！座標へ移動中...",
      "page.sync.no_mark_btn": "⚠️ 最寄りのピンに標記ボタンが見つかりません。",
      "page.sync.switching_map": "🔄 マップを自動切替中: [{name}]...",
      "page.sync.synced_pos": "✅ 座標を同期しました{floor}！",
      "page.tsp.cleared": "🧹 マップからTSPルートを消去しました。",
      "page.tsp.error": "❌ TSPルートエラー: {error}",
      "page.tsp.no_pins": "⚠️ ルート計算できる未標記ピンが表示されていません。",
      "page.tsp.planned": "🧭 ルート作成完了: {count}個 (ワープ {teleports}回)！",
      "page.tsp.planning": "🧭 最適回収ルート (TSP) を計算中...",
      "page.unpin.recenter_btn": "中央に戻す",
      "page.unpin.recenter_title": "現在地の自動追従を再開",
      "page.unpin.resumed_toast": "🎯 現在地の自動追従を再開しました",
      "page.focus.tooltip": "星を付けた種類のみHUD案内（他の表示ピンはAlt+Vで寄り道標記）",
      "page.focus.star_add": "星を付けてHUD案内をこの種類に絞る（他はAlt+V）",
      "page.focus.star_remove": "この種類の優先を解除",
      "page.focus.clear_title": "{count}種類を優先中 — クリックで全解除",
      "page.unpin.toast": "✋ 自動追従を一時停止中 — ボタンで再中央寄せ"
    },
    "ru": {
      "page.area.fallback": "Область {id}",
      "page.area.switched": "🗺️ Карта переключена на: [{name}]!",
      "page.autosync.off": "⏸️ Авто-карта (M): ВЫКЛ",
      "page.autosync.on": "⚡ Авто-карта (M): ВКЛ",
      "page.compact.disabled": "✨ Компактный интерфейс {site}: ВЫКЛ",
      "page.compact.enabled": "✨ Компактный интерфейс {site}: ВКЛ",
      "page.diag.captured_ok": "📸 Диагностика сохранена: [{folder}]! Опишите ошибку в окне.",
      "page.diag.captured_warn": "📸 Диагностика сохранена: [{folder}]! {reason}",
      "page.diag.modal.badge_ok": "Координаты определены",
      "page.diag.modal.badge_warn": "Мало ориентиров / Вне экрана",
      "page.diag.modal.bundle_prefix": "Папка: {folder}",
      "page.diag.modal.close": "Закрыть",
      "page.diag.modal.copied_discord": "Шаблон Discord скопирован — откройте тикет в #report-a-bug, перетащите .zip и вставьте.",
      "page.diag.modal.copy_discord": "Шаблон Discord",
      "page.diag.modal.discord_footer": "Прикрепите {zip} (UID и личные данные скрыты)",
      "page.diag.modal.discord_hint": "Скриншоты и логи сохранены в папку (без .zip). Нажмите «Сохранить заметку» или «Сохранить и открыть .zip» для отправки в Discord.",
      "page.diag.modal.folder_error": "Не удалось открыть папку (проверьте запуск приложения).",
      "page.diag.modal.folder_opened": "Папка Diagnostics открыта в Проводнике.",
      "page.diag.modal.offline_error": "Нет связи с локальным сервером (127.0.0.1:8765)!",
      "page.diag.modal.open_discord": "Открыть #report-a-bug",
      "page.diag.modal.open_folder": "Открыть папку",
      "page.diag.modal.placeholder": "Опишите ошибку здесь (например: перетащил карту в Фонтейн, но она отпрыгнула назад)...",
      "page.diag.modal.save": "Сохранить и открыть .zip",
      "page.diag.modal.save_error": "Не удалось сохранить заметку.",
      "page.diag.modal.save_only": "Сохранить заметку",
      "page.diag.modal.saved_inline": "Упакован {zip}, папка открыта, шаблон Discord скопирован!",
      "page.diag.modal.saved_only_inline": "Заметка сохранена в {folder}/05_user_note.txt (.zip не создавался).",
      "page.diag.modal.saved_toast": "📝 Заметка сохранена в [{folder}]/05_user_note.txt",
      "page.diag.modal.saving": "Сохранение...",
      "page.diag.modal.shortcut_hint": "Ctrl + Enter: сохранить заметку • Esc: закрыть (снимки сохранены)",
      "page.diag.modal.skip": "Закрыть (сохр.)",
      "page.diag.modal.title": "📸 Диагностика сохранена",
      "page.diag.tag.no_cave_img": "[Нет слоя пещеры]",
      "page.diag.tag.other": "[Другое]",
      "page.diag.tag.panning_no_arrow": "[Сдвиг карты / Нет стрелки]",
      "page.diag.tag.wrong_floor": "[Неверный этаж]",
      "page.diag.tag.wrong_pos": "[Неверная позиция]",
      "page.engine.resumed": "⚡ Движок возобновлён!",
      "page.engine.standby": "💤 Движок на паузе (Режим ожидания — 0% CPU)",
      "page.export.done": "✅ Экспорт [{format}]: {matched} совп. • {unmatched} без пары • {missing} без данных",
      "page.export.error": "❌ Ошибка экспорта: {error}",
      "page.export.err_download_blocked": "Браузеру не удалось начать сохранение экспортированного файла.",
      "page.export.err_format_unavailable": "Формат быстрого экспорта [{format}] недоступен для этой карты.",
      "page.export.err_kongying_offline": "Не удалось загрузить каталог Kongying Tavern (нет сети или сервер недоступен). Пустой файл не сохранён.",
      "page.export.fetching": "📦 Загрузка полного списка точек и отметок {site} ({format})...",
      "page.export.login_required": "⚠️ Войдите в аккаунт {site} на странице карты для экспорта отметок.",
      "page.hotkey.updated": "⚙️ Клавиша [{action}] изменена на: [{name}]",
      "page.layer.activated_floor": "✅ Включён уровень: [{label}]!",
      "page.layer.activating": "🗺️ Включение [Многоуровневой карты]...",
      "page.layer.default_underground": "Подземелье",
      "page.layer.enter_explore": "🗺️ Открыт многоуровневый слой: [{label}]!",
      "page.layer.exit_surface": "🌤️ Возврат на поверхность!",
      "page.layer.floor_fallback": "Уровень {idx}",
      "page.layer.layered_label": "Слои",
      "page.layer.selected_floor": "✅ Выбран уровень: [{label}]!",
      "page.layer.surface_label": "Поверхность",
      "page.layer.switch_floor": "🗺️ Переключён подземный уровень: [{label}]!",
      "page.manual.banner_pick": "📍 Выберите уровень на карте и кликните по позиции персонажа (Esc — отмена)",
      "page.manual.btn_cancel": "Отмена",
      "page.manual.btn_set": "Указать точку",
      "page.manual.btn_set_title": "Нажмите и выберите точку на карте для задания позиции и уровня (или Shift + ПКМ)",
      "page.manual.ctx_set_here": "📍 Указать позицию здесь ({layer})",
      "page.manual.ctx_set_lock": "🔒 Указать позицию и закрепить ({layer})",
      "page.manual.ctx_unlock": "🔓 Разблокировать уровень",
      "page.manual.lock_floor": "Закрепить",
      "page.manual.toast_failed": "❌ Не удалось задать позицию — проверьте запуск приложения",
      "page.manual.toast_set": "📍 Позиция задана вручную ({layer})",
      "page.manual.toast_set_locked": "🔒 Позиция задана, уровень закреплён ({layer})",
      "page.manual.toast_unlocked": "🔓 Уровень разблокирован — автоопределение включено",
      "page.manual.unlock_floor_title": "Снять фиксацию уровня (вернуть автоопределение)",
      "page.marker.title": "Игрок ({lat}, {lng}){floor}",
      "page.nav.lock_pill_cancel": "Сброс",
      "page.nav.marked": "Отмечено из игры: {name}",
      "page.nav.marked_direct": "Отмечено напрямую в {site}: {name} (фильтр не нужен)",
      "page.nav.navigate_btn": "Вести",
      "page.nav.navigate_err": "Не удалось зафиксировать цель — проверьте запуск приложения.",
      "page.nav.navigate_locked": "🧭 Навигация к: {name}",
      "page.nav.navigate_title": "Зафиксировать метку в мини-HUD и вернуться в игру",
      "page.nav.pin_not_found": "Метка «{name}» не найдена на веб-карте — включите её категорию в фильтре.",
      "page.nav.route_local_login": "Этап маршрута «{name}» выполнен в приложении (нет входа в {site}).",
      "page.nav.route_local_only": "Этап маршрута «{name}» выполнен в приложении (локальная точка).",
      "page.nav.unlock_btn": "Сброс цели",
      "page.nav.unlock_title": "Снять фиксацию текущей цели навигации",
      "page.nav.unlocked": "Фиксация цели навигации снята.",
      "page.nav.unmarked": "Снята отметка из игры: {name}",
      "page.local_sync.adopt_offline_btn": "Синхр. {count}",
      "page.local_sync.adopt_offline_discard_btn": "Пропустить",
      "page.local_sync.adopt_offline_prompt": "Найдено {count} локальных отметок, сделанных без браузера. Синхронизировать их с аккаунтом {provider}?",
      "page.local_sync.confirm_btn": "Синхр. {count} меток",
      "page.local_sync.confirm_large": "Накопилось {count} офлайн-изменений для {provider}. Подтвердите синхронизацию.",
      "page.local_sync.dismiss_btn": "Позже",
      "page.local_sync.login_required": "Ожидают синхронизации {count} изменений для {provider}. Войдите на этой странице для отправки.",
      "page.local_sync.mismatch_keep_btn": "Оставить в очереди",
      "page.local_sync.mismatch_warn": "Аккаунт {provider} не совпадает: {count} изменений безопасно сохранены для прежнего аккаунта.",
      "page.local_sync.retry_btn": "Повторить",
      "page.local_sync.retry_warn": "Не удалось синхронизировать {count} изменений с {provider}. Повтор скоро или нажмите «Повторить».",
      "page.local_sync.synced_toast": "Синхронизировано меток с {provider}: {count}.",
      "page.local_sync.syncing_progress": "Синхронизация {done}/{total} с {provider}...",
      "page.local_sync.undo_btn": "Отменить",
      "page.local_sync.undo_failed": "Не удалось полностью отменить на {provider} — проверьте карту вручную.",
      "page.local_sync.undone_toast": "Отменено меток на {provider}: {count}.",
      "page.nav.unmarked_direct": "Снята отметка напрямую в {site}: {name}",
      "page.route.age_day": "{n}д",
      "page.route.age_hour": "{n}ч",
      "page.route.age_min": "{n}м",
      "page.route.captured": "🧭 Маршрут синхронизирован: {title} ({sections} эт.)",
      "page.route.captured_hint": "🧭 Синхр. маршрут: {title} ({sections} эт.) — нажмите M в игре",
      "page.route.cleared": "🧹 Веб-маршрут остановлен.",
      "page.route.drawer_close": "Закрыть список этапов",
      "page.route.drawer_count": "{enabled}/{total} вкл.",
      "page.route.drawer_disabled_hint": "Отключено: {count} (пропуск на HUD и Радаре)",
      "page.route.drawer_disabled_tag": "Выкл",
      "page.route.drawer_empty": "Нет этапов под выбранный фильтр.",
      "page.route.drawer_export_enabled": "Экспорт {count} выбр.",
      "page.route.drawer_fit_all": "Показать все",
      "page.route.drawer_hide_done": "Скрыть вып.",
      "page.route.drawer_only_active": "Только вкл.",
      "page.route.drawer_open_hint": "Открыть/скрыть список этапов",
      "page.route.drawer_reset_sec_title": "Сбросить этап Э{sec}",
      "page.route.drawer_search": "Фильтр этапов...",
      "page.route.drawer_select_all": "Включить все",
      "page.route.drawer_title": "Этапы маршрута",
      "page.route.export_btn": "Экспорт",
      "page.route.focus_btn": "К маршруту",
      "page.route.last_completed_title": "Последнее завершение: {time}",
      "page.route.next_sec_title": "Следующий этап",
      "page.route.prev_sec_title": "Предыдущий этап",
      "page.route.reattach_btn": "К игроку",
      "page.route.reattached": "📍 Камера снова следует за игроком",
      "page.route.reclick_hint": "🧭 Список маршрутов уже открыт — нажмите на маршрут или обновите страницу",
      "page.route.reset_all_opt": "Сбросить весь маршрут ({count} эт.)",
      "page.route.reset_btn": "Сброс",
      "page.route.reset_done": "↺ Прогресс маршрута сброшен к этапу 1!",
      "page.route.reset_section_done": "↺ Сброшен прогресс этапа Э{sec}!",
      "page.route.reset_section_opt": "Сбросить этот этап (Э{sec})",
      "page.route.reset_title": "Начать маршрут с этапа 1 (отметки {site} сохраняются)",
      "page.route.section_picker_title": "Перейти к этапу маршрута",
      "page.route.stop_btn": "Стоп",
      "page.sync.default_pin_title": "Метка карты",
      "page.sync.error_toast": "❌ Ошибка: {error}",
      "page.sync.low_landmarks": "⚠️ Мало ориентиров мира! (Отдалите или сдвиньте карту к телепортам)",
      "page.sync.map_not_found": "❌ Карта Leaflet не найдена! Дождитесь полной загрузки страницы.",
      "page.sync.map_opened": "✅ Открыта карта [{name}]! Переход к позиции...",
      "page.sync.no_mark_btn": "⚠️ На ближайшей метке не найдена кнопка отметки.",
      "page.sync.switching_map": "🔄 Переключение на карту [{name}]...",
      "page.sync.synced_pos": "✅ Позиция синхронизирована{floor}!",
      "page.tsp.cleared": "🧹 Маршрут TSP очищен с карты.",
      "page.tsp.error": "❌ Ошибка маршрута TSP: {error}",
      "page.tsp.no_pins": "⚠️ На карте нет видимых несобранных меток для маршрута TSP.",
      "page.tsp.planned": "🧭 Маршрут TSP готов: {count} меток ({teleports} телеп.)!",
      "page.tsp.planning": "🧭 Оптимизация маршрута сбора (TSP)...",
      "page.unpin.recenter_btn": "К игроку",
      "page.unpin.recenter_title": "Возобновить автоследование за игроком",
      "page.unpin.resumed_toast": "🎯 Автоследование за позицией возобновлено",
      "page.focus.tooltip": "Отметьте ★ категории для ведения HUD; остальные метки отмечайте через Alt+V",
      "page.focus.star_add": "Отметить ★ для фокуса HUD (остальные через Alt+V)",
      "page.focus.star_remove": "Убрать фокус HUD с этой категории",
      "page.focus.clear_title": "В фокусе категорий: {count} — нажмите для сброса",
      "page.unpin.toast": "✋ Автоследование на паузе — нажмите кнопку для центровки"
    },
    "zh-hans": {
      "page.area.fallback": "区域 {id}",
      "page.area.switched": "🗺️ 已自动切换区域：[{name}]！",
      "page.autosync.off": "⏸️ 自动同步地图 (M)：关",
      "page.autosync.on": "⚡ 自动同步地图 (M)：开",
      "page.compact.disabled": "✨ {site} 精简界面：关",
      "page.compact.enabled": "✨ {site} 精简界面：开",
      "page.diag.captured_ok": "📸 诊断信息已截取：[{folder}]！请在对话框中填写问题说明。",
      "page.diag.captured_warn": "📸 诊断信息已截取：[{folder}]！{reason}",
      "page.diag.modal.badge_ok": "世界坐标已锁定",
      "page.diag.modal.badge_warn": "地标过少/超出画面",
      "page.diag.modal.bundle_prefix": "诊断包：{folder}",
      "page.diag.modal.close": "关闭",
      "page.diag.modal.copied_discord": "Discord 模板已复制 — 在 #report-a-bug 开一个私密工单，拖入 .zip 并粘贴。",
      "page.diag.modal.copy_discord": "复制 Discord 表单",
      "page.diag.modal.discord_footer": "附上 {zip}（已遮盖 UID 和个人数据）",
      "page.diag.modal.discord_hint": "截图和日志已保存到文件夹（尚未生成 .zip）。点击「保存说明」可快速备注；准备好在 Discord 分享时，点击「保存并打开 .zip」。",
      "page.diag.modal.folder_error": "无法打开文件夹（请检查桌面应用是否在运行）。",
      "page.diag.modal.folder_opened": "已在资源管理器中打开诊断文件夹。",
      "page.diag.modal.offline_error": "无法连接桌面服务（127.0.0.1:8765）！",
      "page.diag.modal.open_discord": "打开 #report-a-bug",
      "page.diag.modal.open_folder": "打开文件夹",
      "page.diag.modal.placeholder": "在此描述问题（例如：把地图拖到枫丹后，浏览器又跳了回来）...",
      "page.diag.modal.save": "保存并打开 .zip",
      "page.diag.modal.save_error": "无法保存说明。",
      "page.diag.modal.save_only": "保存说明",
      "page.diag.modal.saved_inline": "已打包 {zip}，打开文件夹并复制 Discord 模板！",
      "page.diag.modal.saved_only_inline": "说明已保存到 {folder}/05_user_note.txt（未生成 .zip）。",
      "page.diag.modal.saved_toast": "📝 诊断说明已保存到 [{folder}]/05_user_note.txt",
      "page.diag.modal.saving": "正在保存...",
      "page.diag.modal.shortcut_hint": "Ctrl + Enter：仅保存说明 • Esc：关闭（截取内容已保存）",
      "page.diag.modal.skip": "关闭（已保存）",
      "page.diag.modal.title": "📸 诊断截取已保存",
      "page.diag.tag.no_cave_img": "[缺少洞穴图层]",
      "page.diag.tag.other": "[其他]",
      "page.diag.tag.panning_no_arrow": "[拖动地图/无箭头]",
      "page.diag.tag.wrong_floor": "[楼层错误]",
      "page.diag.tag.wrong_pos": "[位置错误]",
      "page.engine.resumed": "⚡ 引擎已恢复！",
      "page.engine.standby": "💤 引擎已暂停（待机 — 0% CPU）",
      "page.export.done": "✅ 已导出 [{format}]：匹配 {matched} • 未匹配 {unmatched} • 缺少元数据 {missing}",
      "page.export.error": "❌ 导出失败：{error}",
      "page.export.err_download_blocked": "浏览器无法启动导出文件的下载。",
      "page.export.err_format_unavailable": "此地图不支持快速导出格式 [{format}]。",
      "page.export.err_kongying_offline": "无法加载空荧酒馆目录（离线或服务器不可用），未保存空文件。",
      "page.export.fetching": "📦 正在获取完整的 {site} 点位列表和标记（{format}）...",
      "page.export.login_required": "⚠️ 请先在地图页面登录 {site}，再导出已标记点位。",
      "page.hotkey.updated": "⚙️ 热键 [{action}] 已更新为：[{name}]",
      "page.layer.activated_floor": "✅ 已启用分层楼层：[{label}]！",
      "page.layer.activating": "🗺️ 正在启用 [分层探索]...",
      "page.layer.default_underground": "地下",
      "page.layer.enter_explore": "🗺️ 已进入分层探索：[{label}]！",
      "page.layer.exit_surface": "🌤️ 已返回地表图层！",
      "page.layer.floor_fallback": "第 {idx} 层",
      "page.layer.layered_label": "分层",
      "page.layer.selected_floor": "✅ 已选择分层楼层：[{label}]！",
      "page.layer.surface_label": "地表",
      "page.layer.switch_floor": "🗺️ 已切换地下楼层：[{label}]！",
      "page.manual.banner_pick": "📍 先在地图上选择楼层，再点击角色所在位置（Esc 取消）",
      "page.manual.btn_cancel": "取消",
      "page.manual.btn_set": "设置位置",
      "page.manual.btn_set_title": "点击后在地图上选点以设置位置和楼层（或 Shift + 右键点击）",
      "page.manual.ctx_set_here": "📍 将位置设在这里（{layer}）",
      "page.manual.ctx_set_lock": "🔒 设置位置并锁定楼层（{layer}）",
      "page.manual.ctx_unlock": "🔓 解除楼层锁定",
      "page.manual.lock_floor": "锁定楼层",
      "page.manual.toast_failed": "❌ 无法手动设置位置 — 请检查桌面应用",
      "page.manual.toast_set": "📍 已手动设置位置（{layer}）",
      "page.manual.toast_set_locked": "🔒 已设置位置并锁定楼层（{layer}）",
      "page.manual.toast_unlocked": "🔓 楼层已解锁 — 恢复自动识别",
      "page.manual.unlock_floor_title": "解除手动楼层锁定（恢复自动识别楼层）",
      "page.marker.title": "玩家 ({lat}, {lng}){floor}",
      "page.nav.lock_pill_cancel": "取消",
      "page.nav.marked": "已从游戏内标记：{name}",
      "page.nav.marked_direct": "已直接在 {site} 上标记：{name}（无需筛选）",
      "page.nav.navigate_btn": "导航",
      "page.nav.navigate_err": "无法锁定目标 — 请检查桌面应用是否在运行。",
      "page.nav.navigate_locked": "🧭 正在导航至：{name}",
      "page.nav.navigate_title": "在游戏内迷你 HUD 上锁定此点位并切回游戏",
      "page.nav.pin_not_found": "在网页地图上找不到点位「{name}」 — 请勾选该类点位的筛选。",
      "page.nav.route_local_login": "已在应用内完成路线点「{name}」（{site} 未登录）。",
      "page.nav.route_local_only": "已在应用内完成路线点「{name}」（自定义/本地路线点）。",
      "page.nav.unlock_btn": "取消导航",
      "page.nav.unlock_title": "清除已锁定的导航目标",
      "page.nav.unlocked": "已取消导航目标锁定。",
      "page.nav.unmarked": "已从游戏内取消标记：{name}",
      "page.local_sync.adopt_offline_btn": "同步 {count} 个",
      "page.local_sync.adopt_offline_discard_btn": "忽略",
      "page.local_sync.adopt_offline_prompt": "检测到 {count} 个在未打开浏览器时本地标记的标点，是否同步到此 {provider} 账号？",
      "page.local_sync.confirm_btn": "同步 {count} 个标点",
      "page.local_sync.confirm_large": "有 {count} 条离线更改待同步至 {provider}，请点击确认继续。",
      "page.local_sync.dismiss_btn": "稍后",
      "page.local_sync.login_required": "有 {count} 条离线更改待同步至 {provider}，请在此页面登录后同步。",
      "page.local_sync.mismatch_keep_btn": "保持待同步",
      "page.local_sync.mismatch_warn": "{provider} 账号不匹配：已为原账号安全保留 {count} 条待同步更改（未写入）。",
      "page.local_sync.retry_btn": "重试",
      "page.local_sync.retry_warn": "未能完成 {count} 条更改向 {provider} 的同步，将自动重试或点击重试。",
      "page.local_sync.synced_toast": "已向 {provider} 同步 {count} 个标点。",
      "page.local_sync.syncing_progress": "正在向 {provider} 同步 {done}/{total} 个标点...",
      "page.local_sync.undo_btn": "撤销",
      "page.local_sync.undo_failed": "未能在 {provider} 上完全撤销，请在地图上直接检查。",
      "page.local_sync.undone_toast": "已在 {provider} 上撤销 {count} 个标点。",
      "page.nav.unmarked_direct": "已直接在 {site} 上取消标记：{name}",
      "page.route.age_day": "{n}天",
      "page.route.age_hour": "{n}时",
      "page.route.age_min": "{n}分",
      "page.route.captured": "🧭 已同步网页路线：{title}（{sections} 段）",
      "page.route.captured_hint": "🧭 已同步路线：{title}（{sections} 段）— 在游戏内按 M 查看指引",
      "page.route.cleared": "🧹 网页路线已停止。",
      "page.route.drawer_close": "关闭分段面板",
      "page.route.drawer_count": "已启用 {enabled}/{total}",
      "page.route.drawer_disabled_hint": "已停用 {count} 段（HUD 和雷达会跳过）",
      "page.route.drawer_disabled_tag": "停用",
      "page.route.drawer_empty": "没有符合筛选条件的路段。",
      "page.route.drawer_export_enabled": "导出已选 {count} 段",
      "page.route.drawer_fit_all": "显示全部",
      "page.route.drawer_hide_done": "隐藏已完成",
      "page.route.drawer_only_active": "仅当前段",
      "page.route.drawer_open_hint": "打开/关闭路线分段面板",
      "page.route.drawer_reset_sec_title": "重置 S{sec} 段",
      "page.route.drawer_search": "筛选路段...",
      "page.route.drawer_select_all": "全部启用",
      "page.route.drawer_title": "路线分段",
      "page.route.export_btn": "导出",
      "page.route.focus_btn": "查看路线",
      "page.route.last_completed_title": "上次完成：{time}",
      "page.route.next_sec_title": "下一段",
      "page.route.prev_sec_title": "上一段",
      "page.route.reattach_btn": "回到玩家",
      "page.route.reattached": "📍 视角已重新跟随玩家",
      "page.route.reclick_hint": "🧭 路线面板已打开 — 请点击一次路线或刷新页面以同步",
      "page.route.reset_all_opt": "重置整条路线（{count} 段）",
      "page.route.reset_btn": "重置",
      "page.route.reset_done": "↺ 路线进度已重置到第 1 段！",
      "page.route.reset_section_done": "↺ 已重置 S{sec} 段进度！",
      "page.route.reset_section_opt": "重置本段 (S{sec})",
      "page.route.reset_title": "从第 1 段重新开始路线（不影响 {site} 标记）",
      "page.route.section_picker_title": "跳转到路段",
      "page.route.stop_btn": "停止",
      "page.sync.default_pin_title": "地图点位",
      "page.sync.error_toast": "❌ 错误：{error}",
      "page.sync.low_landmarks": "⚠️ 可用地标不足！（请缩小或拖动地图，直到能看到传送锚点）",
      "page.sync.map_not_found": "❌ 找不到 Leaflet 地图！请确认地图已加载完成。",
      "page.sync.map_opened": "✅ 已打开地图 [{name}]！正在移动到所在位置...",
      "page.sync.no_mark_btn": "⚠️ 在最近的点位上找不到标记按钮。",
      "page.sync.switching_map": "🔄 正在自动切换到地图 [{name}]...",
      "page.sync.synced_pos": "✅ 位置已同步{floor}！",
      "page.tsp.cleared": "🧹 已从地图清除 TSP 路线。",
      "page.tsp.error": "❌ TSP 路线错误：{error}",
      "page.tsp.no_pins": "⚠️ 没有可见的未收集点位，无法规划 TSP 路线。",
      "page.tsp.planned": "🧭 TSP 路线已规划：{count} 个点位（{teleports} 次传送）！",
      "page.tsp.planning": "🧭 正在优化采集路线 (TSP)...",
      "page.unpin.recenter_btn": "重新居中",
      "page.unpin.recenter_title": "恢复自动跟随玩家位置",
      "page.unpin.resumed_toast": "🎯 已恢复自动跟随玩家位置",
      "page.focus.tooltip": "为分类加星，让 HUD 只引导这些分类；其他可见点位可用 Alt+V 快速标记",
      "page.focus.star_add": "加星后 HUD 专注于此分类（其他分类用 Alt+V）",
      "page.focus.star_remove": "取消 HUD 对此分类的专注",
      "page.focus.clear_title": "正在专注 {count} 个分类 — 点击全部清除",
      "page.unpin.toast": "✋ 自动跟随已暂停 — 点击按钮重新居中"
    }
  };

  function mergeWithEmbeddedPageBundles(bundles) {
    if (!bundles || typeof bundles !== 'object') return null;
    let any = false;
    const out = {};
    for (const lang of SUPPORTED_LANGS) {
      const incoming = (bundles[lang] && typeof bundles[lang] === 'object') ? bundles[lang] : {};
      if (Object.keys(incoming).length > 0) any = true;
      out[lang] = { ...(EMBEDDED_PAGE_BUNDLES[lang] || {}), ...incoming };
    }
    return any ? out : null;
  }

  // Export cleanly for Node / offline verification
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = {
      SUPPORTED_LANGS,
      DEFAULT_LANG,
      EMBEDDED_PAGE_BUNDLES,
      resolveLanguage,
      normalizeLang,
      createI18n
    };
  }

  if (typeof window === 'undefined') {
    return;
  }

  const hasChromeRuntime = Boolean(
    typeof chrome !== 'undefined' &&
    chrome.runtime &&
    chrome.runtime.id &&
    typeof chrome.runtime.getURL === 'function'
  );
  const isExtensionPage = window.location.protocol === 'chrome-extension:' ||
    window.location.protocol === 'moz-extension:';
  const hostLower = String(window.location.hostname || '').toLowerCase();
  const isHoyolabMap = ((hostLower === 'hoyolab.com' || hostLower.endsWith('.hoyolab.com')) &&
    window.location.pathname.includes('/interactive-map/')) ||
    (hostLower === 'act.mihoyo.com' && window.location.pathname.startsWith('/ys/app/interactive-map/')) ||
    hostLower === 'v3.yuanshen.site' ||
    hostLower === 'yuanshen.site' ||
    hostLower === 'genshin-impact-map.appsample.com';

  async function fetchJsonSafe(url) {
    try {
      const res = await fetch(url);
      if (!res.ok) return {};
      const parsed = await res.json();
      return (parsed && typeof parsed === 'object') ? parsed : {};
    } catch (e) {
      return {};
    }
  }

  async function fetchLocaleBundles(baseUrlResolver) {
    const fetched = await Promise.all(
      SUPPORTED_LANGS.map((lang) => fetchJsonSafe(baseUrlResolver(`locales/${lang}.json`)))
    );
    const out = {};
    SUPPORTED_LANGS.forEach((lang, idx) => {
      out[lang] = fetched[idx] || {};
    });
    return out;
  }

  function storageGet(keys) {
    return new Promise((resolve) => {
      try {
        if (typeof chrome !== 'undefined' && chrome.storage && chrome.storage.local) {
          chrome.storage.local.get(keys, (items) => {
            void (chrome.runtime && chrome.runtime.lastError);
            resolve(items || {});
          });
          return;
        }
      } catch (e) {}
      resolve({});
    });
  }

  function storageSet(obj) {
    return new Promise((resolve) => {
      try {
        if (typeof chrome !== 'undefined' && chrome.storage && chrome.storage.local) {
          chrome.storage.local.set(obj, () => {
            void (chrome.runtime && chrome.runtime.lastError);
            resolve(true);
          });
          return;
        }
      } catch (e) {}
      resolve(false);
    });
  }

  // The isolated-world bridge (service worker bundles, chrome.storage gh_lang / gh_compact_ui
  // -> page) lives in i18n_bridge.js. Chromium injects each manifest content-script file at most
  // once per frame, so one file cannot serve both the isolated and the MAIN-world entry: with
  // i18n.js in both, only the isolated copy ran and window.GHI18n never reached the page.

  // -------------------------------------------------------------------------
  // Extension Popup (chrome-extension:) & Page MAIN World
  // -------------------------------------------------------------------------
  let initialStoredLang = null;
  try {
    initialStoredLang = localStorage.getItem(STORAGE_KEY_LANG_CACHE);
    localStorage.removeItem(LEGACY_LOCAL_KEY_LANG);
  } catch (e) {}

  function cacheLang(lang) {
    try { localStorage.setItem(STORAGE_KEY_LANG_CACHE, lang); } catch (e) {}
  }

  const useEmbeddedPageBundles = !isExtensionPage && isHoyolabMap;
  // The extension can execute this file again in an open map tab (popup Reconnect, extension
  // reload/update) while page_main.js exits early on the same SCRIPT_BUILD. Its
  // GHI18n.onChange handlers must move to the new core instead of staying on the discarded
  // one, and an unsubscribe returned by the old core must still remove them, so every core in
  // this window shares one listener Set.
  let sharedI18nListeners = null;
  try {
    if (!(globalScope.__gh_i18n_listeners instanceof Set)) {
      globalScope.__gh_i18n_listeners = new Set();
    }
    sharedI18nListeners = globalScope.__gh_i18n_listeners;
  } catch (e) {}
  const core = createI18n(
    useEmbeddedPageBundles ? EMBEDDED_PAGE_BUNDLES : null,
    initialStoredLang,
    sharedI18nListeners
  );
  let initPromise = null;
  // True only once the user's choice (chrome.storage gh_lang) is known — never from the cache.
  let hasExplicitStoredLang = false;

  function updateDocumentLang(lang) {
    try {
      if (isExtensionPage && typeof document !== 'undefined' && document.documentElement) {
        document.documentElement.lang = lang;
      }
    } catch (e) {}
  }

  async function init() {
    if (initPromise) return initPromise;
    initPromise = (async () => {
      if (isExtensionPage && hasChromeRuntime) {
        const [bundles, stored] = await Promise.all([
          fetchLocaleBundles((rel) => chrome.runtime.getURL(rel)),
          storageGet([STORAGE_KEY_LANG])
        ]);
        const storedCode = normalizeLang(stored[STORAGE_KEY_LANG]);
        hasExplicitStoredLang = Boolean(storedCode);
        const resolved = resolveLanguage(storedCode || initialStoredLang);
        core.setLangSync(resolved);
        core.setBundles(bundles);
        cacheLang(resolved);
        updateDocumentLang(resolved);
        return resolved;
      }

      // MAIN world on HoYoLAB: request push from isolated script (SW-backed) + retry if isolated boots later
      if (isHoyolabMap) {
        const pingIsolated = () => {
          try {
            window.postMessage({
              __gh_ext: true,
              dir: 'to-isolated',
              kind: 'I18N_REQUEST'
            }, window.location.origin);
          } catch (e) {}
        };
        pingIsolated();

        if (!core.isReady()) {
          const bundles = await fetchLocaleBundles(
            (rel) => `chrome-extension://${PINNED_EXT_ID}/${rel}`
          );
          const merged = mergeWithEmbeddedPageBundles(bundles);
          if (!core.isReady() && merged) {
            core.setBundles(merged);
          }
        }
        if (!core.isReady()) {
          setTimeout(() => { if (!core.isReady()) pingIsolated(); }, 300);
          setTimeout(() => { if (!core.isReady()) pingIsolated(); }, 1000);
        }
      } else if (window.location.protocol === 'http:' || window.location.protocol === 'https:') {
        const bundles = await fetchLocaleBundles((rel) => rel);
        if (hasAnyBundleEntries(bundles)) {
          const resolved = resolveLanguage(initialStoredLang || document.documentElement.lang || DEFAULT_LANG);
          core.setLangSync(resolved);
          core.setBundles(bundles);
          updateDocumentLang(resolved);
        }
      }
      return core.getLang();
    })();
    return initPromise;
  }

  // opts.explicit === false: a default (e.g. the desktop app's language while the user has not
  // picked one) — applied and cached, but neither persisted nor treated as the user's choice.
  async function setLang(nextLang, opts = {}) {
    const explicit = opts.explicit !== false;
    const resolved = core.setLangSync(nextLang);
    if (explicit) hasExplicitStoredLang = true;
    cacheLang(resolved);
    updateDocumentLang(resolved);

    if (explicit && isExtensionPage && hasChromeRuntime && opts.persist !== false) {
      await storageSet({ [STORAGE_KEY_LANG]: resolved });
    } else if (explicit && !isExtensionPage && isHoyolabMap && opts.notifyIsolated !== false) {
      try {
        window.postMessage({
          __gh_ext: true,
          dir: 'to-isolated',
          kind: 'I18N_SET_LANG',
          lang: resolved
        }, window.location.origin);
      } catch (e) {}
    }

    if (isExtensionPage && opts.applyDom !== false) {
      core.applyDom(document);
    }
    return resolved;
  }

  // Receive pushed bundles & live language switches from isolated bridge in MAIN world
  if (!isExtensionPage && isHoyolabMap) {
    let lastAppliedBundlesSig = null;
    let lastAppliedSyncLang = undefined;
    const computeBundlesSig = (bundleMap) => {
      if (!bundleMap || typeof bundleMap !== 'object') return '';
      try {
        return JSON.stringify(bundleMap);
      } catch (e) {
        return '';
      }
    };
    const applyIncomingSync = (data) => {
      if (!data || data.kind !== 'I18N_SYNC') return;
      const merged = data.bundles ? mergeWithEmbeddedPageBundles(data.bundles) : null;
      const nextSig = merged ? computeBundlesSig(merged) : null;
      const incomingLang = data.lang ? normalizeLang(data.lang) : null;
      try {
        window.__gh_i18n_last_sync = {
          bundles: merged || (window.__gh_i18n_last_sync && window.__gh_i18n_last_sync.bundles) || null,
          lang: data.lang || (window.__gh_i18n_last_sync && window.__gh_i18n_last_sync.lang) || null
        };
      } catch (err) {}
      if (
        nextSig !== null &&
        nextSig === lastAppliedBundlesSig &&
        incomingLang === lastAppliedSyncLang &&
        (!incomingLang || core.getLang() === incomingLang)
      ) {
        return;
      }
      if (merged && (nextSig === '' || nextSig !== lastAppliedBundlesSig)) {
        lastAppliedBundlesSig = nextSig;
        core.setBundles(merged);
      }
      if (data.lang) {
        // The bridge only sends a language the user picked (chrome.storage gh_lang).
        const resolved = core.setLangSync(data.lang);
        hasExplicitStoredLang = true;
        cacheLang(resolved);
      }
      lastAppliedSyncLang = incomingLang;
    };
    window.__gh_i18n_main_sync_handler = applyIncomingSync;
    if (window.__gh_i18n_last_sync) {
      applyIncomingSync({ kind: 'I18N_SYNC', ...window.__gh_i18n_last_sync });
    }
    if (!window.__gh_i18n_main_listener) {
      window.__gh_i18n_main_listener = true;
      window.addEventListener('message', (e) => {
        if (
          e.source !== window ||
          e.origin !== window.location.origin ||
          !e.data ||
          e.data.__gh_ext !== true ||
          e.data.dir !== 'to-page'
        ) {
          return;
        }
        if (e.data.kind === 'I18N_SYNC' && typeof window.__gh_i18n_main_sync_handler === 'function') {
          window.__gh_i18n_main_sync_handler(e.data);
        }
      });
    }
  }

  globalScope.GHI18n = {
    SUPPORTED_LANGS,
    DEFAULT_LANG,
    STORAGE_KEY_LANG,
    init,
    t: core.t,
    getLang: core.getLang,
    setLang,
    applyDom: core.applyDom,
    onChange: core.onChange,
    resolveLanguage: core.resolveLanguage,
    normalizeLang: core.normalizeLang,
    setBundles: core.setBundles,
    isReady: core.isReady,
    hasExplicitPreference: () => hasExplicitStoredLang
  };

  // Auto-kickstart in MAIN world so bundles arrive immediately
  if (!isExtensionPage && isHoyolabMap) {
    init();
  }
})(typeof window !== 'undefined' ? window : globalThis);
