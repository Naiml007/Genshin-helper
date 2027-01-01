'use strict';

function sendBg(msg) {
  return new Promise((resolve) => {
    try {
      chrome.runtime.sendMessage(msg, (response) => {
        const err = chrome.runtime.lastError;
        if (err) {
          resolve({ ok: false, error: err.message });
          return;
        }
        resolve(response || { ok: false, error: 'Empty response' });
      });
    } catch (e) {
      resolve({ ok: false, error: e.message || 'sendMessage failed' });
    }
  });
}

function apiRequest(path, method = 'GET', body = undefined) {
  return sendBg({ kind: 'API_REQUEST', path, method, body });
}

function t(key, params) {
  if (window.GHI18n && typeof window.GHI18n.t === 'function') {
    return window.GHI18n.t(key, params);
  }
  return key;
}

function isI18nReady() {
  return !window.GHI18n || typeof window.GHI18n.isReady !== 'function' || window.GHI18n.isReady();
}

function getActiveLang() {
  if (window.GHI18n && typeof window.GHI18n.getLang === 'function') {
    return window.GHI18n.getLang();
  }
  return 'vi';
}

const DISCORD_COMMUNITY_URL = 'https://discord.gg/DdA4qyvqH3';
const DISCORD_BUG_REPORT_URL = 'https://discord.gg/FSG2untYs5';

function openExternalTab(url) {
  const safeUrl = (typeof url === 'string' && url.startsWith('https://')) ? url : '';
  if (!safeUrl) return;
  try {
    if (typeof chrome !== 'undefined' && chrome.tabs && typeof chrome.tabs.create === 'function') {
      chrome.tabs.create({ url: safeUrl, active: true });
      return;
    }
  } catch (e) {}
  window.open(safeUrl, '_blank', 'noopener,noreferrer');
}

function notifyMapTabs(payload) {
  try {
    if (typeof chrome === 'undefined' || !chrome.tabs || typeof chrome.tabs.query !== 'function') {
      return;
    }
    const queryUrls = (window.GHMapProviders && Array.isArray(window.GHMapProviders.ALL_TAB_QUERY_URLS))
      ? window.GHMapProviders.ALL_TAB_QUERY_URLS
      : ['https://act.hoyolab.com/*'];
    chrome.tabs.query({ url: queryUrls }, (tabs) => {
      void (chrome.runtime && chrome.runtime.lastError);
      if (!Array.isArray(tabs)) return;
      for (const tab of tabs) {
        if (tab && typeof tab.id === 'number') {
          try {
            chrome.tabs.sendMessage(tab.id, payload, () => {
              void (chrome.runtime && chrome.runtime.lastError);
            });
          } catch (e) {}
        }
      }
    });
  } catch (e) {}
}

function readLocalStorage(keys) {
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

function writeLocalStorage(obj) {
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

function formatRelativeTime(tsVal) {
  if (typeof tsVal !== 'number' || !Number.isFinite(tsVal) || tsVal <= 0) {
    return '';
  }
  const tsMs = tsVal < 1e12 ? tsVal * 1000 : tsVal;
  const diffSec = Math.max(0, Math.floor((Date.now() - tsMs) / 1000));
  if (diffSec < 5) return t('popup.time.just_now');
  if (diffSec < 60) return t('popup.time.seconds_ago', { n: diffSec });
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return t('popup.time.minutes_ago', { n: diffMin });
  const diffHr = Math.floor(diffMin / 60);
  if (diffHr < 24) return t('popup.time.hours_ago', { n: diffHr });
  try {
    const cur = getActiveLang();
    const localeTag = cur === 'vi' ? 'vi-VN' : (cur === 'ja' ? 'ja-JP' : (cur === 'ru' ? 'ru-RU' : (cur === 'zh-hans' ? 'zh-CN' : 'en-US')));
    return new Date(tsMs).toLocaleTimeString(localeTag, { hour: '2-digit', minute: '2-digit' });
  } catch (e) {
    return '';
  }
}

document.addEventListener('DOMContentLoaded', () => {
  // Header & Tabs
  const versionBadge = document.getElementById('version-badge');
  const btnLangToggle = document.getElementById('btn-lang-toggle');
  const statusPill = document.getElementById('status-pill');
  const statusText = document.getElementById('status-text');
  const tabButtons = Array.from(document.querySelectorAll('.tab-btn'));
  const tabPanels = {
    control: document.getElementById('tab-panel-control'),
    tools: document.getElementById('tab-panel-tools'),
    wish: document.getElementById('tab-panel-wish'),
    settings: document.getElementById('tab-panel-settings')
  };
  const uipiWarningBanner = document.getElementById('uipi-warning-banner');

  // Tab 1: Control
  const powerTitle = document.getElementById('power-title');
  const powerDesc = document.getElementById('power-desc');
  const btnPowerToggle = document.getElementById('btn-power-toggle');
  const btnPowerStandby = document.getElementById('btn-power-standby');
  const nativeHostBanner = document.getElementById('native-host-banner');

  const syncFloorBadge = document.getElementById('sync-floor-badge');
  const syncLocation = document.getElementById('sync-location');
  const syncCoordsRow = document.getElementById('sync-coords-row');
  const syncCoords = document.getElementById('sync-coords');
  const syncTime = document.getElementById('sync-time');

  const toggleAutoSync = document.getElementById('toggle-auto-sync');
  const toggleMinimapTracking = document.getElementById('toggle-minimap-tracking');
  const toggleNavHud = document.getElementById('toggle-nav-hud');
  const hudSubGroup = document.getElementById('hud-sub-group');
  const selectHudPosition = document.getElementById('select-hud-position');
  const selectHudGuideZoom = document.getElementById('select-hud-guide-zoom');
  const btnHudEdit = document.getElementById('btn-hud-edit');
  const toggleHudCapture = document.getElementById('toggle-hud-capture');
  const toggleHudGuideVideo = document.getElementById('toggle-hud-guide-video');
  const toggleHudCombatFade = document.getElementById('toggle-hud-combat-fade');
  const toggleVideoFollow = document.getElementById('toggle-video-follow');
  const btnVfOverlay = document.getElementById('btn-vf-overlay');
  const btnVfPinTab = document.getElementById('btn-vf-pin-tab');
  let vfTabsCache = { activeTabId: null, pinnedTabId: null, overlayEnabled: false, tabs: [] };
  let hudEditBusy = false;
  let guideVideoPermitted = true; // until the browser answers
  let guideVideoPermissionHinted = false;
  let videoFollowPermitted = true; // until the browser answers
  let videoFollowPermissionHinted = false;
  let localControlEditGen = 0;
  let audioVolumeDragging = false;
  let gpRecordOpSeq = 0;
  let gpRecordPollBusy = false;
  let mapDataSyncBusy = false;
  let routeActionBusy = false;
  let diagMmPreviewSeq = 0;
  const controlQueues = new Map();

  function isControlBusy(key) {
    const q = controlQueues.get(key);
    return Boolean(q && q.busy);
  }

  function runControlSerialized(key, payload, runner) {
    localControlEditGen += 1;
    let q = controlQueues.get(key);
    if (!q) {
      q = { busy: false, hasNext: false, nextPayload: null };
      controlQueues.set(key, q);
    }
    if (q.busy) {
      q.hasNext = true;
      q.nextPayload = payload;
      return;
    }
    q.busy = true;
    const drain = async (curPayload) => {
      try {
        await runner(curPayload, () => q.hasNext);
      } finally {
        if (q.hasNext) {
          const next = q.nextPayload;
          q.hasNext = false;
          q.nextPayload = null;
          await drain(next);
        } else {
          q.busy = false;
        }
      }
    };
    void drain(payload);
  }
  const toggleAudioEnabled = document.getElementById('toggle-audio-enabled');
  const audioVolRow = document.getElementById('audio-vol-row');
  const rangeAudioVolume = document.getElementById('range-audio-volume');
  const audioVolFill = document.getElementById('audio-vol-fill');
  const audioVolThumb = document.getElementById('audio-vol-thumb');
  const audioVolumeValue = document.getElementById('audio-volume-value');
  const btnAudioTest = document.getElementById('btn-audio-test');
  const audioCuesRow = document.getElementById('audio-cues-row');
  const audioCueButtons = Array.from(document.querySelectorAll('.audio-cue-chip[data-audio-cue]'));
  const toggleRadarEnabled = document.getElementById('toggle-radar-enabled');
  const btnRadarReset = document.getElementById('btn-radar-reset');
  const btnNativeHostDownload = document.getElementById('btn-native-host-download');
  const btnUipiHelp = document.getElementById('btn-uipi-help');
  const btnUipiDismiss = document.getElementById('btn-uipi-dismiss');
  const hotkeyConflictsTray = document.getElementById('hotkey-conflicts-tray');
  const btnResetHotkeys = document.getElementById('btn-reset-hotkeys');
  const btnKdeHotkeysPreset = document.getElementById('btn-kde-hotkeys-preset');
  const audioSheetEl = document.querySelector('.t3-audio-sheet');
  const popupInertTargets = [
    document.querySelector('.popup-header'),
    document.querySelector('.session-band'),
    document.querySelector('.tab-bar'),
    document.querySelector('.tab-viewport')
  ].filter(Boolean);
  const toggleCompactUi = document.getElementById('toggle-compact-ui');

  const btnOpenMap = document.getElementById('btn-open-map');
  const selectMapProvider = document.getElementById('select-map-provider');
  const btnSwitchGame = document.getElementById('btn-switch-game');

  // Tab 2: Tools (Web Route Companion, Cross-Map Export, LAN Companion QR, Borderless Launch)
  const routeStatusText = document.getElementById('route-status-text');
  const selectMmapOverlayMode = document.getElementById('select-mmap-overlay-mode');
  const selectSavedRoute = document.getElementById('select-saved-route');
  const btnRouteReset = document.getElementById('btn-route-reset');
  const btnRouteExport = document.getElementById('btn-route-export');
  const btnRouteImport = document.getElementById('btn-route-import');
  const btnRouteClear = document.getElementById('btn-route-clear');
  const btnOpenRouteHub = document.getElementById('btn-open-route-hub');
  const routeImportTray = document.getElementById('route-import-tray');
  const inputRouteFile = document.getElementById('input-route-file');
  const btnRoutePickFile = document.getElementById('btn-route-pick-file');
  const inputRouteUrl = document.getElementById('input-route-url');
  const btnRouteOpenUrl = document.getElementById('btn-route-open-url');
  let cachedRouteStatus = null;
  let cachedSavedRoutes = [];
  let routeStatusInFlight = false;
  let activeTabName = 'control';
  const selectExportFormat = document.getElementById('select-export-format');
  const btnExportPins = document.getElementById('btn-export-pins');
  const btnOpenImporter = document.getElementById('btn-open-importer');
  const lanStatusBadge = document.getElementById('lan-status-badge');
  const btnToggleLan = document.getElementById('btn-toggle-lan');
  const lanDetails = document.getElementById('lan-details');
  const lanQrBox = document.getElementById('lan-qr-box');
  const lanPinCode = document.getElementById('lan-pin-code');
  const lanUrlText = document.getElementById('lan-url-text');
  const btnCopyLanUrl = document.getElementById('btn-copy-lan-url');
  const lanClientsText = document.getElementById('lan-clients-text');
  const btnLaunchBorderless = document.getElementById('btn-launch-borderless');
  const autostartTray = document.getElementById('autostart-tray');
  const toggleAutostart = document.getElementById('toggle-autostart');
  const autostartHint = document.getElementById('autostart-hint');
  let currentAutostartSupported = false;

  // Tab 3: Paimon.moe Wish Import
  const wishCachePill = document.getElementById('wish-cache-pill');
  const wishCacheText = document.getElementById('wish-cache-text');
  const btnWishRefresh = document.getElementById('btn-wish-refresh');
  const btnWishImport = document.getElementById('btn-wish-import');
  const wishStepper = document.getElementById('wish-stepper');
  const wishStepEls = wishStepper ? Array.from(wishStepper.querySelectorAll('.wish-step[data-wish-step]')) : [];
  const wishRecoveryRow = document.getElementById('wish-recovery-row');
  const wishRecoveryText = document.getElementById('wish-recovery-text');
  const btnWishSwitchGame = document.getElementById('btn-wish-switch-game');
  const btnWishCopyUrl = document.getElementById('btn-wish-copy-url');
  const btnWishOpenPaimon = document.getElementById('btn-wish-open-paimon');
  const selectWishServer = document.getElementById('select-wish-server');
  const toggleWishAutoSave = document.getElementById('toggle-wish-auto-save');
  const toggleWishInpageBtn = document.getElementById('toggle-wish-inpage-btn');
  const btnPaimonWish = document.getElementById('btn-paimon-wish');
  const btnPaimonTimeline = document.getElementById('btn-paimon-timeline');
  const btnPaimonAchievement = document.getElementById('btn-paimon-achievement');
  let wishBusy = false;
  let wishStatusInFlight = false;
  let lastWishProbe = null;
  let wishPrefs = { server: 'auto', autoSave: false, inPageBtn: true };

  // Tab 4: Hotkeys & Diagnostics
  const recorders = {
    switch: {
      box: document.getElementById('rec-box-switch'),
      display: document.getElementById('rec-display-switch'),
      badge: document.getElementById('rec-badge-switch'),
      val: 'alt+q',
      displayText: 'Alt + Q'
    },
    debug: {
      box: document.getElementById('rec-box-debug'),
      display: document.getElementById('rec-display-debug'),
      badge: document.getElementById('rec-badge-debug'),
      val: 'alt+f12',
      displayText: 'Alt + F12'
    }
  };
  // In-game navigation hotkeys (left-hand Alt-only, zero Shift Sprint conflicts)
  const NAV_HOTKEY_DEFAULTS = {
    nav_mark: ['alt+f', 'Alt + F'],
    nav_undo: ['alt+t', 'Alt + T'],
    nav_guide: ['alt+h', 'Alt + H'],
    nav_guide_next: ['alt+n', 'Alt + N'],
    nav_next: ['alt+e', 'Alt + E'],
    nav_layout: ['alt+f3', 'Alt + F3'],
    nav_toggle: ['alt+x', 'Alt + X'],
    radar_toggle: ['alt+`', 'Alt + `'],
    route_prev: ['alt+f5', 'Alt + F5'],
    route_next: ['alt+f6', 'Alt + F6'],
    route_stop: ['alt+f7', 'Alt + F7'],
    nav_unlock: ['alt+f2', 'Alt + F2'],
    nav_detour: ['alt+v', 'Alt + V'],
    nav_floor: ['alt+b', 'Alt + B'],
    world_map_toggle: ['alt+m', 'Alt + M']
  };
  for (const [navKey, [navVal, navDisp]] of Object.entries(NAV_HOTKEY_DEFAULTS)) {
    const box = document.getElementById(`rec-box-${navKey}`);
    if (!box) continue;
    recorders[navKey] = {
      box,
      display: document.getElementById(`rec-display-${navKey}`),
      badge: document.getElementById(`rec-badge-${navKey}`),
      val: navVal,
      displayText: navDisp
    };
  }
  // KDE Plasma reserves Alt+F2 (KRunner), Alt+F3 (Window Menu) and Alt+` (Window Switcher).
  const KDE_SAFE_HOTKEYS = {
    nav_unlock: ['alt+u', 'Alt + U'],
    nav_layout: ['alt+l', 'Alt + L'],
    radar_toggle: ['alt+r', 'Alt + R']
  };
  const HOTKEY_ACTIONS = ['switch', 'debug', ...Object.keys(NAV_HOTKEY_DEFAULTS)];
  const presetButtons = Array.from(document.querySelectorAll('.preset-btn[data-target]'));
  const hotkeyBackupsBar = document.getElementById('hotkey-backups-bar');
  const btnSaveHotkeys = document.getElementById('btn-save-hotkeys');

  // Tab 3: Mode Sub-Switch & Controller (Gamepad) View
  const settingsIcoKb = document.getElementById('settings-ico-kb');
  const settingsIcoGp = document.getElementById('settings-ico-gp');
  const settingsModeTitle = document.getElementById('settings-mode-title');
  const btnHkModeKb = document.getElementById('hk-mode-kb');
  const btnHkModeGp = document.getElementById('hk-mode-gp');
  const hkKbView = document.getElementById('hk-kb-view');
  const hkGpView = document.getElementById('hk-gp-view');
  const gpEnabledToggle = document.getElementById('gp-enabled-toggle');
  const gpConnPill = document.getElementById('gp-conn-pill');
  const gpConnText = document.getElementById('gp-conn-text');
  const gpSafeAreaToggle = document.getElementById('gp-safe-area-toggle');
  const gpGlyphSelect = document.getElementById('gp-glyph-select');
  const btnGpSafePreset = document.getElementById('btn-gp-safe-preset');
  const btnGpClearAll = document.getElementById('btn-gp-clear-all');
  const gpRecGrid = document.getElementById('gp-rec-grid');
  const gpOnboardingTip = document.getElementById('gp-onboarding-tip');
  const gpConflictBanner = document.getElementById('gp-conflict-banner');
  const gpBoxes = {};
  for (const act of HOTKEY_ACTIONS) {
    const box = document.getElementById(`gp-box-${act}`);
    if (!box) continue;
    gpBoxes[act] = {
      box,
      display: document.getElementById(`gp-display-${act}`),
      badge: document.getElementById(`gp-badge-${act}`),
      unbindBtn: document.querySelector(`.gp-unbind-btn[data-gp-unbind="${act}"]`)
    };
  }
  const diagDrawer = document.getElementById('diag-drawer');
  const btnDiagToggle = document.getElementById('btn-diag-toggle');
  const btnDiagClose = document.getElementById('btn-diag-close');
  const diagMmImg = document.getElementById('diag-mm-img');
  const diagMmEmpty = document.getElementById('diag-mm-empty');
  const diagMmMeta = document.getElementById('diag-mm-meta');
  const btnDiagMmRefresh = document.getElementById('btn-diag-mm-refresh');
  const diagCatChips = Array.from(document.querySelectorAll('.diag-cat-chip[data-diag-cat]'));
  const diagNoteInput = document.getElementById('diag-note-input');
  const toggleDiagBrowser = document.getElementById('toggle-diag-browser');
  const btnTriggerDiag = document.getElementById('btn-trigger-diag');
  const diagStatus = document.getElementById('diag-status');
  const diagResultBox = document.getElementById('diag-result-box');
  const diagZipName = document.getElementById('diag-zip-name');
  const diagZipMeta = document.getElementById('diag-zip-meta');
  const btnDiagOpenFolder = document.getElementById('btn-diag-open-folder');
  const btnDiagCopyTemplate = document.getElementById('btn-diag-copy-template');
  const btnDiagOpenDiscord = document.getElementById('btn-diag-open-discord');
  const btnHardQuit = document.getElementById('btn-hard-quit');

  // Global header, feedback & footer
  const btnGuideOpen = document.getElementById('btn-guide-open');
  const btnDiscordOpen = document.getElementById('btn-discord-open');
  const feedbackBar = document.getElementById('popup-feedback');
  const footerConnDot = document.getElementById('footer-conn-dot');
  const mapTabStatus = document.getElementById('map-tab-status');
  const donateDrawer = document.getElementById('donate-drawer');
  const btnDonateToggle = document.getElementById('btn-donate-toggle');
  const btnDonateClose = document.getElementById('btn-donate-close');
  const btnDonateMomo = document.getElementById('btn-donate-momo');
  const donateMomoSub = document.getElementById('donate-momo-sub');
  const donateQrWrap = document.getElementById('donate-qr-wrap');
  const donateQrImg = document.getElementById('donate-qr-img');
  const updateDrawer = document.getElementById('update-drawer');
  const btnUpdateClose = document.getElementById('btn-update-close');
  const updateVerCurrent = document.getElementById('update-ver-current');
  const updateVerArrow = document.getElementById('update-ver-arrow');
  const updateVerLatest = document.getElementById('update-ver-latest');
  const updateShaPill = document.getElementById('update-sha-pill');
  const updateStatusText = document.getElementById('update-status-text');
  const updateProgressWrap = document.getElementById('update-progress-wrap');
  const updateProgressFill = document.getElementById('update-progress-fill');
  const updateProgressMeta = document.getElementById('update-progress-meta');
  const updateNotesBox = document.getElementById('update-notes-box');
  const btnUpdatePrimary = document.getElementById('btn-update-primary');
  const btnUpdateGithub = document.getElementById('btn-update-github');
  const selectUpdateMode = document.getElementById('select-update-mode');
  const updateMapStatus = document.getElementById('update-map-status');
  const btnSyncMapData = document.getElementById('btn-sync-map-data');
  const updateUninstallRow = document.getElementById('update-uninstall-row');
  const btnUninstallExtension = document.getElementById('btn-uninstall-extension');

  // Local state
  let currentConnected = false;
  let currentEngineActive = true;
  let currentLastStatus = null;
  let currentLastSync = null;
  let currentUpdateState = null;
  let updatePollTimer = null;
  let updateOfflineProbeTick = 0;
  let updateOfflineProbeInFlight = false;
  let updateActionBusy = false;
  let cachedTabCount = 0;
  let powerBusy = false;
  let hotkeysDirty = false;
  let activeRecordTarget = null;
  let activeExtRecord = null;
  let settingsInputMode = 'kb';
  let activeGpRecord = null;
  let gpRecordPollTimer = null;
  let gpConflictSeq = 0;
  let initialGpConflictChecked = false;
  let conflictCheckSeq = 0;
  let initialConflictChecked = false;
  let feedbackTimer = null;
  let diagHasCustomStatus = false;
  let selectedDiagCategory = '';
  let lastDiagBundle = null;
  let diagCaptureBusy = false;
  let lanRunning = false;
  let lanInfo = null;
  let lanBusy = false;
  let lanStatusFetchInFlight = false;
  let lastRenderedQrSvg = '';
  let uipiDismissed = false;
  let lastUipiMismatch = false;
  const confirmResetTimers = new WeakMap();

  function clearInlineConfirm(btn, normalText) {
    if (!btn) return;
    const prevTimer = confirmResetTimers.get(btn);
    if (prevTimer) {
      clearTimeout(prevTimer);
      confirmResetTimers.delete(btn);
    }
    delete btn.dataset.confirmArmed;
    btn.classList.remove('is-confirm-armed');
    if (typeof normalText === 'string') {
      setBtnLabel(btn, normalText);
    }
  }

  function armInlineConfirm(btn, getNormalLabel, getConfirmLabel, onConfirm, timeoutMs = 3000) {
    if (!btn) return;
    btn.addEventListener('click', async () => {
      if (btn.disabled) return;
      if (btn.dataset.confirmArmed !== '1') {
        btn.dataset.confirmArmed = '1';
        btn.classList.add('is-confirm-armed');
        setBtnLabel(btn, getConfirmLabel());
        const tid = setTimeout(() => {
          clearInlineConfirm(btn, getNormalLabel());
        }, timeoutMs);
        confirmResetTimers.set(btn, tid);
        return;
      }
      clearInlineConfirm(btn, getNormalLabel());
      await onConfirm();
    });
  }

  function setBackgroundInert(inert) {
    for (const el of popupInertTargets) {
      if (!el) continue;
      el.inert = Boolean(inert);
    }
  }

  function syncSaveHotkeysBtnState() {
    if (!btnSaveHotkeys) return;
    const needSave = Boolean(hotkeysDirty);
    btnSaveHotkeys.classList.toggle('pill-btn--primary', needSave);
    btnSaveHotkeys.classList.toggle('pill-btn--secondary', !needSave);
    setBtnLabel(
      btnSaveHotkeys,
      needSave || !currentConnected ? t('popup.hotkeys.save_btn') : t('popup.hotkeys.autosaved_btn')
    );
  }

  function syncRadarResetVisibility() {
    if (!btnRadarReset) return;
    const show = Boolean(currentConnected && toggleRadarEnabled && toggleRadarEnabled.checked);
    btnRadarReset.hidden = !show;
    btnRadarReset.disabled = !show;
  }

  const popupShellEl = document.querySelector('.popup-shell');

  function syncAutostartUI() {
    if (!autostartTray || !toggleAutostart) return;
    if (!currentConnected) {
      toggleAutostart.disabled = true;
      autostartTray.classList.add('is-disabled');
      if (autostartHint) autostartHint.hidden = true;
      return;
    }
    if (!currentAutostartSupported) {
      toggleAutostart.disabled = true;
      autostartTray.classList.add('is-disabled');
      if (autostartHint) {
        autostartHint.textContent = t('popup.autostart.unsupported_hint');
        autostartHint.hidden = false;
      }
      return;
    }
    toggleAutostart.disabled = false;
    autostartTray.classList.remove('is-disabled');
    if (autostartHint) autostartHint.hidden = true;
  }

  function syncDesktopAvailabilityUI() {
    const off = !currentConnected;
    if (popupShellEl) popupShellEl.classList.toggle('is-desktop-offline', off);
    const desktopInputs = [
      toggleAutoSync,
      toggleMinimapTracking,
      toggleNavHud,
      toggleRadarEnabled,
      toggleAudioEnabled,
      rangeAudioVolume,
      btnAudioTest,
      btnSwitchGame,
      selectMmapOverlayMode,
      btnLaunchBorderless,
      gpEnabledToggle,
      gpSafeAreaToggle,
      gpGlyphSelect,
      btnGpSafePreset,
      btnGpClearAll,
      ...audioCueButtons
    ];
    for (const el of desktopInputs) {
      if (el) el.disabled = off;
    }
    if (btnToggleLan && !lanBusy) {
      btnToggleLan.disabled = off;
    }
    const rowToggles = [
      toggleAutoSync && toggleAutoSync.closest('.t3-pair-cell'),
      toggleMinimapTracking && toggleMinimapTracking.closest('.t3-pair-cell'),
      toggleNavHud && toggleNavHud.closest('.t3-full-row'),
      toggleRadarEnabled && toggleRadarEnabled.closest('.t3-pair-cell'),
      audioSheetEl,
      btnLaunchBorderless && btnLaunchBorderless.closest('.tools-row'),
      btnToggleLan && btnToggleLan.closest('.tools-row')
    ];
    for (const container of rowToggles) {
      if (container) container.classList.toggle('is-desktop-disabled', off);
    }
    if (off && hudSubGroup) {
      hudSubGroup.classList.add('is-disabled');
      if (selectHudPosition) selectHudPosition.disabled = true;
      if (selectHudGuideZoom) selectHudGuideZoom.disabled = true;
      if (btnHudEdit) btnHudEdit.disabled = true;
      if (toggleHudCapture) toggleHudCapture.disabled = true;
      if (toggleHudGuideVideo) toggleHudGuideVideo.disabled = true;
      if (toggleHudCombatFade) toggleHudCombatFade.disabled = true;
      if (toggleVideoFollow) toggleVideoFollow.disabled = true;
    } else {
      syncHudSubGroupState();
    }
    syncRadarResetVisibility();
    syncSaveHotkeysBtnState();
    syncAutostartUI();
  }

  function setBtnLabel(btn, text) {
    if (!btn) return;
    const lbl = btn.querySelector('.btn-label');
    if (lbl) {
      lbl.textContent = text;
    } else {
      btn.textContent = text;
    }
  }

  function updateOpenMapButtonLabel() {
    if (!btnOpenMap) return;
    const provId = selectMapProvider ? String(selectMapProvider.value || 'hoyolab') : 'hoyolab';
    const providerNames = {
      hoyolab: 'HoYoLAB',
      miyoushe: t('popup.provider.miyoushe'),
      kongying: 'Kongying',
      appsample: 'AppSample'
    };
    const name = providerNames[provId] || 'HoYoLAB';
    setBtnLabel(btnOpenMap, t('popup.action.open_map'));
    btnOpenMap.title = t('popup.action.open_map_provider', { provider: name });
  }

  function syncHudSubGroupState() {
    if (!toggleNavHud) return;
    const enabled = Boolean(toggleNavHud.checked);
    if (hudSubGroup) {
      hudSubGroup.classList.toggle('is-disabled', !enabled);
    }
    if (selectHudPosition) selectHudPosition.disabled = !enabled;
    if (selectHudGuideZoom) selectHudGuideZoom.disabled = !enabled;
    if (btnHudEdit) btnHudEdit.disabled = !enabled || hudEditBusy;
    if (toggleHudCapture) toggleHudCapture.disabled = !enabled;
    if (toggleHudGuideVideo) toggleHudGuideVideo.disabled = !enabled;
    if (toggleHudCombatFade) toggleHudCombatFade.disabled = !enabled;
    if (toggleVideoFollow) toggleVideoFollow.disabled = !enabled;
  }

  function renderLangToggleUI(lang) {
    if (btnLangToggle) btnLangToggle.value = lang;
  }

  function applyLanguageToPopup() {
    if (!isI18nReady()) return;
    const lang = getActiveLang();
    renderLangToggleUI(lang);
    if (window.GHI18n && typeof window.GHI18n.applyDom === 'function') {
      window.GHI18n.applyDom(document);
    }
    updateOpenMapButtonLabel();
    if (donateMomoSub && donateQrWrap) {
      donateMomoSub.textContent = donateQrWrap.hidden
        ? t('popup.donate.momo_sub')
        : t('popup.donate.momo_hide');
    }
    document.title = t('popup.title');
    for (const [act, rec] of Object.entries(recorders)) {
      if (rec.box.classList.contains('is-recording')) {
        const isCompact = act !== 'switch' && act !== 'debug';
        rec.display.textContent = isCompact ? t('popup.hotkeys.press_key_short') : t('popup.hotkeys.press_key');
        rec.badge.textContent = t('popup.hotkeys.badge_listening');
      } else if (rec.box.classList.contains('is-dirty')) {
        rec.badge.textContent = t('popup.hotkeys.badge_unsaved');
      } else {
        rec.badge.textContent = t('popup.hotkeys.badge_change');
      }
    }
    syncSaveHotkeysBtnState();
    syncAutostartUI();
    if (!diagHasCustomStatus) {
      diagStatus.textContent = t('popup.diag.ready');
    }
    if (!diagCaptureBusy && btnTriggerDiag) {
      setBtnLabel(btnTriggerDiag, t('popup.diag.btn'));
    }
    if (lastDiagBundle && diagZipMeta) {
      renderDiagResultMeta(lastDiagBundle);
    }
    if (settingsModeTitle) {
      settingsModeTitle.textContent = settingsInputMode === 'gp'
        ? t('popup.gamepad.section')
        : t('popup.hotkeys.section');
    }
    for (const [act, slot] of Object.entries(gpBoxes)) {
      if (activeGpRecord === act) {
        if (slot.display) slot.display.textContent = t('popup.gamepad.press_btn');
        if (slot.badge) slot.badge.textContent = t('popup.hotkeys.badge_listening');
      } else if (slot.badge) {
        slot.badge.textContent = t('popup.gamepad.badge_set');
      }
    }
    applyState({
      connected: currentConnected,
      engineActive: currentEngineActive,
      statusData: currentLastStatus,
      lastSync: currentLastSync,
      tabCount: cachedTabCount
    });
    renderSavedRoutesSelect();
    if (!wishBusy && btnWishImport) {
      setBtnLabel(btnWishImport, t('popup.wish.import_btn'));
    }
    if (lastWishProbe) {
      renderWishCacheStatus(lastWishProbe);
    }
  }

  function showFeedback(text, variant = 'warn', autoHideMs = 0) {
    if (feedbackTimer) {
      clearTimeout(feedbackTimer);
      feedbackTimer = null;
    }
    feedbackBar.classList.remove('is-error', 'is-success');
    if (!text) {
      feedbackBar.hidden = true;
      feedbackBar.textContent = '';
      return;
    }
    feedbackBar.hidden = false;
    feedbackBar.textContent = text;
    if (variant === 'error') {
      feedbackBar.classList.add('is-error');
    } else if (variant === 'success') {
      feedbackBar.classList.add('is-success');
    }
    const hideMs = autoHideMs > 0 ? autoHideMs : (variant === 'error' ? 5000 : 4000);
    feedbackTimer = setTimeout(() => {
      feedbackBar.hidden = true;
      feedbackBar.textContent = '';
      feedbackBar.classList.remove('is-error', 'is-success');
    }, hideMs);
  }

  if (feedbackBar) {
    feedbackBar.addEventListener('click', () => showFeedback(''));
  }

  function renderSafeQrSvg(container, svgMarkup) {
    if (!container) return;
    if (!svgMarkup || typeof svgMarkup !== 'string') {
      while (container.firstChild) container.removeChild(container.firstChild);
      lastRenderedQrSvg = '';
      return;
    }
    if (svgMarkup === lastRenderedQrSvg && container.firstChild) {
      return;
    }
    try {
      const parser = new DOMParser();
      const doc = parser.parseFromString(svgMarkup, 'image/svg+xml');
      const root = doc && doc.documentElement;
      if (!root || root.nodeName.toLowerCase() !== 'svg' || doc.querySelector('parsererror')) {
        return;
      }
      const SVG_NS = 'http://www.w3.org/2000/svg';
      const ALLOWED_TAGS = new Set(['svg', 'rect', 'path', 'g']);
      const ALLOWED_ATTRS = new Set([
        'viewbox', 'width', 'height', 'shape-rendering', 'role', 'aria-label',
        'd', 'fill', 'x', 'y', 'rx', 'ry'
      ]);
      const cloneSafe = (node) => {
        const tag = node.nodeName.toLowerCase();
        if (!ALLOWED_TAGS.has(tag)) return null;
        const el = document.createElementNS(SVG_NS, tag);
        if (node.attributes) {
          for (const attr of Array.from(node.attributes)) {
            const nameLower = attr.name.toLowerCase();
            if (ALLOWED_ATTRS.has(nameLower)) {
              const properName = nameLower === 'viewbox' ? 'viewBox' : attr.name;
              el.setAttribute(properName, attr.value);
            }
          }
        }
        for (const child of Array.from(node.childNodes)) {
          if (child.nodeType === 1) {
            const safeChild = cloneSafe(child);
            if (safeChild) el.appendChild(safeChild);
          }
        }
        return el;
      };
      const safeSvg = cloneSafe(root);
      if (safeSvg) {
        while (container.firstChild) container.removeChild(container.firstChild);
        container.appendChild(safeSvg);
        lastRenderedQrSvg = svgMarkup;
      }
    } catch (e) {}
  }

  function renderLanCompanionUI() {
    if (lanStatusBadge) {
      lanStatusBadge.classList.toggle('is-on', lanRunning);
      lanStatusBadge.classList.toggle('is-off', !lanRunning);
      lanStatusBadge.textContent = lanRunning ? t('popup.lan.status_on') : t('popup.lan.status_off');
    }
    if (btnToggleLan && !lanBusy) {
      setBtnLabel(btnToggleLan, lanRunning ? t('popup.lan.stop_btn') : t('popup.lan.start_btn'));
      btnToggleLan.classList.toggle('btn-brass', lanRunning);
      btnToggleLan.classList.toggle('btn-primary', !lanRunning);
      btnToggleLan.classList.toggle('is-lan-on', lanRunning);
      btnToggleLan.disabled = !currentConnected;
    }
    if (lanDetails) {
      lanDetails.hidden = !lanRunning;
    }
    if (lanRunning && lanInfo && typeof lanInfo === 'object') {
      if (lanPinCode) {
        lanPinCode.textContent = lanInfo.pin ? String(lanInfo.pin) : '------';
      }
      if (lanUrlText) {
        const urlStr = lanInfo.url ? String(lanInfo.url) : '';
        lanUrlText.textContent = urlStr;
        lanUrlText.title = urlStr;
      }
      if (lanClientsText) {
        const cnt = typeof lanInfo.client_count === 'number' ? lanInfo.client_count : 0;
        lanClientsText.textContent = t('popup.lan.clients', { count: cnt });
      }
      if (lanQrBox) {
        renderSafeQrSvg(lanQrBox, lanInfo.qr_svg || '');
      }
    } else if (!lanRunning && lanQrBox) {
      renderSafeQrSvg(lanQrBox, '');
    }
  }

  async function fetchLanStatus() {
    if (lanStatusFetchInFlight || !currentConnected) return;
    lanStatusFetchInFlight = true;
    try {
      const res = await apiRequest('/lan_companion', 'POST', { action: 'status' });
      if (res && res.ok && res.data && typeof res.data === 'object') {
        const isOn = Boolean(res.data.running || res.data.is_running);
        lanRunning = isOn;
        lanInfo = isOn ? res.data : null;
        renderLanCompanionUI();
      }
    } finally {
      lanStatusFetchInFlight = false;
    }
  }

  function switchTab(tabName) {
    activeTabName = tabName;
    if (activeRecordTarget || activeExtRecord) {
      stopRecording(null, null, false);
    }
    if (tabName !== 'settings' && activeGpRecord) {
      stopGamepadRecording(true);
    }
    for (const btn of tabButtons) {
      const active = btn.getAttribute('data-tab') === tabName;
      btn.classList.toggle('is-active', active);
      btn.setAttribute('aria-selected', active ? 'true' : 'false');
    }
    for (const [key, panel] of Object.entries(tabPanels)) {
      if (panel) {
        panel.hidden = key !== tabName;
      }
    }
    if (tabName === 'tools' && currentConnected) {
      refreshRouteStatus();
      if (lanRunning && (!lanInfo || !lanInfo.qr_svg)) fetchLanStatus();
    }
    if (tabName === 'wish') {
      refreshWishCacheStatus();
    }
    if (tabName === 'settings') {
      if (settingsInputMode === 'gp') {
        checkGamepadConflicts();
      } else {
        checkHotkeyConflicts();
      }
    }
  }

  function renderTelemetry(lastSync) {
    currentLastSync = lastSync || null;
    const valid = Boolean(
      lastSync &&
      typeof lastSync === 'object' &&
      typeof lastSync.lat === 'number' &&
      typeof lastSync.lng === 'number'
    );

    if (!valid) {
      syncFloorBadge.hidden = true;
      syncFloorBadge.classList.remove('is-underground');
      syncLocation.textContent = t('popup.telemetry.empty');
      syncLocation.classList.add('is-empty');
      syncCoordsRow.hidden = true;
      return;
    }

    const mapName = lastSync.map_name || (lastSync.map_id ? `Map ${lastSync.map_id}` : 'Teyvat');
    const areaPart = lastSync.area_name ? ` • ${lastSync.area_name}` : '';
    syncLocation.textContent = `${mapName}${areaPart}`;
    syncLocation.classList.remove('is-empty');

    syncFloorBadge.hidden = false;
    if (lastSync.is_underground) {
      syncFloorBadge.textContent = t('popup.telemetry.floor_underground', { floor: lastSync.floor || 'B1' });
      syncFloorBadge.classList.add('is-underground');
    } else {
      syncFloorBadge.textContent = (lastSync.floor && lastSync.floor !== 'G')
        ? lastSync.floor
        : t('popup.telemetry.floor_surface');
      syncFloorBadge.classList.remove('is-underground');
    }

    syncCoordsRow.hidden = false;
    syncCoords.textContent = `(${lastSync.lat.toFixed(1)}, ${lastSync.lng.toFixed(1)})`;
    syncTime.textContent = formatRelativeTime(lastSync.ts);
  }

  function renderHotkeysFromStatus(statusData) {
    if (!statusData || typeof statusData !== 'object' || hotkeysDirty || activeRecordTarget || activeExtRecord) {
      return;
    }
    const mappings = [
      { key: 'switch', raw: statusData.hotkey_switch, disp: statusData.display_name_switch },
      { key: 'debug', raw: statusData.hotkey_debug, disp: statusData.display_name_debug },
      ...Object.keys(NAV_HOTKEY_DEFAULTS).map((k) => ({
        key: k,
        raw: statusData[`hotkey_${k}`],
        disp: statusData[`display_name_${k}`]
      }))
    ];
    for (const m of mappings) {
      const rec = recorders[m.key];
      if (!rec || isControlBusy(`kb_slot:${m.key}`)) continue;
      if (m.raw) rec.val = String(m.raw).trim().toLowerCase();
      if (m.disp) {
        rec.displayText = String(m.disp).trim();
        rec.display.textContent = rec.displayText;
      }
      rec.box.classList.remove('is-dirty');
      rec.badge.textContent = t('popup.hotkeys.badge_change');
    }
    if (!initialConflictChecked && currentConnected) {
      initialConflictChecked = true;
      checkHotkeyConflicts();
    }
  }

  let cachedActiveProvider = null;
  let cachedProviderCounts = null;

  function applyState({ connected, engineActive, statusData, lastSync, tabCount, activeProvider, providerCounts }) {
    if (typeof connected === 'boolean') currentConnected = connected;
    if (typeof engineActive === 'boolean') currentEngineActive = engineActive;
    if (statusData !== undefined) currentLastStatus = statusData;
    if (typeof tabCount === 'number') cachedTabCount = tabCount;
    if (providerCounts && typeof providerCounts === 'object') cachedProviderCounts = providerCounts;
    const backendProv = (currentLastStatus && typeof currentLastStatus.active_map_provider === 'string' && currentLastStatus.active_map_provider)
      ? currentLastStatus.active_map_provider
      : null;
    if (backendProv && currentConnected) {
      cachedActiveProvider = backendProv;
    } else if (typeof activeProvider === 'string' && activeProvider) {
      cachedActiveProvider = activeProvider;
    } else if (tabCount === 0) {
      cachedActiveProvider = null;
    }
    if (lastSync !== undefined) {
      currentLastSync = lastSync || null;
    }
    if (!isI18nReady()) {
      return;
    }

    const baseTabText = t('popup.footer.map_tabs', { count: cachedTabCount });
    const distinctSources = cachedProviderCounts
      ? Object.values(cachedProviderCounts).filter((n) => Number(n) > 0).length
      : 0;
    if (cachedTabCount > 0 && cachedActiveProvider && window.GHMapProviders) {
      const pMeta = window.GHMapProviders.getProvider(cachedActiveProvider);
      mapTabStatus.textContent = distinctSources >= 2
        ? `★ ${pMeta.shortName} · ${baseTabText}`
        : `${pMeta.shortName} · ${baseTabText}`;
    } else {
      mapTabStatus.textContent = baseTabText;
    }

    const verRaw = (currentLastStatus && currentLastStatus.version) ? String(currentLastStatus.version) : '5.17.1';
    const curVerText = verRaw.startsWith('v') ? verRaw : `v${verRaw}`;
    const updSummary = (currentUpdateState && typeof currentUpdateState === 'object')
      ? currentUpdateState
      : ((currentLastStatus && currentLastStatus.app_update && typeof currentLastStatus.app_update === 'object')
          ? currentLastStatus.app_update
          : null);
    const updPhase = (updSummary && typeof updSummary.phase === 'string') ? updSummary.phase : 'idle';
    const hasUpdate = Boolean(currentConnected && updSummary && updSummary.has_update && updSummary.latest_version);
    const latestClean = hasUpdate ? String(updSummary.latest_version).replace(/^v/i, '') : '';
    const isChecking = Boolean(currentConnected && updPhase === 'checking');
    const isDownloading = Boolean(currentConnected && (updPhase === 'downloading' || updPhase === 'verifying'));
    const isReady = Boolean(hasUpdate && (updPhase === 'ready_to_install' || updSummary.verified_ready));
    const dlPct = (updSummary && typeof updSummary.progress_pct === 'number')
      ? Math.max(0, Math.min(100, Math.round(updSummary.progress_pct)))
      : 0;
    if (versionBadge) {
      versionBadge.classList.remove('has-update', 'is-checking', 'is-downloading', 'is-ready');
      if (isDownloading) {
        versionBadge.classList.add('is-downloading');
        setBtnLabel(versionBadge, `${dlPct}%`);
        versionBadge.title = t('popup.update.badge_downloading_title', {
          latest: latestClean || curVerText.replace(/^v/i, ''),
          pct: dlPct
        });
      } else if (isChecking) {
        versionBadge.classList.add('is-checking');
        setBtnLabel(versionBadge, curVerText);
        versionBadge.title = t('popup.update.status_checking');
      } else if (isReady) {
        versionBadge.classList.add('is-ready');
        setBtnLabel(versionBadge, `v${latestClean}`);
        versionBadge.title = t('popup.update.badge_ready_title', { latest: latestClean });
      } else if (hasUpdate) {
        versionBadge.classList.add('has-update');
        setBtnLabel(versionBadge, `v${latestClean}`);
        versionBadge.title = t('popup.update.badge_new_title', { latest: latestClean });
      } else {
        setBtnLabel(versionBadge, curVerText);
        versionBadge.title = t('popup.update.badge_title');
      }
    }
    renderUpdateDrawerUI();

    statusPill.classList.remove('is-online', 'is-standby', 'is-offline');
    if (footerConnDot) footerConnDot.classList.remove('is-online', 'is-standby', 'is-offline');
    if (currentConnected && currentEngineActive) {
      statusPill.classList.add('is-online');
      if (footerConnDot) footerConnDot.classList.add('is-online');
      statusText.textContent = t('popup.status.active');
    } else if (currentConnected && !currentEngineActive) {
      statusPill.classList.add('is-standby');
      if (footerConnDot) footerConnDot.classList.add('is-standby');
      statusText.textContent = t('popup.status.standby');
    } else {
      statusPill.classList.add('is-offline');
      if (footerConnDot) footerConnDot.classList.add('is-offline');
      statusText.textContent = t('popup.status.offline');
    }

    if (!powerBusy) {
      if (btnPowerToggle) btnPowerToggle.classList.remove('is-active', 'is-busy');
      if (btnPowerStandby) btnPowerStandby.classList.remove('is-active', 'is-busy');
      if (btnHardQuit) btnHardQuit.classList.remove('is-active', 'is-busy');
      setBtnLabel(btnPowerToggle, t('popup.power.active.label'));
      if (btnPowerStandby) setBtnLabel(btnPowerStandby, t('popup.power.standby.label'));
      if (btnHardQuit) setBtnLabel(btnHardQuit, t('popup.power.quit.label'));

      if (currentConnected && currentEngineActive) {
        powerTitle.textContent = t('popup.power.active.title');
        powerDesc.textContent = t('popup.power.active.desc');
        if (btnPowerToggle) {
          btnPowerToggle.classList.add('is-active');
          btnPowerToggle.setAttribute('aria-pressed', 'true');
          btnPowerToggle.disabled = false;
        }
        if (btnPowerStandby) {
          btnPowerStandby.setAttribute('aria-pressed', 'false');
          btnPowerStandby.disabled = false;
        }
        if (btnHardQuit) {
          btnHardQuit.setAttribute('aria-pressed', 'false');
          btnHardQuit.disabled = false;
        }
        nativeHostBanner.hidden = true;
      } else if (currentConnected && !currentEngineActive) {
        powerTitle.textContent = t('popup.power.standby.title');
        powerDesc.textContent = t('popup.power.standby.desc');
        if (btnPowerToggle) {
          btnPowerToggle.setAttribute('aria-pressed', 'false');
          btnPowerToggle.disabled = false;
        }
        if (btnPowerStandby) {
          btnPowerStandby.classList.add('is-active');
          btnPowerStandby.setAttribute('aria-pressed', 'true');
          btnPowerStandby.disabled = false;
        }
        if (btnHardQuit) {
          btnHardQuit.setAttribute('aria-pressed', 'false');
          btnHardQuit.disabled = false;
        }
        nativeHostBanner.hidden = true;
      } else {
        powerTitle.textContent = t('popup.power.offline.title');
        powerDesc.textContent = t('popup.power.offline.desc');
        if (btnPowerToggle) {
          btnPowerToggle.setAttribute('aria-pressed', 'false');
          btnPowerToggle.disabled = false;
        }
        if (btnPowerStandby) {
          btnPowerStandby.setAttribute('aria-pressed', 'false');
          btnPowerStandby.disabled = true;
        }
        if (btnHardQuit) {
          btnHardQuit.classList.add('is-active');
          btnHardQuit.setAttribute('aria-pressed', 'true');
          btnHardQuit.disabled = true;
        }
      }
    }

    const uipiMismatch = Boolean(
      currentConnected &&
      currentLastStatus &&
      (currentLastStatus.uipi_mismatch === true || currentLastStatus.uipi_blocked === true)
    );
    if (!uipiMismatch || !currentConnected) {
      uipiDismissed = false;
    }
    lastUipiMismatch = uipiMismatch;
    if (uipiWarningBanner) {
      uipiWarningBanner.hidden = !uipiMismatch || uipiDismissed;
    }

    if (currentLastStatus && typeof currentLastStatus === 'object') {
      if (toggleAutoSync && typeof currentLastStatus.auto_sync_m === 'boolean' && !isControlBusy('auto_sync')) {
        toggleAutoSync.checked = currentLastStatus.auto_sync_m;
      }
      if (typeof currentLastStatus.autostart_supported === 'boolean') {
        currentAutostartSupported = currentLastStatus.autostart_supported;
      }
      if (toggleAutostart && typeof currentLastStatus.autostart_enabled === 'boolean' && !isControlBusy('autostart')) {
        toggleAutostart.checked = currentLastStatus.autostart_enabled;
      }
      syncAutostartUI();
      if (toggleMinimapTracking && typeof currentLastStatus.minimap_tracking === 'boolean' && !isControlBusy('minimap_tracking')) {
        toggleMinimapTracking.checked = currentLastStatus.minimap_tracking;
      }
      if (toggleNavHud && typeof currentLastStatus.nav_hud_enabled === 'boolean' && !isControlBusy('nav_hud')) {
        toggleNavHud.checked = currentLastStatus.nav_hud_enabled;
      }
      syncHudSubGroupState();
      if (selectHudPosition && typeof currentLastStatus.nav_hud_position === 'string' && document.activeElement !== selectHudPosition && !isControlBusy('hud_position')) {
        const pos = currentLastStatus.nav_hud_position;
        if (Array.from(selectHudPosition.options).some((o) => o.value === pos)) {
          selectHudPosition.value = pos;
        }
      }
      if (btnHudEdit && !hudEditBusy) {
        btnHudEdit.classList.toggle('is-active', currentLastStatus.nav_hud_edit_mode === true);
      }
      if (toggleHudCapture && typeof currentLastStatus.nav_hud_capture_visible === 'boolean' && !isControlBusy('hud_capture')) {
        toggleHudCapture.checked = currentLastStatus.nav_hud_capture_visible;
      }
      if (toggleHudCombatFade && typeof currentLastStatus.combat_auto_fade === 'boolean' && !isControlBusy('hud_combat_fade')) {
        toggleHudCombatFade.checked = currentLastStatus.combat_auto_fade;
      }
      syncGuideVideoToggle();
      syncVideoFollowToggle();
      if (selectHudGuideZoom && typeof currentLastStatus.nav_hud_guide_zoom_mode === 'string' && document.activeElement !== selectHudGuideZoom && !isControlBusy('hud_guide_zoom')) {
        const zmode = currentLastStatus.nav_hud_guide_zoom_mode;
        if (Array.from(selectHudGuideZoom.options).some((o) => o.value === zmode)) {
          selectHudGuideZoom.value = zmode;
        }
      }
      if (selectMmapOverlayMode && typeof currentLastStatus.mmap_overlay_mode === 'string' && document.activeElement !== selectMmapOverlayMode && !isControlBusy('mmap_overlay_mode')) {
        const ovMode = currentLastStatus.mmap_overlay_mode;
        if (Array.from(selectMmapOverlayMode.options).some((o) => o.value === ovMode)) {
          selectMmapOverlayMode.value = ovMode;
        }
      }
      if (toggleAudioEnabled && typeof currentLastStatus.audio_enabled === 'boolean' && !isControlBusy('audio_enabled')) {
        toggleAudioEnabled.checked = currentLastStatus.audio_enabled;
      }
      if (rangeAudioVolume && typeof currentLastStatus.audio_volume === 'number' && document.activeElement !== rangeAudioVolume && !audioVolumeDragging && !isControlBusy('audio_volume')) {
        const clampedVol = Math.max(0, Math.min(100, Math.round(currentLastStatus.audio_volume)));
        rangeAudioVolume.value = String(clampedVol);
        rangeAudioVolume.style.setProperty('--vol-pct', `${clampedVol}%`);
        if (audioVolFill) audioVolFill.style.width = `${clampedVol}%`;
        if (audioVolThumb) audioVolThumb.style.left = `${clampedVol}%`;
        if (audioVolumeValue) {
          audioVolumeValue.textContent = `${clampedVol}%`;
        }
      }
      if (audioVolRow && toggleAudioEnabled) {
        audioVolRow.classList.toggle('is-muted', !toggleAudioEnabled.checked);
      }
      if (currentLastStatus.audio_cues && typeof currentLastStatus.audio_cues === 'object') {
        syncAudioCuesUi(currentLastStatus.audio_cues);
      }
      if (audioCuesRow && toggleAudioEnabled) {
        audioCuesRow.classList.toggle('is-muted', !toggleAudioEnabled.checked);
      }
      if (toggleRadarEnabled && typeof currentLastStatus.radar_enabled === 'boolean' && !isControlBusy('radar')) {
        toggleRadarEnabled.checked = currentLastStatus.radar_enabled;
      }
      renderHotkeysFromStatus(currentLastStatus);
      renderGamepadFromStatus(currentLastStatus.gamepad);

      if (!lanBusy) {
        const nextLanOn = Boolean(
          currentConnected && (
            currentLastStatus.lan_companion_running === true ||
            (currentLastStatus.lan_companion && (currentLastStatus.lan_companion.running || currentLastStatus.lan_companion.is_running))
          )
        );
        lanRunning = nextLanOn;
        if (nextLanOn) {
          if (currentLastStatus.lan_companion && currentLastStatus.lan_companion.qr_svg) {
            lanInfo = currentLastStatus.lan_companion;
          } else if (!lanInfo || !lanInfo.qr_svg) {
            fetchLanStatus();
          }
        } else {
          lanInfo = null;
        }
      }
    } else if (!currentConnected && !lanBusy) {
      lanRunning = false;
      lanInfo = null;
    }

    renderLanCompanionUI();
    renderRouteCardStatus(cachedRouteStatus);
    syncDesktopAvailabilityUI();

    if (lastSync !== undefined) {
      renderTelemetry(lastSync);
    }
  }

  async function refreshFromBg() {
    if (!isI18nReady()) {
      return null;
    }
    const reqGen = localControlEditGen;
    const bgState = await sendBg({ kind: 'GET_STATE' });
    if (reqGen !== localControlEditGen) {
      return bgState;
    }
    if (bgState && typeof bgState === 'object') {
      if (bgState.lastUpdateState && typeof bgState.lastUpdateState === 'object') {
        currentUpdateState = bgState.lastUpdateState;
      }
      applyState({
        connected: Boolean(bgState.connected),
        engineActive: typeof bgState.engineActive === 'boolean' ? bgState.engineActive : true,
        statusData: bgState.lastStatus || null,
        lastSync: bgState.lastSync !== undefined ? bgState.lastSync : currentLastSync,
        tabCount: typeof bgState.tabCount === 'number' ? bgState.tabCount : cachedTabCount,
        activeProvider: (bgState.lastStatus && bgState.lastStatus.active_map_provider) || bgState.activeProvider || null,
        providerCounts: bgState.providerCounts || null
      });
      if (activeTabName === 'tools' && currentConnected) {
        refreshRouteStatus();
      }
    }
    return bgState;
  }

  async function initPopup() {
    if (window.GHI18n && typeof window.GHI18n.init === 'function') {
      await window.GHI18n.init();
    }
    const storedPrefs = await readLocalStorage(['gh_compact_ui', 'gh_export_format', 'gh_preferred_provider', 'gh_paimon_prefs']);
    if (storedPrefs && storedPrefs.gh_paimon_prefs && typeof storedPrefs.gh_paimon_prefs === 'object') {
      const p = storedPrefs.gh_paimon_prefs;
      wishPrefs = {
        server: ['auto', 'Asia', 'America', 'Europe', 'China'].includes(p.server) ? p.server : 'auto',
        autoSave: Boolean(p.autoSave),
        inPageBtn: p.inPageBtn !== false
      };
    }
    if (selectWishServer) selectWishServer.value = wishPrefs.server;
    if (toggleWishAutoSave) toggleWishAutoSave.checked = wishPrefs.autoSave;
    if (toggleWishInpageBtn) toggleWishInpageBtn.checked = wishPrefs.inPageBtn;
    if (toggleCompactUi) {
      toggleCompactUi.checked = Boolean(storedPrefs.gh_compact_ui);
    }
    if (selectMapProvider && typeof storedPrefs.gh_preferred_provider === 'string') {
      const allowed = ['hoyolab', 'miyoushe', 'kongying', 'appsample'];
      if (allowed.includes(storedPrefs.gh_preferred_provider)) {
        selectMapProvider.value = storedPrefs.gh_preferred_provider;
      }
    }
    if (selectExportFormat && typeof storedPrefs.gh_export_format === 'string') {
      const valid = ['kongying', 'appsample', 'canonical'];
      if (valid.includes(storedPrefs.gh_export_format)) {
        selectExportFormat.value = storedPrefs.gh_export_format;
      }
    }
    applyLanguageToPopup();

    const bgState = await refreshFromBg();
    let res = await apiRequest('/status', 'GET');
    if (res && res.ok && res.data) {
      if (window.GHI18n) {
        if (!window.GHI18n.hasExplicitPreference()) {
          if (res.data.language) {
            await window.GHI18n.setLang(res.data.language, { explicit: false });
            applyLanguageToPopup();
          }
        } else {
          const extLang = getActiveLang();
          const desktopSetting = typeof res.data.language_setting === 'string'
            ? res.data.language_setting.toLowerCase()
            : 'auto';
          if (desktopSetting === 'auto' && res.data.language && res.data.language !== extLang) {
            const setRes = await apiRequest('/set_language', 'POST', { language: extLang }).catch(() => null);
            if (setRes && setRes.ok) {
              const refreshed = await apiRequest('/status', 'GET').catch(() => null);
              if (refreshed && refreshed.ok && refreshed.data) {
                res = refreshed;
              }
            }
          }
        }
      }
      const nextEngine = typeof res.data.engine_active === 'boolean' ? res.data.engine_active : true;
      const nextSync = Object.prototype.hasOwnProperty.call(res.data, 'last_sync')
        ? res.data.last_sync
        : (bgState ? bgState.lastSync : null);
      applyState({
        connected: true,
        engineActive: nextEngine,
        statusData: res.data,
        lastSync: nextSync,
        tabCount: cachedTabCount
      });
      refreshRouteStatus();
      if (activeTabName === 'wish') {
        refreshWishCacheStatus();
      }
    } else {
      applyState({
        connected: false,
        engineActive: false,
        statusData: (bgState && bgState.lastStatus) || null,
        lastSync: (bgState && bgState.lastSync) || null,
        tabCount: cachedTabCount
      });
      renderRouteCardStatus({ active: false });
      renderWishCacheStatus({ engineOffline: true });
    }
  }

  // Smart Conflict Advisor + NVIDIA Overlay Remapper (Tab 3)
  function collectCurrentBindings() {
    const bindings = {};
    for (const act of HOTKEY_ACTIONS) {
      const rec = recorders[act];
      if (rec && rec.val) {
        bindings[act] = String(rec.val).trim().toLowerCase();
      }
    }
    return bindings;
  }

  function buildLocalDuplicateResults(bindings) {
    const byKey = new Map();
    for (const [act, hk] of Object.entries(bindings || {})) {
      if (!hk) continue;
      if (!byKey.has(hk)) byKey.set(hk, []);
      byKey.get(hk).push(act);
    }
    const actions = {};
    for (const [act, hk] of Object.entries(bindings || {})) {
      const peers = (byKey.get(hk) || []).filter((x) => x !== act);
      const conflicts = peers.map((otherAct) => ({
        kind: 'internal',
        severity: 'error',
        app_id: 'genshin_helper',
        app_name: 'Genshin Helper',
        shortcut_id: otherAct,
        can_remap: false,
        message: t('popup.hotkeys.duplicate_error', { key: hk.toUpperCase() })
      }));
      actions[act] = { hotkey: hk, ok: conflicts.length === 0, severity: conflicts.length ? 'error' : 'ok', conflicts, suggestions: [] };
    }
    return { ok: true, actions, active_backups: [] };
  }

  function renderBackupsBar(backups) {
    if (!hotkeyBackupsBar) return;
    hotkeyBackupsBar.textContent = '';
    const list = Array.isArray(backups) ? backups : [];
    if (list.length === 0) {
      hotkeyBackupsBar.hidden = true;
      return;
    }
    hotkeyBackupsBar.hidden = false;

    const titleEl = document.createElement('div');
    titleEl.className = 'backups-title';
    titleEl.textContent = t('popup.hotkeys.backups_title');
    hotkeyBackupsBar.appendChild(titleEl);

    const lang = getActiveLang();
    for (const b of list) {
      const row = document.createElement('div');
      row.className = 'backup-row';

      const desc = (
        lang === 'ja'
          ? (b.desc_ja || b.desc_en)
          : (lang === 'ru'
              ? (b.desc_ru || b.desc_en)
              : (lang === 'zh-hans'
                  ? (b.desc_zh || b.desc_en)
                  : (lang === 'en' ? b.desc_en : b.desc_vi)))
      ) || b.shortcut_id || '';
      const origDisp = b.original_display || b.original_hotkey || '';
      const curDisp = b.current_display || b.current_hotkey || '';
      const infoEl = document.createElement('span');
      infoEl.className = 'backup-info';
      infoEl.textContent = `${b.app_name || 'NVIDIA'} (${desc}): ${origDisp} -> ${curDisp}`;

      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'btn-backup-restore';
      btn.textContent = t('popup.hotkeys.restore_btn', { old_key: origDisp });
      btn.addEventListener('click', async () => {
        btn.disabled = true;
        btn.textContent = t('popup.hotkeys.restoring');
        const res = await apiRequest('/restore_external_hotkey', 'POST', {
          app_id: b.app_id,
          shortcut_id: b.shortcut_id
        });
        if (res && res.ok && res.data && res.data.ok) {
          showFeedback(
            t('popup.hotkeys.restore_ok', {
              old_key: res.data.restored_display || origDisp,
              app: b.app_name || 'NVIDIA Overlay'
            }),
            'success',
            3200
          );
          checkHotkeyConflicts();
        } else {
          btn.disabled = false;
          btn.textContent = t('popup.hotkeys.restore_btn', { old_key: origDisp });
          const errMsg = (res && res.data && res.data.error) || (res && res.error) || 'Error';
          showFeedback(t('popup.hotkeys.restore_err', { error: errMsg }), 'error', 3600);
        }
      });

      row.appendChild(infoEl);
      row.appendChild(btn);
      hotkeyBackupsBar.appendChild(row);
    }
  }

  function renderConflictAnalysis(data) {
    const actions = (data && data.actions && typeof data.actions === 'object') ? data.actions : {};
    if (hotkeyConflictsTray) {
      hotkeyConflictsTray.textContent = '';
    }
    let trayCount = 0;

    for (const act of HOTKEY_ACTIONS) {
      const groupEl = document.querySelector(`.recorder-group[data-group="${act}"]`);
      const rec = recorders[act];
      const infoDot = document.querySelector(`.hk-info-dot[data-hk-info="${act}"]`);
      if (groupEl) {
        const oldPanel = groupEl.querySelector('.hotkey-conflict-panel');
        if (oldPanel) oldPanel.remove();
        groupEl.classList.remove('has-conflict');
      }
      if (rec && rec.box) {
        rec.box.classList.remove('is-conflict-warn', 'is-conflict-err');
      }
      if (infoDot) {
        infoDot.hidden = true;
        infoDot.removeAttribute('title');
        infoDot.setAttribute('aria-label', '');
      }

      const analysis = actions[act];
      const conflicts = (analysis && Array.isArray(analysis.conflicts)) ? analysis.conflicts : [];
      if (conflicts.length === 0) continue;

      const infoConflicts = conflicts.filter((c) => c && c.severity === 'info');
      const actionable = conflicts.filter((c) => c && c.severity !== 'info');

      if (infoConflicts.length > 0 && infoDot) {
        const infoText = `${t('popup.hotkeys.info_badge_prefix')}: ${infoConflicts.map((c) => c.message || '').filter(Boolean).join(' ')}`;
        infoDot.hidden = false;
        infoDot.title = infoText;
        infoDot.setAttribute('aria-label', infoText);
      }

      if (actionable.length === 0) continue;

      const hasErr = actionable.some((c) => c.severity === 'error');
      if (rec && rec.box) {
        rec.box.classList.toggle('is-conflict-err', hasErr);
        rec.box.classList.toggle('is-conflict-warn', !hasErr);
      }

      if (!hotkeyConflictsTray) continue;
      const panel = document.createElement('div');
      panel.className = 'hotkey-conflict-panel';
      const actionLabel = getGamepadActionLabel(act);
      const suggestions = Array.isArray(analysis.suggestions) ? analysis.suggestions : [];

      for (const c of actionable) {
        const item = document.createElement('div');
        const sevClass = c.severity === 'warn' ? 'is-warn' : 'is-error';
        item.className = `conflict-item ${sevClass}`;

        const msgEl = document.createElement('div');
        msgEl.className = 'conflict-msg';
        msgEl.textContent = `[${actionLabel}] ${c.message || ''}`;
        item.appendChild(msgEl);

        if (c.can_remap === true) {
          const remapBox = document.createElement('div');
          remapBox.className = 'conflict-remap-box';

          const lbl = document.createElement('div');
          lbl.className = 'conflict-remap-label';
          lbl.textContent = t('popup.hotkeys.ext_move_label', {
            app: c.app_name || 'External App',
            action: c.shortcut_label || c.shortcut_id || '',
            old_key: c.current_external_display || c.current_external_hotkey || ''
          });
          remapBox.appendChild(lbl);

          const defaultExt = suggestions.find(
            (s) => s && s.hotkey && !String(s.hotkey).includes('mouse') && !['middle', 'right'].includes(String(s.hotkey))
          ) || null;
          let chosenExtKey = defaultExt ? defaultExt.hotkey : '';
          let chosenExtDisp = defaultExt ? (defaultExt.display_name || defaultExt.hotkey) : t('popup.hotkeys.ext_custom_placeholder');

          const ctrlRow = document.createElement('div');
          ctrlRow.className = 'conflict-remap-controls';

          const chipBtn = document.createElement('button');
          chipBtn.type = 'button';
          chipBtn.className = 'remap-target-chip';
          chipBtn.textContent = chosenExtDisp;
          chipBtn.addEventListener('click', (e) => {
            e.stopPropagation();
            startExternalRecording(chipBtn, chosenExtDisp, (val, disp) => {
              chosenExtKey = val;
              chosenExtDisp = disp;
            });
          });

          const claimBtn = document.createElement('button');
          claimBtn.type = 'button';
          claimBtn.className = 'btn-conflict-remap';
          const claimLabel = t('popup.hotkeys.ext_claim_btn', { app: c.app_name || 'NVIDIA' });
          claimBtn.textContent = claimLabel;
          claimBtn.addEventListener('click', async () => {
            if (activeRecordTarget || activeExtRecord) {
              stopRecording(null, null, false);
            }
            if (!chosenExtKey) {
              showFeedback(t('popup.hotkeys.ext_need_key'), 'warn');
              return;
            }
            claimBtn.disabled = true;
            claimBtn.textContent = t('popup.hotkeys.ext_remapping');
            localControlEditGen += 1;
            const res = await apiRequest('/remap_external_hotkey', 'POST', {
              app_id: c.app_id,
              shortcut_id: c.shortcut_id,
              new_external_hotkey: chosenExtKey,
              claim_action: act,
              claim_hotkey: (rec && rec.val) || '',
              bindings: collectCurrentBindings(),
              lang: getActiveLang()
            });
            claimBtn.disabled = false;
            claimBtn.textContent = claimLabel;

            if (res && res.ok && res.data && res.data.ok) {
              if (res.data.claim_updated && rec) {
                const cu = res.data.claim_updated;
                rec.val = cu.hotkey || rec.val;
                rec.displayText = cu.display_name || rec.displayText;
                rec.display.textContent = rec.displayText;
                rec.box.classList.remove('is-dirty');
                rec.badge.textContent = t('popup.hotkeys.badge_change');
                hotkeysDirty = Object.values(recorders).some((r) => r.box.classList.contains('is-dirty'));
                syncSaveHotkeysBtnState();
              }
              showFeedback(
                t('popup.hotkeys.ext_remap_ok', {
                  app: c.app_name || 'NVIDIA Overlay',
                  new_key: res.data.new_display || chosenExtDisp || chosenExtKey
                }),
                'success',
                4500
              );
              checkHotkeyConflicts();
            } else {
              const errMsg = (res && res.data && res.data.error) || (res && res.error) || 'Unknown error';
              showFeedback(t('popup.hotkeys.ext_remap_err', { error: errMsg }), 'error', 4200);
            }
          });

          ctrlRow.appendChild(chipBtn);
          ctrlRow.appendChild(claimBtn);
          remapBox.appendChild(ctrlRow);
          item.appendChild(remapBox);
        }

        panel.appendChild(item);
      }

      if (suggestions.length > 0 && rec) {
        const sugRow = document.createElement('div');
        sugRow.className = 'conflict-suggest-row';
        const sugLbl = document.createElement('span');
        sugLbl.className = 'conflict-suggest-label';
        sugLbl.textContent = t('popup.hotkeys.suggest_switch');
        sugRow.appendChild(sugLbl);

        for (const sug of suggestions) {
          if (!sug || !sug.hotkey) continue;
          const pill = document.createElement('button');
          pill.type = 'button';
          pill.className = 'conflict-suggest-pill';
          pill.textContent = sug.display_name || sug.hotkey;
          pill.addEventListener('click', () => {
            if (activeRecordTarget || activeExtRecord) {
              stopRecording(null, null, false);
            }
            applyHotkeySlotChange(act, sug.hotkey, sug.display_name || sug.hotkey);
          });
          sugRow.appendChild(pill);
        }
        panel.appendChild(sugRow);
      }

      hotkeyConflictsTray.appendChild(panel);
      trayCount += 1;
    }

    if (hotkeyConflictsTray) {
      hotkeyConflictsTray.hidden = trayCount === 0;
    }
    renderBackupsBar(data && data.active_backups);
  }

  async function checkHotkeyConflicts() {
    const seq = ++conflictCheckSeq;
    const bindings = collectCurrentBindings();
    const res = await apiRequest('/check_hotkey_conflicts', 'POST', {
      bindings,
      lang: getActiveLang()
    });
    if (seq !== conflictCheckSeq) return;
    if (res && res.ok && res.data && res.data.actions) {
      renderConflictAnalysis(res.data);
    } else {
      renderConflictAnalysis(buildLocalDuplicateResults(bindings));
    }
  }

  async function applyHotkeySlotChange(target, newVal, newDisplay) {
    const rec = recorders[target];
    if (!rec || !newVal) return;
    const norm = String(newVal).trim().toLowerCase();
    rec.val = norm;
    rec.displayText = newDisplay || norm;
    rec.display.textContent = rec.displayText;

    const dupPeer = HOTKEY_ACTIONS.find(
      (a) => a !== target && recorders[a] && String(recorders[a].val || '').trim().toLowerCase() === norm
    );
    if (dupPeer) {
      rec.box.classList.add('is-dirty', 'is-conflict-err');
      rec.badge.textContent = t('popup.hotkeys.badge_unsaved');
      hotkeysDirty = true;
      syncSaveHotkeysBtnState();
      showFeedback(t('popup.hotkeys.duplicate_error', { key: (newDisplay || norm).toUpperCase() }), 'error', 3200);
      checkHotkeyConflicts();
      return;
    }

    if (!currentConnected) {
      rec.box.classList.add('is-dirty');
      rec.badge.textContent = t('popup.hotkeys.badge_unsaved');
      hotkeysDirty = true;
      syncSaveHotkeysBtnState();
      checkHotkeyConflicts();
      return;
    }

    rec.box.classList.remove('is-conflict-err');
    runControlSerialized(`kb_slot:${target}`, { norm, display: newDisplay || norm }, async (cur, hasMore) => {
      const res = await apiRequest('/set_hotkeys', 'POST', { action: target, hotkey: cur.norm });
      if (hasMore()) return;
      const slotRes = res && res.ok && res.data && res.data.results ? res.data.results[target] : null;
      if (slotRes && slotRes.ok) {
        rec.val = slotRes.hotkey || cur.norm;
        rec.displayText = slotRes.display_name || cur.display;
        rec.display.textContent = rec.displayText;
        rec.box.classList.remove('is-dirty');
        rec.badge.textContent = t('popup.hotkeys.badge_change');
        hotkeysDirty = Object.values(recorders).some((r) => r.box.classList.contains('is-dirty'));
        syncSaveHotkeysBtnState();
        showFeedback(
          t('popup.hotkeys.saved_slot', { action: getGamepadActionLabel(target), display: rec.displayText }),
          'success',
          2200
        );
        checkHotkeyConflicts();
      } else {
        rec.box.classList.add('is-dirty');
        rec.badge.textContent = t('popup.hotkeys.badge_unsaved');
        hotkeysDirty = true;
        syncSaveHotkeysBtnState();
        showFeedback(
          t('popup.hotkeys.register_failed', { actions: getGamepadActionLabel(target) }),
          'error',
          3200
        );
        checkHotkeyConflicts();
      }
    });
  }

  // Hotkey Recorder Logic (Keyboard + Preset Pills)
  function stopRecording(newVal, newDisplay, markDirty = true) {
    if (activeExtRecord) {
      const ext = activeExtRecord;
      activeExtRecord = null;
      removeRecordingListeners();
      ext.chipEl.classList.remove('is-recording');
      if (newVal && newDisplay) {
        ext.displayText = newDisplay;
        ext.chipEl.textContent = newDisplay;
        if (typeof ext.onDone === 'function') {
          ext.onDone(newVal, newDisplay);
        }
      } else {
        ext.chipEl.textContent = ext.displayText;
      }
      return;
    }
    if (!activeRecordTarget) return;
    const target = activeRecordTarget;
    const rec = recorders[target];
    activeRecordTarget = null;
    removeRecordingListeners();
    if (!rec) return;

    rec.box.classList.remove('is-recording');
    if (newVal && newDisplay) {
      if (markDirty) {
        applyHotkeySlotChange(target, newVal, newDisplay);
      } else {
        rec.val = newVal;
        rec.displayText = newDisplay;
        rec.display.textContent = newDisplay;
        rec.box.classList.remove('is-dirty');
        rec.badge.textContent = t('popup.hotkeys.badge_change');
        syncSaveHotkeysBtnState();
      }
    } else {
      rec.display.textContent = rec.displayText;
      rec.badge.textContent = rec.box.classList.contains('is-dirty')
        ? t('popup.hotkeys.badge_unsaved')
        : t('popup.hotkeys.badge_change');
    }
  }

  function startRecording(target) {
    if (activeRecordTarget || activeExtRecord) {
      stopRecording(null, null, false);
    }
    const rec = recorders[target];
    if (!rec) return;
    activeRecordTarget = target;
    rec.box.classList.add('is-recording');
    const isCompact = target !== 'switch' && target !== 'debug';
    rec.display.textContent = isCompact ? t('popup.hotkeys.press_key_short') : t('popup.hotkeys.press_key');
    rec.badge.textContent = t('popup.hotkeys.badge_listening');
    rec.box.focus();
    addRecordingListeners();
  }

  function startExternalRecording(chipEl, currentDisplay, onDone) {
    if (activeRecordTarget || activeExtRecord) {
      stopRecording(null, null, false);
    }
    activeExtRecord = { chipEl, displayText: currentDisplay, onDone };
    chipEl.classList.add('is-recording');
    chipEl.textContent = t('popup.hotkeys.press_key');
    chipEl.focus();
    addRecordingListeners();
  }

  function onRecordKeyDown(e) {
    if (!activeRecordTarget && !activeExtRecord) return;
    e.preventDefault();
    e.stopPropagation();

    if (e.key === 'Escape') {
      stopRecording(null, null, false);
      return;
    }

    if (['Control', 'Alt', 'Shift', 'Meta', 'OS'].includes(e.key)) {
      const modsPreview = [];
      if (e.ctrlKey) modsPreview.push('Ctrl');
      if (e.altKey) modsPreview.push('Alt');
      if (e.shiftKey) modsPreview.push('Shift');
      const targetEl = activeExtRecord
        ? activeExtRecord.chipEl
        : (recorders[activeRecordTarget] ? recorders[activeRecordTarget].display : null);
      if (targetEl) {
        targetEl.textContent = `${modsPreview.join(' + ')} + ...`;
      }
      return;
    }

    if (
      e.isComposing ||
      e.key === 'Process' ||
      e.key === 'Unidentified' ||
      [
        'Convert',
        'NonConvert',
        'KanaMode',
        'Zenkaku',
        'Hankaku',
        'Alphanumeric',
        'Hiragana',
        'Katakana',
        'HankakuZenkaku'
      ].includes(e.key)
    ) {
      return;
    }

    const modsVal = [];
    const modsDisplay = [];
    if (e.ctrlKey) { modsVal.push('ctrl'); modsDisplay.push('Ctrl'); }
    if (e.altKey) { modsVal.push('alt'); modsDisplay.push('Alt'); }
    if (e.shiftKey) { modsVal.push('shift'); modsDisplay.push('Shift'); }

    let keyName = (e.key || '').toLowerCase();
    let keyDisplayName = (e.key || '').toUpperCase();

    const CODE_PUNCT_MAP = {
      Backquote: '`',
      BracketLeft: '[',
      BracketRight: ']',
      Minus: '-',
      Equal: '=',
      Comma: ',',
      Period: '.',
      Slash: '/',
      Semicolon: ';',
      Quote: "'",
      Backslash: '\\'
    };

    if (e.code && e.code.startsWith('F') && !isNaN(parseInt(e.code.slice(1), 10))) {
      keyName = e.code.toLowerCase();
      keyDisplayName = e.code.toUpperCase();
    } else if (e.code === 'Space') {
      keyName = 'space';
      keyDisplayName = 'Space';
    } else if (e.code && CODE_PUNCT_MAP[e.code]) {
      keyName = CODE_PUNCT_MAP[e.code];
      keyDisplayName = keyName;
    } else if (e.code && e.code.startsWith('Key')) {
      keyName = e.code.slice(3).toLowerCase();
      keyDisplayName = e.code.slice(3).toUpperCase();
    } else if (e.code && e.code.startsWith('Digit')) {
      keyName = e.code.slice(5);
      keyDisplayName = keyName;
    } else if (keyName === ' ') {
      keyName = 'space';
      keyDisplayName = 'Space';
    }

    if (!keyName) return;
    modsVal.push(keyName);
    modsDisplay.push(keyDisplayName);

    stopRecording(modsVal.join('+'), modsDisplay.join(' + '), true);
  }

  function onRecordMouseDown(e) {
    if (activeExtRecord) {
      if (e.target !== activeExtRecord.chipEl) {
        stopRecording(null, null, false);
      }
      return;
    }
    if (!activeRecordTarget) return;
    if (e.button === 1 || e.button === 2 || e.button === 3 || e.button === 4) {
      e.preventDefault();
      e.stopPropagation();
      const map = {
        1: { val: 'middle', name: t('popup.hotkeys.mouse_middle') },
        2: { val: 'right', name: t('popup.hotkeys.mouse_right') },
        3: { val: 'mouse4', name: t('popup.hotkeys.mouse4') },
        4: { val: 'mouse5', name: t('popup.hotkeys.mouse5') }
      };
      const btn = map[e.button];
      if (!btn) return;
      if (
      e.isComposing ||
      e.key === 'Process' ||
      e.key === 'Unidentified' ||
      [
        'Convert',
        'NonConvert',
        'KanaMode',
        'Zenkaku',
        'Hankaku',
        'Alphanumeric',
        'Hiragana',
        'Katakana',
        'HankakuZenkaku'
      ].includes(e.key)
    ) {
      return;
    }

    const modsVal = [];
      const modsDisplay = [];
      if (e.ctrlKey) { modsVal.push('ctrl'); modsDisplay.push('Ctrl'); }
      if (e.altKey) { modsVal.push('alt'); modsDisplay.push('Alt'); }
      if (e.shiftKey) { modsVal.push('shift'); modsDisplay.push('Shift'); }
      modsVal.push(btn.val);
      modsDisplay.push(btn.name);
      stopRecording(modsVal.join('+'), modsDisplay.join(' + '), true);
    } else if (e.target && typeof e.target.closest === 'function') {
      const insideActiveBox = e.target.closest('.recorder-box') === recorders[activeRecordTarget].box;
      if (!insideActiveBox) {
        stopRecording(null, null, false);
      }
    }
  }

  function onRecordContextMenu(e) {
    if (activeRecordTarget) {
      e.preventDefault();
      e.stopPropagation();
    }
  }

  function addRecordingListeners() {
    window.addEventListener('keydown', onRecordKeyDown, { capture: true });
    window.addEventListener('mousedown', onRecordMouseDown, { capture: true });
    window.addEventListener('auxclick', onRecordMouseDown, { capture: true });
    window.addEventListener('contextmenu', onRecordContextMenu, { capture: true });
  }

  function removeRecordingListeners() {
    window.removeEventListener('keydown', onRecordKeyDown, { capture: true });
    window.removeEventListener('mousedown', onRecordMouseDown, { capture: true });
    window.removeEventListener('auxclick', onRecordMouseDown, { capture: true });
    setTimeout(() => {
      window.removeEventListener('contextmenu', onRecordContextMenu, { capture: true });
    }, 200);
  }

  for (const [target, rec] of Object.entries(recorders)) {
    rec.box.addEventListener('click', (e) => {
      e.stopPropagation();
      if (activeRecordTarget !== target) {
        startRecording(target);
      }
    });
    rec.box.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' || e.key === ' ') {
        e.preventDefault();
        e.stopPropagation();
        if (activeRecordTarget !== target) {
          startRecording(target);
        }
      }
    });
  }

  for (const btn of presetButtons) {
    btn.addEventListener('click', () => {
      const target = btn.getAttribute('data-target');
      const key = btn.getAttribute('data-key');
      const labelKey = btn.getAttribute('data-label-i18n');
      const label = labelKey ? t(labelKey) : (btn.getAttribute('data-label') || btn.textContent.trim());
      const rec = recorders[target];
      if (!rec || !key) return;
      if (activeRecordTarget || activeExtRecord) {
        stopRecording(null, null, false);
      }
      applyHotkeySlotChange(target, key, label);
    });
  }

  // Controller / Gamepad Mode & Capture Handlers
  function getGamepadActionLabel(act) {
    const k = `popup.hotkeys.${act}_title`;
    const txt = t(k);
    return (txt && txt !== k) ? txt : act;
  }

  function formatGlyphBadgeLabel(styleRaw) {
    const s = String(styleRaw || 'xbox').toLowerCase();
    if (s === 'playstation') return 'PS';
    if (s === 'nintendo') return 'NS';
    return 'Xbox';
  }

  function createPsGlyphSvg(sym) {
    const NS = 'http://www.w3.org/2000/svg';
    const svg = document.createElementNS(NS, 'svg');
    svg.setAttribute('class', 'gp-ps-glyph');
    svg.setAttribute('viewBox', '0 0 12 12');
    svg.setAttribute('width', '10');
    svg.setAttribute('height', '10');
    svg.setAttribute('fill', 'none');
    svg.setAttribute('stroke', 'currentColor');
    svg.setAttribute('stroke-width', '1.8');
    svg.setAttribute('stroke-linecap', 'round');
    svg.setAttribute('stroke-linejoin', 'round');
    svg.setAttribute('aria-hidden', 'true');
    if (sym === '✕') {
      const l1 = document.createElementNS(NS, 'line');
      l1.setAttribute('x1', '2.2'); l1.setAttribute('y1', '2.2');
      l1.setAttribute('x2', '9.8'); l1.setAttribute('y2', '9.8');
      const l2 = document.createElementNS(NS, 'line');
      l2.setAttribute('x1', '9.8'); l2.setAttribute('y1', '2.2');
      l2.setAttribute('x2', '2.2'); l2.setAttribute('y2', '9.8');
      svg.appendChild(l1);
      svg.appendChild(l2);
    } else if (sym === '○') {
      const c = document.createElementNS(NS, 'circle');
      c.setAttribute('cx', '6'); c.setAttribute('cy', '6'); c.setAttribute('r', '4.1');
      svg.appendChild(c);
    } else if (sym === '□') {
      const r = document.createElementNS(NS, 'rect');
      r.setAttribute('x', '2.1'); r.setAttribute('y', '2.1');
      r.setAttribute('width', '7.8'); r.setAttribute('height', '7.8');
      r.setAttribute('rx', '1');
      svg.appendChild(r);
    } else if (sym === '△') {
      const p = document.createElementNS(NS, 'polygon');
      p.setAttribute('points', '6,1.9 10.3,9.7 1.7,9.7');
      svg.appendChild(p);
    }
    return svg;
  }

  function renderGamepadComboDisplay(el, text) {
    if (!el) return;
    const raw = String(text || '');
    if (!/[✕○□△]/.test(raw)) {
      el.textContent = raw;
      return;
    }
    el.textContent = '';
    const chunks = raw.split(/([✕○□△])/);
    for (const part of chunks) {
      if (!part) continue;
      if (part === '✕' || part === '○' || part === '□' || part === '△') {
        el.appendChild(createPsGlyphSvg(part));
      } else {
        el.appendChild(document.createTextNode(part));
      }
    }
  }

  function syncGamepadOnboardingVisibility(hasAnyBound) {
    if (!gpOnboardingTip) return;
    const conflictShown = Boolean(gpConflictBanner && !gpConflictBanner.hidden);
    gpOnboardingTip.hidden = Boolean(hasAnyBound || conflictShown);
  }

  function formatRawGamepadCombo(raw) {
    const tokenMap = {
      dpad_up: '↑',
      dpad_down: '↓',
      dpad_left: '←',
      dpad_right: '→',
      l3: 'L3',
      r3: 'R3',
      lb: 'LB',
      rb: 'RB',
      lt: 'LT',
      rt: 'RT',
      start: 'Start',
      select: 'Select',
      back: 'Back',
      south: 'A',
      east: 'B',
      west: 'X',
      north: 'Y'
    };
    return String(raw || '')
      .split('+')
      .map((part) => {
        const key = part.trim().toLowerCase();
        return tokenMap[key] || part.trim().toUpperCase();
      })
      .filter(Boolean)
      .join(' + ');
  }

  function mergeGamepadStatus(nextGp, authoritativeKey = null) {
    const prev = (currentLastStatus && currentLastStatus.gamepad && typeof currentLastStatus.gamepad === 'object')
      ? currentLastStatus.gamepad
      : {};
    const merged = { ...nextGp };
    if (authoritativeKey !== 'gp_enabled' && authoritativeKey !== 'gp_bulk' && isControlBusy('gp_enabled') && !isControlBusy('gp_bulk') && typeof prev.enabled === 'boolean') {
      merged.enabled = prev.enabled;
    }
    if (authoritativeKey !== 'gp_safe_area' && isControlBusy('gp_safe_area') && typeof prev.hud_safe_area === 'boolean') {
      merged.hud_safe_area = prev.hud_safe_area;
    }
    if (authoritativeKey !== 'gp_glyph' && isControlBusy('gp_glyph') && typeof prev.glyph_style === 'string') {
      merged.glyph_style = prev.glyph_style;
    }
    if (currentLastStatus && typeof currentLastStatus === 'object') {
      currentLastStatus.gamepad = merged;
    } else {
      currentLastStatus = { gamepad: merged };
    }
    return merged;
  }

  function renderGamepadFromStatus(gp, authoritativeKey = null) {
    if (!gp || typeof gp !== 'object') {
      syncGamepadOnboardingVisibility(false);
      return;
    }
    const gpBulkBusy = authoritativeKey !== 'gp_bulk' && isControlBusy('gp_bulk');
    const busyKey = (k) => k !== authoritativeKey && isControlBusy(k);
    const isEnabled = Boolean(gp.enabled);
    if (!busyKey('gp_enabled') && !gpBulkBusy) {
      if (gpEnabledToggle) {
        gpEnabledToggle.checked = isEnabled;
      }
      if (gpRecGrid) {
        gpRecGrid.classList.toggle('is-paused', !isEnabled);
      }
    }
    if (gpSafeAreaToggle && typeof gp.hud_safe_area === 'boolean' && !busyKey('gp_safe_area')) {
      gpSafeAreaToggle.checked = gp.hud_safe_area;
    }
    if (gpGlyphSelect && typeof gp.glyph_style === 'string' && (authoritativeKey === 'gp_glyph' || (document.activeElement !== gpGlyphSelect && !busyKey('gp_glyph')))) {
      if (Array.from(gpGlyphSelect.options).some((o) => o.value === gp.glyph_style)) {
        gpGlyphSelect.value = gp.glyph_style;
      }
    }
    if (gpConnPill && gpConnText) {
      const ctrls = Array.isArray(gp.connected_controllers) ? gp.connected_controllers : [];
      if (ctrls.length > 0 && currentConnected) {
        gpConnPill.classList.add('is-connected');
        gpConnText.textContent = t('popup.gamepad.connected_count', {
          count: ctrls.length,
          style: formatGlyphBadgeLabel(gp.detected_glyph_style || ctrls[0].glyph_family)
        });
      } else {
        gpConnPill.classList.remove('is-connected');
        gpConnText.textContent = t('popup.gamepad.disconnected_badge');
      }
    }
    const dispMap = (gp.display_bindings && typeof gp.display_bindings === 'object') ? gp.display_bindings : {};
    const rawMap = (gp.bindings && typeof gp.bindings === 'object') ? gp.bindings : {};
    let boundCount = 0;
    for (const [act, slot] of Object.entries(gpBoxes)) {
      const rawCombo = String(rawMap[act] || '').trim();
      const disp = String(dispMap[act] || (rawCombo ? formatRawGamepadCombo(rawCombo) : '')).trim();
      if (disp) boundCount += 1;
      if (activeGpRecord === act || busyKey(`gp_slot:${act}`) || gpBulkBusy) continue;
      if (slot.display) renderGamepadComboDisplay(slot.display, disp || '—');
      if (slot.badge) slot.badge.textContent = t('popup.gamepad.badge_set');
      slot.box.classList.toggle('is-bound', Boolean(disp));
      slot.box.classList.remove('is-dirty', 'is-recording');
      if (slot.unbindBtn) {
        slot.unbindBtn.hidden = !disp;
      }
    }
    if (btnGpSafePreset && !gpBulkBusy) {
      btnGpSafePreset.classList.toggle('pill-btn--primary', boundCount === 0);
      btnGpSafePreset.classList.toggle('pill-btn--secondary', boundCount > 0);
    }
    syncGamepadOnboardingVisibility(boundCount > 0);
    if (!initialGpConflictChecked && currentConnected && settingsInputMode === 'gp') {
      initialGpConflictChecked = true;
      checkGamepadConflicts();
    }
  }

  function renderGamepadConflicts(data) {
    if (!gpConflictBanner) return;
    gpConflictBanner.textContent = '';
    const actions = (data && data.actions && typeof data.actions === 'object') ? data.actions : {};
    const issues = [];
    for (const act of HOTKEY_ACTIONS) {
      const slot = gpBoxes[act];
      const entry = actions[act];
      if (!entry || entry.ok !== false) {
        if (slot) {
          slot.box.classList.remove('is-conflict-warn', 'is-conflict-err');
          slot.box.removeAttribute('title');
        }
        continue;
      }
      const list = Array.isArray(entry.conflicts) ? entry.conflicts : [];
      const primary = list.find((c) => c && c.severity === 'error') || list[0];
      if (slot && primary) {
        slot.box.classList.toggle('is-conflict-err', primary.severity === 'error');
        slot.box.classList.toggle('is-conflict-warn', primary.severity !== 'error');
        if (primary.detail) slot.box.title = primary.detail;
      }
      if (primary) {
        issues.push({
          action: act,
          conflict: primary,
          suggestions: Array.isArray(entry.suggestions) ? entry.suggestions : []
        });
      }
    }
    if (issues.length === 0) {
      gpConflictBanner.hidden = true;
      gpConflictBanner.classList.remove('is-error');
      const hasAny = Object.values(gpBoxes).some((s) => s.box.classList.contains('is-bound'));
      syncGamepadOnboardingVisibility(hasAny);
      return;
    }
    const firstIssue = issues[0];
    gpConflictBanner.hidden = false;
    gpConflictBanner.classList.toggle('is-error', issues.some((i) => i.conflict.severity === 'error'));
    syncGamepadOnboardingVisibility(true);

    const actionLabel = getGamepadActionLabel(firstIssue.action);
    const extraSuffix = issues.length > 1
      ? ` ${t('popup.gamepad.more_conflicts', { count: issues.length - 1 })}`
      : '';
    const msgSpan = document.createElement('span');
    msgSpan.textContent = `[${actionLabel}] ${firstIssue.conflict.detail || ''}${extraSuffix}`;
    gpConflictBanner.appendChild(msgSpan);

    const sugs = firstIssue.suggestions.slice(0, 2);
    if (sugs.length > 0) {
      const sugWrap = document.createElement('div');
      sugWrap.className = 'gp-conflict-sug';
      for (const sug of sugs) {
        if (!sug || !sug.combo) continue;
        const pill = document.createElement('button');
        pill.type = 'button';
        pill.className = 'conflict-suggest-pill';
        renderGamepadComboDisplay(pill, sug.display || sug.combo);
        pill.addEventListener('click', () => {
          applyGamepadPatch(
            { action: firstIssue.action, combo: sug.combo },
            t('popup.gamepad.saved_slot', {
              action: actionLabel,
              display: sug.display || sug.combo
            }),
            `gp_slot:${firstIssue.action}`
          );
        });
        sugWrap.appendChild(pill);
      }
      gpConflictBanner.appendChild(sugWrap);
    }
  }

  async function checkGamepadConflicts() {
    if (!currentConnected) {
      renderGamepadConflicts(null);
      return;
    }
    const seq = ++gpConflictSeq;
    const res = await apiRequest('/check_gamepad_conflicts', 'POST', { lang: getActiveLang() });
    if (seq !== gpConflictSeq) return;
    if (res && res.ok && res.data && res.data.actions) {
      renderGamepadConflicts(res.data);
    }
  }

  function setGpBulkButtonsDisabled(disabled) {
    if (btnGpSafePreset) btnGpSafePreset.disabled = disabled;
    if (btnGpClearAll) btnGpClearAll.disabled = disabled;
  }

  let gpApiTail = Promise.resolve();

  function enqueueGamepadApi(fn) {
    const run = gpApiTail.then(fn, fn);
    gpApiTail = run.catch(() => {});
    return run;
  }

  function applyGamepadPatch(patch, okToastText, controlKey = 'gp_bulk', onFailure = null) {
    if (!currentConnected) {
      showFeedback(t('popup.gamepad.offline_error'), 'error', 2800);
      if (typeof onFailure === 'function') onFailure(patch);
      return;
    }
    if (controlKey === 'gp_bulk') setGpBulkButtonsDisabled(true);
    runControlSerialized(controlKey, { patch, okToastText, onFailure }, async (cur, hasMore) => {
      try {
        const res = await enqueueGamepadApi(() => apiRequest('/set_gamepad', 'POST', cur.patch));
        if (res && res.ok && res.data && res.data.gamepad) {
          const merged = mergeGamepadStatus(res.data.gamepad, controlKey);
          if (hasMore()) return;
          if (controlKey === 'gp_bulk') setGpBulkButtonsDisabled(false);
          renderGamepadFromStatus(merged, controlKey);
          checkGamepadConflicts();
          if (cur.okToastText) {
            showFeedback(cur.okToastText, 'success', 2600);
          }
          return;
        }
        if (hasMore()) return;
        if (typeof cur.onFailure === 'function') cur.onFailure(cur.patch);
        showFeedback(t('popup.gamepad.offline_error'), 'error', 2800);
      } finally {
        if (controlKey === 'gp_bulk' && !hasMore()) setGpBulkButtonsDisabled(false);
      }
    });
  }

  function stopGamepadRecording(sendCancel = false) {
    gpRecordOpSeq += 1;
    gpRecordPollBusy = false;
    if (gpRecordPollTimer) {
      clearInterval(gpRecordPollTimer);
      gpRecordPollTimer = null;
    }
    const prevAct = activeGpRecord;
    activeGpRecord = null;
    if (prevAct && gpBoxes[prevAct]) {
      gpBoxes[prevAct].box.classList.remove('is-recording');
    }
    if (sendCancel && currentConnected) {
      apiRequest('/gamepad/record/cancel', 'POST', {}).catch(() => {});
    }
    renderGamepadFromStatus(currentLastStatus && currentLastStatus.gamepad);
  }

  async function startGamepadRecording(act) {
    if (activeRecordTarget || activeExtRecord) {
      stopRecording(null, null, false);
    }
    if (!currentConnected) {
      showFeedback(t('popup.gamepad.offline_error'), 'error', 2800);
      return;
    }
    if (activeGpRecord) {
      stopGamepadRecording(true);
    }
    const opSeq = ++gpRecordOpSeq;
    const startRes = await apiRequest('/gamepad/record/start', 'POST', { action: act });
    if (opSeq !== gpRecordOpSeq) return;
    if (!startRes || !startRes.ok || !startRes.data || startRes.data.ok === false) {
      showFeedback(t('popup.gamepad.offline_error'), 'error', 2800);
      return;
    }

    activeGpRecord = act;
    const slot = gpBoxes[act];
    if (slot) {
      slot.box.classList.add('is-recording');
      if (slot.display) slot.display.textContent = t('popup.gamepad.press_btn');
      if (slot.badge) slot.badge.textContent = t('popup.hotkeys.badge_listening');
      if (slot.unbindBtn) slot.unbindBtn.hidden = true;
    }

    gpRecordPollTimer = setInterval(async () => {
      if (opSeq !== gpRecordOpSeq || activeGpRecord !== act) {
        stopGamepadRecording(false);
        return;
      }
      if (gpRecordPollBusy) return;
      gpRecordPollBusy = true;
      let stRes = null;
      try {
        stRes = await apiRequest('/gamepad/record/status', 'GET');
      } finally {
        gpRecordPollBusy = false;
      }
      if (opSeq !== gpRecordOpSeq || activeGpRecord !== act) return;
      if (!stRes || !stRes.ok || !stRes.data || !stRes.data.record) return;
      const rec = stRes.data.record;
      if (rec.state === 'listening') {
        if (slot && slot.display) {
          if (rec.live_display) {
            renderGamepadComboDisplay(slot.display, `${rec.live_display} ...`);
          } else {
            slot.display.textContent = t('popup.gamepad.press_btn');
          }
        }
        return;
      }
      if (rec.state === 'captured' && rec.combo) {
        const capturedCombo = rec.combo;
        const capturedDisplay = rec.display || rec.combo;
        const wasEnabled = Boolean(currentLastStatus && currentLastStatus.gamepad && currentLastStatus.gamepad.enabled);
        stopGamepadRecording(false);
        const patch = wasEnabled ? { action: act, combo: capturedCombo } : { enabled: true, action: act, combo: capturedCombo };
        applyGamepadPatch(
          patch,
          t('popup.gamepad.saved_slot', {
            action: getGamepadActionLabel(act),
            display: capturedDisplay
          }),
          `gp_slot:${act}`
        );
        return;
      }
      stopGamepadRecording(false);
    }, 120);
  }

  function setSettingsInputMode(mode) {
    const nextMode = mode === 'gp' ? 'gp' : 'kb';
    if (settingsInputMode === nextMode) return;
    settingsInputMode = nextMode;
    if (activeRecordTarget || activeExtRecord) {
      stopRecording(null, null, false);
    }
    if (activeGpRecord) {
      stopGamepadRecording(true);
    }
    if (btnHkModeKb) {
      btnHkModeKb.classList.toggle('is-active', nextMode === 'kb');
      btnHkModeKb.setAttribute('aria-selected', nextMode === 'kb' ? 'true' : 'false');
    }
    if (btnHkModeGp) {
      btnHkModeGp.classList.toggle('is-active', nextMode === 'gp');
      btnHkModeGp.setAttribute('aria-selected', nextMode === 'gp' ? 'true' : 'false');
    }
    if (settingsIcoKb) settingsIcoKb.hidden = nextMode !== 'kb';
    if (settingsIcoGp) settingsIcoGp.hidden = nextMode !== 'gp';
    if (hkKbView) hkKbView.hidden = nextMode !== 'kb';
    if (hkGpView) hkGpView.hidden = nextMode !== 'gp';
    if (settingsModeTitle) {
      settingsModeTitle.textContent = nextMode === 'gp'
        ? t('popup.gamepad.section')
        : t('popup.hotkeys.section');
    }
    if (nextMode === 'gp') {
      renderGamepadFromStatus(currentLastStatus && currentLastStatus.gamepad);
      if (currentConnected) checkGamepadConflicts();
    } else if (nextMode === 'kb') {
      checkHotkeyConflicts();
    }
  }

  if (btnHkModeKb) {
    btnHkModeKb.addEventListener('click', () => setSettingsInputMode('kb'));
  }
  if (btnHkModeGp) {
    btnHkModeGp.addEventListener('click', () => setSettingsInputMode('gp'));
  }
  const hkModeBtns = [btnHkModeKb, btnHkModeGp].filter(Boolean);
  for (const modeBtn of hkModeBtns) {
    modeBtn.addEventListener('keydown', (e) => {
      if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(e.key)) return;
      e.preventDefault();
      const idx = hkModeBtns.indexOf(modeBtn);
      let nextIdx = idx;
      if (e.key === 'ArrowRight') nextIdx = (idx + 1) % hkModeBtns.length;
      else if (e.key === 'ArrowLeft') nextIdx = (idx - 1 + hkModeBtns.length) % hkModeBtns.length;
      else if (e.key === 'Home') nextIdx = 0;
      else if (e.key === 'End') nextIdx = hkModeBtns.length - 1;
      const targetBtn = hkModeBtns[nextIdx];
      if (targetBtn) {
        setSettingsInputMode(targetBtn.getAttribute('data-hk-mode') || 'kb');
        targetBtn.focus();
      }
    });
  }
  if (gpEnabledToggle) {
    gpEnabledToggle.addEventListener('change', () => {
      const want = Boolean(gpEnabledToggle.checked);
      if (gpRecGrid) gpRecGrid.classList.toggle('is-paused', !want);
      applyGamepadPatch({ enabled: want }, null, 'gp_enabled', (p) => {
        gpEnabledToggle.checked = !p.enabled;
        if (gpRecGrid) gpRecGrid.classList.toggle('is-paused', Boolean(p.enabled));
      });
    });
  }
  if (gpSafeAreaToggle) {
    gpSafeAreaToggle.addEventListener('change', () => {
      const want = Boolean(gpSafeAreaToggle.checked);
      applyGamepadPatch({ hud_safe_area: want }, null, 'gp_safe_area', (p) => {
        gpSafeAreaToggle.checked = !p.hud_safe_area;
      });
    });
  }
  if (gpGlyphSelect) {
    gpGlyphSelect.addEventListener('change', () => {
      applyGamepadPatch({ glyph_style: gpGlyphSelect.value }, null, 'gp_glyph');
    });
  }
  if (btnGpSafePreset) {
    btnGpSafePreset.addEventListener('click', () => {
      if (btnGpSafePreset.disabled) return;
      applyGamepadPatch({ enabled: true, preset: 'safe' }, t('popup.gamepad.preset_applied'), 'gp_bulk');
    });
  }
  armInlineConfirm(
    btnGpClearAll,
    () => t('popup.gamepad.clear_all_btn'),
    () => t('popup.gamepad.clear_all_confirm'),
    () => applyGamepadPatch({ clear: true }, t('popup.gamepad.cleared_all'), 'gp_bulk')
  );
  for (const [act, slot] of Object.entries(gpBoxes)) {
    slot.box.addEventListener('click', (e) => {
      e.stopPropagation();
      if (activeGpRecord === act) {
        stopGamepadRecording(true);
      } else {
        startGamepadRecording(act);
      }
    });
    slot.box.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' || e.key === ' ') {
        e.preventDefault();
        e.stopPropagation();
        if (activeGpRecord === act) {
          stopGamepadRecording(true);
        } else {
          startGamepadRecording(act);
        }
      }
    });
    slot.box.addEventListener('contextmenu', (e) => {
      e.preventDefault();
      e.stopPropagation();
      if (activeGpRecord) return;
      applyGamepadPatch(
        { action: act, combo: '' },
        t('popup.gamepad.unbound_slot', { action: getGamepadActionLabel(act) }),
        `gp_slot:${act}`
      );
    });
    if (slot.unbindBtn) {
      slot.unbindBtn.addEventListener('click', (e) => {
        e.stopPropagation();
        if (activeGpRecord) return;
        applyGamepadPatch(
          { action: act, combo: '' },
          t('popup.gamepad.unbound_slot', { action: getGamepadActionLabel(act) }),
          `gp_slot:${act}`
        );
      });
    }
  }

  // Event Listeners
  if (btnLangToggle) {
    btnLangToggle.addEventListener('change', () => {
      const targetLang = btnLangToggle.value;
      if (!targetLang || targetLang === getActiveLang()) return;
      runControlSerialized('lang', targetLang, async (lang, hasMore) => {
        if (window.GHI18n && typeof window.GHI18n.setLang === 'function') {
          await window.GHI18n.setLang(lang);
        }
        if (hasMore()) return;
        applyLanguageToPopup();
        notifyMapTabs({ kind: 'GH_SET_LANG', lang });
        if (currentConnected) {
          await apiRequest('/set_language', 'POST', { language: lang }).catch(() => null);
          if (hasMore()) return;
          const st = await apiRequest('/status', 'GET').catch(() => null);
          if (hasMore()) return;
          if (st && st.ok && st.data) {
            const nextSync = Object.prototype.hasOwnProperty.call(st.data, 'last_sync')
              ? st.data.last_sync
              : currentLastSync;
            applyState({
              connected: true,
              engineActive: typeof st.data.engine_active === 'boolean' ? st.data.engine_active : currentEngineActive,
              statusData: st.data,
              lastSync: nextSync,
              tabCount: cachedTabCount
            });
            refreshRouteStatus();
          }
          checkHotkeyConflicts();
        } else {
          renderConflictAnalysis(buildLocalDuplicateResults(collectCurrentBindings()));
        }
      });
    });
  }

  if (toggleRadarEnabled) {
    toggleRadarEnabled.addEventListener('change', () => {
      const want = Boolean(toggleRadarEnabled.checked);
      showFeedback('');
      syncRadarResetVisibility();
      runControlSerialized('radar', want, async (w, hasMore) => {
        const res = await apiRequest('/set_radar', 'POST', {
          enabled: w,
          radar_enabled: w
        });
        if (hasMore()) return;
        if (res && res.ok && res.data) {
          const nextVal = typeof res.data.radar_enabled === 'boolean'
            ? res.data.radar_enabled
            : (typeof res.data.enabled === 'boolean' ? res.data.enabled : w);
          toggleRadarEnabled.checked = nextVal;
        } else {
          toggleRadarEnabled.checked = !w;
          showFeedback(t('popup.modes.offline_error'), 'error');
        }
        syncRadarResetVisibility();
      });
    });
  }

  if (btnRadarReset) {
    btnRadarReset.addEventListener('click', async () => {
      if (!currentConnected) return;
      localControlEditGen += 1;
      btnRadarReset.disabled = true;
      showFeedback('');
      const res = await apiRequest('/set_radar', 'POST', { radar_rect: null });
      btnRadarReset.disabled = !currentConnected;
      if (res && res.ok) {
        showFeedback(t('popup.radar.reset_ok'), 'success', 2400);
      } else {
        showFeedback(t('popup.modes.offline_error'), 'error');
      }
    });
  }

  if (btnNativeHostDownload) {
    btnNativeHostDownload.addEventListener('click', () => {
      openExternalTab('https://github.com/tuanminh26596/Genshin-helper/releases/latest');
    });
  }

  if (btnUipiHelp) {
    btnUipiHelp.addEventListener('click', () => {
      const lang = getActiveLang();
      openExternalTab(`https://tuanminh26596.github.io/Genshin-helper/?lang=${lang}#sec-hotkeys`);
    });
  }

  if (btnUipiDismiss && uipiWarningBanner) {
    btnUipiDismiss.addEventListener('click', () => {
      uipiDismissed = true;
      uipiWarningBanner.hidden = true;
    });
  }

  if (toggleCompactUi) {
    toggleCompactUi.addEventListener('change', async () => {
      const want = Boolean(toggleCompactUi.checked);
      await writeLocalStorage({ gh_compact_ui: want });
      if (cachedTabCount === 0) {
        const re = await sendBg({ kind: 'RECONNECT_MAP_TABS' });
        if (re && typeof re.tabCount === 'number') {
          cachedTabCount = re.tabCount;
          if (mapTabStatus) {
            mapTabStatus.textContent = t('popup.footer.map_tabs', { count: cachedTabCount });
          }
        }
      }
      notifyMapTabs({ kind: 'GH_SET_COMPACT_UI', enabled: want });
    });
  }

  for (const btn of tabButtons) {
    btn.addEventListener('click', () => {
      const targetTab = btn.getAttribute('data-tab');
      if (targetTab) switchTab(targetTab);
    });
    btn.addEventListener('keydown', (e) => {
      if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(e.key)) return;
      e.preventDefault();
      const idx = tabButtons.indexOf(btn);
      if (idx < 0) return;
      let nextIdx = idx;
      if (e.key === 'ArrowRight') nextIdx = (idx + 1) % tabButtons.length;
      else if (e.key === 'ArrowLeft') nextIdx = (idx - 1 + tabButtons.length) % tabButtons.length;
      else if (e.key === 'Home') nextIdx = 0;
      else if (e.key === 'End') nextIdx = tabButtons.length - 1;
      const nextBtn = tabButtons[nextIdx];
      if (nextBtn) {
        const nextTab = nextBtn.getAttribute('data-tab');
        if (nextTab) switchTab(nextTab);
        nextBtn.focus();
      }
    });
  }

  function setPowerBusyUI(activeBtn, busyLabel) {
    powerBusy = true;
    if (btnPowerToggle) btnPowerToggle.disabled = true;
    if (btnPowerStandby) btnPowerStandby.disabled = true;
    if (btnHardQuit) btnHardQuit.disabled = true;
    if (activeBtn) {
      activeBtn.classList.add('is-busy');
      setBtnLabel(activeBtn, busyLabel);
    }
  }

  function clearPowerBusyUI(activeBtn) {
    powerBusy = false;
    if (activeBtn) activeBtn.classList.remove('is-busy');
    setBtnLabel(btnPowerToggle, t('popup.power.active.label'));
    if (btnPowerStandby) setBtnLabel(btnPowerStandby, t('popup.power.standby.label'));
    if (btnHardQuit) setBtnLabel(btnHardQuit, t('popup.power.quit.label'));
  }

  btnPowerToggle.addEventListener('click', async () => {
    if (powerBusy) return;
    if (currentConnected && currentEngineActive) {
      await refreshFromBg();
      return;
    }
    setPowerBusyUI(btnPowerToggle, t('popup.power.starting'));
    nativeHostBanner.hidden = true;
    showFeedback('');

    const res = await sendBg({ kind: 'SET_ENGINE_POWER', active: true });
    clearPowerBusyUI(btnPowerToggle);

    if (res && res.ok) {
      await refreshFromBg();
      const statusRes = await apiRequest('/status', 'GET');
      if (statusRes && statusRes.ok && statusRes.data) {
        applyState({
          connected: true,
          engineActive: typeof statusRes.data.engine_active === 'boolean' ? statusRes.data.engine_active : true,
          statusData: statusRes.data,
          lastSync: Object.prototype.hasOwnProperty.call(statusRes.data, 'last_sync') ? statusRes.data.last_sync : currentLastSync
        });
      }
      showFeedback(
        res.via === 'native_host'
          ? t('popup.power.feedback.started_native')
          : t('popup.power.feedback.resumed'),
        'success',
        2600
      );
    } else if (
      res &&
      (res.needNativeHost ||
        res.errorCode === 'server_missing' ||
        res.errorCode === 'server_blocked_av')
    ) {
      applyState({ connected: false, engineActive: false });
      const bannerKey =
        !res.needNativeHost &&
        (res.errorCode === 'server_missing' || res.errorCode === 'server_blocked_av')
          ? 'popup.power.av_blocked_banner'
          : 'popup.power.native_host_banner';
      const bannerLabel = nativeHostBanner.querySelector('span[data-i18n]');
      if (bannerLabel) {
        bannerLabel.setAttribute('data-i18n', bannerKey);
        bannerLabel.textContent = t(bannerKey);
      }
      nativeHostBanner.hidden = false;
    } else {
      await refreshFromBg();
      showFeedback((res && res.error) || t('popup.power.feedback.start_failed'), 'error');
    }
  });

  if (btnPowerStandby) {
    btnPowerStandby.addEventListener('click', async () => {
      if (powerBusy || !currentConnected || !currentEngineActive) return;
      setPowerBusyUI(btnPowerStandby, t('popup.power.stopping'));
      nativeHostBanner.hidden = true;
      showFeedback('');

      const res = await sendBg({ kind: 'SET_ENGINE_POWER', active: false });
      clearPowerBusyUI(btnPowerStandby);

      if (res && res.alreadyOffline) {
        applyState({ connected: false, engineActive: false });
        showFeedback(t('popup.power.feedback.already_offline'), 'warn', 2200);
      } else {
        await refreshFromBg();
        showFeedback(t('popup.power.feedback.standby'), 'success', 2400);
      }
    });
  }

  armInlineConfirm(
    btnHardQuit,
    () => t('popup.power.quit.label'),
    () => t('popup.power.quit_confirm'),
    async () => {
      if (powerBusy || !currentConnected) return;
      setPowerBusyUI(btnHardQuit, t('popup.quit.stopping'));
      nativeHostBanner.hidden = true;
      showFeedback('');

      const res = await sendBg({ kind: 'HARD_SHUTDOWN' });
      clearPowerBusyUI(btnHardQuit);

      applyState({ connected: false, engineActive: false, statusData: null });
      if (res && res.ok) {
        showFeedback(t('popup.quit.done'), 'warn', 3000);
      } else {
        showFeedback(t('popup.quit.already_off'), 'warn', 2500);
      }
    }
  );

  toggleAutoSync.addEventListener('change', () => {
    const want = Boolean(toggleAutoSync.checked);
    showFeedback('');
    runControlSerialized('auto_sync', want, async (w, hasMore) => {
      const res = await apiRequest('/set_auto_sync', 'POST', { auto_sync_m: w });
      if (hasMore()) return;
      if (res && res.ok && res.data) {
        toggleAutoSync.checked = Boolean(res.data.auto_sync_m);
      } else {
        toggleAutoSync.checked = !w;
        showFeedback(t('popup.modes.offline_error'), 'error');
      }
    });
  });

  if (toggleMinimapTracking) {
    toggleMinimapTracking.addEventListener('change', () => {
      const want = Boolean(toggleMinimapTracking.checked);
      showFeedback('');
      runControlSerialized('minimap_tracking', want, async (w, hasMore) => {
        const res = await apiRequest('/set_minimap_tracking', 'POST', {
          enabled: w,
          minimap_tracking: w
        });
        if (hasMore()) return;
        if (res && res.ok && res.data) {
          const nextVal = typeof res.data.minimap_tracking === 'boolean'
            ? res.data.minimap_tracking
            : Boolean(res.data.enabled);
          toggleMinimapTracking.checked = nextVal;
        } else {
          toggleMinimapTracking.checked = !w;
          showFeedback(t('popup.modes.offline_error'), 'error');
        }
      });
    });
  }

  if (toggleNavHud) {
    toggleNavHud.addEventListener('change', () => {
      const want = Boolean(toggleNavHud.checked);
      syncHudSubGroupState();
      showFeedback('');
      runControlSerialized('nav_hud', want, async (w, hasMore) => {
        const res = await apiRequest('/set_nav_hud', 'POST', {
          enabled: w,
          nav_hud_enabled: w
        });
        if (hasMore()) return;
        if (res && res.ok && res.data) {
          const nextVal = typeof res.data.nav_hud_enabled === 'boolean'
            ? res.data.nav_hud_enabled
            : Boolean(res.data.enabled);
          toggleNavHud.checked = nextVal;
        } else {
          toggleNavHud.checked = !w;
          showFeedback(t('popup.modes.offline_error'), 'error');
        }
        syncHudSubGroupState();
      });
    });
  }

  if (selectHudPosition) {
    selectHudPosition.addEventListener('change', () => {
      const want = selectHudPosition.value;
      showFeedback('');
      runControlSerialized('hud_position', want, async (w, hasMore) => {
        const res = await apiRequest('/set_nav_hud', 'POST', { position: w, nav_hud_position: w });
        if (hasMore()) return;
        if (res && res.ok && res.data) {
          if (res.data.edit_mode === true) {
            showFeedback(t('popup.nav_hud.edit_started'), 'success', 4200);
          } else if (typeof res.data.position === 'string') {
            selectHudPosition.value = res.data.position;
          }
        } else {
          showFeedback(t('popup.modes.offline_error'), 'error');
        }
      });
    });
  }

  if (btnHudEdit) {
    btnHudEdit.addEventListener('click', async () => {
      if (hudEditBusy || !currentConnected) return;
      hudEditBusy = true;
      localControlEditGen += 1;
      btnHudEdit.disabled = true;
      showFeedback('');
      try {
        const res = await apiRequest('/set_nav_hud', 'POST', { edit_mode: 'toggle' });
        if (res && res.ok && res.data) {
          const editing = res.data.edit_mode === true;
          btnHudEdit.classList.toggle('is-active', editing);
          showFeedback(t(editing ? 'popup.nav_hud.edit_started' : 'popup.nav_hud.edit_saved'), 'success', editing ? 4200 : 2200);
        } else {
          showFeedback(t('popup.modes.offline_error'), 'error');
        }
      } finally {
        hudEditBusy = false;
        btnHudEdit.disabled = !currentConnected || (toggleNavHud && !toggleNavHud.checked);
      }
    });
  }

  const GUIDE_VIDEO_ORIGINS = [
    'https://www.youtube.com/*',
    'https://m.youtube.com/*',
    'https://player.bilibili.com/*'
  ];
  const VIDEO_FOLLOW_ORIGINS = [
    'https://www.youtube.com/*',
    'https://m.youtube.com/*',
    'https://www.bilibili.com/*',
    'https://m.bilibili.com/*'
  ];

  // The switch is on only when videos really work here: the app setting AND this browser's
  // permission. Without the permission it shows off, so switching it on asks for it.
  function syncGuideVideoToggle() {
    const enabled = currentLastStatus && currentLastStatus.nav_hud_guide_video_enabled;
    if (!toggleHudGuideVideo || isControlBusy('hud_guide_video') || typeof enabled !== 'boolean') return;
    toggleHudGuideVideo.checked = enabled && guideVideoPermitted;
    if (enabled && !guideVideoPermitted && !guideVideoPermissionHinted) {
      guideVideoPermissionHinted = true;
      showFeedback(t('popup.nav_hud.guide_video_perm_denied'), 'warning');
    }
  }

  function renderVideoFollowTabPin() {
    const enabled = Boolean(
      currentLastStatus && currentLastStatus.video_follow_enabled && videoFollowPermitted
    );
    const tabs = Array.isArray(vfTabsCache.tabs) ? vfTabsCache.tabs : [];
    const overlayOn = Boolean(
      vfTabsCache.overlayEnabled || (currentLastStatus && currentLastStatus.video_overlay_active)
    );
    if (btnVfOverlay) {
      if (!enabled && !overlayOn) {
        btnVfOverlay.hidden = true;
        btnVfOverlay.classList.remove('is-active');
      } else {
        btnVfOverlay.hidden = false;
        btnVfOverlay.classList.toggle('is-active', overlayOn);
      }
    }
    if (!btnVfPinTab) return;
    if (!enabled || tabs.length === 0) {
      btnVfPinTab.hidden = true;
      btnVfPinTab.classList.remove('is-pinned');
      return;
    }
    btnVfPinTab.hidden = false;
    const pinned = tabs.find((x) => x.id === vfTabsCache.pinnedTabId) || null;
    const active = pinned || tabs.find((x) => x.id === vfTabsCache.activeTabId) || tabs[0];
    btnVfPinTab.classList.toggle('is-pinned', Boolean(pinned));
    const titleText = pinned
      ? t('popup.nav_hud.video_follow_pin_locked', { title: pinned.title })
      : t('popup.nav_hud.video_follow_pin_auto', { title: active ? active.title : '' });
    btnVfPinTab.title = titleText;
    btnVfPinTab.setAttribute('aria-label', titleText);
  }

  let videoFollowFrozenHinted = false;

  function refreshVideoFollowTabPin() {
    if (!btnVfPinTab && !btnVfOverlay) return;
    const enabled = Boolean(
      currentLastStatus && currentLastStatus.video_follow_enabled && videoFollowPermitted
    );
    if (!enabled) {
      if (btnVfPinTab) btnVfPinTab.hidden = true;
      if (btnVfOverlay && !(currentLastStatus && currentLastStatus.video_overlay_active)) {
        btnVfOverlay.hidden = true;
      }
      videoFollowFrozenHinted = false;
      return;
    }
    try {
      chrome.runtime.sendMessage({ kind: 'GH_VF_GET_TABS' }, (resp) => {
        void (chrome.runtime && chrome.runtime.lastError);
        if (resp && resp.ok) {
          vfTabsCache = {
            activeTabId: resp.activeTabId || null,
            pinnedTabId: resp.pinnedTabId || null,
            overlayEnabled: Boolean(resp.overlayEnabled),
            tabs: Array.isArray(resp.tabs) ? resp.tabs : []
          };
          if (resp.frozen) {
            if (!videoFollowFrozenHinted) {
              videoFollowFrozenHinted = true;
              showFeedback(t('popup.nav_hud.video_follow_frozen_hint'), 'warning', 6000);
            }
          } else {
            videoFollowFrozenHinted = false;
          }
        }
        renderVideoFollowTabPin();
      });
    } catch (e) {}
  }

  function syncVideoFollowToggle() {
    const enabled = currentLastStatus && currentLastStatus.video_follow_enabled;
    if (!toggleVideoFollow || isControlBusy('video_follow') || typeof enabled !== 'boolean') return;
    toggleVideoFollow.checked = enabled && videoFollowPermitted;
    if (enabled && !videoFollowPermitted && !videoFollowPermissionHinted) {
      videoFollowPermissionHinted = true;
      showFeedback(t('popup.nav_hud.video_follow_perm_denied'), 'warning');
    }
    refreshVideoFollowTabPin();
  }

  async function refreshGuideVideoPermission() {
    try {
      const api = (typeof browser !== 'undefined' && browser && browser.permissions) ? browser : chrome;
      guideVideoPermitted = Boolean(await api.permissions.contains({ origins: GUIDE_VIDEO_ORIGINS }));
      videoFollowPermitted = Boolean(await api.permissions.contains({ origins: VIDEO_FOLLOW_ORIGINS }));
    } catch (e) {
      return;
    }
    syncGuideVideoToggle();
    syncVideoFollowToggle();
  }
  refreshGuideVideoPermission();

  // Firefox MV3 requires calling permissions.request() synchronously inside the user gesture
  // without awaiting anything beforehand.
  function requestOriginPermissions(origins) {
    try {
      if (typeof browser !== 'undefined' && browser && browser.permissions && typeof browser.permissions.request === 'function') {
        return Promise.resolve(browser.permissions.request({ origins }))
          .then(Boolean)
          .catch(() => false);
      }
    } catch (e) {}
    try {
      if (typeof chrome !== 'undefined' && chrome.permissions && typeof chrome.permissions.request === 'function') {
        return new Promise((res) => {
          try {
            chrome.permissions.request({ origins }, (granted) => {
              void (chrome.runtime && chrome.runtime.lastError);
              res(Boolean(granted));
            });
          } catch (e) {
            res(false);
          }
        });
      }
    } catch (e) {}
    return Promise.resolve(false);
  }

  function requestGuideVideoOriginPermissions() {
    return requestOriginPermissions(GUIDE_VIDEO_ORIGINS);
  }

  if (toggleHudGuideVideo) {
    toggleHudGuideVideo.addEventListener('change', () => {
      const want = Boolean(toggleHudGuideVideo.checked);
      showFeedback('');
      if (want) {
        // Fire-and-forget BEFORE permissions.request() so Firefox MV3 keeps the user gesture
        // AND Chromium still enables the feature via permissions.onAdded if the popup closes.
        try { chrome.runtime.sendMessage({ kind: 'GH_GV_PENDING_ENABLE' }); } catch (e) {}
      }
      // Call permissions.request() synchronously inside the change handler for Firefox MV3.
      const permPromise = want ? requestGuideVideoOriginPermissions() : Promise.resolve(true);
      runControlSerialized('hud_guide_video', { want, permPromise }, async (cur, hasMore) => {
        const granted = await cur.permPromise.catch(() => false);
        if (hasMore()) return;
        if (cur.want && !granted) {
          try { chrome.runtime.sendMessage({ kind: 'GH_GV_CLEAR_PENDING_ENABLE' }); } catch (e) {}
          toggleHudGuideVideo.checked = false;
          showFeedback(t('popup.nav_hud.guide_video_perm_denied'), 'warning');
          return;
        }
        if (cur.want) guideVideoPermitted = true;
        const res = await apiRequest('/set_nav_hud', 'POST', {
          guide_video_enabled: cur.want,
          nav_hud_guide_video_enabled: cur.want
        });
        try { chrome.runtime.sendMessage({ kind: 'GH_GV_CLEAR_PENDING_ENABLE' }); } catch (e) {}
        if (hasMore()) return;
        if (res && res.ok && res.data) {
          const nextVal = typeof res.data.nav_hud_guide_video_enabled === 'boolean'
            ? res.data.nav_hud_guide_video_enabled
            : (typeof res.data.guide_video_enabled === 'boolean' ? res.data.guide_video_enabled : cur.want);
          toggleHudGuideVideo.checked = nextVal;
          if (!nextVal) {
            try { chrome.runtime.sendMessage({ kind: 'GH_GV_CLOSE_MANAGED_TAB' }); } catch (e) {}
          }
        } else {
          toggleHudGuideVideo.checked = !cur.want;
          showFeedback(t('popup.modes.offline_error'), 'error');
        }
      });
    });
  }

  if (toggleHudCapture) {
    toggleHudCapture.addEventListener('change', () => {
      const want = Boolean(toggleHudCapture.checked);
      showFeedback('');
      runControlSerialized('hud_capture', want, async (w, hasMore) => {
        const res = await apiRequest('/set_nav_hud', 'POST', {
          capture_visible: w,
          nav_hud_capture_visible: w
        });
        if (hasMore()) return;
        if (res && res.ok && res.data) {
          const nextVal = typeof res.data.nav_hud_capture_visible === 'boolean'
            ? res.data.nav_hud_capture_visible
            : (typeof res.data.capture_visible === 'boolean' ? res.data.capture_visible : w);
          toggleHudCapture.checked = nextVal;
        } else {
          toggleHudCapture.checked = !w;
          showFeedback(t('popup.modes.offline_error'), 'error');
        }
      });
    });
  }

  if (toggleHudCombatFade) {
    toggleHudCombatFade.addEventListener('change', () => {
      const want = Boolean(toggleHudCombatFade.checked);
      showFeedback('');
      runControlSerialized('hud_combat_fade', want, async (w, hasMore) => {
        const res = await apiRequest('/set_nav_hud', 'POST', {
          combat_auto_fade: w
        });
        if (hasMore()) return;
        if (res && res.ok && res.data) {
          const nextVal = typeof res.data.combat_auto_fade === 'boolean'
            ? res.data.combat_auto_fade
            : w;
          toggleHudCombatFade.checked = nextVal;
        } else {
          toggleHudCombatFade.checked = !w;
          showFeedback(t('popup.modes.offline_error'), 'error');
        }
      });
    });
  }

  if (toggleVideoFollow) {
    toggleVideoFollow.addEventListener('change', () => {
      const want = Boolean(toggleVideoFollow.checked);
      showFeedback('');
      const permPromise = want ? requestOriginPermissions(VIDEO_FOLLOW_ORIGINS) : Promise.resolve(true);
      runControlSerialized('video_follow', { want, permPromise }, async (cur, hasMore) => {
        const granted = await cur.permPromise.catch(() => false);
        if (hasMore()) return;
        if (cur.want && !granted) {
          toggleVideoFollow.checked = false;
          showFeedback(t('popup.nav_hud.video_follow_perm_denied'), 'warning');
          return;
        }
        if (cur.want) videoFollowPermitted = true;
        const res = await apiRequest('/set_nav_hud', 'POST', {
          video_follow_enabled: cur.want
        });
        if (hasMore()) return;
        if (res && res.ok && res.data) {
          const nextVal = typeof res.data.video_follow_enabled === 'boolean'
            ? res.data.video_follow_enabled
            : cur.want;
          toggleVideoFollow.checked = nextVal;
          try { chrome.runtime.sendMessage({ kind: 'GH_VF_SYNC', enabled: nextVal }); } catch (e) {}
          if (currentLastStatus) currentLastStatus.video_follow_enabled = nextVal;
          setTimeout(refreshVideoFollowTabPin, 120);
        } else {
          toggleVideoFollow.checked = !cur.want;
          showFeedback(t('popup.modes.offline_error'), 'error');
        }
      });
    });
  }

  let vfOverlayBusy = false;
  if (btnVfOverlay) {
    btnVfOverlay.addEventListener('click', () => {
      if (vfOverlayBusy) return;
      vfOverlayBusy = true;
      btnVfOverlay.disabled = true;
      const want = !(
        vfTabsCache.overlayEnabled || (currentLastStatus && currentLastStatus.video_overlay_active)
      );
      const sendToggle = (preferredTabId, streamId = null) => {
        try {
          chrome.runtime.sendMessage(
            {
              kind: 'GH_VF_TOGGLE_OVERLAY',
              enabled: want,
              tabId: preferredTabId || null,
              streamId: streamId || null
            },
            (resp) => {
              void (chrome.runtime && chrome.runtime.lastError);
              vfOverlayBusy = false;
              btnVfOverlay.disabled = false;
              if (resp && resp.ok) {
                vfTabsCache.overlayEnabled = Boolean(resp.enabled);
                if (currentLastStatus) currentLastStatus.video_overlay_active = Boolean(resp.enabled);
                renderVideoFollowTabPin();
                if (resp.enabled && resp.tabCaptureActive === false) {
                  showFeedback(t('popup.nav_hud.video_follow_overlay_on_no_capture'), 'warning', 6500);
                } else {
                  showFeedback(
                    resp.enabled
                      ? t('popup.nav_hud.video_follow_overlay_on')
                      : t('popup.nav_hud.video_follow_overlay_off'),
                    resp.enabled ? 'success' : 'info'
                  );
                }
              } else if (resp && resp.reason === 'no_video_tab') {
                showFeedback(t('popup.nav_hud.video_follow_overlay_no_tab'), 'warning');
              }
              refreshVideoFollowTabPin();
            }
          );
        } catch (e) {
          vfOverlayBusy = false;
          btnVfOverlay.disabled = false;
        }
      };
      if (want && chrome.tabs && typeof chrome.tabs.query === 'function') {
        try {
          chrome.tabs.query({ active: true, currentWindow: true }, (curTabs) => {
            void (chrome.runtime && chrome.runtime.lastError);
            const cur = Array.isArray(curTabs) && curTabs[0] ? curTabs[0] : null;
            const isVideo = cur && typeof cur.url === 'string' &&
              (/^https:\/\/(?:www|m)\.youtube\.com\/(?:watch\b|live\/)/.test(cur.url) ||
                /^https:\/\/(?:www|m)\.bilibili\.com\/(?:[a-z]{2}\/)?(?:video\/|list\/)/.test(cur.url));
            const tabCaptureApi = chrome.tabCapture;
            if (isVideo && tabCaptureApi && typeof tabCaptureApi.getMediaStreamId === 'function') {
              try {
                // Capture media streamId directly in popup click turn to preserve MV3 activeTab gesture.
                tabCaptureApi.getMediaStreamId({ targetTabId: cur.id }, (streamId) => {
                  const err = chrome.runtime && chrome.runtime.lastError;
                  sendToggle(cur.id, !err && streamId ? streamId : null);
                });
                return;
              } catch (e) {}
            }
            sendToggle(isVideo ? cur.id : null, null);
          });
          return;
        } catch (e) {}
      }
      sendToggle(null, null);
    });
  }

  if (btnVfPinTab) {
    btnVfPinTab.addEventListener('click', (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      const tabs = Array.isArray(vfTabsCache.tabs) ? vfTabsCache.tabs : [];
      if (tabs.length === 0) {
        refreshVideoFollowTabPin();
        return;
      }
      // Cycle: auto -> tab[0] -> tab[1] -> ... -> auto (unpinned).
      let nextTabId = null;
      if (vfTabsCache.pinnedTabId === null) {
        const activeIdx = tabs.findIndex((x) => x.id === vfTabsCache.activeTabId);
        nextTabId = tabs[activeIdx >= 0 ? activeIdx : 0].id;
      } else {
        const curIdx = tabs.findIndex((x) => x.id === vfTabsCache.pinnedTabId);
        if (curIdx >= 0 && curIdx + 1 < tabs.length) {
          nextTabId = tabs[curIdx + 1].id;
        } else {
          nextTabId = null;
        }
      }
      try {
        chrome.runtime.sendMessage({ kind: 'GH_VF_PIN_TAB', tabId: nextTabId }, (resp) => {
          void (chrome.runtime && chrome.runtime.lastError);
          if (resp && resp.ok) {
            vfTabsCache = {
              activeTabId: resp.activeTabId || null,
              pinnedTabId: resp.pinnedTabId || null,
              tabs: Array.isArray(resp.tabs) ? resp.tabs : []
            };
            renderVideoFollowTabPin();
            const picked = vfTabsCache.tabs.find((x) => x.id === vfTabsCache.pinnedTabId);
            showFeedback(
              picked
                ? t('popup.nav_hud.video_follow_pin_locked', { title: picked.title })
                : t('popup.nav_hud.video_follow_pin_auto', {
                    title: (vfTabsCache.tabs.find((x) => x.id === vfTabsCache.activeTabId) || vfTabsCache.tabs[0] || {}).title || ''
                  }),
              'info'
            );
          }
        });
      } catch (e) {}
    });
  }

  if (selectHudGuideZoom) {
    selectHudGuideZoom.addEventListener('change', () => {
      const want = selectHudGuideZoom.value;
      showFeedback('');
      runControlSerialized('hud_guide_zoom', want, async (w, hasMore) => {
        const res = await apiRequest('/set_nav_hud', 'POST', {
          guide_zoom_mode: w,
          nav_hud_guide_zoom_mode: w
        });
        if (hasMore()) return;
        if (res && res.ok && res.data) {
          const nextMode = res.data.nav_hud_guide_zoom_mode || res.data.guide_zoom_mode || w;
          if (Array.from(selectHudGuideZoom.options).some((o) => o.value === nextMode)) {
            selectHudGuideZoom.value = nextMode;
          }
        } else {
          showFeedback(t('popup.modes.offline_error'), 'error');
        }
      });
    });
  }

  function syncAudioCuesUi(cuesObj, authoritativeCueKey = null) {
    const src = cuesObj && typeof cuesObj === 'object' ? cuesObj : {};
    for (const btn of audioCueButtons) {
      const key = btn.dataset.audioCue;
      if (key && key !== authoritativeCueKey && isControlBusy(`audio_cue:${key}`)) continue;
      const on = src[key] !== false;
      btn.classList.toggle('is-active', on);
      btn.setAttribute('aria-pressed', on ? 'true' : 'false');
    }
  }

  if (toggleAudioEnabled) {
    toggleAudioEnabled.addEventListener('change', () => {
      const want = Boolean(toggleAudioEnabled.checked);
      showFeedback('');
      if (audioVolRow) {
        audioVolRow.classList.toggle('is-muted', !want);
      }
      if (audioCuesRow) {
        audioCuesRow.classList.toggle('is-muted', !want);
      }
      runControlSerialized('audio_enabled', want, async (w, hasMore) => {
        const res = await apiRequest('/set_audio', 'POST', {
          audio_enabled: w,
          enabled: w
        });
        if (hasMore()) return;
        if (res && res.ok && res.data) {
          const nextVal = typeof res.data.audio_enabled === 'boolean' ? res.data.audio_enabled : w;
          toggleAudioEnabled.checked = nextVal;
          if (audioVolRow) {
            audioVolRow.classList.toggle('is-muted', !nextVal);
          }
          if (audioCuesRow) {
            audioCuesRow.classList.toggle('is-muted', !nextVal);
          }
          if (res.data.audio_cues && typeof res.data.audio_cues === 'object') {
            syncAudioCuesUi(res.data.audio_cues);
          }
        } else {
          toggleAudioEnabled.checked = !w;
          if (audioVolRow) {
            audioVolRow.classList.toggle('is-muted', w);
          }
          if (audioCuesRow) {
            audioCuesRow.classList.toggle('is-muted', w);
          }
          showFeedback(t('popup.modes.offline_error'), 'error');
        }
      });
    });
  }

  for (const btn of audioCueButtons) {
    btn.addEventListener('click', () => {
      const cueKey = btn.dataset.audioCue;
      if (!cueKey) return;
      const prevVal = btn.getAttribute('aria-pressed') !== 'false';
      const wantVal = !prevVal;
      btn.classList.toggle('is-active', wantVal);
      btn.setAttribute('aria-pressed', wantVal ? 'true' : 'false');
      showFeedback('');
      runControlSerialized(`audio_cue:${cueKey}`, wantVal, async (w, hasMore) => {
        const res = await apiRequest('/set_audio', 'POST', {
          audio_cues: { [cueKey]: w }
        });
        if (hasMore()) return;
        if (res && res.ok && res.data) {
          if (res.data.audio_cues && typeof res.data.audio_cues === 'object') {
            syncAudioCuesUi(res.data.audio_cues, cueKey);
          }
        } else {
          btn.classList.toggle('is-active', !w);
          btn.setAttribute('aria-pressed', !w ? 'true' : 'false');
          showFeedback(t('popup.modes.offline_error'), 'error');
        }
      });
    });
  }

  if (rangeAudioVolume) {
    const syncAudioSliderCss = (val) => {
      const pct = Math.max(0, Math.min(100, Math.round(Number(val) || 0)));
      rangeAudioVolume.style.setProperty('--vol-pct', `${pct}%`);
      if (audioVolFill) audioVolFill.style.width = `${pct}%`;
      if (audioVolThumb) audioVolThumb.style.left = `${pct}%`;
    };
    syncAudioSliderCss(rangeAudioVolume.value);
    rangeAudioVolume.addEventListener('pointerdown', () => { audioVolumeDragging = true; });
    rangeAudioVolume.addEventListener('mousedown', () => { audioVolumeDragging = true; });
    rangeAudioVolume.addEventListener('touchstart', () => { audioVolumeDragging = true; }, { passive: true });
    rangeAudioVolume.addEventListener('pointerup', () => { audioVolumeDragging = false; });
    rangeAudioVolume.addEventListener('mouseup', () => { audioVolumeDragging = false; });
    rangeAudioVolume.addEventListener('blur', () => { audioVolumeDragging = false; });
    rangeAudioVolume.addEventListener('input', () => {
      syncAudioSliderCss(rangeAudioVolume.value);
      if (audioVolumeValue) {
        audioVolumeValue.textContent = `${rangeAudioVolume.value}%`;
      }
    });
    rangeAudioVolume.addEventListener('change', () => {
      audioVolumeDragging = false;
      const wantVol = Math.max(0, Math.min(100, Math.round(Number(rangeAudioVolume.value) || 0)));
      syncAudioSliderCss(wantVol);
      if (audioVolumeValue) {
        audioVolumeValue.textContent = `${wantVol}%`;
      }
      showFeedback('');
      runControlSerialized('audio_volume', wantVol, async (w, hasMore) => {
        const res = await apiRequest('/set_audio', 'POST', {
          audio_volume: w,
          volume: w
        });
        if (hasMore()) return;
        if (res && res.ok && res.data && typeof res.data.audio_volume === 'number') {
          const actual = Math.max(0, Math.min(100, Math.round(res.data.audio_volume)));
          rangeAudioVolume.value = String(actual);
          syncAudioSliderCss(actual);
          if (audioVolumeValue) {
            audioVolumeValue.textContent = `${actual}%`;
          }
        } else if (!res || !res.ok) {
          showFeedback(t('popup.modes.offline_error'), 'error');
        }
      });
    });
  }

  if (btnAudioTest) {
    btnAudioTest.addEventListener('click', async () => {
      if (btnAudioTest.disabled) return;
      btnAudioTest.disabled = true;
      showFeedback('');
      try {
        const res = await apiRequest('/set_audio', 'POST', { test: true });
        if (!res || !res.ok) {
          showFeedback(t('popup.modes.offline_error'), 'error');
        }
      } finally {
        btnAudioTest.disabled = false;
      }
    });
  }

  let lastSavedRoutesSig = '';

  function renderSavedRoutesSelect() {
    if (!selectSavedRoute || !isI18nReady()) return;
    if (document.activeElement === selectSavedRoute) return;
    const langNow = window.GHI18n ? String(window.GHI18n.getLang() || '') : '';
    const sig = JSON.stringify([
      Boolean(currentConnected),
      langNow,
      cachedSavedRoutes.map((r) => r ? [
        String(r.filename || ''),
        String(r.title || ''),
        Number(r.done_count || 0),
        Number(r.collectible_count || 0),
        Boolean(r.is_active)
      ] : null)
    ]);
    if (sig === lastSavedRoutesSig) return;
    lastSavedRoutesSig = sig;
    const prevVal = selectSavedRoute.value;
    const placeholder = document.createElement('option');
    placeholder.value = '';
    placeholder.textContent = cachedSavedRoutes.length > 0
      ? t('popup.route.saved_placeholder')
      : t('popup.route.saved_empty');
    const opts = [placeholder];
    let activeFilename = '';
    for (const r of cachedSavedRoutes) {
      if (!r || !r.filename) continue;
      const opt = document.createElement('option');
      opt.value = String(r.filename);
      const total = Number(r.collectible_count || 0);
      const done = Math.min(Number(r.done_count || 0), total);
      const title = String(r.title || r.filename);
      opt.textContent = total > 0 ? `${title} (${done}/${total})` : title;
      if (r.is_active) activeFilename = String(r.filename);
      opts.push(opt);
    }
    selectSavedRoute.replaceChildren(...opts);
    if (activeFilename) {
      selectSavedRoute.value = activeFilename;
    } else if (prevVal && opts.some((o) => o.value === prevVal)) {
      selectSavedRoute.value = prevVal;
    } else {
      selectSavedRoute.value = '';
    }
    selectSavedRoute.disabled = routeActionBusy || !currentConnected || cachedSavedRoutes.length === 0;
  }

  async function refreshSavedRoutesDropdown() {
    if (!currentConnected) {
      cachedSavedRoutes = [];
      renderSavedRoutesSelect();
      return;
    }
    const res = await apiRequest('/route', 'POST', { action: 'list_saved' });
    if (res && res.ok && res.data && Array.isArray(res.data.routes)) {
      cachedSavedRoutes = res.data.routes;
    } else {
      cachedSavedRoutes = [];
    }
    renderSavedRoutesSelect();
  }

  function renderRouteCardStatus(statusObj) {
    if (statusObj && typeof statusObj === 'object') {
      cachedRouteStatus = statusObj;
    }
    if (!isI18nReady()) return;
    const active = Boolean(cachedRouteStatus && cachedRouteStatus.active);
    if (routeStatusText) {
      if (active) {
        const title = String(cachedRouteStatus.title || 'Route');
        const sec = Number(cachedRouteStatus.active_section || 0) + 1;
        const secs = Math.max(1, Number(cachedRouteStatus.section_count || 1));
        const done = Number(cachedRouteStatus.section_done || 0);
        const total = Number(cachedRouteStatus.section_total || 0);
        routeStatusText.textContent = t('popup.route.active_fmt', { title, sec, secs, done, total });
      } else {
        routeStatusText.textContent = t('popup.route.idle');
      }
    }
    if (btnRouteExport) btnRouteExport.disabled = routeActionBusy || !active;
    if (btnRouteClear) btnRouteClear.disabled = routeActionBusy || !active;
    if (btnRouteReset) btnRouteReset.disabled = routeActionBusy || !active;
  }

  async function refreshRouteStatus() {
    if (!currentConnected) {
      renderRouteCardStatus({ active: false });
      renderSavedRoutesSelect();
      return;
    }
    if (routeStatusInFlight) return;
    routeStatusInFlight = true;
    try {
      const [res] = await Promise.all([
        apiRequest('/route', 'GET'),
        refreshSavedRoutesDropdown()
      ]);
      if (res && res.ok && res.data && typeof res.data === 'object') {
        renderRouteCardStatus(res.data);
      }
    } finally {
      routeStatusInFlight = false;
    }
  }

  function triggerPopupDownload(filename, contentStr) {
    const blob = new Blob([contentStr], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = filename || 'route.ghroute.json';
    (document.body || document.documentElement).appendChild(a);
    a.click();
    setTimeout(() => {
      try { a.remove(); } catch (e) {}
      try { URL.revokeObjectURL(url); } catch (e) {}
    }, 800);
  }

  if (selectMmapOverlayMode) {
    selectMmapOverlayMode.addEventListener('change', () => {
      const want = selectMmapOverlayMode.value;
      showFeedback('');
      runControlSerialized('mmap_overlay_mode', want, async (w, hasMore) => {
        const res = await apiRequest('/set_nav_hud', 'POST', { mmap_overlay_mode: w });
        if (hasMore()) return;
        if (res && res.ok && res.data && typeof res.data.mmap_overlay_mode === 'string') {
          selectMmapOverlayMode.value = res.data.mmap_overlay_mode;
        } else {
          showFeedback(t('popup.modes.offline_error'), 'error');
        }
      });
    });
  }

  if (selectSavedRoute) {
    selectSavedRoute.addEventListener('change', async () => {
      if (routeActionBusy || selectSavedRoute.disabled) return;
      const fname = String(selectSavedRoute.value || '').trim();
      if (!fname) return;
      routeActionBusy = true;
      localControlEditGen += 1;
      selectSavedRoute.disabled = true;
      showFeedback('');
      try {
        const res = await apiRequest('/route', 'POST', { action: 'load_saved', filename: fname });
        if (res && res.ok && res.data && res.data.active) {
          renderRouteCardStatus(res.data);
          await sendBg({ kind: 'GH_CMD_ROUTE_IMPORT', payload: { fit: true } }).catch(() => {});
          await refreshSavedRoutesDropdown();
          showFeedback(t('popup.route.imported', { title: String(res.data.title || fname) }), 'success', 2400);
        } else {
          await refreshSavedRoutesDropdown();
          showFeedback((res && res.error) || t('popup.modes.offline_error'), 'error');
        }
      } finally {
        routeActionBusy = false;
        renderRouteCardStatus(cachedRouteStatus);
        renderSavedRoutesSelect();
      }
    });
  }

  armInlineConfirm(
    btnRouteReset,
    () => '↺',
    () => t('popup.route.reset_confirm'),
    async () => {
      if (routeActionBusy || btnRouteReset.disabled) return;
      routeActionBusy = true;
      localControlEditGen += 1;
      btnRouteReset.disabled = true;
      showFeedback('');
      try {
        const res = await apiRequest('/route', 'POST', { action: 'reset' });
        if (res && res.ok) {
          await refreshRouteStatus();
          showFeedback(t('popup.route.reset_ok'), 'success', 2200);
        } else {
          showFeedback((res && res.error) || t('popup.modes.offline_error'), 'error');
        }
      } finally {
        routeActionBusy = false;
        renderRouteCardStatus(cachedRouteStatus);
        renderSavedRoutesSelect();
      }
    }
  );

  if (btnRouteExport) {
    btnRouteExport.addEventListener('click', async () => {
      if (routeActionBusy || btnRouteExport.disabled) return;
      routeActionBusy = true;
      btnRouteExport.disabled = true;
      showFeedback('');
      try {
        const res = await apiRequest('/route', 'POST', { action: 'export' });
        if (res && res.ok && res.data && res.data.doc) {
          const fname = String(res.data.filename || 'route.ghroute.json');
          triggerPopupDownload(fname, JSON.stringify(res.data.doc, null, 2));
          showFeedback(t('popup.route.exported', { file: fname }), 'success', 2600);
        } else {
          showFeedback(t('popup.route.none_active'), 'warn', 2600);
        }
      } finally {
        routeActionBusy = false;
        renderRouteCardStatus(cachedRouteStatus);
        renderSavedRoutesSelect();
      }
    });
  }

  if (btnRouteImport && routeImportTray) {
    btnRouteImport.addEventListener('click', () => {
      routeImportTray.hidden = !routeImportTray.hidden;
    });
  }

  if (btnRoutePickFile && inputRouteFile) {
    btnRoutePickFile.addEventListener('click', () => {
      inputRouteFile.value = '';
      inputRouteFile.click();
    });
    inputRouteFile.addEventListener('change', async () => {
      if (routeActionBusy) return;
      const file = inputRouteFile.files && inputRouteFile.files[0];
      if (!file) return;
      routeActionBusy = true;
      localControlEditGen += 1;
      showFeedback('');
      try {
        const rawText = await file.text();
        const parsed = JSON.parse(rawText);
        const res = await apiRequest('/route', 'POST', { action: 'import', raw: parsed });
        if (res && res.ok && res.data && res.data.active) {
          renderRouteCardStatus(res.data);
          if (routeImportTray) routeImportTray.hidden = true;
          await sendBg({ kind: 'GH_CMD_ROUTE_IMPORT', payload: { fit: true } }).catch(() => {});
          showFeedback(t('popup.route.imported', { title: String(res.data.title || file.name) }), 'success', 2600);
        } else {
          const err = (res && res.data && res.data.error) || (res && res.error) || 'Import failed';
          showFeedback(t('popup.route.invalid_file', { error: err }), 'error');
        }
      } catch (err) {
        const msg = (err && err.message) ? err.message : 'Invalid JSON';
        showFeedback(t('popup.route.invalid_file', { error: msg }), 'error');
      } finally {
        routeActionBusy = false;
        renderRouteCardStatus(cachedRouteStatus);
        renderSavedRoutesSelect();
      }
    });
  }

  if (btnRouteOpenUrl && inputRouteUrl) {
    btnRouteOpenUrl.addEventListener('click', async () => {
      if (btnRouteOpenUrl.disabled) return;
      const rawUrl = (inputRouteUrl.value || '').trim();
      if (!window.GHMapProviders.routeUrlProvider(rawUrl)) {
        showFeedback(t('popup.route.invalid_url'), 'warn', 2800);
        return;
      }
      btnRouteOpenUrl.disabled = true;
      showFeedback('');
      try {
        const res = await sendBg({ kind: 'GH_CMD_OPEN_ROUTE_URL', url: rawUrl });
        if (res && res.ok) {
          if (routeImportTray) routeImportTray.hidden = true;
          showFeedback(t('popup.route.opening_url'), 'success', 2400);
        } else {
          showFeedback((res && res.error) || t('popup.route.invalid_url'), 'error');
        }
      } finally {
        btnRouteOpenUrl.disabled = false;
      }
    });
  }

  if (btnRouteClear) {
    btnRouteClear.addEventListener('click', async () => {
      if (routeActionBusy || btnRouteClear.disabled) return;
      routeActionBusy = true;
      localControlEditGen += 1;
      btnRouteClear.disabled = true;
      showFeedback('');
      try {
        const res = await apiRequest('/route', 'POST', { action: 'clear' });
        if (res && res.ok) {
          renderRouteCardStatus({ active: false });
          await sendBg({ kind: 'GH_CMD_ROUTE_CLEAR' }).catch(() => {});
          await refreshSavedRoutesDropdown();
          showFeedback(t('popup.route.cleared'), 'success', 2000);
        } else {
          showFeedback(t('popup.modes.offline_error'), 'error');
        }
      } finally {
        routeActionBusy = false;
        renderRouteCardStatus(cachedRouteStatus);
        renderSavedRoutesSelect();
      }
    });
  }

  if (selectExportFormat) {
    selectExportFormat.addEventListener('change', () => {
      writeLocalStorage({ gh_export_format: selectExportFormat.value });
    });
  }

  if (btnOpenRouteHub) {
    btnOpenRouteHub.addEventListener('click', async () => {
      await sendBg({ kind: 'OPEN_ROUTE_HUB' });
      window.close();
    });
  }

  if (btnOpenImporter) {
    btnOpenImporter.addEventListener('click', async () => {
      await sendBg({ kind: 'OPEN_IMPORTER_TAB' });
      window.close();
    });
  }

  if (btnExportPins) {
    btnExportPins.addEventListener('click', async () => {
      if (btnExportPins.disabled) return;
      const fmt = selectExportFormat ? selectExportFormat.value : 'canonical';
      btnExportPins.disabled = true;
      showFeedback('');
      try {
        const res = await sendBg({ kind: 'GH_CMD_EXPORT_PINS', targetFormat: fmt });
        if (res && res.ok) {
          showFeedback(t('popup.export.started', { format: fmt }), 'success', 2800);
        } else if (res && res.noTab) {
          showFeedback(t('popup.tools.need_map_tab'), 'warn', 3200);
        } else {
          showFeedback((res && res.error) || t('popup.tools.need_map_tab'), 'error');
        }
      } finally {
        btnExportPins.disabled = false;
      }
    });
  }

  if (btnToggleLan) {
    btnToggleLan.addEventListener('click', async () => {
      if (lanBusy) return;
      const wantStart = !lanRunning;
      lanBusy = true;
      localControlEditGen += 1;
      btnToggleLan.disabled = true;
      setBtnLabel(btnToggleLan, wantStart ? t('popup.lan.starting') : t('popup.lan.stopping'));
      showFeedback('');

      const res = await apiRequest('/lan_companion', 'POST', { action: wantStart ? 'start' : 'stop' });
      lanBusy = false;
      btnToggleLan.disabled = false;

      if (res && res.ok && res.data && res.data.ok !== false) {
        const isOn = Boolean(res.data.running || res.data.is_running);
        lanRunning = isOn;
        lanInfo = isOn ? res.data : null;
        renderLanCompanionUI();
        showFeedback(isOn ? t('popup.lan.started') : t('popup.lan.stopped'), isOn ? 'success' : 'warn', 2600);
      } else {
        renderLanCompanionUI();
        const errText = (res && res.data && res.data.error) || (res && res.error);
        if (!currentConnected) {
          showFeedback(t('popup.modes.offline_error'), 'error');
        } else {
          showFeedback(t('popup.lan.error', { error: errText || 'Unknown error' }), 'error');
        }
      }
    });
  }

  if (btnCopyLanUrl) {
    btnCopyLanUrl.addEventListener('click', async () => {
      const urlStr = (lanInfo && lanInfo.url) ? String(lanInfo.url) : (lanUrlText ? lanUrlText.textContent : '');
      if (!urlStr) return;
      try {
        if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
          await navigator.clipboard.writeText(urlStr);
        }
        showFeedback(t('popup.lan.copied'), 'success', 1800);
      } catch (e) {}
    });
  }

  if (toggleAutostart) {
    toggleAutostart.addEventListener('change', () => {
      const want = Boolean(toggleAutostart.checked);
      showFeedback('');
      runControlSerialized('autostart', want, async (w, hasMore) => {
        const res = await apiRequest('/set_autostart', 'POST', { enabled: w });
        if (hasMore()) return;
        if (res && res.ok && res.data && typeof res.data.autostart_supported === 'boolean') {
          currentAutostartSupported = res.data.autostart_supported;
        }
        if (res && res.ok && res.data && res.data.ok) {
          const on = Boolean(res.data.autostart_enabled);
          toggleAutostart.checked = on;
          syncAutostartUI();
          showFeedback(t(on ? 'popup.autostart.on_ok' : 'popup.autostart.off_ok'), 'success', 2200);
        } else {
          toggleAutostart.checked = !w;
          syncAutostartUI();
          const errMsg = (res && res.data && (res.data.reason || res.data.error)) || (res && res.error) || t('popup.modes.offline_error');
          showFeedback(t('popup.autostart.failed', { error: errMsg }), 'error');
        }
      });
    });
  }

  if (btnLaunchBorderless) {
    btnLaunchBorderless.addEventListener('click', async () => {
      if (btnLaunchBorderless.disabled) return;
      btnLaunchBorderless.disabled = true;
      setBtnLabel(btnLaunchBorderless, t('popup.borderless.launching'));
      showFeedback('');
      try {
        const res = await apiRequest('/launch_borderless', 'POST', {});
        if (res && res.ok && res.data && (res.data.ok || res.data.launched)) {
          showFeedback(t('popup.borderless.launched'), 'success', 3000);
        } else {
          const errMsg = (res && res.data && (res.data.message || res.data.error)) || (res && res.error) || t('popup.modes.offline_error');
          showFeedback(t('popup.borderless.failed', { error: errMsg }), 'error');
        }
      } finally {
        btnLaunchBorderless.disabled = false;
        setBtnLabel(btnLaunchBorderless, t('popup.borderless.btn'));
      }
    });
  }

  if (selectMapProvider) {
    selectMapProvider.addEventListener('change', () => {
      const val = String(selectMapProvider.value || 'hoyolab');
      writeLocalStorage({ gh_preferred_provider: val });
      updateOpenMapButtonLabel();
    });
  }

  btnOpenMap.addEventListener('click', async () => {
    btnOpenMap.disabled = true;
    const providerId = selectMapProvider ? String(selectMapProvider.value || 'hoyolab') : 'hoyolab';
    await sendBg({ kind: 'OPEN_MAP_TAB', providerId });
    window.close();
  });

  btnSwitchGame.addEventListener('click', async () => {
    if (btnSwitchGame.disabled) return;
    btnSwitchGame.disabled = true;
    showFeedback('');
    try {
      const res = await apiRequest('/quick_switch', 'POST', {});
      if (!res || !res.ok || !res.data) {
        showFeedback(t('popup.action.switch_offline'), 'error');
        return;
      }
      const target = res.data.target;
      if (target === 'game' || target === 'browser') {
        window.close();
      } else if (target === 'no_browser') {
        showFeedback(t('popup.action.switch_no_browser'));
      } else {
        showFeedback(t('popup.action.switch_no_game'));
      }
    } finally {
      btnSwitchGame.disabled = false;
    }
  });

  // Tab 3: Paimon.moe Wish Import Helpers & Handlers
  function formatWishAge(secs) {
    if (typeof secs !== 'number' || !Number.isFinite(secs) || secs < 0) return '';
    if (secs < 60) return t('popup.wish.age_seconds', { n: Math.round(secs) });
    if (secs < 3600) return t('popup.wish.age_minutes', { n: Math.floor(secs / 60) });
    return t('popup.wish.age_hours', { n: Math.floor(secs / 3600) });
  }

  function wishErrorText(code) {
    switch (code) {
      case 'engine_offline':
        return t('popup.wish.err_engine_offline');
      case 'game_not_found':
        return t('popup.wish.err_game_not_found');
      case 'cache_not_found':
        return t('popup.wish.err_cache_not_found');
      case 'authkey_expired':
        return t('popup.wish.err_expired');
      case 'rate_limited':
        return t('popup.wish.err_rate_limited');
      case 'network_error':
        return t('popup.wish.err_network');
      default:
        return t('popup.wish.err_no_url');
    }
  }

  function setWishStepper(state, errorStep = null) {
    const order = ['cache', 'validate', 'paimon'];
    const activeIdx = state === 'done' ? 99 : order.indexOf(state);
    for (let i = 0; i < wishStepEls.length; i += 1) {
      const el = wishStepEls[i];
      const stepName = el.getAttribute('data-wish-step');
      el.classList.remove('is-active', 'is-done', 'is-error');
      if (state === 'idle') continue;
      if (state === 'done') {
        el.classList.add('is-done');
        continue;
      }
      if (state === 'error') {
        const errIdx = order.indexOf(errorStep || 'cache');
        if (i < errIdx) el.classList.add('is-done');
        else if (stepName === (errorStep || 'cache')) el.classList.add('is-error');
        continue;
      }
      if (i < activeIdx) el.classList.add('is-done');
      else if (i === activeIdx) el.classList.add('is-active');
    }
  }

  function setWishRecovery(text, opts = {}) {
    if (!wishRecoveryRow || !wishRecoveryText) return;
    if (!text) {
      wishRecoveryRow.hidden = true;
      wishRecoveryRow.classList.remove('is-error');
      wishRecoveryText.textContent = '';
      if (btnWishSwitchGame) btnWishSwitchGame.hidden = true;
      return;
    }
    wishRecoveryRow.hidden = false;
    wishRecoveryRow.classList.toggle('is-error', Boolean(opts.isError));
    wishRecoveryText.textContent = text;
    if (btnWishSwitchGame) {
      btnWishSwitchGame.hidden = !opts.showSwitchGame;
    }
  }

  function renderWishCacheStatus(probe) {
    lastWishProbe = probe || null;
    if (!wishCachePill || !wishCacheText) return;
    wishCachePill.classList.remove('is-ready', 'is-warn', 'is-err');
    if (!probe || probe.engineOffline) {
      wishCachePill.classList.add('is-err');
      wishCacheText.textContent = t('popup.wish.cache_offline');
      return;
    }
    if (probe.cache_found) {
      wishCachePill.classList.add('is-ready');
      const age = formatWishAge(probe.cache_age_secs);
      wishCacheText.textContent = age
        ? t('popup.wish.cache_ready_age', { age })
        : t('popup.wish.cache_ready');
      return;
    }
    if (probe.game_found) {
      wishCachePill.classList.add('is-warn');
      wishCacheText.textContent = t('popup.wish.cache_need_history');
      return;
    }
    wishCachePill.classList.add('is-warn');
    wishCacheText.textContent = t('popup.wish.cache_no_game');
  }

  async function refreshWishCacheStatus() {
    if (wishStatusInFlight) return;
    wishStatusInFlight = true;
    if (btnWishRefresh) btnWishRefresh.classList.add('is-busy');
    if (wishCacheText && !lastWishProbe) {
      wishCacheText.textContent = t('popup.wish.cache_checking');
    }
    try {
      const res = await sendBg({
        kind: 'PAIMON_CACHE_STATUS',
        serverHint: wishPrefs.server || 'auto'
      });
      renderWishCacheStatus(res);
    } finally {
      wishStatusInFlight = false;
      if (btnWishRefresh) btnWishRefresh.classList.remove('is-busy');
    }
  }

  function saveWishPrefs() {
    writeLocalStorage({ gh_paimon_prefs: { ...wishPrefs } });
  }

  // Firefox MV3 requires calling permissions.request() synchronously inside the user gesture
  // without awaiting anything beforehand.
  function requestPaimonOriginPermission() {
    const origins = ['https://paimon.moe/*'];
    try {
      if (typeof browser !== 'undefined' && browser && browser.permissions && typeof browser.permissions.request === 'function') {
        return Promise.resolve(browser.permissions.request({ origins }))
          .then(Boolean)
          .catch(() => false);
      }
    } catch (e) {}
    try {
      if (typeof chrome !== 'undefined' && chrome.permissions && typeof chrome.permissions.request === 'function') {
        return new Promise((res) => {
          try {
            chrome.permissions.request({ origins }, (granted) => {
              void (chrome.runtime && chrome.runtime.lastError);
              res(Boolean(granted));
            });
          } catch (e) {
            res(true);
          }
        });
      }
    } catch (e) {}
    return Promise.resolve(true);
  }

  function setWishActionBusy(isBusy) {
    wishBusy = isBusy;
    if (btnWishImport) {
      btnWishImport.disabled = isBusy;
      setBtnLabel(btnWishImport, isBusy ? t('popup.wish.importing_btn') : t('popup.wish.import_btn'));
    }
    if (btnWishCopyUrl) btnWishCopyUrl.disabled = isBusy;
  }

  if (btnWishRefresh) {
    btnWishRefresh.addEventListener('click', () => {
      refreshWishCacheStatus();
    });
  }

  if (selectWishServer) {
    selectWishServer.addEventListener('change', () => {
      const val = String(selectWishServer.value || 'auto');
      wishPrefs.server = ['auto', 'Asia', 'America', 'Europe', 'China'].includes(val) ? val : 'auto';
      saveWishPrefs();
      refreshWishCacheStatus();
    });
  }

  if (toggleWishAutoSave) {
    toggleWishAutoSave.addEventListener('change', () => {
      wishPrefs.autoSave = Boolean(toggleWishAutoSave.checked);
      saveWishPrefs();
    });
  }

  if (toggleWishInpageBtn) {
    toggleWishInpageBtn.addEventListener('change', () => {
      wishPrefs.inPageBtn = Boolean(toggleWishInpageBtn.checked);
      saveWishPrefs();
    });
  }

  if (btnWishImport) {
    btnWishImport.addEventListener('click', async () => {
      if (wishBusy) return;
      const permPromise = requestPaimonOriginPermission();
      setWishActionBusy(true);
      setWishRecovery('');
      showFeedback('');
      setWishStepper('cache');

      const granted = await permPromise;
      if (!granted) {
        setWishActionBusy(false);
        setWishStepper('error', 'paimon');
        setWishRecovery(t('popup.wish.err_permission'), { isError: true });
        return;
      }

      setWishStepper('validate');
      const res = await sendBg({
        kind: 'PAIMON_ONE_TAP_IMPORT',
        serverHint: wishPrefs.server || 'auto',
        autoSave: Boolean(wishPrefs.autoSave)
      });
      setWishActionBusy(false);

      if (!res || !res.ok) {
        const code = (res && res.error_code) || (res && res.engineOffline ? 'engine_offline' : 'no_wish_url');
        const errStep = (code === 'authkey_expired' || code === 'rate_limited' || code === 'network_error')
          ? 'validate'
          : (code === 'tab_open_failed' || code === 'page_not_ready' || code === 'input_not_found' || code === 'import_btn_not_found'
              ? 'paimon'
              : 'cache');
        setWishStepper('error', errStep);
        const msg = wishErrorText(code);
        setWishRecovery(msg, {
          isError: code === 'engine_offline' || code === 'network_error',
          showSwitchGame: Boolean(res && res.game_running && code !== 'engine_offline')
        });
        showFeedback(msg, 'error', 3600);
        return;
      }

      setWishStepper('done');
      const srv = res.paimon_server || 'Asia';
      const okMsg = res.auto_save
        ? t('popup.wish.started_autosave_ok', { server: srv })
        : t('popup.wish.started_ok', { server: srv });
      showFeedback(okMsg, 'success', 3600);
    });
  }

  if (btnWishCopyUrl) {
    btnWishCopyUrl.addEventListener('click', async () => {
      if (wishBusy) return;
      setWishActionBusy(true);
      setWishRecovery('');
      showFeedback('');
      setWishStepper('validate');

      const res = await sendBg({
        kind: 'PAIMON_COPY_WISH_URL',
        serverHint: wishPrefs.server || 'auto'
      });
      setWishActionBusy(false);

      if (!res || !res.ok || typeof res.url !== 'string') {
        const code = (res && res.error_code) || (res && res.engineOffline ? 'engine_offline' : 'no_wish_url');
        setWishStepper('error', code === 'authkey_expired' || code === 'rate_limited' || code === 'network_error' ? 'validate' : 'cache');
        const msg = wishErrorText(code);
        setWishRecovery(msg, {
          isError: code === 'engine_offline' || code === 'network_error',
          showSwitchGame: Boolean(res && res.game_running && code !== 'engine_offline')
        });
        showFeedback(msg, 'error', 3600);
        return;
      }

      const copied = await copyPlainText(res.url);
      res.url = '';
      if (copied) {
        setWishStepper('done');
        showFeedback(t('popup.wish.copied_ok', { server: res.paimon_server || 'Asia' }), 'success', 3200);
      } else {
        setWishStepper('error', 'validate');
        showFeedback(t('popup.wish.err_no_url'), 'error', 3200);
      }
    });
  }

  if (btnWishSwitchGame) {
    btnWishSwitchGame.addEventListener('click', async () => {
      if (btnWishSwitchGame.disabled) return;
      btnWishSwitchGame.disabled = true;
      try {
        const res = await apiRequest('/quick_switch', 'POST', {});
        if (res && res.ok && res.data && res.data.target === 'game') {
          window.close();
        } else {
          showFeedback(t('popup.action.switch_no_game'));
        }
      } finally {
        btnWishSwitchGame.disabled = false;
      }
    });
  }

  function bindPaimonShortcut(btn, path) {
    if (!btn) return;
    btn.addEventListener('click', async () => {
      await sendBg({ kind: 'OPEN_PAIMON_PAGE', path });
      window.close();
    });
  }
  bindPaimonShortcut(btnWishOpenPaimon, '/wish/import');
  bindPaimonShortcut(btnPaimonWish, '/wish');
  bindPaimonShortcut(btnPaimonTimeline, '/timeline');
  bindPaimonShortcut(btnPaimonAchievement, '/achievement');

  btnSaveHotkeys.addEventListener('click', async () => {
    if (activeRecordTarget || activeExtRecord) {
      stopRecording(null, null, false);
    }
    const payload = {};
    for (const act of HOTKEY_ACTIONS) {
      const rec = recorders[act];
      if (!rec) continue;
      payload[`hotkey_${act}`] = (rec.val || '').trim().toLowerCase();
    }

    if (Object.values(payload).some((v) => !v)) {
      showFeedback(t('popup.hotkeys.missing_error'), 'error');
      return;
    }
    const seenKeys = new Map();
    for (const [k, v] of Object.entries(payload)) {
      if (seenKeys.has(v)) {
        showFeedback(t('popup.hotkeys.duplicate_error', { key: v.toUpperCase() }), 'error');
        return;
      }
      seenKeys.set(v, k);
    }

    if (btnSaveHotkeys.disabled) return;
    btnSaveHotkeys.disabled = true;
    localControlEditGen += 1;
    setBtnLabel(btnSaveHotkeys, t('popup.hotkeys.saving'));
    showFeedback('');
    let res = null;
    try {
      res = await apiRequest('/set_hotkeys', 'POST', payload);
    } finally {
      btnSaveHotkeys.disabled = false;
      setBtnLabel(btnSaveHotkeys, t('popup.hotkeys.save_btn'));
    }

    if (!res || !res.ok || !res.data || !res.data.results) {
      showFeedback(t('popup.hotkeys.offline_error'), 'error');
      return;
    }

    const results = res.data.results;
    const failed = [];
    for (const act of HOTKEY_ACTIONS) {
      const r = results[act];
      if (r && r.ok === false) {
        failed.push(act);
      } else if (r && r.ok) {
        const rec = recorders[act];
        if (rec) {
          rec.val = r.hotkey || rec.val;
          rec.displayText = r.display_name || rec.displayText;
          rec.display.textContent = rec.displayText;
          rec.box.classList.remove('is-dirty');
          rec.badge.textContent = t('popup.hotkeys.badge_change');
        }
      }
    }

    if (failed.length > 0) {
      showFeedback(t('popup.hotkeys.register_failed', { actions: failed.join(', ') }), 'error');
      return;
    }

    hotkeysDirty = false;
    syncSaveHotkeysBtnState();
    showFeedback(t('popup.hotkeys.saved'), 'success', 2600);
    checkHotkeyConflicts();
  });

  armInlineConfirm(
    btnResetHotkeys,
    () => t('popup.hotkeys.reset_defaults_btn'),
    () => t('popup.hotkeys.reset_defaults_confirm'),
    async () => {
      if (activeRecordTarget || activeExtRecord) {
        stopRecording(null, null, false);
      }
      const defaults = {
        switch: ['alt+q', 'Alt + Q'],
        debug: ['alt+f12', 'Alt + F12'],
        ...NAV_HOTKEY_DEFAULTS
      };
      const payload = {};
      for (const [act, [k]] of Object.entries(defaults)) {
        payload[`hotkey_${act}`] = k;
      }
      if (!currentConnected) {
        for (const [act, [k, disp]] of Object.entries(defaults)) {
          const rec = recorders[act];
          if (!rec) continue;
          rec.val = k;
          rec.displayText = disp;
          rec.display.textContent = disp;
          rec.box.classList.add('is-dirty');
          rec.badge.textContent = t('popup.hotkeys.badge_unsaved');
        }
        hotkeysDirty = true;
        syncSaveHotkeysBtnState();
        checkHotkeyConflicts();
        return;
      }
      if (btnResetHotkeys.disabled) return;
      btnResetHotkeys.disabled = true;
      localControlEditGen += 1;
      let res = null;
      try {
        res = await apiRequest('/set_hotkeys', 'POST', payload);
      } finally {
        btnResetHotkeys.disabled = false;
      }
      if (!res || !res.ok || !res.data || !res.data.results) {
        showFeedback(t('popup.hotkeys.offline_error'), 'error');
        return;
      }
      for (const [act, [k, disp]] of Object.entries(defaults)) {
        const rec = recorders[act];
        if (!rec) continue;
        const r = res.data.results[act];
        rec.val = (r && r.hotkey) || k;
        rec.displayText = (r && r.display_name) || disp;
        rec.display.textContent = rec.displayText;
        rec.box.classList.remove('is-dirty', 'is-conflict-err', 'is-conflict-warn');
        rec.badge.textContent = t('popup.hotkeys.badge_change');
      }
      hotkeysDirty = false;
      syncSaveHotkeysBtnState();
      showFeedback(t('popup.hotkeys.reset_defaults_ok'), 'success', 2600);
      checkHotkeyConflicts();
    }
  );

  if (btnKdeHotkeysPreset) {
    if (!/linux/i.test(`${navigator.platform || ''} ${navigator.userAgent || ''}`)) {
      btnKdeHotkeysPreset.hidden = true;
    }
    btnKdeHotkeysPreset.addEventListener('click', async () => {
      if (activeRecordTarget || activeExtRecord) {
        stopRecording(null, null, false);
      }
      const payload = {};
      for (const [act, [k]] of Object.entries(KDE_SAFE_HOTKEYS)) {
        payload[`hotkey_${act}`] = k;
      }
      if (!currentConnected) {
        for (const [act, [k, disp]] of Object.entries(KDE_SAFE_HOTKEYS)) {
          const rec = recorders[act];
          if (!rec) continue;
          rec.val = k;
          rec.displayText = disp;
          rec.display.textContent = disp;
          rec.box.classList.add('is-dirty');
          rec.badge.textContent = t('popup.hotkeys.badge_unsaved');
        }
        hotkeysDirty = true;
        syncSaveHotkeysBtnState();
        checkHotkeyConflicts();
        showFeedback(t('popup.hotkeys.kde_preset_ok'), 'success', 2600);
        return;
      }
      btnKdeHotkeysPreset.disabled = true;
      const res = await apiRequest('/set_hotkeys', 'POST', payload);
      btnKdeHotkeysPreset.disabled = false;
      if (!res || !res.ok || !res.data || !res.data.results) {
        showFeedback(t('popup.hotkeys.offline_error'), 'error');
        return;
      }
      for (const [act, [k, disp]] of Object.entries(KDE_SAFE_HOTKEYS)) {
        const rec = recorders[act];
        if (!rec) continue;
        const r = res.data.results[act];
        if (r && r.ok === false) {
          showFeedback(t('popup.hotkeys.register_failed', { actions: act }), 'error');
          return;
        }
        rec.val = (r && r.hotkey) || k;
        rec.displayText = (r && r.display_name) || disp;
        rec.display.textContent = rec.displayText;
        rec.box.classList.remove('is-dirty', 'is-conflict-err', 'is-conflict-warn');
        rec.badge.textContent = t('popup.hotkeys.badge_change');
      }
      hotkeysDirty = Object.values(recorders).some((r) => r.box.classList.contains('is-dirty'));
      syncSaveHotkeysBtnState();
      showFeedback(t('popup.hotkeys.kde_preset_ok'), 'success', 2600);
      checkHotkeyConflicts();
    });
  }

  function formatBytesHuman(bytes) {
    const b = Number(bytes) || 0;
    if (b <= 0) return '0 KB';
    if (b < 1024 * 1024) return `${Math.max(1, Math.round(b / 1024))} KB`;
    return `${(b / (1024 * 1024)).toFixed(2)} MB`;
  }

  function renderDiagResultMeta(bundle) {
    if (!diagZipMeta || !bundle) return;
    const sizeText = formatBytesHuman(bundle.zip_size_bytes);
    const hasBrowser = Boolean(bundle.summary && bundle.summary.browser_captured);
    diagZipMeta.textContent = hasBrowser
      ? t('popup.diag.saved_meta_browser', { size: sizeText })
      : t('popup.diag.saved_meta_nobrowser', { size: sizeText });
  }

  function getSelectedDiagCategoryLabel() {
    if (!selectedDiagCategory) return '';
    const chip = diagCatChips.find((c) => c.getAttribute('data-diag-cat') === selectedDiagCategory);
    return chip ? chip.textContent.trim() : selectedDiagCategory;
  }

  function formatDiscordReportTemplate(bundle) {
    const zipName = (bundle && (bundle.zip_name || (bundle.folder_name ? `${bundle.folder_name}.zip` : ''))) || 'diag_bundle.zip';
    const summary = (bundle && bundle.summary && typeof bundle.summary === 'object') ? bundle.summary : {};
    const appVer = summary.app_version || '5.17.1';
    let extVer = '5.17.1';
    try {
      extVer = (chrome.runtime && chrome.runtime.getManifest && chrome.runtime.getManifest().version) || '5.17.1';
    } catch (e) {}
    const catLabel = getSelectedDiagCategoryLabel() || t('popup.diag.cat_other');
    const noteText = (bundle && bundle.user_note) || (diagNoteInput ? diagNoteInput.value.trim() : '') || '-';
    const osStr = summary.os_label || 'Windows';
    const resStr = summary.resolution_label || 'N/A';
    const dpiStr = summary.dpi_scale_pct ? `${summary.dpi_scale_pct}%` : 'N/A';
    const flags = [];
    if (summary.game_found === false) flags.push('no-game-window');
    if (summary.hdr_clipped) flags.push('HDR-clipped');
    if (summary.uipi_blocked) flags.push('UIPI-admin-game');
    if (summary.browser_captured) flags.push('map-viewport-ok');
    const envLine = `${osStr} | ${resStr} @ ${dpiStr}${flags.length ? ` (${flags.join(', ')})` : ''}`;
    return [
      `**[${catLabel}]** \`${zipName}\``,
      `- **App / Ext:** \`v${appVer}\` / \`v${extVer}\``,
      `- **Env:** ${envLine}`,
      `- **Details:** ${noteText}`,
      `_${t('popup.diag.discord_footer', { zip: zipName })}_`
    ].join('\n');
  }

  async function copyPlainText(text) {
    if (!text) return false;
    try {
      if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
        await navigator.clipboard.writeText(text);
        return true;
      }
    } catch (e) {}
    try {
      const ta = document.createElement('textarea');
      ta.value = text;
      ta.style.position = 'fixed';
      ta.style.opacity = '0';
      document.body.appendChild(ta);
      ta.select();
      const ok = document.execCommand('copy');
      ta.remove();
      return Boolean(ok);
    } catch (e) {
      return false;
    }
  }

  function stopUpdatePolling() {
    if (updatePollTimer) {
      clearInterval(updatePollTimer);
      updatePollTimer = null;
    }
    updateOfflineProbeTick = 0;
  }

  function ensureUpdatePollingIfActive() {
    const isOpen = Boolean(updateDrawer && !updateDrawer.hidden);
    const phase = (currentUpdateState && currentUpdateState.phase) || '';
    const mapPhase = (currentUpdateState && currentUpdateState.map_data && currentUpdateState.map_data.phase) || '';
    const active = isOpen && (
      phase === 'checking' ||
      phase === 'downloading' ||
      phase === 'verifying' ||
      phase === 'installing' ||
      mapPhase === 'checking' ||
      mapPhase === 'updating'
    );
    if (!active) {
      stopUpdatePolling();
      return;
    }
    if (!updatePollTimer) {
      updatePollTimer = setInterval(async () => {
        if (currentConnected) {
          updateOfflineProbeTick = 0;
          fetchAppUpdateStatus(true);
        } else {
          updateOfflineProbeTick += 1;
          await refreshFromBg();
          if (
            !updateOfflineProbeInFlight &&
            currentUpdateState &&
            currentUpdateState.phase === 'installing' &&
            updateOfflineProbeTick % 3 === 0
          ) {
            updateOfflineProbeInFlight = true;
            try {
              const probe = await apiRequest('/status', 'GET');
              if (probe && probe.ok) {
                await refreshFromBg();
                await fetchAppUpdateStatus(true);
              }
            } finally {
              updateOfflineProbeInFlight = false;
            }
          }
          ensureUpdatePollingIfActive();
        }
      }, 650);
    }
  }

  async function fetchAppUpdateStatus(quiet = false) {
    if (!currentConnected) {
      renderUpdateDrawerUI();
      ensureUpdatePollingIfActive();
      return null;
    }
    const res = await apiRequest('/app_update', 'POST', { action: 'status' });
    if (res && res.ok && res.data && typeof res.data === 'object') {
      currentUpdateState = res.data;
      renderUpdateDrawerUI();
      ensureUpdatePollingIfActive();
      return res.data;
    }
    if (!quiet) {
      renderUpdateDrawerUI();
    }
    return null;
  }

  function renderUpdateDrawerUI(authoritativeKey = null) {
    if (!updateDrawer) return;
    const st = currentUpdateState || {};
    const summary = (currentLastStatus && currentLastStatus.app_update && typeof currentLastStatus.app_update === 'object')
      ? currentLastStatus.app_update
      : {};
    const curVer = String(
      st.current_version ||
      (currentLastStatus && currentLastStatus.version) ||
      '5.17.1'
    ).replace(/^v/i, '');
    const latestVer = String(st.latest_version || summary.latest_version || '').replace(/^v/i, '');
    const phase = String(st.phase || summary.phase || 'idle');
    const hasUpdate = Boolean(st.has_update ?? summary.has_update) && Boolean(latestVer);
    const canOneClick = Boolean(st.can_one_click ?? summary.can_one_click);
    const checksumPresent = Boolean(st.checksum_present ?? canOneClick);
    const verifiedReady = Boolean(st.verified_ready ?? summary.verified_ready);
    const willInstallOnExit = Boolean(st.will_install_on_exit ?? summary.will_install_on_exit);
    const autoInstallBlocked = Boolean(st.auto_install_blocked ?? summary.auto_install_blocked);
    const justUpdatedFrom = String(st.just_updated_from || summary.just_updated_from || '').replace(/^v/i, '');
    const downloadedBytes = Number(st.downloaded_bytes) || 0;
    const totalBytes = Number(st.total_bytes || st.installer_size) || 0;
    const pct = typeof st.progress_pct === 'number'
      ? Math.max(0, Math.min(100, Math.round(st.progress_pct)))
      : (totalBytes > 0 ? Math.min(100, Math.round((downloadedBytes * 100) / totalBytes)) : 0);

    if (updateVerCurrent) updateVerCurrent.textContent = `v${curVer}`;
    if (updateVerArrow) updateVerArrow.hidden = !hasUpdate;
    if (updateVerLatest) {
      updateVerLatest.hidden = !hasUpdate;
      if (hasUpdate) updateVerLatest.textContent = `v${latestVer}`;
    }

    if (updateShaPill) {
      if (hasUpdate) {
        updateShaPill.hidden = false;
        updateShaPill.classList.toggle('is-warn', !checksumPresent);
        if (verifiedReady || phase === 'ready_to_install' || phase === 'installing') {
          updateShaPill.textContent = t('popup.update.sha_verified');
        } else if (checksumPresent) {
          updateShaPill.textContent = t('popup.update.sha_ready');
        } else {
          updateShaPill.textContent = t('popup.update.sha_missing');
        }
      } else {
        updateShaPill.hidden = true;
      }
    }

    if (updateStatusText) {
      updateStatusText.classList.remove('is-success', 'is-error');
      if (phase === 'installing') {
        updateStatusText.classList.add('is-success');
        updateStatusText.textContent = t('popup.update.status_installing', { latest: latestVer || curVer });
      } else if (phase === 'install_timeout') {
        updateStatusText.classList.add('is-error');
        updateStatusText.textContent = t('popup.update.status_install_timeout', { latest: latestVer || curVer });
      } else if (!currentConnected) {
        updateStatusText.textContent = t('popup.update.status_offline');
      } else if (phase === 'checking') {
        updateStatusText.textContent = t('popup.update.status_checking');
      } else if (phase === 'up_to_date') {
        updateStatusText.classList.add('is-success');
        updateStatusText.textContent = t('popup.update.status_up_to_date', { current: curVer });
      } else if (phase === 'downloading') {
        updateStatusText.textContent = t('popup.update.status_downloading', { latest: latestVer || curVer, pct });
      } else if (phase === 'verifying') {
        updateStatusText.textContent = t('popup.update.status_verifying');
      } else if (phase === 'ready_to_install') {
        updateStatusText.classList.add('is-success');
        updateStatusText.textContent = willInstallOnExit
          ? t('popup.update.status_ready_auto_exit', { latest: latestVer || curVer })
          : t('popup.update.status_ready', { latest: latestVer || curVer });
      } else if (phase === 'available' && hasUpdate) {
        if (canOneClick && autoInstallBlocked) {
          updateStatusText.textContent = t('popup.update.status_available_auto_blocked', {
            latest: latestVer,
            size: formatBytesHuman(totalBytes)
          });
        } else if (canOneClick) {
          updateStatusText.classList.add('is-success');
          updateStatusText.textContent = t('popup.update.status_available', {
            latest: latestVer,
            size: formatBytesHuman(totalBytes)
          });
        } else {
          updateStatusText.textContent = t('popup.update.status_available_no_sha', { latest: latestVer });
        }
      } else if (phase === 'error') {
        updateStatusText.classList.add('is-error');
        updateStatusText.textContent = t('popup.update.status_error', { error: st.error || 'Network error' });
      } else if (justUpdatedFrom) {
        updateStatusText.classList.add('is-success');
        updateStatusText.textContent = t('popup.update.status_just_updated', {
          prev: justUpdatedFrom,
          current: curVer
        });
      } else {
        updateStatusText.textContent = t('popup.update.status_idle');
      }
    }

    const showProgress = currentConnected && (phase === 'downloading' || phase === 'verifying');
    if (updateProgressWrap) {
      updateProgressWrap.hidden = !showProgress;
      if (showProgress) {
        if (updateProgressFill) updateProgressFill.style.width = `${pct}%`;
        if (updateProgressMeta) {
          updateProgressMeta.textContent = totalBytes > 0
            ? `${pct}% • ${formatBytesHuman(downloadedBytes)} / ${formatBytesHuman(totalBytes)}`
            : `${pct}%`;
        }
      }
    }

    if (updateNotesBox) {
      const notes = typeof st.release_notes === 'string' ? st.release_notes.trim() : '';
      if (hasUpdate && notes) {
        updateNotesBox.hidden = false;
        updateNotesBox.textContent = notes;
      } else {
        updateNotesBox.hidden = true;
        updateNotesBox.textContent = '';
      }
    }

    if (btnUpdatePrimary) {
      const allowOfflineRecovery = phase === 'install_timeout' && !currentConnected;
      btnUpdatePrimary.disabled = (!currentConnected && !allowOfflineRecovery) || updateActionBusy || phase === 'checking' || phase === 'verifying' || phase === 'installing';
      btnUpdatePrimary.classList.toggle('btn-update-ready', phase === 'ready_to_install' && hasUpdate);
      if (phase === 'checking') {
        btnUpdatePrimary.dataset.state = 'busy';
        setBtnLabel(btnUpdatePrimary, t('popup.update.checking_btn'));
      } else if (phase === 'downloading') {
        btnUpdatePrimary.disabled = !currentConnected;
        btnUpdatePrimary.dataset.state = 'busy';
        setBtnLabel(btnUpdatePrimary, t('popup.update.cancel_btn'));
      } else if (phase === 'installing') {
        btnUpdatePrimary.dataset.state = 'busy';
        setBtnLabel(btnUpdatePrimary, t('popup.update.installing_btn'));
      } else if (allowOfflineRecovery) {
        btnUpdatePrimary.dataset.state = 'idle';
        setBtnLabel(btnUpdatePrimary, t('popup.update.start_app_btn'));
      } else if (phase === 'ready_to_install' && hasUpdate) {
        btnUpdatePrimary.dataset.state = 'ready';
        setBtnLabel(btnUpdatePrimary, t('popup.update.restart_update_btn', { latest: latestVer }));
      } else if (phase === 'available' && hasUpdate && canOneClick) {
        btnUpdatePrimary.dataset.state = 'download';
        setBtnLabel(btnUpdatePrimary, t('popup.update.install_1click_btn', { latest: latestVer }));
      } else {
        btnUpdatePrimary.dataset.state = 'idle';
        setBtnLabel(btnUpdatePrimary, t('popup.update.check_btn'));
      }
    }

    if (selectUpdateMode && (authoritativeKey === 'update_mode' || (document.activeElement !== selectUpdateMode && !isControlBusy('update_mode')))) {
      const resolvedMode = typeof st.app_update_mode === 'string'
        ? st.app_update_mode
        : (typeof summary.app_update_mode === 'string'
            ? summary.app_update_mode
            : (currentLastStatus && typeof currentLastStatus.app_update_mode === 'string'
                ? currentLastStatus.app_update_mode
                : 'notify'));
      if (Array.from(selectUpdateMode.options).some((o) => o.value === resolvedMode)) {
        selectUpdateMode.value = resolvedMode;
      }
      selectUpdateMode.disabled = !currentConnected;
    }

    const mapData = (st.map_data && typeof st.map_data === 'object') ? st.map_data : {};
    const mapPhase = String(mapData.phase || summary.map_data_phase || 'idle');
    const mapChangedCount = Math.max(
      1,
      (Array.isArray(mapData.updated_maps) ? mapData.updated_maps.length : 0) +
      (Array.isArray(mapData.new_map_ids) ? mapData.new_map_ids.length : 0)
    );
    if (updateMapStatus) {
      updateMapStatus.classList.remove('is-success', 'is-error');
      if (mapPhase === 'checking' || mapPhase === 'updating') {
        updateMapStatus.textContent = t('popup.update.map_checking');
      } else if (mapPhase === 'up_to_date') {
        updateMapStatus.classList.add('is-success');
        updateMapStatus.textContent = t('popup.update.map_up_to_date');
      } else if (mapPhase === 'update_available') {
        updateMapStatus.textContent = t('popup.update.map_available', { count: mapChangedCount });
      } else if (mapPhase === 'updated') {
        updateMapStatus.classList.add('is-success');
        updateMapStatus.textContent = t('popup.update.map_updated', { count: mapChangedCount });
      } else if (mapPhase === 'disabled') {
        updateMapStatus.textContent = t('popup.update.map_disabled');
      } else if (mapPhase === 'error') {
        updateMapStatus.classList.add('is-error');
        updateMapStatus.textContent = t('popup.update.map_error', { error: mapData.error || 'Error' });
      } else {
        updateMapStatus.textContent = t('popup.update.map_idle');
      }
    }
    if (btnSyncMapData) {
      const syncing = mapDataSyncBusy || mapPhase === 'checking' || mapPhase === 'updating';
      btnSyncMapData.disabled = !currentConnected || syncing;
      setBtnLabel(btnSyncMapData, syncing ? t('popup.update.map_syncing_btn') : t('popup.update.map_sync_btn'));
    }
    if (updateUninstallRow) {
      const canSelfUninstall = Boolean(
        typeof chrome !== 'undefined' &&
        chrome.management &&
        typeof chrome.management.uninstallSelf === 'function'
      );
      updateUninstallRow.hidden = currentConnected || !canSelfUninstall;
    }
  }

  const syncOverlayInert = () => {
    const anyOpen = Boolean(
      (updateDrawer && !updateDrawer.hidden) ||
      (donateDrawer && !donateDrawer.hidden) ||
      (diagDrawer && !diagDrawer.hidden)
    );
    setBackgroundInert(anyOpen);
  };

  const setUpdateOpen = (open) => {
    if (!updateDrawer) return;
    if (open) {
      setDonateOpen(false);
      setDiagOpen(false);
    }
    updateDrawer.hidden = !open;
    if (versionBadge) {
      versionBadge.classList.toggle('is-open', open);
      versionBadge.setAttribute('aria-expanded', open ? 'true' : 'false');
    }
    syncOverlayInert();
    if (open) {
      renderUpdateDrawerUI();
      fetchAppUpdateStatus(true);
      if (btnUpdateClose) setTimeout(() => btnUpdateClose.focus(), 20);
    } else {
      stopUpdatePolling();
    }
  };

  const setDonateOpen = (open) => {
    if (!donateDrawer || !btnDonateToggle) return;
    if (open) {
      setDiagOpen(false);
      setUpdateOpen(false);
    }
    donateDrawer.hidden = !open;
    btnDonateToggle.classList.toggle('is-open', open);
    btnDonateToggle.setAttribute('aria-expanded', open ? 'true' : 'false');
    if (!open && donateQrWrap) {
      donateQrWrap.hidden = true;
      if (btnDonateMomo) btnDonateMomo.setAttribute('aria-expanded', 'false');
      if (donateMomoSub) donateMomoSub.textContent = t('popup.donate.momo_sub');
    }
    syncOverlayInert();
    if (open && btnDonateClose) {
      setTimeout(() => btnDonateClose.focus(), 20);
    }
  };

  async function refreshDiagMinimapPreview() {
    if (!diagMmMeta) return;
    if (!currentConnected) {
      if (diagMmImg) {
        diagMmImg.hidden = true;
        diagMmImg.removeAttribute('src');
      }
      if (diagMmEmpty) diagMmEmpty.hidden = false;
      diagMmMeta.textContent = t('popup.diag.mm_preview_offline');
      return;
    }
    const previewSeq = ++diagMmPreviewSeq;
    diagMmMeta.textContent = t('popup.diag.mm_preview_loading');
    if (btnDiagMmRefresh) btnDiagMmRefresh.disabled = true;
    const res = await apiRequest('/minimap_preview', 'GET');
    if (previewSeq !== diagMmPreviewSeq) return;
    if (btnDiagMmRefresh) btnDiagMmRefresh.disabled = false;
    if (!diagDrawer || diagDrawer.hidden) return;
    const d = res && res.ok ? res.data : null;
    if (d && d.available && typeof d.png_base64 === 'string' && d.png_base64) {
      if (diagMmImg) {
        diagMmImg.src = 'data:image/png;base64,' + d.png_base64;
        diagMmImg.hidden = false;
      }
      if (diagMmEmpty) diagMmEmpty.hidden = true;
      const modeLabel = d.hud_mode === 'gamepad' ? 'Gamepad' : 'Desktop';
      const parts = [modeLabel];
      if (d.game_res) parts.push(String(d.game_res));
      if (d.hdr) parts.push('HDR');
      if (d.state) parts.push(String(d.state));
      diagMmMeta.textContent = parts.join(' · ');
    } else {
      if (diagMmImg) {
        diagMmImg.hidden = true;
        diagMmImg.removeAttribute('src');
      }
      if (diagMmEmpty) diagMmEmpty.hidden = false;
      const reason = d && d.reason ? String(d.reason) : '';
      if (reason === 'standby') diagMmMeta.textContent = t('popup.diag.mm_preview_standby');
      else if (reason === 'no_game') diagMmMeta.textContent = t('popup.diag.mm_preview_no_game');
      else diagMmMeta.textContent = t('popup.diag.mm_preview_offline');
    }
  }

  const setDiagOpen = (open) => {
    if (!diagDrawer) return;
    if (open) {
      setDonateOpen(false);
      setUpdateOpen(false);
    } else if (diagMmImg) {
      diagMmImg.hidden = true;
      diagMmImg.removeAttribute('src');
      if (diagMmEmpty) diagMmEmpty.hidden = false;
    }
    diagDrawer.hidden = !open;
    if (btnDiagToggle) {
      btnDiagToggle.classList.toggle('is-open', open);
      btnDiagToggle.setAttribute('aria-expanded', open ? 'true' : 'false');
    }
    syncOverlayInert();
    if (open) {
      refreshDiagMinimapPreview();
    }
  };

  if (btnDiagMmRefresh) {
    btnDiagMmRefresh.addEventListener('click', () => {
      refreshDiagMinimapPreview();
    });
  }

  for (const chip of diagCatChips) {
    chip.addEventListener('click', () => {
      const cat = chip.getAttribute('data-diag-cat') || '';
      selectedDiagCategory = selectedDiagCategory === cat ? '' : cat;
      for (const item of diagCatChips) {
        const active = (item.getAttribute('data-diag-cat') || '') === selectedDiagCategory && selectedDiagCategory !== '';
        item.classList.toggle('is-active', active);
        item.setAttribute('aria-pressed', active ? 'true' : 'false');
      }
    });
  }

  if (btnDiagToggle && diagDrawer) {
    btnDiagToggle.addEventListener('click', () => {
      const nextOpen = diagDrawer.hidden;
      setDiagOpen(nextOpen);
      if (nextOpen && diagNoteInput) setTimeout(() => diagNoteInput.focus(), 20);
    });
  }

  if (btnDiagClose && diagDrawer) {
    btnDiagClose.addEventListener('click', () => {
      setDiagOpen(false);
      if (btnDiagToggle) btnDiagToggle.focus();
    });
  }

  if (btnTriggerDiag) {
    btnTriggerDiag.addEventListener('click', async () => {
      if (diagCaptureBusy) return;
      diagCaptureBusy = true;
      btnTriggerDiag.disabled = true;
      setBtnLabel(btnTriggerDiag, t('popup.diag.capturing_btn'));
      diagHasCustomStatus = true;
      diagStatus.classList.remove('is-success', 'is-error');
      diagStatus.textContent = t('popup.diag.capturing_status');

      const res = await sendBg({
        kind: 'TRIGGER_DIAGNOSTIC_FLOW',
        note: diagNoteInput ? diagNoteInput.value.trim() : '',
        category: selectedDiagCategory,
        includeBrowserCapture: toggleDiagBrowser ? Boolean(toggleDiagBrowser.checked) : true,
        compactUiEnabled: toggleCompactUi ? Boolean(toggleCompactUi.checked) : false,
        lang: getActiveLang()
      });

      diagCaptureBusy = false;
      btnTriggerDiag.disabled = false;
      setBtnLabel(btnTriggerDiag, t('popup.diag.btn'));

      if (res && res.ok && res.data && res.data.bundle) {
        const bundle = res.data.bundle;
        lastDiagBundle = bundle;
        const zipName = bundle.zip_name || (bundle.folder_name ? `${bundle.folder_name}.zip` : 'diag_bundle.zip');
        if (diagResultBox && diagZipName) {
          diagZipName.textContent = zipName;
          renderDiagResultMeta(bundle);
          diagResultBox.hidden = false;
        }
        const md = formatDiscordReportTemplate(bundle);
        const copied = await copyPlainText(md);
        const openRes = await apiRequest(
          '/open_diagnostics',
          'POST',
          bundle.folder_name ? { folder_name: bundle.folder_name } : {}
        );
        const opened = Boolean(openRes && openRes.ok && openRes.data && openRes.data.opened);
        diagStatus.classList.add('is-success');
        if (opened && copied) {
          diagStatus.textContent = t('popup.diag.saved_auto_ready', { folder: zipName });
          showFeedback(t('popup.diag.saved_auto_ready', { folder: zipName }), 'success', 4000);
        } else {
          diagStatus.textContent = t('popup.diag.saved_status', { folder: zipName });
          showFeedback(t('popup.diag.saved_feedback', { folder: zipName }), 'success', 3500);
        }
      } else {
        diagStatus.classList.add('is-error');
        if (res && (res.status === 0 || res.status === 403)) {
          diagStatus.textContent = res.status === 403
            ? `${t('popup.diag.offline_error')} (HTTP 403)`
            : t('popup.diag.offline_error');
        } else {
          diagStatus.textContent = t('popup.diag.error_status');
        }
      }
    });
  }

  if (btnDiagOpenFolder) {
    btnDiagOpenFolder.addEventListener('click', async () => {
      if (btnDiagOpenFolder.disabled) return;
      btnDiagOpenFolder.disabled = true;
      try {
        const folderName = (lastDiagBundle && lastDiagBundle.folder_name) || '';
        const res = await apiRequest('/open_diagnostics', 'POST', folderName ? { folder_name: folderName } : {});
        if (res && res.ok && res.data && res.data.opened) {
          showFeedback(t('popup.diag.folder_opened'), 'success', 2400);
        } else {
          showFeedback(t('popup.diag.folder_open_err'), 'error', 3000);
        }
      } finally {
        btnDiagOpenFolder.disabled = false;
      }
    });
  }

  if (btnDiagCopyTemplate) {
    btnDiagCopyTemplate.addEventListener('click', async () => {
      const md = formatDiscordReportTemplate(lastDiagBundle);
      const copied = await copyPlainText(md);
      if (copied) {
        showFeedback(t('popup.diag.copied_discord'), 'success', 2600);
      }
    });
  }

  if (btnDiagOpenDiscord) {
    btnDiagOpenDiscord.addEventListener('click', () => {
      openExternalTab(DISCORD_BUG_REPORT_URL);
    });
  }

  if (btnDonateToggle && donateDrawer) {
    btnDonateToggle.addEventListener('click', () => {
      setDonateOpen(donateDrawer.hidden);
    });
    if (btnDonateClose) {
      btnDonateClose.addEventListener('click', () => {
        setDonateOpen(false);
        btnDonateToggle.focus();
      });
    }
    if (donateQrImg && btnDonateMomo) {
      donateQrImg.addEventListener('error', () => {
        btnDonateMomo.hidden = true;
        if (donateQrWrap) donateQrWrap.hidden = true;
        const grid = btnDonateMomo.closest('.donate-grid');
        if (grid) grid.classList.add('is-single');
      });
    }
    if (btnDonateMomo && donateQrWrap) {
      btnDonateMomo.addEventListener('click', () => {
        const showQr = donateQrWrap.hidden;
        donateQrWrap.hidden = !showQr;
        btnDonateMomo.setAttribute('aria-expanded', showQr ? 'true' : 'false');
        if (donateMomoSub) {
          donateMomoSub.textContent = showQr ? t('popup.donate.momo_hide') : t('popup.donate.momo_sub');
        }
      });
    }
  }

  if (versionBadge && updateDrawer) {
    versionBadge.addEventListener('click', () => {
      setUpdateOpen(updateDrawer.hidden);
    });
  }

  if (btnUpdateClose && updateDrawer) {
    btnUpdateClose.addEventListener('click', () => {
      setUpdateOpen(false);
      if (versionBadge) versionBadge.focus();
    });
  }

  if (btnUpdatePrimary) {
    btnUpdatePrimary.addEventListener('click', async () => {
      if (updateActionBusy) return;
      const st = currentUpdateState || {};
      const phase = String(st.phase || 'idle');
      if (!currentConnected && phase !== 'install_timeout') return;
      const hasUpdate = Boolean(st.has_update);
      const canOneClick = Boolean(st.can_one_click);

      updateActionBusy = true;
      localControlEditGen += 1;
      renderUpdateDrawerUI();
      try {
        if (phase === 'install_timeout' && !currentConnected) {
          const wakeRes = await sendBg({ kind: 'SET_ENGINE_POWER', active: true });
          await refreshFromBg();
          if (wakeRes && wakeRes.ok) {
            await fetchAppUpdateStatus(true);
          } else {
            const errMsg = (wakeRes && wakeRes.error) || t('popup.update.status_offline');
            showFeedback(t('popup.update.status_error', { error: errMsg }), 'error', 4200);
          }
        } else if (phase === 'downloading') {
          const res = await apiRequest('/app_update', 'POST', { action: 'cancel' });
          if (res && res.ok && res.data) currentUpdateState = res.data;
        } else if (phase === 'ready_to_install' && hasUpdate) {
          const res = await apiRequest('/app_update', 'POST', { action: 'install' });
          if (res && res.ok && res.data) {
            currentUpdateState = res.data;
          } else {
            const errMsg = (res && res.data && res.data.error) || (res && res.error) || 'Install failed';
            showFeedback(t('popup.update.status_error', { error: errMsg }), 'error', 4200);
          }
        } else if (phase === 'available' && hasUpdate && canOneClick) {
          const res = await apiRequest('/app_update', 'POST', {
            action: 'download_and_install',
            auto_install: true
          });
          if (res && res.ok && res.data) {
            currentUpdateState = res.data;
          } else {
            const errMsg = (res && res.data && res.data.error) || (res && res.error) || 'Download failed';
            showFeedback(t('popup.update.status_error', { error: errMsg }), 'error', 4200);
          }
        } else {
          currentUpdateState = { ...(currentUpdateState || {}), phase: 'checking', error: null };
          renderUpdateDrawerUI();
          const res = await apiRequest('/app_update', 'POST', { action: 'check' });
          if (res && res.ok && res.data) {
            currentUpdateState = res.data;
          } else {
            const errMsg = (res && res.data && res.data.error) || (res && res.error) || 'Check failed';
            currentUpdateState = { ...(currentUpdateState || {}), phase: 'error', error: errMsg };
          }
        }
      } finally {
        updateActionBusy = false;
        renderUpdateDrawerUI();
        ensureUpdatePollingIfActive();
        applyState({});
      }
    });
  }

  if (btnGuideOpen) {
    btnGuideOpen.addEventListener('click', () => {
      const lang = getActiveLang();
      const tabHashes = {
        control: '#sec-popup',
        tools: '#sec-routes',
        wish: '#sec-wish',
        settings: '#sec-hotkeys'
      };
      const hash = tabHashes[activeTabName] || '#sec-popup';
      openExternalTab(`https://tuanminh26596.github.io/Genshin-helper/?lang=${lang}${hash}`);
    });
  }

  if (btnDiscordOpen) {
    btnDiscordOpen.addEventListener('click', () => {
      openExternalTab(DISCORD_COMMUNITY_URL);
    });
  }

  if (btnUpdateGithub) {
    btnUpdateGithub.addEventListener('click', () => {
      const rawUrl = (currentUpdateState && typeof currentUpdateState.release_url === 'string')
        ? currentUpdateState.release_url
        : '';
      const safeUrl = rawUrl.startsWith('https://github.com/tuanminh26596/Genshin-helper/')
        ? rawUrl
        : 'https://github.com/tuanminh26596/Genshin-helper/releases';
      openExternalTab(safeUrl);
    });
  }

  if (selectUpdateMode) {
    selectUpdateMode.addEventListener('change', () => {
      const wantMode = selectUpdateMode.value;
      runControlSerialized('update_mode', wantMode, async (w, hasMore) => {
        const res = await apiRequest('/app_update', 'POST', {
          action: 'set_mode',
          mode: w
        });
        if (hasMore()) return;
        if (res && res.ok && res.data) {
          currentUpdateState = res.data;
          renderUpdateDrawerUI('update_mode');
          ensureUpdatePollingIfActive();
          applyState({});
        } else {
          showFeedback(t('popup.modes.offline_error'), 'error', 2800);
        }
      });
    });
  }

  if (btnSyncMapData) {
    btnSyncMapData.addEventListener('click', async () => {
      if (!currentConnected || mapDataSyncBusy || btnSyncMapData.disabled) return;
      mapDataSyncBusy = true;
      currentUpdateState = {
        ...(currentUpdateState || {}),
        map_data: { ...((currentUpdateState && currentUpdateState.map_data) || {}), phase: 'checking' }
      };
      renderUpdateDrawerUI();
      try {
        const res = await apiRequest('/app_update', 'POST', { action: 'sync_map_data' });
        if (res && res.ok && res.data) {
          currentUpdateState = res.data;
        }
      } finally {
        mapDataSyncBusy = false;
        renderUpdateDrawerUI();
        ensureUpdatePollingIfActive();
      }
    });
  }

  if (btnUninstallExtension) {
    btnUninstallExtension.addEventListener('click', () => {
      try {
        if (typeof chrome !== 'undefined' && chrome.management && typeof chrome.management.uninstallSelf === 'function') {
          chrome.management.uninstallSelf({ showConfirmDialog: true }, () => {
            void (chrome.runtime && chrome.runtime.lastError);
          });
        }
      } catch (e) {}
    });
  }

  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && activeGpRecord) {
      e.preventDefault();
      stopGamepadRecording(true);
      return;
    }
    if (e.key !== 'Escape' || activeRecordTarget || activeExtRecord) return;
    if (routeImportTray && !routeImportTray.hidden) {
      e.preventDefault();
      routeImportTray.hidden = true;
      if (btnRouteImport) btnRouteImport.focus();
      return;
    }
    if (updateDrawer && !updateDrawer.hidden) {
      e.preventDefault();
      setUpdateOpen(false);
      if (versionBadge) versionBadge.focus();
      return;
    }
    if (diagDrawer && !diagDrawer.hidden) {
      e.preventDefault();
      setDiagOpen(false);
      if (btnDiagToggle) btnDiagToggle.focus();
      return;
    }
    if (donateDrawer && !donateDrawer.hidden) {
      e.preventDefault();
      setDonateOpen(false);
      if (btnDonateToggle) btnDonateToggle.focus();
    }
  });

  document.addEventListener('click', (e) => {
    const target = e.target;
    if (updateDrawer && !updateDrawer.hidden) {
      if (!updateDrawer.contains(target) && (!versionBadge || !versionBadge.contains(target))) {
        setUpdateOpen(false);
      }
    }
    if (donateDrawer && !donateDrawer.hidden) {
      if (!donateDrawer.contains(target) && (!btnDonateToggle || !btnDonateToggle.contains(target))) {
        setDonateOpen(false);
      }
    }
    if (diagDrawer && !diagDrawer.hidden) {
      const insideDiag = diagDrawer.contains(target)
        || (btnDiagToggle && btnDiagToggle.contains(target));
      if (!insideDiag) {
        setDiagOpen(false);
      }
    }
  });

  if (window.GHI18n && typeof window.GHI18n.onChange === 'function') {
    window.GHI18n.onChange(() => {
      if (isI18nReady()) {
        applyLanguageToPopup();
      }
    });
  }

  initPopup().finally(() => {
    setInterval(() => {
      if (!powerBusy && isI18nReady()) {
        refreshFromBg();
      }
    }, 2000);
  });
});
