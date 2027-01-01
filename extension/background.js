'use strict';

// Firefox background pages do not have importScripts. The manifest loads
// providers_registry.js before background.js there; Chromium's service worker
// still needs importScripts.
if (typeof importScripts === 'function') {
  importScripts('providers_registry.js');
}

// Firefox exposes promise-based APIs under `browser`; Chromium MV3 returns
// promises from `chrome.*` when no callback is supplied. Use the promise-based
// object for the async/await call sites below so one background file works in
// both browsers.
const EXT = (typeof browser !== 'undefined' && browser && browser.tabs) ? browser : chrome;

const API_BASE = 'http://127.0.0.1:8765';
const ALARM_NAME = 'gh-keepalive-poll';
const GUIDE_VIDEO_IDLE_ALARM = 'gh-guide-video-idle';
const MAP_DEFAULT_URL = GHMapProviders.getProvider('hoyolab').defaultUrl;
const NATIVE_HOST_NAME = 'com.genshinhelper.host';

const MAP_TAB_ALLOWED_ROUTES = Object.freeze({
  '/status': Object.freeze(['GET']),
  '/route': Object.freeze(['GET', 'POST']),
  '/action_feedback': Object.freeze(['POST']),
  '/tab_visibility': Object.freeze(['POST']),
  '/report_state': Object.freeze(['POST']),
  '/nearby_pins': Object.freeze(['POST']),
  '/lan_pins': Object.freeze(['POST']),
  '/local_sync': Object.freeze(['GET', 'POST']),
  '/nav_command': Object.freeze(['POST']),
  '/plan_tsp_route': Object.freeze(['POST']),
  '/cross_map_export': Object.freeze(['POST']),
  '/calibrate_provider': Object.freeze(['POST']),
  '/save_diagnostic_note': Object.freeze(['POST']),
  '/open_diagnostics': Object.freeze(['POST'])
});

const MAP_TAB_ALLOWED_ROUTE_ACTIONS = new Set([
  'load',
  'clear',
  'reset',
  'reset_section',
  'sync_marked',
  'export',
  'status',
  'section_prev',
  'section_next',
  'step_prev',
  'step_next',
  'set_section',
  'set_sections_enabled',
  'section',
  'mark_stop',
  'unmark_stop',
  'parse_share_url'
]);

const MAP_TAB_ALLOWED_LOCAL_SYNC_ACTIONS = new Set([
  'ingest_snapshot',
  'claim_flush_batch',
  'ack_flush_batch',
  'adopt_offline_ops',
  'discard_offline_ops'
]);

const MAP_TAB_FORWARDED_EVENTS = new Set([
  'GH_CMD_EXPORT_PINS',
  'GH_CMD_IMPORT_PINS',
  'GH_CMD_FOCUS_PIN',
  'GH_CMD_PLAN_TSP',
  'GH_CMD_CLEAR_TSP',
  'GH_CMD_REFRESH_PINS',
  'GH_CMD_ROUTE_EXPORT',
  'GH_CMD_ROUTE_IMPORT',
  'GH_CMD_ROUTE_CLEAR',
  'HOTKEY_UPDATED',
  'LANGUAGE_UPDATED',
  'AUTO_SYNC_UPDATED',
  'SINGLE_MONITOR_UPDATED',
  'ENGINE_STATE_UPDATED',
  'DIAGNOSTIC_CAPTURED',
  'ROUTE_UPDATED',
  'TARGET_LOCK_UPDATED',
  'NAV_TARGET_UPDATED',
  'TSP_ROUTE_UPDATED',
  'MINIMAP_POSITION',
  'LIVE_POSITION',
  'NAV_MARK_PIN',
  'LAN_FOCUS_PIN',
  'LAN_SET_FLOOR',
  'MANUAL_FLOOR_LOCK_UPDATED',
  'SYNC_POSITION_ONLY'
]);

// The desktop app accepts at most this many pins in one route build.
const MAX_ROUTE_PINS = 5000;

const PIN_SOURCE_URLS = {
  hoyolab: ['https://act.hoyolab.com/ys/app/interactive-map/*'],
  miyoushe: ['https://act.mihoyo.com/ys/app/interactive-map/*'],
  appsample: ['https://genshin-impact-map.appsample.com/*'],
  kongying: ['https://v3.yuanshen.site/*', 'https://yuanshen.site/*']
};

async function findPinSourceTab(provider) {
  const key = typeof provider === 'string' ? provider.trim().toLowerCase() : 'auto';
  const url = Object.prototype.hasOwnProperty.call(PIN_SOURCE_URLS, key)
    ? PIN_SOURCE_URLS[key]
    : Object.values(PIN_SOURCE_URLS).flat();
  const tabs = await new Promise((res) => {
    chrome.tabs.query({ url }, (list) => {
      void chrome.runtime.lastError;
      // Tabs the browser restored or discarded but has not loaded cannot run scripts.
      res((Array.isArray(list) ? list : []).filter((t) => t && typeof t.id === 'number' && !t.discarded && t.status !== 'unloaded'));
    });
  });
  const primaryId = resolvePrimaryMapTabId();
  return tabs.find((t) => t.active) || tabs.find((t) => t.id === primaryId) || tabs[0] || null;
}

// Loads custom_pins.js into the map tab only when it is needed, then runs one of its actions.
async function runCustomPins(tabId, action, arg) {
  const target = { tabId };
  await EXT.scripting.executeScript({ target, world: 'MAIN', files: ['custom_pins.js'] });
  const results = await EXT.scripting.executeScript({
    target,
    world: 'MAIN',
    args: [action, arg],
    func: async (act, param) => {
      const reader = window.__GHCustomPins.currentReader();
      if (act === 'scan') return reader.scan();
      if (act === 'details') return reader.details(param);
      const mapId = reader.currentMapId();
      const res = await reader.scan([mapId]);
      const pins = (res.pins || []).slice(0, param).map((p) => ({
        ...p,
        label_id: 0,
        floor_name: '',
        is_underground: Boolean(p.floor_id),
        is_custom: true
      }));
      return { ...res, map_id: mapId, mode: 'custom', pins, truncated: (res.pins || []).length > param };
    }
  });
  const payload = results && results[0] && results[0].result;
  if (!payload || typeof payload !== 'object') throw new Error('Empty response from map tab');
  return payload;
}

const IS_FIREFOX_EXT = (() => {
  try {
    return (
      typeof chrome !== 'undefined' &&
      chrome.runtime &&
      typeof chrome.runtime.getURL === 'function' &&
      chrome.runtime.getURL('').startsWith('moz-extension:')
    );
  } catch (_) {
    return false;
  }
})();

const BROWSER_INSTANCE_ID = (() => {
  try {
    const bytes = new Uint8Array(6);
    crypto.getRandomValues(bytes);
    return `bi_${Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('')}`;
  } catch (_) {
    return `bi_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 8)}`;
  }
})();

function getAuthoritativeTabId(tabId) {
  return typeof tabId === 'number' ? `${BROWSER_INSTANCE_ID}:${tabId}` : null;
}

function inferRouteActionFromPayload(body, normMethod) {
  if (normMethod === 'GET') return 'status';
  if (!body || typeof body !== 'object' || Array.isArray(body)) return 'status';
  const raw = typeof body.action === 'string' ? body.action.trim().toLowerCase() : '';
  if (raw) return raw;
  if (body.sections || body.data || body.format || body.raw || body.document) return 'load';
  return 'status';
}

function isAllowedMapTabApiRequest(path, method, body) {
  if (typeof path !== 'string' || !path.startsWith('/')) return false;
  if (/[?#\\\s]/.test(path) || path.includes('..')) return false;
  if (!Object.prototype.hasOwnProperty.call(MAP_TAB_ALLOWED_ROUTES, path)) return false;
  const normMethod = String(method || 'GET').toUpperCase();
  if (!MAP_TAB_ALLOWED_ROUTES[path].includes(normMethod)) return false;
  if (path === '/route' && normMethod === 'POST') {
    const action = inferRouteActionFromPayload(body, normMethod);
    if (!MAP_TAB_ALLOWED_ROUTE_ACTIONS.has(action)) return false;
  }
  if (path === '/local_sync' && normMethod === 'POST') {
    if (!body || typeof body !== 'object' || Array.isArray(body)) return false;
    const action = typeof body.action === 'string' ? body.action.trim().toLowerCase() : '';
    if (!MAP_TAB_ALLOWED_LOCAL_SYNC_ACTIONS.has(action)) return false;
  }
  return true;
}

function isTrustedExtensionPageSender(sender) {
  if (!sender || typeof sender !== 'object') return false;
  if (sender.id && typeof chrome !== 'undefined' && chrome.runtime && chrome.runtime.id && sender.id !== chrome.runtime.id) {
    return false;
  }
  const extBase = (typeof chrome !== 'undefined' && chrome.runtime && typeof chrome.runtime.getURL === 'function')
    ? chrome.runtime.getURL('')
    : '';
  if (!extBase) return false;
  const url = typeof sender.url === 'string' ? sender.url : '';
  if (url.startsWith(extBase)) return true;
  const tabUrl = sender.tab && typeof sender.tab.url === 'string' ? sender.tab.url : '';
  return !url && tabUrl.startsWith(extBase);
}

const PAIMON_IMPORT_URL = 'https://paimon.moe/wish/import';
const PAIMON_ALLOWED_PATHS = new Set(['/wish', '/wish/import', '/timeline', '/achievement']);

function isTrustedPaimonImportSender(sender) {
  if (!sender || typeof sender !== 'object') return false;
  if (sender.id && typeof chrome !== 'undefined' && chrome.runtime && chrome.runtime.id && sender.id !== chrome.runtime.id) {
    return false;
  }
  if (sender.frameId !== 0) return false;
  const tab = sender.tab;
  if (!tab || typeof tab.id !== 'number') return false;
  const rawUrl = (typeof sender.url === 'string' && sender.url) || (typeof tab.url === 'string' ? tab.url : '');
  if (!rawUrl) return false;
  try {
    const parsed = new URL(rawUrl);
    return parsed.protocol === 'https:' && parsed.hostname === 'paimon.moe' && parsed.pathname.startsWith('/wish/import');
  } catch (_) {
    return false;
  }
}

function isPaimonImportUrl(rawUrl) {
  if (typeof rawUrl !== 'string' || !rawUrl) return false;
  try {
    const parsed = new URL(rawUrl);
    return parsed.protocol === 'https:' && parsed.hostname === 'paimon.moe' && parsed.pathname.startsWith('/wish/import');
  } catch (_) {
    return false;
  }
}

function waitForTabComplete(tabId, timeoutMs = 15000) {
  return new Promise((resolve) => {
    let settled = false;
    let timer = null;
    const done = (tabObj) => {
      if (settled) return;
      settled = true;
      if (timer) clearTimeout(timer);
      try {
        chrome.tabs.onUpdated.removeListener(onUpdated);
      } catch (_) {}
      resolve(tabObj || null);
    };
    const onUpdated = (id, changeInfo, tabObj) => {
      if (id !== tabId) return;
      if (changeInfo && changeInfo.status === 'complete' && tabObj && isPaimonImportUrl(tabObj.url)) {
        done(tabObj);
      }
    };
    try {
      chrome.tabs.onUpdated.addListener(onUpdated);
    } catch (_) {}
    timer = setTimeout(() => {
      chrome.tabs.get(tabId, (tabObj) => {
        void (chrome.runtime && chrome.runtime.lastError);
        done(tabObj || null);
      });
    }, timeoutMs);
    chrome.tabs.get(tabId, (tabObj) => {
      const err = chrome.runtime && chrome.runtime.lastError;
      if (!err && tabObj && tabObj.status === 'complete' && isPaimonImportUrl(tabObj.url)) {
        done(tabObj);
      }
    });
  });
}

async function findOrOpenPaimonTab(targetUrl, preferredTabId = null) {
  let targetTab = null;
  if (typeof preferredTabId === 'number') {
    targetTab = await new Promise((res) => {
      chrome.tabs.get(preferredTabId, (t) => {
        const err = chrome.runtime && chrome.runtime.lastError;
        res(!err && t ? t : null);
      });
    });
    if (targetTab && typeof targetTab.url === 'string') {
      try {
        const u = new URL(targetTab.url);
        if (u.protocol !== 'https:' || u.hostname !== 'paimon.moe') {
          targetTab = null;
        }
      } catch (_) {
        targetTab = null;
      }
    } else {
      targetTab = null;
    }
  }

  if (!targetTab) {
    const tabs = await new Promise((res) => {
      chrome.tabs.query({ url: 'https://paimon.moe/*' }, (list) => {
        void (chrome.runtime && chrome.runtime.lastError);
        res(Array.isArray(list) ? list : []);
      });
    });
    targetTab =
      tabs.find((t) => t && t.active && isPaimonImportUrl(t.url)) ||
      tabs.find((t) => t && isPaimonImportUrl(t.url)) ||
      tabs.find((t) => t && t.active) ||
      tabs[0] ||
      null;
  }

  if (targetTab && typeof targetTab.id === 'number') {
    const alreadyExact = (() => {
      try {
        const cur = new URL(targetTab.url || '');
        const want = new URL(targetUrl);
        return cur.origin === want.origin && cur.pathname === want.pathname;
      } catch (_) {
        return false;
      }
    })();
    if (typeof targetTab.windowId === 'number') {
      await new Promise((res) => {
        chrome.windows.update(targetTab.windowId, { focused: true }, () => {
          void (chrome.runtime && chrome.runtime.lastError);
          res();
        });
      });
    }
    const updated = await new Promise((res) => {
      const props = alreadyExact ? { active: true } : { url: targetUrl, active: true };
      chrome.tabs.update(targetTab.id, props, (t) => {
        void (chrome.runtime && chrome.runtime.lastError);
        res(t || targetTab);
      });
    });
    return updated;
  }

  return await new Promise((res) => {
    chrome.tabs.create({ url: targetUrl, active: true }, (created) => {
      void (chrome.runtime && chrome.runtime.lastError);
      res(created || null);
    });
  });
}

// Executed strictly inside top-frame ISOLATED world of https://paimon.moe/wish/import.
async function automatePaimonImportOnPage(wishUrl, targetServer, autoSave, expectedOrigin = 'https://paimon.moe') {
  const isSafeImportLocation = () => (
    window.location.origin === expectedOrigin &&
    window.location.pathname.startsWith('/wish/import')
  );
  if (!isSafeImportLocation()) {
    wishUrl = '';
    return { ok: false, error_code: 'unexpected_tab_url' };
  }

  const sleepLocal = (ms) => new Promise((r) => setTimeout(r, ms));
  const rootScope = () => document.querySelector('div.max-w-screen-lg') || document;

  const waitUntil = async (fn, timeoutMs = 8000, stepMs = 80) => {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      const val = fn();
      if (val) return val;
      await sleepLocal(stepMs);
    }
    return fn();
  };

  // Wait for Svelte hydration.
  const hydrated = await waitUntil(
    () => rootScope().querySelector('.content button.h-14') || rootScope().querySelector('.content button.pill'),
    8000,
    80
  );
  if (!hydrated) {
    return { ok: false, error_code: 'page_not_ready' };
  }

  // Ensure Platform = PC and Method = Auto Importer (Method 1) so text input is mounted.
  const allPills = Array.from(rootScope().querySelectorAll('.content button.pill'));
  const pcPill = allPills.find((b) => (b.textContent || '').trim().toUpperCase() === 'PC');
  if (pcPill && !pcPill.classList.contains('active') && !pcPill.disabled) {
    pcPill.click();
    await sleepLocal(90);
  }
  const pillGroups = Array.from(rootScope().querySelectorAll('.content')).filter((c) => c.querySelector('button.pill'));
  if (pillGroups.length >= 2) {
    const methodPills = Array.from(pillGroups[1].querySelectorAll('button.pill'));
    if (methodPills.length > 0 && !methodPills[0].classList.contains('active') && !methodPills[0].disabled) {
      methodPills[0].click();
      await sleepLocal(90);
    }
  }

  // Step 1: Select matching server if needed.
  const normWant = String(targetServer || 'Asia').trim().toLowerCase();
  const selectBtn = rootScope().querySelector('.content button.h-14');
  if (selectBtn && !selectBtn.disabled) {
    const curLabel = (selectBtn.textContent || '').trim().toLowerCase();
    const alreadyMatches = curLabel.includes(normWant);
    if (!alreadyMatches) {
      selectBtn.click();
      await sleepLocal(60);
      const selectContainer = selectBtn.parentElement;
      const optionEl = await waitUntil(() => {
        if (!selectContainer) return null;
        const opts = Array.from(selectContainer.querySelectorAll('span.cursor-pointer'));
        return opts.find((el) => (el.textContent || '').trim().toLowerCase().includes(normWant)) || null;
      }, 600, 40);
      if (optionEl) {
        optionEl.click();
        await sleepLocal(110);
      }
    }
  }

  // Locate URL input.
  const urlInput = await waitUntil(
    () =>
      rootScope().querySelector('.content input[type="text"]') ||
      rootScope().querySelector('input[placeholder*="http"]'),
    2500,
    60
  );
  if (!urlInput) {
    return { ok: false, error_code: 'input_not_found' };
  }
  if (!isSafeImportLocation()) {
    wishUrl = '';
    return { ok: false, error_code: 'unexpected_tab_url' };
  }

  // Fill URL via native prototype setter and notify Svelte binding.
  const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set;
  if (setter) setter.call(urlInput, wishUrl);
  else urlInput.value = wishUrl;
  wishUrl = '';
  urlInput.dispatchEvent(new Event('input', { bubbles: true }));
  urlInput.dispatchEvent(new Event('change', { bubbles: true }));
  await sleepLocal(60);

  // Locate Import button structurally (works across every Paimon.moe locale).
  const inputBlock = urlInput.closest('.content') || rootScope();
  const importBtn =
    inputBlock.querySelector('button.text-green-400.rounded-l-xl') ||
    inputBlock.querySelector('button.text-green-400') ||
    rootScope().querySelector('button.text-green-400.rounded-l-xl');
  if (!importBtn || importBtn.disabled) {
    return { ok: false, error_code: 'import_btn_not_found' };
  }

  importBtn.click();
  if (typeof inputBlock.scrollIntoView === 'function') {
    inputBlock.scrollIntoView({ behavior: 'smooth', block: 'center' });
  }
  if (typeof window.__ghPaimonUpdateStatus === 'function') {
    window.__ghPaimonUpdateStatus({ phase: 'importing' });
  }

  // Start clean completion / auto-save watcher in isolated world.
  if (window.__ghPaimonWatcherTimer) {
    clearInterval(window.__ghPaimonWatcherTimer);
    window.__ghPaimonWatcherTimer = null;
  }
  const watchToken = (window.__ghPaimonWatcherToken = (window.__ghPaimonWatcherToken || 0) + 1);
  let ticks = 0;
  const maxTicks = 450; // 180 seconds max

  window.__ghPaimonWatcherTimer = setInterval(() => {
    if (window.__ghPaimonWatcherToken !== watchToken || !window.location.pathname.startsWith('/wish/import')) {
      clearInterval(window.__ghPaimonWatcherTimer);
      window.__ghPaimonWatcherTimer = null;
      return;
    }
    ticks += 1;
    if (ticks > maxTicks) {
      clearInterval(window.__ghPaimonWatcherTimer);
      window.__ghPaimonWatcherTimer = null;
      return;
    }

    const scope = rootScope();
    const errBox = scope.querySelector('.content div.bg-red-400, div.bg-red-400');
    if (errBox && (errBox.textContent || '').trim()) {
      clearInterval(window.__ghPaimonWatcherTimer);
      window.__ghPaimonWatcherTimer = null;
      if (typeof window.__ghPaimonUpdateStatus === 'function') {
        window.__ghPaimonUpdateStatus({ phase: 'error', text: errBox.textContent.trim() });
      }
      return;
    }

    const saveBtn = scope.querySelector('button.text-green-400:not(.rounded-l-xl)');
    if (saveBtn && !saveBtn.disabled) {
      clearInterval(window.__ghPaimonWatcherTimer);
      window.__ghPaimonWatcherTimer = null;
      if (typeof saveBtn.scrollIntoView === 'function') {
        saveBtn.scrollIntoView({ behavior: 'smooth', block: 'center' });
      }
      if (autoSave) {
        saveBtn.click();
        if (typeof window.__ghPaimonUpdateStatus === 'function') {
          window.__ghPaimonUpdateStatus({ phase: 'saved' });
        }
      } else if (typeof window.__ghPaimonUpdateStatus === 'function') {
        window.__ghPaimonUpdateStatus({ phase: 'ready_to_save' });
      }
      return;
    }

    const importStillPresent = Boolean(scope.querySelector('button.text-green-400.rounded-l-xl'));
    const hasProgressTable = Boolean(scope.querySelector('table.progress'));
    const hasSpinningIcon = Boolean(scope.querySelector('.step-number svg g[style*="animation"]'));
    if (!importStillPresent && !hasProgressTable && !hasSpinningIcon && ticks > 2) {
      clearInterval(window.__ghPaimonWatcherTimer);
      window.__ghPaimonWatcherTimer = null;
      if (typeof window.__ghPaimonUpdateStatus === 'function') {
        window.__ghPaimonUpdateStatus({ phase: 'no_new_data' });
      }
    }
  }, 400);

  return { ok: true, stage: 'importing', paimon_server: targetServer, auto_save: Boolean(autoSave) };
}

function activeMapProvider() {
  const raw = lastStatus && typeof lastStatus.active_map_provider === 'string' ? lastStatus.active_map_provider : '';
  return raw.trim().toLowerCase() || null;
}

// Routes made on either official map carry HoYoLAB's provider id and its pin ids, which Miyoushe
// shares: a player who uses Miyoushe gets such a route there instead of on a HoYoLAB tab.
async function officialMapInUse(provider) {
  if (provider !== 'hoyolab') return provider;
  if (ports.size > 0) return activeMapProvider() === 'miyoushe' ? 'miyoushe' : provider;
  const stored = await new Promise((res) => {
    chrome.storage.local.get(['gh_preferred_provider'], (items) => {
      void chrome.runtime.lastError;
      res(items || {});
    });
  });
  return stored.gh_preferred_provider === 'miyoushe' ? 'miyoushe' : provider;
}

// Official map a HOYOLAB_* message is about (HoYoLAB unless it names Miyoushe).
function officialSiteId(msg) {
  return msg && msg.provider === 'miyoushe' ? 'miyoushe' : 'hoyolab';
}

function getConnectedProvidersSummary() {
  const providerCounts = {};
  let activeProvider = null;
  for (const port of ports) {
    const tab = port && port.sender && port.sender.tab;
    const pid = (tab && tab.url) ? (GHMapProviders.detectProviderFromUrl(tab.url) || 'hoyolab') : 'hoyolab';
    providerCounts[pid] = (providerCounts[pid] || 0) + 1;
    if (tab && typeof tab.id === 'number' && tab.id === primaryMapTabId) {
      activeProvider = pid;
    }
  }
  if (!activeProvider) {
    const keys = Object.keys(providerCounts);
    if (keys.length > 0) activeProvider = keys[0];
  }
  return { activeProvider, providerCounts };
}

const ports = new Set();
let primaryMapTabId = null;
let focusedWindowId = null;
let lastEventSeq = -1;
let connected = false;
let engineActive = true;
let lastStatus = null;
let lastSync = null;
let lastLivePosEvent = null;
let lastUpdateState = null;
let postUpdateReconnectTimer = null;
let postUpdateReconnectUntil = 0;
let pollInFlight = false;
let pollTimer = null;
let pollAbortController = null;
let pollGeneration = 0;
let consecutivePollErrors = 0;
const SHUTDOWN_GUARD_MS = 1600;
let shutdownGuardUntil = 0;

function isShutdownGuardActive() {
  return shutdownGuardUntil > Date.now();
}

function beginShutdownGuard(durationMs = SHUTDOWN_GUARD_MS) {
  shutdownGuardUntil = Math.max(shutdownGuardUntil, Date.now() + durationMs);
}

function clearShutdownGuard() {
  shutdownGuardUntil = 0;
}

function isShutdownPayload(path, data) {
  return String(path || '').startsWith('/shutdown')
    || Boolean(data && typeof data === 'object' && (data.shutting_down === true || data.type === 'SHUTDOWN'));
}
let cachedI18nBundles = null;
let firefoxAuthToken = null;
let firefoxTokenInflight = null;
let pendingRouteDrawerHint = null;
const ROUTE_DRAWER_HINT_TTL_MS = 20000;

function focusMapTabForPort(preferredProvider = null) {
  const allPorts = Array.from(ports).filter(
    (p) => p && p.sender && p.sender.tab && typeof p.sender.tab.id === 'number'
  );
  if (allPorts.length === 0) return Promise.resolve(null);
  let chosen = null;
  if (preferredProvider) {
    chosen = allPorts.find((p) => (
      GHMapProviders.detectProviderFromUrl(p.sender.tab.url || '') === preferredProvider
    )) || null;
  }
  if (!chosen && primaryMapTabId !== null) {
    chosen = allPorts.find((p) => p.sender.tab.id === primaryMapTabId) || null;
  }
  if (!chosen) chosen = allPorts[0];
  const tab = chosen.sender.tab;
  return new Promise((resolve) => {
    const activateTab = () => {
      chrome.tabs.update(tab.id, { active: true }, () => {
        void (chrome.runtime && chrome.runtime.lastError);
        resolve(tab.id);
      });
    };
    if (typeof tab.windowId === 'number') {
      chrome.windows.update(tab.windowId, { focused: true }, () => {
        void (chrome.runtime && chrome.runtime.lastError);
        activateTab();
      });
    } else {
      activateTab();
    }
  });
}

async function loadI18nBundlesInSw() {
  if (
    cachedI18nBundles &&
    ['vi', 'en', 'ja', 'ru', 'zh-hans'].some((l) => Object.keys(cachedI18nBundles[l] || {}).length > 0)
  ) {
    return cachedI18nBundles;
  }
  const fetchOne = async (rel) => {
    try {
      const res = await fetch(chrome.runtime.getURL(rel));
      if (!res.ok) return {};
      const parsed = await res.json();
      return (parsed && typeof parsed === 'object') ? parsed : {};
    } catch (e) {
      return {};
    }
  };
  const [vi, en, ja, ru, zhHans] = await Promise.all([
    fetchOne('locales/vi.json'),
    fetchOne('locales/en.json'),
    fetchOne('locales/ja.json'),
    fetchOne('locales/ru.json'),
    fetchOne('locales/zh-hans.json')
  ]);
  const loaded = { vi, en, ja, ru, 'zh-hans': zhHans };
  if (['vi', 'en', 'ja', 'ru', 'zh-hans'].some((l) => Object.keys(loaded[l] || {}).length > 0)) {
    cachedI18nBundles = loaded;
  }
  return loaded;
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

let lastBadgeKey = '';
let badgeTextColorApplied = false;

function updateBadge(isConnected, isEngineActive = engineActive) {
  try {
    let text = 'OFF';
    let color = '#dc2626';
    if (isConnected) {
      if (isEngineActive) {
        text = 'ON';
        color = '#16a34a';
      } else {
        text = 'ZZZ';
        color = '#d97706';
      }
    }
    const nextKey = `${text}|${color}`;
    if (nextKey === lastBadgeKey) return;
    lastBadgeKey = nextKey;
    chrome.action.setBadgeText({ text });
    chrome.action.setBadgeBackgroundColor({ color });
    if (!badgeTextColorApplied && typeof chrome.action.setBadgeTextColor === 'function') {
      chrome.action.setBadgeTextColor({ color: '#ffffff' });
      badgeTextColorApplied = true;
    }
  } catch (e) {}
}

function broadcastToTabs(payload) {
  let outPayload = payload;
  let targetPorts = Array.from(ports);

  if (payload && payload.kind === 'SERVER_EVENT') {
    const ev = payload.data;
    const evType = ev && typeof ev.type === 'string' ? ev.type : '';
    if (!evType || !MAP_TAB_FORWARDED_EVENTS.has(evType)) {
      return;
    }

    const { owner_tab_id: ownerTabId, ...safeEv } = ev;
    outPayload = { ...payload, data: safeEv };

    const targetProv =
      typeof ev.target_provider === 'string' && ev.target_provider.trim()
        ? ev.target_provider.trim().toLowerCase()
        : null;

    if (typeof ownerTabId === 'string' && ownerTabId.trim()) {
      const wantOwner = ownerTabId.trim();
      targetPorts = targetPorts.filter((p) => {
        const tid = p && p.sender && p.sender.tab ? p.sender.tab.id : null;
        return getAuthoritativeTabId(tid) === wantOwner;
      });
    } else if (evType === 'DIAGNOSTIC_CAPTURED' || evType.startsWith('GH_CMD_')) {
      const primaryId = resolvePrimaryMapTabId();
      let chosen = null;
      if (targetProv) {
        chosen =
          targetPorts.find((p) => {
            const tab = p && p.sender && p.sender.tab;
            return (
              tab &&
              tab.id === primaryId &&
              GHMapProviders.detectProviderFromUrl(tab.url) === targetProv
            );
          }) ||
          targetPorts.find((p) => {
            const tab = p && p.sender && p.sender.tab;
            return tab && tab.active && GHMapProviders.detectProviderFromUrl(tab.url) === targetProv;
          }) ||
          (targetPorts.length === 1 &&
          GHMapProviders.detectProviderFromUrl(
            targetPorts[0] && targetPorts[0].sender && targetPorts[0].sender.tab && targetPorts[0].sender.tab.url
          ) === targetProv
            ? targetPorts[0]
            : null);
      } else {
        chosen =
          getConnectedPortForTab(primaryId) ||
          targetPorts.find((p) => p && p.sender && p.sender.tab && p.sender.tab.active) ||
          (targetPorts.length === 1 ? targetPorts[0] : null);
      }
      targetPorts = chosen ? [chosen] : [];
    } else if (targetProv) {
      targetPorts = targetPorts.filter((p) => {
        const url = p && p.sender && p.sender.tab && p.sender.tab.url;
        return GHMapProviders.detectProviderFromUrl(url) === targetProv;
      });
    }
  }

  for (const port of targetPorts) {
    try {
      port.postMessage(outPayload);
    } catch (e) {
      ports.delete(port);
    }
  }
}

function setConnectionState(nextConnected, opts = {}) {
  const normalized = Boolean(nextConnected);
  const changed = connected !== normalized;
  connected = normalized;
  if (normalized) {
    if (ports.size > 0) {
      ensurePolling({ immediate: !pollInFlight });
    }
    if (changed && !engineActive && !(opts && opts.fromStatus)) {
      refreshStatusQuietly();
    }
  } else {
    // One slow request also lands here: only a lost app may end the video.
    setTimeout(() => { if (!connected) closeGuideVideoPlayerNow(); }, 8000);
  }
  updateBadge(connected, engineActive);
  if (changed) {
    broadcastToTabs({ kind: 'CONNECTION_STATUS', connected, engineActive });
  }
}

function setEngineActiveState(nextActive) {
  const normalized = Boolean(nextActive);
  const changed = engineActive !== normalized;
  engineActive = normalized;
  if (!engineActive) {
    closeGuideVideoPlayerNow();
  }
  if (lastStatus && typeof lastStatus === 'object' && lastStatus.engine_active !== engineActive) {
    lastStatus = { ...lastStatus, engine_active: engineActive };
  }
  updateBadge(connected, engineActive);
  if (changed) {
    broadcastToTabs({ kind: 'ENGINE_STATE', engineActive });
  }
}

function pickNavHudExtras(data) {
  const out = {};
  if (!data || typeof data !== 'object') return out;
  const pos = typeof data.nav_hud_position === 'string' ? data.nav_hud_position
    : (typeof data.position === 'string' ? data.position : null);
  if (pos) out.nav_hud_position = pos;
  if (typeof data.edit_mode === 'boolean') out.nav_hud_edit_mode = data.edit_mode;
  if (Object.prototype.hasOwnProperty.call(data, 'custom_pos')) out.nav_hud_custom_pos = data.custom_pos;
  if (typeof data.capture_visible === 'boolean') {
    out.nav_hud_capture_visible = data.capture_visible;
  } else if (typeof data.nav_hud_capture_visible === 'boolean') {
    out.nav_hud_capture_visible = data.nav_hud_capture_visible;
  }
  if (typeof data.nav_hud_guide_video_enabled === 'boolean') {
    out.nav_hud_guide_video_enabled = data.nav_hud_guide_video_enabled;
  } else if (typeof data.guide_video_enabled === 'boolean') {
    out.nav_hud_guide_video_enabled = data.guide_video_enabled;
  }
  if (typeof data.combat_auto_fade === 'boolean') {
    out.combat_auto_fade = data.combat_auto_fade;
  }
  if (typeof data.video_follow_enabled === 'boolean') {
    out.video_follow_enabled = data.video_follow_enabled;
  }
  if (typeof data.video_overlay_enabled === 'boolean') {
    out.video_overlay_enabled = data.video_overlay_enabled;
  }
  if (typeof data.video_overlay_active === 'boolean') {
    out.video_overlay_active = data.video_overlay_active;
  }
  if (typeof data.video_overlay_opacity === 'number') {
    out.video_overlay_opacity = data.video_overlay_opacity;
  }
  const zoomMode = typeof data.nav_hud_guide_zoom_mode === 'string' ? data.nav_hud_guide_zoom_mode
    : (typeof data.guide_zoom_mode === 'string' ? data.guide_zoom_mode : null);
  if (zoomMode) out.nav_hud_guide_zoom_mode = zoomMode;
  if (typeof data.mmap_overlay_mode === 'string' && data.mmap_overlay_mode) {
    out.mmap_overlay_mode = data.mmap_overlay_mode;
  }
  return out;
}

function syncStatusCacheFromEvent(data) {
  if (!data || !data.type) return;
  if (!lastStatus) lastStatus = {};

  if (typeof data.uipi_mismatch === 'boolean') {
    lastStatus = { ...lastStatus, uipi_mismatch: data.uipi_mismatch };
  } else if (typeof data.uipi_blocked === 'boolean') {
    lastStatus = { ...lastStatus, uipi_mismatch: data.uipi_blocked };
  }

  if (data.type === 'AUTO_SYNC_UPDATED' && typeof data.auto_sync_m === 'boolean') {
    apiMutationSeq += 1;
    lastStatus = { ...lastStatus, auto_sync_m: data.auto_sync_m };
  } else if (data.type === 'AUTOSTART_UPDATED') {
    apiMutationSeq += 1;
    const next = { ...lastStatus };
    if (typeof data.autostart_enabled === 'boolean') next.autostart_enabled = data.autostart_enabled;
    if (typeof data.autostart_supported === 'boolean') next.autostart_supported = data.autostart_supported;
    lastStatus = next;
  } else if (data.type === 'SINGLE_MONITOR_UPDATED' && typeof data.single_monitor_mode === 'boolean') {
    apiMutationSeq += 1;
    lastStatus = { ...lastStatus, single_monitor_mode: data.single_monitor_mode };
  } else if (data.type === 'ENGINE_STATE_UPDATED' && typeof data.engine_active === 'boolean') {
    apiMutationSeq += 1;
    setEngineActiveState(data.engine_active);
  } else if (data.type === 'LANGUAGE_UPDATED' && typeof data.language === 'string' && data.language) {
    apiMutationSeq += 1;
    lastStatus = { ...lastStatus, language: data.language };
  } else if (data.type === 'MINIMAP_TRACKING_UPDATED') {
    const val = typeof data.minimap_tracking === 'boolean'
      ? data.minimap_tracking
      : (typeof data.enabled === 'boolean' ? data.enabled : null);
    if (val !== null) {
      apiMutationSeq += 1;
      lastStatus = { ...lastStatus, minimap_tracking: val };
    }
  } else if (data.type === 'NAV_HUD_UPDATED') {
    apiMutationSeq += 1;
    const val = typeof data.nav_hud_enabled === 'boolean'
      ? data.nav_hud_enabled
      : (typeof data.enabled === 'boolean' ? data.enabled : null);
    if (val !== null) {
      lastStatus = { ...lastStatus, nav_hud_enabled: val };
    }
    const extras = pickNavHudExtras(data);
    lastStatus = { ...lastStatus, ...extras };
    if (val === false || extras.nav_hud_guide_video_enabled === false) {
      closeGuideVideoPlayerNow();
    }
    if (typeof extras.video_follow_enabled === 'boolean') {
      setVideoFollowEnabled(extras.video_follow_enabled);
    }
    if (extras.video_overlay_enabled === false && videoOverlayEnabled) {
      disableVideoOverlay(false);
    }
  } else if (data.type === 'RADAR_UPDATED') {
    apiMutationSeq += 1;
    const next = { ...lastStatus };
    const enabled = typeof data.radar_enabled === 'boolean'
      ? data.radar_enabled
      : (typeof data.enabled === 'boolean' ? data.enabled : null);
    if (enabled !== null) next.radar_enabled = enabled;
    if (typeof data.radar_zoom === 'number') next.radar_zoom = data.radar_zoom;
    if (typeof data.radar_opacity === 'number') next.radar_opacity = data.radar_opacity;
    if (Array.isArray(data.radar_rect)) next.radar_rect = data.radar_rect;
    lastStatus = next;
  } else if (data.type === 'LAN_COMPANION_UPDATED') {
    apiMutationSeq += 1;
    const running = typeof data.lan_companion_running === 'boolean'
      ? data.lan_companion_running
      : (typeof data.is_running === 'boolean'
          ? data.is_running
          : (typeof data.running === 'boolean' ? data.running : null));
    const next = { ...lastStatus };
    if (running !== null) next.lan_companion_running = running;
    const info = (data.info && typeof data.info === 'object') ? data.info : (data.url || data.pin || data.qr_svg ? data : null);
    if (info) {
      next.lan_companion = info;
    } else if (running === false) {
      next.lan_companion = { is_running: false };
    }
    lastStatus = next;
  } else if (data.type === 'AUDIO_UPDATED') {
    apiMutationSeq += 1;
    const next = { ...lastStatus };
    if (typeof data.audio_enabled === 'boolean') next.audio_enabled = data.audio_enabled;
    else if (typeof data.enabled === 'boolean') next.audio_enabled = data.enabled;
    if (typeof data.audio_volume === 'number') next.audio_volume = data.audio_volume;
    else if (typeof data.volume === 'number') next.audio_volume = data.volume;
    if (data.audio_cues && typeof data.audio_cues === 'object') {
      next.audio_cues = { ...(next.audio_cues || {}), ...data.audio_cues };
    }
    lastStatus = next;
  } else if (data.type === 'UIPI_STATUS_UPDATED') {
    const mismatch = typeof data.uipi_mismatch === 'boolean'
      ? data.uipi_mismatch
      : Boolean(data.uipi_blocked || data.needs_elevation);
    lastStatus = { ...lastStatus, uipi_mismatch: mismatch };
  } else if (data.type === 'APP_UPDATE_UPDATED') {
    apiMutationSeq += 1;
    applyAppUpdateSnapshot(data);
  } else if (data.type === 'HOTKEY_UPDATED') {
    const act = String(data.action || '').trim().toLowerCase();
    if (act) {
      apiMutationSeq += 1;
      const next = { ...lastStatus };
      if (data.hotkey) next[`hotkey_${act}`] = data.hotkey;
      if (data.display_name) next[`display_name_${act}`] = data.display_name;
      lastStatus = next;
    }
  } else if (data.type === 'GAMEPAD_UPDATED') {
    if (data.gamepad && typeof data.gamepad === 'object') {
      apiMutationSeq += 1;
      lastStatus = { ...lastStatus, gamepad: data.gamepad };
    }
  } else if (data.type === 'SYNC_POSITION_ONLY' && data.has_world_coords === true) {
    lastSync = {
      map_id: data.map_id ?? 2,
      map_name: data.map_name || '',
      area_name: data.area_name || '',
      lat: data.lat,
      lng: data.lng,
      is_underground: Boolean(data.is_underground),
      floor: data.floor_short || data.floor_name || 'G',
      ts: Date.now() / 1000
    };
  } else if ((data.type === 'MINIMAP_POSITION' || data.type === 'LIVE_POSITION') && typeof data.lat === 'number' && typeof data.lng === 'number') {
    const prev = lastSync || {};
    const nextMapId = data.map_id ?? prev.map_id ?? 2;
    const sameMap = prev.map_id === nextMapId;
    lastSync = {
      map_id: nextMapId,
      map_name: data.map_name || (sameMap ? prev.map_name : '') || '',
      area_name: data.area_name || (sameMap ? prev.area_name : '') || '',
      lat: data.lat,
      lng: data.lng,
      is_underground: typeof data.is_underground === 'boolean' ? data.is_underground : Boolean(sameMap && prev.is_underground),
      floor: data.floor_short || data.floor_name || (sameMap ? prev.floor : 'G') || 'G',
      ts: Date.now() / 1000
    };
  }
}

const POST_UPDATE_RECONNECT_TIMEOUT_MS = 65000;
let autoReloadScheduledForVersion = '';

function stopPostUpdateReconnectWatch() {
  if (postUpdateReconnectTimer) {
    clearInterval(postUpdateReconnectTimer);
    postUpdateReconnectTimer = null;
  }
  postUpdateReconnectUntil = 0;
}

function markPostUpdateInstallTimedOut() {
  stopPostUpdateReconnectWatch();
  if (!connected && lastUpdateState && lastUpdateState.phase === 'installing') {
    lastUpdateState = {
      ...lastUpdateState,
      phase: 'install_timeout',
      error: null
    };
    if (lastStatus && lastStatus.app_update && typeof lastStatus.app_update === 'object') {
      lastStatus = {
        ...lastStatus,
        app_update: {
          ...lastStatus.app_update,
          phase: 'install_timeout'
        }
      };
    }
  }
}

function reconcileUpdateStateFromStatus(data) {
  if (!lastUpdateState || (lastUpdateState.phase !== 'installing' && lastUpdateState.phase !== 'install_timeout')) {
    return;
  }
  stopPostUpdateReconnectWatch();
  const appUpd = data && data.app_update && typeof data.app_update === 'object' ? data.app_update : null;
  if (appUpd && typeof appUpd.phase === 'string' && appUpd.phase !== 'installing') {
    lastUpdateState = {
      ...lastUpdateState,
      ...appUpd,
      current_version: (typeof data.version === 'string' && data.version) ? data.version : lastUpdateState.current_version,
      error: null
    };
  } else {
    lastUpdateState = null;
  }
}

function startPostUpdateReconnectWatch() {
  if (!postUpdateReconnectTimer || postUpdateReconnectUntil <= 0) {
    postUpdateReconnectUntil = Date.now() + POST_UPDATE_RECONNECT_TIMEOUT_MS;
  }
  if (postUpdateReconnectTimer) return;
  postUpdateReconnectTimer = setInterval(() => {
    if (Date.now() > postUpdateReconnectUntil) {
      if (!connected) {
        markPostUpdateInstallTimedOut();
      } else {
        stopPostUpdateReconnectWatch();
      }
      return;
    }
    refreshStatusQuietly().then((res) => {
      if (res && res.ok && res.data && typeof res.data.version === 'string') {
        maybeAutoReloadForAppUpgrade(res.data.version);
      }
    });
  }, 1500);
}

function applyAppUpdateSnapshot(data) {
  if (!data || typeof data !== 'object') return;
  lastUpdateState = { ...data };
  const mapData = (data.map_data && typeof data.map_data === 'object') ? data.map_data : {};
  const summary = {
    phase: typeof data.phase === 'string' ? data.phase : 'idle',
    has_update: Boolean(data.has_update),
    latest_version: typeof data.latest_version === 'string' && data.latest_version ? data.latest_version : null,
    can_one_click: Boolean(data.can_one_click),
    verified_ready: Boolean(data.verified_ready),
    progress_pct: typeof data.progress_pct === 'number' ? data.progress_pct : 0,
    app_update_mode: typeof data.app_update_mode === 'string'
      ? data.app_update_mode
      : (lastStatus && typeof lastStatus.app_update_mode === 'string' ? lastStatus.app_update_mode : 'notify'),
    auto_check_app_updates: typeof data.auto_check_app_updates === 'boolean'
      ? data.auto_check_app_updates
      : (lastStatus && typeof lastStatus.auto_check_app_updates === 'boolean' ? lastStatus.auto_check_app_updates : true),
    will_install_on_exit: Boolean(data.will_install_on_exit),
    auto_install_blocked: Boolean(data.auto_install_blocked),
    just_updated_from: typeof data.just_updated_from === 'string' && data.just_updated_from ? data.just_updated_from : null,
    map_data_phase: typeof mapData.phase === 'string' ? mapData.phase : 'idle',
    map_restart_recommended: Boolean(mapData.restart_recommended)
  };
  lastStatus = {
    ...(lastStatus || {}),
    app_update_mode: summary.app_update_mode,
    auto_check_app_updates: summary.auto_check_app_updates,
    app_update: summary
  };
  if (data.phase === 'installing') {
    startPostUpdateReconnectWatch();
  }
}

function parseSemverTuple(ver) {
  if (typeof ver !== 'string') return null;
  const clean = ver.trim().replace(/^v/i, '').split('-')[0];
  const parts = clean.split('.').map((p) => Number.parseInt(p, 10));
  if (parts.length < 2 || parts.some((n) => !Number.isFinite(n) || n < 0)) return null;
  return [parts[0] || 0, parts[1] || 0, parts[2] || 0];
}

function compareSemver(a, b) {
  const ta = parseSemverTuple(a);
  const tb = parseSemverTuple(b);
  if (!ta || !tb) return 0;
  for (let i = 0; i < 3; i += 1) {
    if (ta[i] !== tb[i]) return ta[i] - tb[i];
  }
  return 0;
}

function maybeAutoReloadForAppUpgrade(serverVersion) {
  if (typeof serverVersion !== 'string' || !serverVersion.trim()) return;
  let extVer = '';
  try {
    const manifest = chrome.runtime && typeof chrome.runtime.getManifest === 'function'
      ? chrome.runtime.getManifest()
      : null;
    extVer = manifest && manifest.version ? String(manifest.version) : '';
  } catch (e) {
    return;
  }
  if (!extVer || compareSemver(serverVersion, extVer) <= 0) return;

  const target = serverVersion.trim().replace(/^v/i, '');
  if (autoReloadScheduledForVersion === target) return;
  autoReloadScheduledForVersion = target;

  const triggerOnce = () => {
    setTimeout(() => {
      try {
        if (chrome.runtime && typeof chrome.runtime.reload === 'function') {
          chrome.runtime.reload();
        }
      } catch (e) {}
    }, 1200);
  };

  try {
    if (chrome.storage && chrome.storage.session && typeof chrome.storage.session.get === 'function') {
      chrome.storage.session.get({ gh_auto_reloaded_ver: '' }, (stored) => {
        void (chrome.runtime && chrome.runtime.lastError);
        if (stored && stored.gh_auto_reloaded_ver === target) return;
        chrome.storage.session.set({ gh_auto_reloaded_ver: target }, () => {
          void (chrome.runtime && chrome.runtime.lastError);
          triggerOnce();
        });
      });
      return;
    }
  } catch (e) {}

  triggerOnce();
}

let apiMutationSeq = 0;

function syncStatusCacheFromApi(path, ok, data, statusStartMutSeq = apiMutationSeq) {
  if (!ok || !data || typeof data !== 'object') return;
  if (path.startsWith('/status')) {
    if (statusStartMutSeq !== apiMutationSeq) {
      // A newer mutation finished after this /status request began; do not revert lastStatus.
      if (typeof data.version === 'string' && data.version) {
        maybeAutoReloadForAppUpgrade(data.version);
      }
      return;
    }
    const normalized = { ...data };
    if (typeof normalized.uipi_mismatch !== 'boolean' && typeof normalized.uipi_blocked === 'boolean') {
      normalized.uipi_mismatch = normalized.uipi_blocked;
    }
    if (typeof normalized.lan_companion_running !== 'boolean') {
      if (normalized.lan_companion && typeof normalized.lan_companion.is_running === 'boolean') {
        normalized.lan_companion_running = normalized.lan_companion.is_running;
      } else if (typeof normalized.lan_companion_enabled === 'boolean') {
        normalized.lan_companion_running = normalized.lan_companion_enabled;
      }
    }
    lastStatus = normalized;
    // Saved as on in the app: a restarted browser or service worker learns it only here.
    if (data.video_follow_enabled === true && !videoFollowEnabled) setVideoFollowEnabled(true);
    reconcileUpdateStateFromStatus(normalized);
    if (typeof data.version === 'string' && data.version) {
      maybeAutoReloadForAppUpgrade(data.version);
    }
    if (typeof data.engine_active === 'boolean') {
      engineActive = data.engine_active;
    }
    if (Object.prototype.hasOwnProperty.call(data, 'last_sync')) {
      lastSync = data.last_sync || null;
    }
    if (typeof data.latest_seq === 'number') {
      if (lastEventSeq >= 0 && data.latest_seq < lastEventSeq) {
        lastEventSeq = -1;
        lastLivePosEvent = null;
      }
    }
  } else if (path.startsWith('/set_engine_state') && typeof data.engine_active === 'boolean') {
    apiMutationSeq += 1;
    engineActive = data.engine_active;
    lastStatus = { ...(lastStatus || {}), engine_active: engineActive };
  } else if (path.startsWith('/set_auto_sync') && typeof data.auto_sync_m === 'boolean') {
    apiMutationSeq += 1;
    lastStatus = { ...(lastStatus || {}), auto_sync_m: data.auto_sync_m };
  } else if (path.startsWith('/set_autostart')) {
    apiMutationSeq += 1;
    const next = { ...(lastStatus || {}) };
    if (typeof data.autostart_enabled === 'boolean') next.autostart_enabled = data.autostart_enabled;
    if (typeof data.autostart_supported === 'boolean') next.autostart_supported = data.autostart_supported;
    lastStatus = next;
  } else if (path.startsWith('/set_single_monitor') && typeof data.single_monitor_mode === 'boolean') {
    apiMutationSeq += 1;
    lastStatus = { ...(lastStatus || {}), single_monitor_mode: data.single_monitor_mode };
  } else if (path.startsWith('/set_language') && typeof data.language === 'string' && data.language) {
    apiMutationSeq += 1;
    lastStatus = { ...(lastStatus || {}), language: data.language };
  } else if (path.startsWith('/set_minimap_tracking')) {
    const val = typeof data.minimap_tracking === 'boolean'
      ? data.minimap_tracking
      : (typeof data.enabled === 'boolean' ? data.enabled : null);
    if (val !== null) {
      apiMutationSeq += 1;
      lastStatus = { ...(lastStatus || {}), minimap_tracking: val };
    }
  } else if (path.startsWith('/set_nav_hud')) {
    apiMutationSeq += 1;
    const val = typeof data.nav_hud_enabled === 'boolean'
      ? data.nav_hud_enabled
      : (typeof data.enabled === 'boolean' ? data.enabled : null);
    if (val !== null) {
      lastStatus = { ...(lastStatus || {}), nav_hud_enabled: val };
    }
    lastStatus = { ...(lastStatus || {}), ...pickNavHudExtras(data) };
  } else if (path.startsWith('/set_radar')) {
    apiMutationSeq += 1;
    const next = { ...(lastStatus || {}) };
    const enabled = typeof data.radar_enabled === 'boolean'
      ? data.radar_enabled
      : (typeof data.enabled === 'boolean' ? data.enabled : null);
    if (enabled !== null) next.radar_enabled = enabled;
    if (typeof data.radar_zoom === 'number') next.radar_zoom = data.radar_zoom;
    if (typeof data.radar_opacity === 'number') next.radar_opacity = data.radar_opacity;
    if (Array.isArray(data.radar_rect)) next.radar_rect = data.radar_rect;
    lastStatus = next;
  } else if (path.startsWith('/set_audio')) {
    apiMutationSeq += 1;
    const next = { ...(lastStatus || {}) };
    if (typeof data.audio_enabled === 'boolean') next.audio_enabled = data.audio_enabled;
    if (typeof data.audio_volume === 'number') next.audio_volume = data.audio_volume;
    if (data.audio_cues && typeof data.audio_cues === 'object') {
      next.audio_cues = { ...(next.audio_cues || {}), ...data.audio_cues };
    }
    lastStatus = next;
  } else if (path.startsWith('/set_gamepad') && data.gamepad && typeof data.gamepad === 'object') {
    apiMutationSeq += 1;
    lastStatus = { ...(lastStatus || {}), gamepad: data.gamepad };
  } else if (path.startsWith('/lan_companion')) {
    apiMutationSeq += 1;
    const info = (data.info && typeof data.info === 'object') ? data.info : data;
    const running = typeof data.lan_companion_running === 'boolean'
      ? data.lan_companion_running
      : (typeof info.is_running === 'boolean'
          ? info.is_running
          : (typeof data.is_running === 'boolean'
              ? data.is_running
              : (typeof data.running === 'boolean' ? data.running : null)));
    const next = { ...(lastStatus || {}) };
    if (running !== null) next.lan_companion_running = running;
    next.lan_companion = running === false ? { is_running: false } : info;
    lastStatus = next;
  } else if (path.startsWith('/set_hotkey') && data.results && typeof data.results === 'object') {
    apiMutationSeq += 1;
    const next = { ...(lastStatus || {}) };
    for (const act of ['debug', 'switch', 'nav_mark', 'nav_undo', 'nav_guide', 'nav_guide_next', 'nav_next', 'nav_layout', 'nav_toggle', 'nav_unlock', 'nav_detour', 'nav_floor', 'radar_toggle', 'route_prev', 'route_next', 'route_stop', 'world_map_toggle']) {
      const r = data.results[act];
      if (r && r.ok) {
        if (r.hotkey) next[`hotkey_${act}`] = r.hotkey;
        if (r.display_name) next[`display_name_${act}`] = r.display_name;
      }
    }
    lastStatus = next;
  } else if (path.startsWith('/remap_external_hotkey') && data.ok && data.claim_updated && typeof data.claim_updated === 'object') {
    const cu = data.claim_updated;
    if (cu.action) {
      apiMutationSeq += 1;
      const next = { ...(lastStatus || {}) };
      if (cu.hotkey) next[`hotkey_${cu.action}`] = cu.hotkey;
      if (cu.display_name) next[`display_name_${cu.action}`] = cu.display_name;
      lastStatus = next;
    }
  } else if (path.startsWith('/app_update')) {
    apiMutationSeq += 1;
    applyAppUpdateSnapshot(data);
  }
}

async function ensureFirefoxAuthToken(forceRefresh = false) {
  if (!IS_FIREFOX_EXT) return null;
  if (!forceRefresh && firefoxAuthToken) return firefoxAuthToken;
  if (firefoxTokenInflight) return firefoxTokenInflight;
  firefoxTokenInflight = (async () => {
    const res = await sendNativeHostMessage({ cmd: 'ping' });
    if (res && typeof res.firefox_token === 'string' && res.firefox_token.trim()) {
      firefoxAuthToken = res.firefox_token.trim();
    } else if (forceRefresh) {
      firefoxAuthToken = null;
    }
    return firefoxAuthToken;
  })();
  try {
    return await firefoxTokenInflight;
  } finally {
    firefoxTokenInflight = null;
  }
}

async function fetchApi(
  path,
  method = 'GET',
  body = undefined,
  timeoutMs = 12000,
  extraHeaders = null
) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    if (IS_FIREFOX_EXT) {
      await ensureFirefoxAuthToken(false);
    }
    const buildOpts = () => {
      const hdrs = extraHeaders && typeof extraHeaders === 'object' ? { ...extraHeaders } : {};
      if (IS_FIREFOX_EXT && firefoxAuthToken) {
        hdrs['X-GH-Firefox-Token'] = firefoxAuthToken;
      }
      const opts = {
        method: method || 'GET',
        cache: 'no-store',
        signal: controller.signal
      };
      if (body !== undefined && opts.method !== 'GET' && opts.method !== 'HEAD') {
        hdrs['Content-Type'] = 'application/json';
        opts.body = typeof body === 'string' ? body : JSON.stringify(body);
      }
      if (Object.keys(hdrs).length > 0) {
        opts.headers = hdrs;
      }
      return opts;
    };

    const startMutSeq = apiMutationSeq;
    let res = await fetch(`${API_BASE}${path}`, buildOpts());
    if (IS_FIREFOX_EXT && res.status === 403) {
      const refreshed = await ensureFirefoxAuthToken(true);
      if (refreshed) {
        res = await fetch(`${API_BASE}${path}`, buildOpts());
      }
    }
    const text = await res.text();
    let parsed = null;
    if (text) {
      try {
        parsed = JSON.parse(text);
      } catch (e) {
        parsed = { raw: text };
      }
    }

    if (isShutdownPayload(path, parsed) || isShutdownGuardActive()) {
      // Ignore drain/shutdown replies so a quitting app never flips the badge back to ON.
    } else {
      syncStatusCacheFromApi(path, res.ok, parsed, startMutSeq);
      if (path.startsWith('/status')) {
        setConnectionState(res.ok, { fromStatus: true });
      } else if (res.ok || (res.status >= 400 && res.status < 500 && res.status !== 403)) {
        setConnectionState(true);
      }
    }
    return {
      ok: res.ok,
      status: res.status,
      data: parsed,
      error: res.ok ? null : (parsed && parsed.error) || `HTTP ${res.status}`
    };
  } catch (err) {
    if (!err || err.name !== 'AbortError') {
      clearShutdownGuard();
    }
    setConnectionState(false);
    return {
      ok: false,
      status: 0,
      data: null,
      error: (err && err.message) ? err.message : 'Network error'
    };
  } finally {
    clearTimeout(timer);
  }
}

function sendNativeHostMessage(payload) {
  return new Promise((resolve) => {
    try {
      if (typeof chrome === 'undefined' || !chrome.runtime || typeof chrome.runtime.sendNativeMessage !== 'function') {
        resolve({ ok: false, error: 'Native messaging API unavailable', lastError: true });
        return;
      }
      chrome.runtime.sendNativeMessage(NATIVE_HOST_NAME, payload, (response) => {
        const err = chrome.runtime.lastError;
        if (err) {
          resolve({ ok: false, error: err.message || 'Native host error', lastError: true });
          return;
        }
        if (!response || typeof response !== 'object') {
          resolve({ ok: false, error: 'Empty native host response' });
          return;
        }
        if (typeof response.firefox_token === 'string' && response.firefox_token.trim()) {
          firefoxAuthToken = response.firefox_token.trim();
        }
        resolve(response);
      });
    } catch (e) {
      resolve({ ok: false, error: (e && e.message) ? e.message : 'sendNativeMessage failed', lastError: true });
    }
  });
}

async function refreshStatusQuietly() {
  return fetchApi('/status', 'GET', undefined, 2500);
}

async function handleSetEnginePower(active) {
  const wantActive = Boolean(active);

  if (!wantActive) {
    const res = await fetchApi('/set_engine_state', 'POST', { active: false }, 2500);
    if (res && res.ok) {
      setEngineActiveState(Boolean(res.data && typeof res.data.engine_active === 'boolean' ? res.data.engine_active : false));
      return { ok: true, engine_active: engineActive, via: 'http' };
    }
    engineActive = false;
    updateBadge(connected, false);
    return { ok: true, engine_active: false, alreadyOffline: true };
  }

  // active === true: first try HTTP wake from Standby
  const httpRes = await fetchApi('/set_engine_state', 'POST', { active: true }, 2500);
  if (httpRes && httpRes.ok) {
    setEngineActiveState(Boolean(httpRes.data && typeof httpRes.data.engine_active === 'boolean' ? httpRes.data.engine_active : true));
    await refreshStatusQuietly();
    ensurePolling({ immediate: true });
    return { ok: true, engine_active: engineActive, via: 'http' };
  }

  // HTTP failed (Desktop App completely closed) -> launch via Native Messaging Host
  const nativeRes = await sendNativeHostMessage({ cmd: 'start_server' });
  if (!nativeRes || !nativeRes.ok) {
    const hostResponded = Boolean(
      nativeRes && !nativeRes.lastError && typeof nativeRes.host_version === 'string'
    );
    const errorCode =
      nativeRes && typeof nativeRes.error_code === 'string' ? nativeRes.error_code : '';
    return {
      ok: false,
      needNativeHost: !hostResponded,
      errorCode: errorCode || (hostResponded ? 'server_launch_failed' : 'native_host_missing'),
      error: (nativeRes && nativeRes.error) ? nativeRes.error : 'Native host unavailable'
    };
  }

  clearShutdownGuard();

  // Wait briefly for HTTP server on 127.0.0.1:8765 to accept connections
  let statusRes = null;
  for (let attempt = 0; attempt < 6; attempt++) {
    await sleep(attempt === 0 ? 300 : 450);
    statusRes = await refreshStatusQuietly();
    if (statusRes && statusRes.ok) {
      break;
    }
  }

  if (statusRes && statusRes.ok) {
    setConnectionState(true, { fromStatus: true });
    if (statusRes.data && statusRes.data.engine_active === false) {
      await fetchApi('/set_engine_state', 'POST', { active: true }, 2500);
    } else {
      setEngineActiveState(true);
    }
    ensurePolling({ immediate: true });
    return { ok: true, engine_active: true, via: 'native_host' };
  }

  return {
    ok: false,
    error: 'Đã khởi động app nhưng server HTTP chưa kịp phản hồi, hãy thử lại sau vài giây.'
  };
}

async function handleHardShutdown(preferNative = false) {
  beginShutdownGuard();
  stopPolling();
  connected = false;
  engineActive = false;
  lastEventSeq = -1;
  lastLivePosEvent = null;
  if (lastStatus && typeof lastStatus === 'object') {
    lastStatus = { ...lastStatus, engine_active: false };
  }
  updateBadge(false, false);
  broadcastToTabs({ kind: 'CONNECTION_STATUS', connected: false, engineActive: false });
  let via = null;
  let httpRes = null;
  let nativeRes = null;

  if (!preferNative) {
    httpRes = await fetchApi('/shutdown', 'POST', {}, 3000);
    if (httpRes && httpRes.ok) {
      via = 'http';
    }
  }

  if (!via) {
    nativeRes = await sendNativeHostMessage({ cmd: 'stop_server', mode: 'shutdown' });
    if (nativeRes && nativeRes.ok) {
      via = 'native_host';
    }
  }

  beginShutdownGuard();
  connected = false;
  engineActive = false;
  lastEventSeq = -1;
  lastLivePosEvent = null;
  if (lastStatus && typeof lastStatus === 'object') {
    lastStatus = { ...lastStatus, engine_active: false };
  }
  updateBadge(false, false);
  broadcastToTabs({ kind: 'CONNECTION_STATUS', connected: false, engineActive: false });

  if (ports.size > 0) {
    const gen = ++pollGeneration;
    scheduleNextPoll(gen, 1000);
  }

  if (via) {
    return { ok: true, via };
  }
  return {
    ok: false,
    alreadyOffline: true,
    error: (nativeRes && nativeRes.error) || (httpRes && httpRes.error) || 'Desktop app is already offline'
  };
}

function stopPolling() {
  pollGeneration += 1;
  lastEventSeq = -1;
  lastLivePosEvent = null;
  if (pollTimer) {
    clearTimeout(pollTimer);
    pollTimer = null;
  }
  if (pollAbortController) {
    try {
      pollAbortController.abort();
    } catch (e) {}
    pollAbortController = null;
  }
  pollInFlight = false;
  consecutivePollErrors = 0;
}

function scheduleNextPoll(gen, delayMs) {
  if (gen !== pollGeneration || ports.size === 0) return;
  if (pollTimer) clearTimeout(pollTimer);
  pollTimer = setTimeout(() => {
    pollTimer = null;
    pollLoop(gen);
  }, delayMs);
}

async function focusBestMapTab(targetProvider = null) {
  try {
    const tabs = await EXT.tabs.query({ url: GHMapProviders.ALL_TAB_QUERY_URLS });
    if (!Array.isArray(tabs) || tabs.length === 0) return;

    const wantedProvider = (typeof targetProvider === 'string' && targetProvider.trim())
      ? targetProvider.trim().toLowerCase()
      : ((lastStatus && typeof lastStatus.active_map_provider === 'string' && lastStatus.active_map_provider.trim())
          ? lastStatus.active_map_provider.trim().toLowerCase()
          : null);

    // Multi-browser guard: when the desktop app explicitly requests a specific provider
    // (e.g. Edge has AppSample while Chrome has HoYoLAB), a browser that does NOT host any
    // tab for `wantedProvider` MUST NOT call windows.update(focused:true) and steal focus.
    if (wantedProvider) {
      const hasMatchingProvider = tabs.some(
        (t) => t && typeof t.url === 'string' && GHMapProviders.detectProviderFromUrl(t.url) === wantedProvider
      );
      if (!hasMatchingProvider) return;
    }

    const connectedTabIds = new Set();
    for (const port of ports) {
      const tid = port && port.sender && port.sender.tab && port.sender.tab.id;
      if (typeof tid === 'number') connectedTabIds.add(tid);
    }

    const scoreTab = (t) => {
      const url = String((t && t.url) || '');
      const prov = GHMapProviders.detectProviderFromUrl(url);
      let score = 0;
      if (prov) score += 100;
      if (wantedProvider && prov === wantedProvider) score += 80;
      if (typeof primaryMapTabId === 'number' && t && t.id === primaryMapTabId) score += 40;
      if (connectedTabIds.has(t.id)) score += 20;
      if (t.active) score += 5;
      return score;
    };

    let best = tabs[0];
    let bestScore = scoreTab(best);
    for (let i = 1; i < tabs.length; i++) {
      const s = scoreTab(tabs[i]);
      if (s > bestScore) {
        best = tabs[i];
        bestScore = s;
      }
    }
    if (!best || typeof best.id !== 'number') return;

    if (!best.active) {
      await EXT.tabs.update(best.id, { active: true });
    }
    if (typeof best.windowId === 'number') {
      await EXT.windows.update(best.windowId, { focused: true }).catch(() => {});
    }
  } catch (e) {
    // Best-effort tab focus
  }
}

function dispatchPollEvent(data) {
  if (!data || typeof data !== 'object') return false;
  if (data.type === 'SHUTDOWN') {
    beginShutdownGuard();
    engineActive = false;
    setConnectionState(false);
    closeGuideVideoPlayerNow();
    lastEventSeq = -1;
    lastLivePosEvent = null;
    return true;
  }
  clearShutdownGuard();
  consecutivePollErrors = 0;
  if (typeof data.engine_active === 'boolean') {
    engineActive = data.engine_active;
  }
  if (data.type && data.type !== 'HEARTBEAT') {
    if (
      (data.type === 'MINIMAP_POSITION' || data.type === 'LIVE_POSITION') &&
      typeof data.lat === 'number' &&
      typeof data.lng === 'number'
    ) {
      lastLivePosEvent = data;
    }
    syncStatusCacheFromEvent(data);
    setConnectionState(true);
    if (data.type === 'GUIDE_VIDEO_CMD') {
      handleGuideVideoCommand(data);
      return false;
    }
    if (data.type === 'VIDEO_FOLLOW_CMD') {
      handleVideoFollowCommand(data);
      return false;
    }
    if (data.type === 'FOCUS_MAP_TAB') {
      focusBestMapTab(data.target_provider || null);
    }
    if (data.type === 'DIAGNOSTIC_CAPTURED' && data.folder_name) {
      attachHoYoLABViewportToBundle(data.folder_name);
    }
    if (data.type === 'UNINSTALL_EXTENSION') {
      try {
        if (typeof chrome !== 'undefined' && chrome.management && typeof chrome.management.uninstallSelf === 'function') {
          chrome.management.uninstallSelf({ showConfirmDialog: true }, () => {
            void (chrome.runtime && chrome.runtime.lastError);
          });
        }
      } catch (e) {}
    }
    broadcastToTabs({ kind: 'SERVER_EVENT', data });
  } else {
    setConnectionState(true);
  }
  return false;
}

async function pollLoop(gen) {
  if (gen !== pollGeneration || ports.size === 0 || pollInFlight) return;
  pollInFlight = true;

  const controller = new AbortController();
  pollAbortController = controller;
  const timeoutId = setTimeout(() => controller.abort(), 20000);

  let nextDelay = 0;
  try {
    if (IS_FIREFOX_EXT) {
      await ensureFirefoxAuthToken(false);
    }
    const buildPollOpts = () => {
      const opts = {
        cache: 'no-store',
        signal: controller.signal
      };
      if (IS_FIREFOX_EXT && firefoxAuthToken) {
        opts.headers = { 'X-GH-Firefox-Token': firefoxAuthToken };
      }
      return opts;
    };
    let res = await fetch(`${API_BASE}/poll?since=${lastEventSeq}&batch=1`, buildPollOpts());
    if (IS_FIREFOX_EXT && res.status === 403) {
      const refreshed = await ensureFirefoxAuthToken(true);
      if (refreshed) {
        res = await fetch(`${API_BASE}/poll?since=${lastEventSeq}&batch=1`, buildPollOpts());
      }
    }
    if (gen !== pollGeneration) return;
    if (!res.ok) throw new Error(`HTTP ${res.status}`);

    const data = await res.json();
    if (gen !== pollGeneration) return;

    const wasConnected = connected;

    if (data && typeof data._seq === 'number') {
      if (data.type === 'HEARTBEAT') {
        if (lastEventSeq < 0) {
          lastEventSeq = data._seq;
        } else if (data._seq < lastEventSeq) {
          // App restarted with a lower event counter: reset to -1 so the next poll
          // immediately fetches the restarted app's current MINIMAP_POSITION.
          lastEventSeq = -1;
          lastLivePosEvent = null;
        }
      } else {
        lastEventSeq = data._seq > lastEventSeq ? data._seq : lastEventSeq;
      }
    }

    let gotShutdown = false;
    if (data && data.type === 'BATCH' && Array.isArray(data.events)) {
      for (let i = 0; i < data.events.length; i++) {
        const ev = data.events[i];
        if (ev && typeof ev._seq === 'number' && ev._seq > lastEventSeq) {
          lastEventSeq = ev._seq;
        }
        if (dispatchPollEvent(ev)) {
          gotShutdown = true;
          break;
        }
      }
    } else {
      gotShutdown = dispatchPollEvent(data);
    }

    if (gotShutdown) {
      nextDelay = 1000;
    } else if (!wasConnected) {
      refreshStatusQuietly();
    }
  } catch (err) {
    if (gen !== pollGeneration) return;
    if (!controller.signal.aborted) {
      clearShutdownGuard();
    }
    setConnectionState(false);
    consecutivePollErrors += 1;
    nextDelay = consecutivePollErrors <= 3 ? 1000 : (consecutivePollErrors <= 8 ? 2500 : 4000);
  } finally {
    clearTimeout(timeoutId);
    if (pollAbortController === controller) {
      pollAbortController = null;
    }
    pollInFlight = false;
  }

  if (gen === pollGeneration && ports.size > 0) {
    scheduleNextPoll(gen, nextDelay);
  }
}

function ensurePolling({ immediate = false } = {}) {
  if (ports.size === 0 || pollInFlight) return;
  if (pollTimer) {
    if (!immediate) return;
    clearTimeout(pollTimer);
    pollTimer = null;
  }
  consecutivePollErrors = 0;
  const gen = ++pollGeneration;
  pollLoop(gen);
}

function ensureAlarm() {
  try {
    chrome.alarms.create(ALARM_NAME, { periodInMinutes: 1 });
  } catch (e) {}
}

function getConnectedPortForTab(tabId) {
  if (typeof tabId !== 'number') return null;
  for (const p of ports) {
    if (p && p.sender && p.sender.tab && p.sender.tab.id === tabId) return p;
  }
  return null;
}

function setPrimaryMapTab(tabId, requestRefresh = false) {
  if (typeof tabId !== 'number') return;
  const changed = primaryMapTabId !== tabId;
  primaryMapTabId = tabId;
  if (changed && requestRefresh) {
    const port = getConnectedPortForTab(tabId);
    if (port) {
      try {
        port.postMessage({
          kind: 'SERVER_EVENT',
          data: { type: 'GH_CMD_REFRESH_PINS', _local_cmd: true }
        });
      } catch (e) {}
    }
  }
}

function resolvePrimaryMapTabId() {
  if (typeof primaryMapTabId === 'number' && getConnectedPortForTab(primaryMapTabId)) {
    return primaryMapTabId;
  }
  const activePorts = Array.from(ports);
  const chosen = activePorts.find((p) => p && p.sender && p.sender.tab && p.sender.tab.active)
    || activePorts[activePorts.length - 1]
    || null;
  primaryMapTabId = (chosen && chosen.sender && chosen.sender.tab && typeof chosen.sender.tab.id === 'number')
    ? chosen.sender.tab.id
    : null;
  return primaryMapTabId;
}

try {
  if (typeof chrome !== 'undefined' && chrome.tabs && chrome.tabs.onActivated) {
    chrome.tabs.onActivated.addListener((info) => {
      if (info && typeof info.tabId === 'number' && getConnectedPortForTab(info.tabId)) {
        setPrimaryMapTab(info.tabId, true);
      }
    });
  }
  if (typeof chrome !== 'undefined' && chrome.windows && chrome.windows.onFocusChanged) {
    try {
      if (typeof chrome.windows.getLastFocused === 'function') {
        chrome.windows.getLastFocused({}, (win) => {
          void (chrome.runtime && chrome.runtime.lastError);
          if (win && win.focused && typeof win.id === 'number' && win.id >= 0) {
            focusedWindowId = win.id;
          } else if (win) {
            focusedWindowId = -1;
          }
        });
      }
    } catch (e) {}
    chrome.windows.onFocusChanged.addListener((winId) => {
      if (typeof winId !== 'number' || winId < 0) {
        focusedWindowId = -1;
        return;
      }
      focusedWindowId = winId;
      try {
        chrome.tabs.query({ active: true, windowId: winId }, (tabs) => {
          void (chrome.runtime && chrome.runtime.lastError);
          const t = Array.isArray(tabs) ? tabs[0] : null;
          if (t && typeof t.id === 'number' && getConnectedPortForTab(t.id)) {
            setPrimaryMapTab(t.id, true);
          }
        });
      } catch (e) {}
    });
  }
} catch (e) {}

chrome.runtime.onConnect.addListener((port) => {
  if (!port || port.name !== 'gh-map-tab') return;
  const isFirstTab = ports.size === 0;
  ports.add(port);
  const tabId = (port.sender && port.sender.tab && typeof port.sender.tab.id === 'number')
    ? port.sender.tab.id
    : null;
  const portProvider = (
    port.sender &&
    port.sender.tab &&
    typeof port.sender.tab.url === 'string' &&
    GHMapProviders.detectProviderFromUrl(port.sender.tab.url)
  ) || 'hoyolab';
  if (tabId !== null && (primaryMapTabId === null || (port.sender.tab && port.sender.tab.active))) {
    primaryMapTabId = tabId;
  }

  try {
    port.postMessage({ kind: 'CONNECTION_STATUS', connected, engineActive });
  } catch (e) {}

  port.onMessage.addListener((msg) => {
    if (msg && msg.type === 'PING') {
      ensurePolling();
    } else if (msg && msg.type === 'PAGE_READY') {
      if (connected && lastLivePosEvent) {
        try {
          port.postMessage({ kind: 'SERVER_EVENT', data: lastLivePosEvent });
        } catch (err) {
          void err;
        }
      }
      ensurePolling();
    }
  });

  port.onDisconnect.addListener(() => {
    ports.delete(port);
    const wasPrimary = tabId !== null && primaryMapTabId === tabId;
    const stillConnected = tabId !== null && Boolean(getConnectedPortForTab(tabId));
    if (wasPrimary) {
      primaryMapTabId = null;
    }
    const notifyNextPrimary = () => {
      const nextPrimary = resolvePrimaryMapTabId();
      if (nextPrimary === null) return;
      const nextPort = getConnectedPortForTab(nextPrimary);
      if (!nextPort) return;
      try {
        nextPort.postMessage({
          kind: 'SERVER_EVENT',
          data: { type: 'GH_CMD_REFRESH_PINS', _local_cmd: true }
        });
      } catch (err) {
        void err;
      }
    };
    const noTabsRemaining = ports.size === 0;
    if (noTabsRemaining) {
      stopPolling();
    }
    if (tabId !== null && !stillConnected) {
      const closingAuthTabId = getAuthoritativeTabId(tabId);
      if (closingAuthTabId) {
        fetchApi(
          '/tab_visibility',
          'POST',
          {
            tab_id: closingAuthTabId,
            provider_id: portProvider,
            visible: false,
            focused: false,
            interacted: false,
            closing: true,
            no_tabs_remaining: noTabsRemaining
          },
          4000,
          { 'X-GH-Caller-Tier': 'map-tab' }
        ).finally(() => {
          notifyNextPrimary();
        });
      } else if (wasPrimary) {
        notifyNextPrimary();
      }
    } else if (wasPrimary) {
      notifyNextPrimary();
    }
  });

  if (isFirstTab && !lastStatus) {
    refreshStatusQuietly().finally(() => ensurePolling());
  } else {
    ensurePolling();
  }
});

let nonForceReinjectPromise = null;

async function tabHasLiveBridge(tabId) {
  try {
    const results = await EXT.scripting.executeScript({
      target: { tabId },
      func: () => {
        const alive = Boolean(
          window.__gh_bridge_alive &&
          typeof chrome !== 'undefined' &&
          chrome.runtime &&
          chrome.runtime.id &&
          window.__gh_bridge_runtime_id === chrome.runtime.id
        );
        if (alive && typeof window.__gh_bridge_reconnect_now === 'function') {
          try {
            window.__gh_bridge_reconnect_now(true);
          } catch (e) {}
        }
        return alive;
      }
    });
    return Boolean(results && results[0] && results[0].result === true);
  } catch (e) {
    return false;
  }
}

function reinjectOpenMapTabs(opts = {}) {
  const forceAll = Boolean(opts && opts.forceAll);
  if (!forceAll && nonForceReinjectPromise) {
    return nonForceReinjectPromise;
  }
  const run = new Promise((resolve) => {
    try {
      if (
        typeof chrome === 'undefined' ||
        !chrome.tabs ||
        typeof chrome.tabs.query !== 'function' ||
        !EXT.scripting ||
        typeof EXT.scripting.executeScript !== 'function'
      ) {
        resolve({ ok: false, injected: 0, reconnected: 0 });
        return;
      }
      const connectedTabIds = new Set();
      for (const p of ports) {
        if (p && p.sender && p.sender.tab && typeof p.sender.tab.id === 'number') {
          connectedTabIds.add(p.sender.tab.id);
        }
      }
      chrome.tabs.query({ url: GHMapProviders.ALL_TAB_QUERY_URLS }, (tabs) => {
        void chrome.runtime.lastError;
        const targets = Array.isArray(tabs)
          ? tabs.filter(
              (t) =>
                t &&
                typeof t.id === 'number' &&
                typeof t.url === 'string' &&
                GHMapProviders.isSupportedMapUrl(t.url) &&
                (forceAll || !connectedTabIds.has(t.id))
            )
          : [];
        if (targets.length === 0) {
          resolve({ ok: true, injected: 0, reconnected: 0 });
          return;
        }
        let injected = 0;
        let reconnected = 0;
        Promise.all(
          targets.map(async (tab) => {
            try {
              if (!forceAll && (await tabHasLiveBridge(tab.id))) {
                reconnected += 1;
                return;
              }
              await EXT.scripting.executeScript({
                target: { tabId: tab.id },
                files: ['content_bridge.js', 'i18n_bridge.js']
              });
              await EXT.scripting.executeScript({
                target: { tabId: tab.id },
                world: 'MAIN',
                files: ['i18n.js', 'local_sync_bridge.js', 'coord_transform.js', 'provider_runtime.js', 'page_main.js']
              });
              injected += 1;
            } catch (e) {}
          })
        ).then(() => resolve({ ok: true, injected, reconnected }));
      });
    } catch (e) {
      resolve({ ok: false, injected: 0, reconnected: 0 });
    }
  });
  if (!forceAll) {
    nonForceReinjectPromise = run;
    run.finally(() => {
      if (nonForceReinjectPromise === run) {
        nonForceReinjectPromise = null;
      }
    });
  }
  return run;
}

function forwardCommandToMapTab(cmdType, payload = {}, broadcastAll = false, opts = {}) {
  return new Promise(async (resolve) => {
    if (ports.size === 0) {
      await reinjectOpenMapTabs();
      if (ports.size === 0) {
        await sleep(220);
      }
    }
    const requiredProviders = opts && Array.isArray(opts.requiredProviders) && opts.requiredProviders.length > 0
      ? opts.requiredProviders
      : null;
    const preferredProvider = opts && typeof opts.preferredProvider === 'string' && opts.preferredProvider.trim()
      ? opts.preferredProvider.trim().toLowerCase()
      : activeMapProvider();

    const allPorts = Array.from(ports);
    const activePorts = requiredProviders
      ? allPorts.filter((p) => {
          const url = p && p.sender && p.sender.tab && p.sender.tab.url;
          return requiredProviders.includes(GHMapProviders.detectProviderFromUrl(url));
        })
      : allPorts;
    if (activePorts.length === 0) {
      resolve({
        ok: false,
        noTab: true,
        error: requiredProviders
          ? 'No HoYoLAB / Miyoushe Map tab connected'
          : 'No supported Map tab connected'
      });
      return;
    }

    const envelope = {
      kind: 'SERVER_EVENT',
      data: {
        ...payload,
        type: cmdType,
        _local_cmd: true
      }
    };

    if (broadcastAll) {
      let sent = 0;
      for (const port of activePorts) {
        try {
          port.postMessage(envelope);
          sent += 1;
        } catch (e) {
          ports.delete(port);
        }
      }
      resolve(sent > 0 ? { ok: true, count: sent } : { ok: false, noTab: true, error: 'No HoYoLAB Map tab connected' });
      return;
    }

    const pickAndSend = (preferredTabId) => {
      let chosen = null;
      if (typeof preferredTabId === 'number') {
        chosen = activePorts.find((p) => p && p.sender && p.sender.tab && p.sender.tab.id === preferredTabId) || null;
      }
      if (!chosen && preferredProvider) {
        chosen = activePorts.find((p) => {
          const url = p && p.sender && p.sender.tab && p.sender.tab.url;
          return GHMapProviders.detectProviderFromUrl(url) === preferredProvider;
        }) || null;
      }
      if (!chosen) {
        chosen = activePorts.find((p) => p && p.sender && p.sender.tab && p.sender.tab.active) || activePorts[activePorts.length - 1];
      }
      if (!chosen) {
        resolve({ ok: false, noTab: true, error: 'No HoYoLAB Map tab connected' });
        return;
      }
      try {
        chosen.postMessage(envelope);
        const tabId = (chosen.sender && chosen.sender.tab && typeof chosen.sender.tab.id === 'number')
          ? chosen.sender.tab.id
          : null;
        resolve({ ok: true, tabId });
      } catch (e) {
        ports.delete(chosen);
        resolve({ ok: false, noTab: true, error: (e && e.message) ? e.message : 'Failed to post to map tab' });
      }
    };

    try {
      chrome.tabs.query({ url: GHMapProviders.ALL_TAB_QUERY_URLS }, (tabs) => {
        try {
          void chrome.runtime.lastError;
          const filtered = Array.isArray(tabs)
            ? tabs.filter((t) => {
                if (!t || typeof t.url !== 'string') return false;
                const p = GHMapProviders.detectProviderFromUrl(t.url);
                if (!p) return false;
                return !requiredProviders || requiredProviders.includes(p);
              })
            : [];
          const activeMapTab =
            (preferredProvider && filtered.find((t) => t.active && GHMapProviders.detectProviderFromUrl(t.url) === preferredProvider)) ||
            (preferredProvider && filtered.find((t) => t.id === primaryMapTabId && GHMapProviders.detectProviderFromUrl(t.url) === preferredProvider)) ||
            (preferredProvider && filtered.find((t) => GHMapProviders.detectProviderFromUrl(t.url) === preferredProvider)) ||
            filtered.find((t) => t.active) ||
            filtered.find((t) => typeof t.id === 'number' && t.id === primaryMapTabId) ||
            filtered[0] ||
            null;
          pickAndSend(activeMapTab && typeof activeMapTab.id === 'number' ? activeMapTab.id : null);
        } catch (e) {
          pickAndSend(null);
        }
      });
    } catch (e) {
      pickAndSend(null);
    }
  });
}

function getSanitizedExtensionInfo(extra = {}) {
  let extVersion = '5.17.0';
  try {
    const manifest = chrome.runtime && typeof chrome.runtime.getManifest === 'function'
      ? chrome.runtime.getManifest()
      : null;
    if (manifest && manifest.version) {
      extVersion = String(manifest.version);
    }
  } catch (e) {}

  let browserFamily = 'Chromium';
  try {
    const ua = (typeof navigator !== 'undefined' && navigator.userAgent) ? String(navigator.userAgent) : '';
    const ff = ua.match(/Firefox\/(\d+)/);
    const edg = ua.match(/Edg\/(\d+)/);
    const opr = ua.match(/OPR\/(\d+)/);
    const coc = ua.match(/coc_coc_browser\/(\d+)/i);
    const viv = ua.match(/Vivaldi\/(\d+)/);
    const hasBrave = typeof navigator !== 'undefined' && Boolean(navigator.brave);
    const chr = ua.match(/Chrome\/(\d+)/);
    if (ff) browserFamily = `Firefox ${ff[1]}`;
    else if (edg) browserFamily = `Edge ${edg[1]}`;
    else if (opr) browserFamily = `Opera ${opr[1]}`;
    else if (coc) browserFamily = `CocCoc ${coc[1]}`;
    else if (viv) browserFamily = `Vivaldi ${viv[1]}`;
    else if (hasBrave) browserFamily = chr ? `Brave ${chr[1]}` : 'Brave';
    else if (chr) browserFamily = `Chrome/Chromium ${chr[1]}`;
  } catch (e) {}

  return {
    extension_version: extVersion,
    browser_family: browserFamily,
    connected_map_tabs: ports.size,
    compact_ui_enabled: Boolean(extra.compact_ui_enabled),
    lang: typeof extra.lang === 'string' && extra.lang ? extra.lang : 'vi'
  };
}

function captureHoYoLABMapViewport() {
  return new Promise((resolve) => {
    try {
      if (
        typeof chrome === 'undefined' ||
        !chrome.tabs ||
        typeof chrome.tabs.query !== 'function' ||
        typeof chrome.tabs.captureVisibleTab !== 'function'
      ) {
        resolve({ ok: false, reason: 'capture_api_unavailable' });
        return;
      }

      chrome.tabs.query({ active: true, url: GHMapProviders.ALL_TAB_QUERY_URLS }, (tabs) => {
        const qErr = chrome.runtime && chrome.runtime.lastError;
        if (qErr) {
          resolve({ ok: false, reason: 'tab_query_error' });
          return;
        }
        const candidates = Array.isArray(tabs)
          ? tabs.filter(
              (t) =>
                t &&
                typeof t.id === 'number' &&
                typeof t.windowId === 'number' &&
                typeof t.url === 'string' &&
                GHMapProviders.isSupportedMapUrl(t.url)
            )
          : [];
        if (candidates.length === 0) {
          resolve({ ok: false, reason: 'no_active_map_tab' });
          return;
        }

        const pickTab = async () => {
          const activeProv = (lastStatus && typeof lastStatus.active_map_provider === 'string' && lastStatus.active_map_provider.trim())
            ? lastStatus.active_map_provider.trim().toLowerCase()
            : null;
          const orderedCandidates = activeProv
            ? [
                ...candidates.filter((t) => GHMapProviders.detectProviderFromUrl(t.url) === activeProv),
                ...candidates.filter((t) => GHMapProviders.detectProviderFromUrl(t.url) !== activeProv)
              ]
            : candidates;
          let chosen = orderedCandidates[0];
          for (const t of orderedCandidates) {
            try {
              const win = await new Promise((resWin) => {
                chrome.windows.get(t.windowId, (w) => {
                  void (chrome.runtime && chrome.runtime.lastError);
                  resWin(w || null);
                });
              });
              if (win && win.focused && win.state !== 'minimized') {
                chosen = t;
                break;
              }
            } catch (e) {}
          }

          const targetWin = await new Promise((resWin) => {
            chrome.windows.get(chosen.windowId, (w) => {
              void (chrome.runtime && chrome.runtime.lastError);
              resWin(w || null);
            });
          });
          if (!targetWin || targetWin.state === 'minimized') {
            resolve({ ok: false, reason: 'window_minimized' });
            return;
          }

          const chosenProvider = GHMapProviders.detectProviderFromUrl(chosen.url) || 'hoyolab';
          const privacyCss = GHMapProviders.getPrivacyMaskCss(chosenProvider);

          const applyPrivacyMask = async () => {
            if (!EXT.scripting || typeof EXT.scripting.executeScript !== 'function') return false;
            try {
              await EXT.scripting.executeScript({
                target: { tabId: chosen.id },
                args: [privacyCss],
                func: (cssText) => {
                  const old = document.getElementById('gh-diag-privacy-mask');
                  if (old) old.remove();
                  const st = document.createElement('style');
                  st.id = 'gh-diag-privacy-mask';
                  st.textContent = cssText;
                  (document.head || document.documentElement).appendChild(st);
                  return new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
                }
              });
              return true;
            } catch (e) {
              return false;
            }
          };

          const removePrivacyMask = async () => {
            if (!EXT.scripting || typeof EXT.scripting.executeScript !== 'function') return;
            try {
              await EXT.scripting.executeScript({
                target: { tabId: chosen.id },
                func: () => {
                  const el = document.getElementById('gh-diag-privacy-mask');
                  if (el) el.remove();
                }
              });
            } catch (e) {}
          };

          const isChosenTabStillActive = () => new Promise((resTab) => {
            try {
              chrome.tabs.query({ active: true, windowId: chosen.windowId }, (activeTabs) => {
                void (chrome.runtime && chrome.runtime.lastError);
                const t = Array.isArray(activeTabs) ? activeTabs[0] : null;
                resTab(Boolean(
                  t &&
                  t.id === chosen.id &&
                  typeof t.url === 'string' &&
                  GHMapProviders.isSupportedMapUrl(t.url)
                ));
              });
            } catch (_) {
              resTab(false);
            }
          });

          const maskApplied = await applyPrivacyMask();
          if (!maskApplied) {
            await removePrivacyMask();
            resolve({ ok: false, reason: 'privacy_mask_failed' });
            return;
          }
          try {
            if (!(await isChosenTabStillActive())) {
              resolve({ ok: false, reason: 'active_tab_changed' });
              return;
            }
            const dataUrl = await new Promise((resCap) => {
              chrome.tabs.captureVisibleTab(chosen.windowId, { format: 'png' }, (url) => {
                const capErr = chrome.runtime && chrome.runtime.lastError;
                if (capErr || !url || typeof url !== 'string' || !url.startsWith('data:image/png;base64,')) {
                  resCap(null);
                  return;
                }
                resCap(url);
              });
            });
            if (!(await isChosenTabStillActive())) {
              resolve({ ok: false, reason: 'active_tab_changed' });
              return;
            }
            if (dataUrl) {
              resolve({ ok: true, dataUrl });
            } else {
              resolve({ ok: false, reason: 'capture_failed' });
            }
          } finally {
            await removePrivacyMask();
          }
        };

        pickTab().catch(() => resolve({ ok: false, reason: 'capture_exception' }));
      });
    } catch (e) {
      resolve({ ok: false, reason: 'capture_exception' });
    }
  });
}

async function attachHoYoLABViewportToBundle(folderName) {
  if (!folderName || typeof folderName !== 'string' || !folderName.startsWith('diag_')) {
    return { ok: false, skipped: true };
  }
  const cap = await captureHoYoLABMapViewport();
  if (!cap || !cap.ok || !cap.dataUrl) {
    return { ok: false, reason: (cap && cap.reason) || 'capture_skipped' };
  }
  return fetchApi(
    '/attach_diagnostic_browser',
    'POST',
    { folder_name: folderName, png_base64: cap.dataUrl },
    25000
  );
}

chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  if (!msg || typeof msg !== 'object') return false;
  const trustedExt = isTrustedExtensionPageSender(sender);

  if (msg.kind === 'GH_GV_CLOSE_MANAGED_TAB') {
    if (!trustedExt) {
      sendResponse({ ok: false, error: 'Forbidden' });
      return false;
    }
    closeGuideVideoPlayerNow();
    sendResponse({ ok: true });
    return false;
  }

  if (msg.kind === 'GH_GV_PENDING_ENABLE') {
    if (!trustedExt) {
      sendResponse({ ok: false, error: 'Forbidden' });
      return false;
    }
    setPendingGuideVideoEnable(120000);
    sendResponse({ ok: true });
    return false;
  }

  if (msg.kind === 'GH_GV_CLEAR_PENDING_ENABLE') {
    if (!trustedExt) {
      sendResponse({ ok: false, error: 'Forbidden' });
      return false;
    }
    setPendingGuideVideoEnable(0);
    sendResponse({ ok: true });
    return false;
  }

  if (msg.kind === 'GH_VF_SYNC') {
    if (!trustedExt) {
      sendResponse({ ok: false, error: 'Forbidden' });
      return false;
    }
    if (typeof msg.enabled === 'boolean') {
      setVideoFollowEnabled(msg.enabled);
    }
    sendResponse({ ok: true, enabled: videoFollowEnabled });
    return false;
  }

  if (msg.kind === 'GH_VF_GET_TABS') {
    if (!trustedExt) {
      sendResponse({ ok: false, error: 'Forbidden' });
      return false;
    }
    listVideoFollowTabs()
      .then((info) => sendResponse({ ok: true, enabled: videoFollowEnabled, ...info }))
      .catch(() => sendResponse({ ok: false, enabled: videoFollowEnabled, tabs: [] }));
    return true;
  }

  if (msg.kind === 'GH_VF_PIN_TAB') {
    if (!trustedExt) {
      sendResponse({ ok: false, error: 'Forbidden' });
      return false;
    }
    const nextPin = typeof msg.tabId === 'number' && msg.tabId > 0 ? msg.tabId : null;
    pinnedVideoFollowTabId = nextPin;
    if (nextPin !== null) {
      deprioritizedVideoTabs.delete(nextPin);
      if (autoPausedVideoFollowTabId !== nextPin) autoPausedVideoFollowTabId = null;
      if (verifiedVideoFollowTabId !== nextPin) verifiedVideoFollowTabId = null;
    }
    persistVideoFollowSession();
    syncVideoFollowTabs()
      .then(() => listVideoFollowTabs())
      .then((info) => sendResponse({ ok: true, enabled: videoFollowEnabled, ...info }))
      .catch(() => sendResponse({ ok: false, enabled: videoFollowEnabled, tabs: [] }));
    return true;
  }

  if (msg.kind === 'GH_VF_PROBE_MISS') {
    if (!isVideoFollowSender(sender)) {
      sendResponse({ ok: false, error: 'Forbidden' });
      return false;
    }
    const tid = sender.tab.id;
    if (
      videoFollowEnabled &&
      tid === activeVideoFollowTabId &&
      tid !== pinnedVideoFollowTabId &&
      tid !== verifiedVideoFollowTabId &&
      tid !== autoPausedVideoFollowTabId
    ) {
      deprioritizedVideoTabs.set(tid, Date.now() + VF_DEPRIORITIZE_MS);
      syncVideoFollowTabs();
    }
    sendResponse({ ok: true });
    return false;
  }

  if (msg.kind === 'GH_VF_FROZEN') {
    if (!isVideoFollowSender(sender)) {
      sendResponse({ ok: false, error: 'Forbidden' });
      return false;
    }
    const tid = sender.tab.id;
    if (tid === activeVideoFollowTabId) {
      frozenVideoFollowTabId = msg.frozen ? tid : (frozenVideoFollowTabId === tid ? null : frozenVideoFollowTabId);
    }
    sendResponse({ ok: true });
    return false;
  }

  if (msg.kind === 'GH_VF_TELEMETRY') {
    if (!isVideoFollowSender(sender)) {
      sendResponse({ ok: false, error: 'Forbidden' });
      return false;
    }
    if (videoOverlayEnabled && sender.tab.id === videoOverlayTabId && msg.telemetry && typeof msg.telemetry === 'object') {
      const safeTel = sanitizeVfTelemetry(msg.telemetry, sender.tab.id);
      if (safeTel) sendVfWsTelemetry(safeTel);
    }
    sendResponse({ ok: true });
    return false;
  }

  if (msg.kind === 'GH_VF_TOGGLE_OVERLAY') {
    if (!trustedExt) {
      sendResponse({ ok: false, error: 'Forbidden' });
      return false;
    }
    const want = typeof msg.enabled === 'boolean' ? msg.enabled : !videoOverlayEnabled;
    const preStreamId = typeof msg.streamId === 'string' && msg.streamId.length > 0 ? msg.streamId : null;
    (want ? enableVideoOverlay(msg.tabId || null, preStreamId) : disableVideoOverlay(true))
      .then((res) => sendResponse(res))
      .catch((e) => sendResponse({ ok: false, enabled: videoOverlayEnabled, error: String(e && e.message ? e.message : e) }));
    return true;
  }

  if (msg.kind === 'GH_VF_FRAME') {
    if (!isVideoFollowSender(sender)) {
      sendResponse({ ok: false, error: 'Forbidden' });
      return false;
    }
    if (!videoFollowEnabled) {
      sendResponse({ ok: true, enabled: false, action: 'none', state: 'idle' });
      return false;
    }
    if (activeVideoFollowTabId !== null && sender.tab.id !== activeVideoFollowTabId) {
      stopVideoFollowTab(sender.tab.id);
      sendResponse({ ok: true, enabled: false, action: 'none', state: 'idle' });
      return false;
    }
    forwardVideoFollowFrame(sender.tab.id, msg)
      .then((data) => sendResponse(data || { ok: false, enabled: videoFollowEnabled, action: 'none' }))
      .catch(() => sendResponse({ ok: false, enabled: videoFollowEnabled, action: 'none' }));
    return true;
  }

  if (msg.kind === 'GET_BROWSER_INSTANCE_ID') {
    if (!trustedExt) {
      sendResponse({ ok: false, error: 'Forbidden' });
      return false;
    }
    sendResponse({ ok: true, browserInstanceId: BROWSER_INSTANCE_ID });
    return false;
  }

  if (msg.kind === 'GET_I18N_BUNDLES') {
    loadI18nBundlesInSw().then((bundles) => {
      sendResponse({ ok: true, bundles });
    });
    return true;
  }

  if (msg.kind === 'API_REQUEST') {
    const path = typeof msg.path === 'string' ? msg.path : '';
    if (!path.startsWith('/')) {
      sendResponse({ ok: false, status: 0, data: null, error: 'Invalid API path' });
      return false;
    }
    const method = String(msg.method || 'GET').toUpperCase();
    if (!trustedExt && !isAllowedMapTabApiRequest(path, method, msg.body)) {
      sendResponse({ ok: false, status: 403, data: null, error: 'Forbidden API route from web tab' });
      return false;
    }
    let requestBody = msg.body;
    const senderTab = (sender && sender.tab) ? sender.tab : null;
    const senderTabId = (senderTab && typeof senderTab.id === 'number') ? senderTab.id : null;
    const senderActive = Boolean(senderTab && senderTab.active);

    if (!trustedExt) {
      if (senderTabId !== null && !getConnectedPortForTab(senderTabId)) {
        reinjectOpenMapTabs();
      }
      if (
        path === '/plan_tsp_route' &&
        requestBody &&
        typeof requestBody === 'object' &&
        Array.isArray(requestBody.pins) &&
        requestBody.pins.length > 1000
      ) {
        sendResponse({ ok: false, status: 400, data: null, error: 'Too many pins for /plan_tsp_route (max 1000)' });
        return false;
      }

      const primaryId = resolvePrimaryMapTabId();
      if (senderTabId !== null) {
        const isSecondaryInactive = ports.size > 1 && primaryId !== null && senderTabId !== primaryId && !senderActive;
        if (
          isSecondaryInactive &&
          (
            path === '/open_diagnostics' ||
            path === '/save_diagnostic_note' ||
            path === '/plan_tsp_route' ||
            path === '/cross_map_export' ||
            path === '/nav_command' ||
            (path === '/route' && method === 'POST')
          )
        ) {
          sendResponse({ ok: false, status: 403, data: null, error: 'Secondary inactive map tab cannot execute this action' });
          return false;
        }
        const isLocalSyncAck =
          path === '/local_sync' &&
          method === 'POST' &&
          requestBody &&
          typeof requestBody === 'object' &&
          requestBody.action === 'ack_flush_batch';
        if (path === '/nav_command' && (senderActive || primaryId === null || senderTabId === primaryId)) {
          setPrimaryMapTab(senderTabId, false);
        } else if (
          ports.size > 1 &&
          (
            path === '/nearby_pins' ||
            path === '/lan_pins' ||
            path === '/report_state' ||
            (path === '/local_sync' && method === 'POST' && !isLocalSyncAck)
          ) &&
          primaryId !== null &&
          senderTabId !== primaryId
        ) {
          sendResponse({ ok: true, status: 200, data: { ok: true, ignored_secondary_tab: true } });
          return false;
        }

        if (
          path === '/tab_visibility' ||
          path === '/nearby_pins' ||
          path === '/lan_pins' ||
          path === '/report_state' ||
          (path === '/local_sync' && method === 'POST') ||
          path === '/nav_command' ||
          (path === '/route' && method === 'POST')
        ) {
          const authTabId = getAuthoritativeTabId(senderTabId);
          const authProvider = (typeof senderTab.url === 'string' && GHMapProviders.detectProviderFromUrl(senderTab.url)) || 'hoyolab';
          const senderFocused =
            senderActive && (focusedWindowId === null || senderTab.windowId === focusedWindowId);
          const cloned = (requestBody && typeof requestBody === 'object' && !Array.isArray(requestBody))
            ? { ...requestBody }
            : {};
          if (authTabId) cloned.tab_id = authTabId;
          cloned.provider_id = authProvider;
          if (path === '/local_sync') cloned.provider = authProvider;
          if (!senderActive || !senderFocused) {
            if ('visible' in cloned || path === '/tab_visibility') cloned.visible = senderActive;
            cloned.tab_visible = senderActive;
            cloned.focused = false;
            cloned.tab_focused = false;
            cloned.user_initiated = false;
            if (path === '/nav_command') cloned.auto_switch = false;
            if (path === '/tab_visibility') cloned.interacted = false;
          }
          requestBody = cloned;
        }
      }
    }
    const routeAction = (
      path === '/route' &&
      requestBody &&
      typeof requestBody === 'object' &&
      typeof requestBody.action === 'string'
    )
      ? requestBody.action.trim().toLowerCase()
      : '';
    const timeoutMs = (
      path.startsWith('/cross_map_import_preview') ||
      routeAction === 'community_download' ||
      routeAction === 'community_catalog' ||
      routeAction === 'import_multi'
    )
      ? 120000
      : (path.startsWith('/cross_map_export')
          ? 60000
          : (routeAction === 'build_from_pins'
              ? 30000
              : ((path.startsWith('/trigger_diagnostic') || path.startsWith('/attach_diagnostic_browser'))
                  ? 25000
                  : (path.startsWith('/app_update') || path.startsWith('/cross_map_import_history') || path.startsWith('/wish_url') ? 25000 : 12000))));
    const extraHeaders = trustedExt ? null : { 'X-GH-Caller-Tier': 'map-tab' };
    fetchApi(path, method, requestBody, timeoutMs, extraHeaders).then((result) => {
      sendResponse(result);
      if (!trustedExt && path === '/route' && method === 'GET' && pendingRouteDrawerHint) {
        if (Date.now() - pendingRouteDrawerHint.ts > ROUTE_DRAWER_HINT_TTL_MS) {
          pendingRouteDrawerHint = null;
        } else if (result && result.ok && result.data && result.data.active) {
          const hint = pendingRouteDrawerHint;
          pendingRouteDrawerHint = null;
          const targetPort = (senderTabId !== null ? getConnectedPortForTab(senderTabId) : null)
            || Array.from(ports)[0]
            || null;
          if (targetPort) {
            try {
              targetPort.postMessage({
                kind: 'SERVER_EVENT',
                data: {
                  ...hint.payload,
                  type: 'GH_CMD_ROUTE_IMPORT',
                  _local_cmd: true
                }
              });
            } catch (e) {}
          }
        }
      }
    });
    return true;
  }

  if (msg.kind === 'PAIMON_CACHE_STATUS') {
    const trustedPaimon = isTrustedPaimonImportSender(sender);
    if (!trustedExt && !trustedPaimon) {
      sendResponse({ ok: false, error: 'Forbidden' });
      return false;
    }
    const serverHint = typeof msg.serverHint === 'string' ? msg.serverHint : 'auto';
    fetchApi('/wish_url', 'POST', { action: 'status', server_hint: serverHint }, 8000).then((res) => {
      if (!res || res.status === 0) {
        sendResponse({ ok: false, engineOffline: true, game_found: false, cache_found: false });
        return;
      }
      const d = (res.data && typeof res.data === 'object') ? res.data : {};
      sendResponse({
        ok: Boolean(res.ok && d.ok),
        engineOffline: false,
        game_found: Boolean(d.game_found),
        cache_found: Boolean(d.cache_found),
        cache_age_secs: typeof d.cache_age_secs === 'number' ? d.cache_age_secs : null,
        edition: typeof d.edition === 'string' ? d.edition : null,
        game_running: Boolean(d.game_running)
      });
    });
    return true;
  }

  if (msg.kind === 'PAIMON_ONE_TAP_IMPORT') {
    const trustedPaimon = isTrustedPaimonImportSender(sender);
    if (!trustedExt && !trustedPaimon) {
      sendResponse({ ok: false, error: 'Forbidden' });
      return false;
    }
    const fromInPage = !trustedExt && trustedPaimon;
    const preferredTabId = fromInPage && sender.tab && typeof sender.tab.id === 'number' ? sender.tab.id : null;
    const serverHint = typeof msg.serverHint === 'string' ? msg.serverHint : 'auto';
    const autoSave = Boolean(msg.autoSave);

    (async () => {
      const extRes = await fetchApi('/wish_url', 'POST', { action: 'extract', server_hint: serverHint }, 25000);
      if (!extRes || extRes.status === 0) {
        return { ok: false, engineOffline: true, error_code: 'engine_offline' };
      }
      const d = (extRes.data && typeof extRes.data === 'object') ? extRes.data : {};
      if (!extRes.ok || !d.ok || typeof d.url !== 'string' || !d.url.startsWith('https://')) {
        return {
          ok: false,
          error_code: typeof d.error_code === 'string' ? d.error_code : 'no_wish_url',
          game_running: Boolean(d.game_running),
          cache_found: Boolean(d.cache_found),
          cache_age_secs: typeof d.cache_age_secs === 'number' ? d.cache_age_secs : null
        };
      }

      const wishUrl = d.url;
      const targetServer = typeof d.paimon_server === 'string' && d.paimon_server ? d.paimon_server : 'Asia';

      const tab = await findOrOpenPaimonTab(PAIMON_IMPORT_URL, preferredTabId);
      if (!tab || typeof tab.id !== 'number') {
        return { ok: false, error_code: 'tab_open_failed' };
      }
      const loadedTab = await waitForTabComplete(tab.id, 15000);
      const finalUrl = (loadedTab && loadedTab.url) || tab.url || '';
      if (!isPaimonImportUrl(finalUrl)) {
        return { ok: false, error_code: 'unexpected_tab_url' };
      }

      const execTarget = { tabId: tab.id, frameIds: [0] };
      const results = await EXT.scripting.executeScript({
        target: execTarget,
        world: 'ISOLATED',
        func: automatePaimonImportOnPage,
        args: [wishUrl, targetServer, autoSave, 'https://paimon.moe']
      });
      const out = results && results[0] && results[0].result;
      if (!out || !out.ok) {
        return {
          ok: false,
          error_code: (out && out.error_code) || 'page_automate_failed',
          paimon_server: targetServer
        };
      }
      return {
        ok: true,
        stage: out.stage || 'importing',
        paimon_server: targetServer,
        auto_save: autoSave,
        tabId: tab.id
      };
    })().then(sendResponse).catch((err) => {
      sendResponse({ ok: false, error: (err && err.message) || 'Paimon import failed', error_code: 'internal_error' });
    });
    return true;
  }

  if (!trustedExt) {
    sendResponse({ ok: false, error: 'Forbidden message from web tab' });
    return false;
  }

  if (msg.kind === 'PAIMON_COPY_WISH_URL') {
    const serverHint = typeof msg.serverHint === 'string' ? msg.serverHint : 'auto';
    fetchApi('/wish_url', 'POST', { action: 'extract', server_hint: serverHint }, 25000).then((res) => {
      if (!res || res.status === 0) {
        sendResponse({ ok: false, engineOffline: true, error_code: 'engine_offline' });
        return;
      }
      const d = (res.data && typeof res.data === 'object') ? res.data : {};
      if (!res.ok || !d.ok || typeof d.url !== 'string') {
        sendResponse({
          ok: false,
          error_code: typeof d.error_code === 'string' ? d.error_code : 'no_wish_url',
          game_running: Boolean(d.game_running),
          cache_found: Boolean(d.cache_found),
          cache_age_secs: typeof d.cache_age_secs === 'number' ? d.cache_age_secs : null
        });
        return;
      }
      sendResponse({
        ok: true,
        url: d.url,
        region: typeof d.region === 'string' ? d.region : null,
        paimon_server: typeof d.paimon_server === 'string' ? d.paimon_server : 'Asia',
        cache_age_secs: typeof d.cache_age_secs === 'number' ? d.cache_age_secs : null,
        game_running: Boolean(d.game_running)
      });
    });
    return true;
  }

  if (msg.kind === 'OPEN_PAIMON_PAGE') {
    const reqPath = typeof msg.path === 'string' ? msg.path.trim() : '/wish';
    const safePath = PAIMON_ALLOWED_PATHS.has(reqPath) ? reqPath : '/wish';
    const targetUrl = `https://paimon.moe${safePath}`;
    findOrOpenPaimonTab(targetUrl, null).then((tab) => {
      sendResponse(tab && typeof tab.id === 'number' ? { ok: true, tabId: tab.id } : { ok: false });
    }).catch((err) => {
      sendResponse({ ok: false, error: (err && err.message) || 'Failed to open Paimon.moe' });
    });
    return true;
  }

  if (msg.kind === 'TRIGGER_DIAGNOSTIC_FLOW') {
    (async () => {
      const includeBrowser = msg.includeBrowserCapture !== false;
      const cap = includeBrowser
        ? await captureHoYoLABMapViewport()
        : { ok: false, reason: 'disabled_by_user' };
      const extInfo = getSanitizedExtensionInfo({
        compact_ui_enabled: Boolean(msg.compactUiEnabled),
        lang: msg.lang
      });
      const payload = {
        source: 'extension_popup',
        note: typeof msg.note === 'string' ? msg.note : '',
        category: typeof msg.category === 'string' ? msg.category : '',
        extension_info: extInfo
      };
      if (cap && cap.ok && cap.dataUrl) {
        payload.browser_png_base64 = cap.dataUrl;
      }
      const res = await fetchApi('/trigger_diagnostic', 'POST', payload, 25000);
      return {
        ...res,
        browserCaptured: Boolean(cap && cap.ok),
        browserCaptureSkippedReason: (cap && !cap.ok) ? (cap.reason || null) : null
      };
    })().then(sendResponse);
    return true;
  }

  if (msg.kind === 'GH_CMD_PLAN_TSP') {
    forwardCommandToMapTab('GH_CMD_PLAN_TSP', msg.payload || {}, false).then(sendResponse);
    return true;
  }

  if (msg.kind === 'GH_CMD_CLEAR_TSP') {
    forwardCommandToMapTab('GH_CMD_CLEAR_TSP', msg.payload || {}, true).then(sendResponse);
    return true;
  }

  if (msg.kind === 'GH_CMD_EXPORT_PINS') {
    const targetFormat = typeof msg.targetFormat === 'string' ? msg.targetFormat : 'canonical';
    forwardCommandToMapTab('GH_CMD_EXPORT_PINS', { targetFormat }, false, { requiredProviders: GHMapProviders.OFFICIAL_PROVIDERS }).then(sendResponse);
    return true;
  }

  if (msg.kind === 'OPEN_IMPORTER_TAB') {
    const targetUrl = chrome.runtime.getURL('importer.html');
    chrome.tabs.query({ url: targetUrl }, (tabs) => {
      void chrome.runtime.lastError;
      const existing = Array.isArray(tabs) && tabs.length > 0 ? tabs[0] : null;
      if (existing && typeof existing.id === 'number') {
        chrome.windows.update(existing.windowId, { focused: true }, () => {
          void chrome.runtime.lastError;
          chrome.tabs.update(existing.id, { active: true }, () => {
            const err = chrome.runtime.lastError;
            sendResponse(err ? { ok: false, error: err.message } : { ok: true, tabId: existing.id, created: false });
          });
        });
      } else {
        chrome.tabs.create({ url: targetUrl, active: true }, (created) => {
          const err = chrome.runtime.lastError;
          sendResponse(err ? { ok: false, error: err.message } : { ok: true, tabId: created ? created.id : null, created: true });
        });
      }
    });
    return true;
  }

  if (msg.kind === 'OPEN_ROUTE_HUB') {
    const targetUrl = chrome.runtime.getURL('routes.html');
    chrome.tabs.query({ url: targetUrl }, (tabs) => {
      void chrome.runtime.lastError;
      const existing = Array.isArray(tabs) && tabs.length > 0 ? tabs[0] : null;
      if (existing && typeof existing.id === 'number') {
        chrome.windows.update(existing.windowId, { focused: true }, () => {
          void chrome.runtime.lastError;
          chrome.tabs.update(existing.id, { active: true }, () => {
            const err = chrome.runtime.lastError;
            sendResponse(err ? { ok: false, error: err.message } : { ok: true, tabId: existing.id, created: false });
          });
        });
      } else {
        chrome.tabs.create({ url: targetUrl, active: true }, (created) => {
          const err = chrome.runtime.lastError;
          sendResponse(err ? { ok: false, error: err.message } : { ok: true, tabId: created ? created.id : null, created: true });
        });
      }
    });
    return true;
  }

  if (msg.kind === 'READ_MAP_TAB_PINS') {
    (async () => {
      const tab = await findPinSourceTab(msg.provider);
      if (!tab) return { ok: false, noTab: true, pins: [], error: 'No open supported map tab found' };
      if (msg.mode === 'custom') {
        return { ...(await runCustomPins(tab.id, 'current', MAX_ROUTE_PINS)), tabId: tab.id };
      }
      const results = await EXT.scripting.executeScript({
        target: { tabId: tab.id },
        world: 'MAIN',
        args: [MAX_ROUTE_PINS],
        func: async (maxPins) => {
          if (!window.__GH_BRIDGE__ || typeof window.__GH_BRIDGE__.readRoutePins !== 'function') {
            return { ok: false, pins: [], error: 'Map tab bridge not ready — reload the map tab once.' };
          }
          return await window.__GH_BRIDGE__.readRoutePins(maxPins);
        }
      });
      const payload = results && results[0] && results[0].result;
      if (!payload || typeof payload !== 'object') {
        return { ok: false, pins: [], error: 'Empty response from map tab bridge' };
      }
      return { ...payload, tabId: tab.id };
    })().then(sendResponse).catch((err) => {
      sendResponse({ ok: false, pins: [], error: (err && err.message) ? err.message : 'Failed to read pins from map tab' });
    });
    return true;
  }

  if (msg.kind === 'CUSTOM_PINS_SCAN') {
    (async () => {
      const tab = await findPinSourceTab(msg.provider);
      if (!tab) return { ok: false, noTab: true, pins: [], error: 'No open supported map tab found' };
      return { ...(await runCustomPins(tab.id, 'scan', null)), tabId: tab.id };
    })().then(sendResponse).catch((err) => {
      sendResponse({ ok: false, pins: [], error: (err && err.message) ? err.message : 'Failed to read custom pins' });
    });
    return true;
  }

  if (msg.kind === 'CUSTOM_PINS_DETAILS') {
    const refs = (Array.isArray(msg.refs) ? msg.refs : [])
      .map((r) => ({ id: String((r && r.id) || ''), map_id: Number(r && r.map_id) || 0 }))
      .filter((r) => r.id && r.map_id > 0);
    runCustomPins(Number(msg.tabId), 'details', refs).then(sendResponse).catch((err) => {
      sendResponse({ ok: false, error: (err && err.message) ? err.message : 'Failed to read pin details' });
    });
    return true;
  }

  if (msg.kind === 'READ_APPSAMPLE_TAB') {
    (async () => {
      const tabs = await new Promise((res) => {
        chrome.tabs.query({ url: 'https://genshin-impact-map.appsample.com/*' }, (list) => {
          void chrome.runtime.lastError;
          res(Array.isArray(list) ? list : []);
        });
      });
      const tab = tabs.find((t) => t && t.active) || tabs[0];
      if (!tab || typeof tab.id !== 'number') {
        return { ok: false, noTab: true, error: 'No open Appsample tab found' };
      }
      const includeCatalog = Boolean(msg.includeCatalog);
      const checkOnly = Boolean(msg.checkOnly);
      const filterIds = Array.isArray(msg.filterIds)
        ? msg.filterIds
            .map((v) => Number(v))
            .filter((n) => Number.isSafeInteger(n) && n > 0)
            .slice(0, 200000)
        : null;
      const results = await EXT.scripting.executeScript({
        target: { tabId: tab.id },
        world: 'MAIN',
        args: [includeCatalog, checkOnly, filterIds],
        func: async (wantCatalog, wantCheckOnly, rawFilterIds) => {
          const toIntList = (src) => {
            const out = new Set();
            if (!src) return [];
            if (src instanceof Set) {
              for (const v of src) {
                const n = Number(v);
                if (Number.isInteger(n)) out.add(n);
              }
            } else if (Array.isArray(src)) {
              for (const v of src) {
                const n = Number(v);
                if (Number.isInteger(n)) out.add(n);
              }
            } else if (typeof src === 'object') {
              for (const [k, v] of Object.entries(src)) {
                if (v) {
                  const n = Number(k);
                  if (Number.isInteger(n)) out.add(n);
                }
              }
            }
            return Array.from(out);
          };

          const findAppContext = () => {
            const lc = document.querySelector('.leaflet-container');
            if (lc) {
              const fk = Object.keys(lc).find(
                (k) => k.startsWith('__reactFiber$') || k.startsWith('__reactInternalInstance$')
              );
              let node = fk ? lc[fk] : null;
              let depth = 0;
              while (node && depth < 25) {
                const val = node.memoizedProps && node.memoizedProps.value;
                if (val && typeof val === 'object' && val.store && val.catalog) {
                  return val;
                }
                node = node.return;
                depth += 1;
              }
            }

            const candidates = [
              document,
              document.documentElement,
              document.getElementById('__next'),
              document.getElementById('root'),
              document.body,
              ...(document.body ? Array.from(document.body.children).slice(0, 8) : [])
            ].filter(Boolean);
            const roots = [];
            for (const el of candidates) {
              for (const key of Object.keys(el)) {
                if (key.startsWith('__reactContainer$') || key.startsWith('__reactFiber$')) {
                  roots.push(el[key]);
                }
              }
            }
            if (roots.length > 0) {
              const queue = [...roots];
              const visited = new Set();
              let steps = 0;
              while (queue.length > 0 && steps < 8000) {
                const node = queue.shift();
                if (!node || typeof node !== 'object' || visited.has(node)) continue;
                visited.add(node);
                steps += 1;

                const val = node.memoizedProps && node.memoizedProps.value;
                if (val && typeof val === 'object' && val.store && val.catalog) {
                  return val;
                }
                if (node.child) queue.push(node.child);
                if (node.sibling) queue.push(node.sibling);
                if (node.return) queue.push(node.return);
              }
            }
            return null;
          };

          const appCtx = findAppContext();
          let foundIds = [];
          let sourceMode = 'none';
          const catalogAll =
            (appCtx &&
              appCtx.catalog &&
              (appCtx.catalog.allMarkers || appCtx.catalog.officialMarkers || appCtx.catalog.all)) ||
            null;

          if (appCtx && appCtx.store && typeof appCtx.store.getState === 'function') {
            try {
              const st = appCtx.store.getState();
              if (st && st.found) {
                const ids = toIntList(st.found);
                if (ids.length > 0) {
                  foundIds = ids;
                  sourceMode = 'react_fiber';
                }
              }
            } catch (e) {}
          }

          let loggedIn = false;
          let accountId = null;
          try {
            if (
              appCtx &&
              appCtx.progress &&
              appCtx.progress.deps &&
              typeof appCtx.progress.deps.ensureCloud === 'function'
            ) {
              const cloud = await appCtx.progress.deps.ensureCloud();
              const resolveCloudUser = async (cloudObj) => {
                if (cloudObj && typeof cloudObj.currentUser === 'function') {
                  const u = cloudObj.currentUser();
                  return u && u.uid ? u : null;
                }
                if (cloudObj && cloudObj.auth && 'currentUser' in cloudObj.auth) {
                  if (!cloudObj.auth.currentUser && typeof cloudObj.auth.authStateReady === 'function') {
                    try {
                      await Promise.race([
                        cloudObj.auth.authStateReady(),
                        new Promise((r) => setTimeout(r, 3000))
                      ]);
                    } catch (e) {}
                  }
                  const u = cloudObj.auth.currentUser;
                  return u && u.uid ? u : null;
                }
                if (appCtx && appCtx.store && typeof appCtx.store.getState === 'function') {
                  try {
                    const stUser = appCtx.store.getState().user;
                    if (stUser && stUser.uid) return stUser;
                  } catch (e) {}
                }
                return null;
              };
              const user = await resolveCloudUser(cloud);
              if (user && user.uid) {
                loggedIn = true;
                try {
                  const raw = `appsample:${String(user.uid).trim()}`;
                  const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(raw));
                  const hex = Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, '0')).join('');
                  accountId = `appsample:${hex.slice(0, 16)}`;
                } catch (e) {}
                if (foundIds.length === 0 && typeof cloud.loadFound === 'function') {
                  const cloudFound = await cloud.loadFound(user.uid);
                  const ids = toIntList(cloudFound);
                  if (ids.length > 0) {
                    foundIds = ids;
                    sourceMode = 'firebase_cloud';
                  }
                }
              }
            }
          } catch (e) {}

          if (foundIds.length === 0) {
            try {
              const rawLocal = localStorage.getItem('gim-local-markers');
              if (rawLocal) {
                const parsed = JSON.parse(rawLocal);
                const ids = toIntList(parsed && (parsed.found || parsed.ids || parsed));
                if (ids.length > 0) {
                  foundIds = ids;
                  sourceMode = 'local_storage';
                }
              }
            } catch (e) {}
          }

          const catalogReady = Boolean(Array.isArray(catalogAll) && catalogAll.length > 0);
          if (wantCheckOnly) {
            return {
              ok: true,
              loggedIn,
              accountId,
              sourceMode,
              foundCount: foundIds.length,
              foundIds,
              catalogReady
            };
          }

          const foundSet = new Set(foundIds);
          const filterSet = Array.isArray(rawFilterIds)
            ? new Set(rawFilterIds.map((v) => Number(v)).filter((n) => Number.isSafeInteger(n) && n > 0))
            : null;
          const minLevel =
            Number(
              appCtx &&
                appCtx.data &&
                appCtx.data.config &&
                appCtx.data.config.rules &&
                appCtx.data.config.rules.progressMinLevel
            ) || 5;

          const readMarker = (m) => {
            if (!m || typeof m !== 'object') return null;
            const id = Number(m.id);
            if (!Number.isInteger(id)) return null;
            const typeStr = String(m.type || '');
            const level = Number(m.level ?? 0) || 0;
            const include = filterSet
              ? filterSet.has(id) || typeStr === 'o3'
              : wantCatalog
                ? foundSet.has(id) || typeStr === 'o3' || level >= minLevel
                : foundSet.has(id) || typeStr === 'o3';
            if (!include) return null;
            const lng = Number(m.lng !== undefined ? m.lng : m.position ? m.position.x : NaN);
            const lat = Number(m.lat !== undefined ? m.lat : m.position ? m.position.y : NaN);
            if (!Number.isFinite(lng) || !Number.isFinite(lat)) return null;
            const rawMid = Number(m.mapId ?? m.mid ?? m.map_id ?? m.map ?? 2);
            const mid = Number.isInteger(rawMid) && rawMid > 0 ? rawMid : 2;
            let meta = String(m.meta || '');
            if (!meta && m.layer && typeof m.layer === 'object') {
              const gid = Number(m.layer.groupId || 0);
              const fid = Number(m.layer.floorId || 0);
              if (gid > 0 || fid > 0) {
                meta = `l=0|${gid}|${fid}`;
              }
            }
            return { id, type: typeStr, mid, level, lng, lat, meta };
          };

          if (wantCatalog && !filterSet) {
            const colId = [];
            const colType = [];
            const colMid = [];
            const colLevel = [];
            const colLng = [];
            const colLat = [];
            const colMeta = [];
            if (Array.isArray(catalogAll)) {
              for (const m of catalogAll) {
                const row = readMarker(m);
                if (!row) continue;
                colId.push(row.id);
                colType.push(row.type);
                colMid.push(row.mid);
                colLevel.push(row.level);
                colLng.push(row.lng);
                colLat.push(row.lat);
                colMeta.push(row.meta);
              }
            }
            return {
              ok: true,
              loggedIn,
              sourceMode,
              catalogReady,
              foundCount: foundIds.length,
              catalogCount: colId.length,
              foundIds,
              markers: {
                encoding: { delta: [] },
                data: {
                  id: colId,
                  type: colType,
                  mid: colMid,
                  level: colLevel,
                  lng: colLng,
                  lat: colLat,
                  meta: colMeta
                }
              }
            };
          }

          const markers = [];
          if (Array.isArray(catalogAll)) {
            for (const m of catalogAll) {
              const row = readMarker(m);
              if (row) markers.push(row);
            }
          }

          return {
            ok: true,
            loggedIn,
            sourceMode,
            catalogReady,
            foundCount: foundIds.length,
            catalogCount: markers.length,
            foundIds,
            markers
          };
        }
      });
      const payload = results && results[0] && results[0].result;
      if (!payload || !payload.ok) {
        return { ok: false, error: 'Failed to inspect Appsample tab state' };
      }
      return { ...payload, tabId: tab.id };
    })().then(sendResponse).catch((err) => {
      sendResponse({ ok: false, error: (err && err.message) ? err.message : 'Appsample tab read failed' });
    });
    return true;
  }

  if (msg.kind === 'READ_KONGYING_TAB') {
    (async () => {
      const tabs = await new Promise((res) => {
        chrome.tabs.query({ url: ['https://v3.yuanshen.site/*', 'https://yuanshen.site/*'] }, (list) => {
          void chrome.runtime.lastError;
          res(Array.isArray(list) ? list : []);
        });
      });
      const tab = tabs.find((t) => t && t.active) || tabs[0];
      if (!tab || typeof tab.id !== 'number') {
        return { ok: false, noTab: true, error: 'No open Kongying Tavern tab found' };
      }
      const results = await EXT.scripting.executeScript({
        target: { tabId: tab.id },
        world: 'MAIN',
        func: () => {
          const out = new Set();
          const ingest = (raw) => {
            if (!raw) return;
            try {
              const parsed = typeof raw === 'string' ? JSON.parse(raw) : raw;
              const arr = Array.isArray(parsed)
                ? parsed
                : (parsed && Array.isArray(parsed.Data_KYJG) ? parsed.Data_KYJG : Object.keys(parsed || {}));
              for (const item of arr) {
                const n = Number(item);
                if (Number.isInteger(n) && n > 0) out.add(n);
              }
            } catch (e) {}
          };
          try {
            ingest(localStorage.getItem('marked_layers'));
            if (out.size === 0) ingest(localStorage.getItem('Data_KYJG'));
          } catch (e) {}
          const ids = Array.from(out).sort((a, b) => a - b);
          return { ok: true, count: ids.length, ids };
        }
      });
      const payload = results && results[0] && results[0].result;
      if (!payload || !payload.ok) {
        return { ok: false, error: 'Failed to read Kongying Tavern tab' };
      }
      return { ...payload, tabId: tab.id };
    })().then(sendResponse).catch((err) => {
      sendResponse({ ok: false, error: (err && err.message) ? err.message : 'Kongying tab read failed' });
    });
    return true;
  }

  if (msg.kind === 'APPSAMPLE_BATCH_MARK') {
    (async () => {
      const tabs = await new Promise((res) => {
        chrome.tabs.query({ url: 'https://genshin-impact-map.appsample.com/*' }, (list) => {
          void chrome.runtime.lastError;
          res(Array.isArray(list) ? list : []);
        });
      });
      const hasPinnedTabId = typeof msg.tabId === 'number';
      const tab = hasPinnedTabId
        ? tabs.find((t) => t && t.id === msg.tabId)
        : (tabs.find((t) => t && t.active) || tabs[0]);
      if (!tab || typeof tab.id !== 'number') {
        return { ok: false, noTab: true, error: hasPinnedTabId ? 'tab_closed' : 'Appsample tab was closed' };
      }
      const markerIds = Array.isArray(msg.markerIds)
        ? Array.from(
            new Set(
              msg.markerIds.map((x) => Number(x)).filter((x) => Number.isInteger(x) && x > 0)
            )
          )
        : [];
      const isDelete = Boolean(msg.isDelete);
      const expectedAccountId = typeof msg.expectedAccountId === 'string' && msg.expectedAccountId.trim()
        ? msg.expectedAccountId.trim()
        : null;
      if (markerIds.length === 0) {
        return { ok: true, appliedCount: 0 };
      }
      const results = await EXT.scripting.executeScript({
        target: { tabId: tab.id },
        world: 'MAIN',
        args: [markerIds, isDelete, expectedAccountId],
        func: async (ids, del, expectedAcct) => {
          const findAppContext = () => {
            const lc = document.querySelector('.leaflet-container');
            if (lc) {
              const fk = Object.keys(lc).find(
                (k) => k.startsWith('__reactFiber$') || k.startsWith('__reactInternalInstance$')
              );
              let node = fk ? lc[fk] : null;
              let depth = 0;
              while (node && depth < 25) {
                const val = node.memoizedProps && node.memoizedProps.value;
                if (val && typeof val === 'object' && val.progress && val.progress.deps) {
                  return val;
                }
                node = node.return;
                depth += 1;
              }
            }
            const candidates = [
              document,
              document.documentElement,
              document.getElementById('__next'),
              document.getElementById('root'),
              document.body,
              ...(document.body ? Array.from(document.body.children).slice(0, 8) : [])
            ].filter(Boolean);
            for (const el of candidates) {
              for (const key of Object.keys(el)) {
                if (!key.startsWith('__reactContainer$') && !key.startsWith('__reactFiber$')) {
                  continue;
                }
                const queue = [el[key]];
                const visited = new Set();
                let steps = 0;
                while (queue.length > 0 && steps < 8000) {
                  const node = queue.shift();
                  if (!node || typeof node !== 'object' || visited.has(node)) continue;
                  visited.add(node);
                  steps += 1;
                  const val = node.memoizedProps && node.memoizedProps.value;
                  if (val && typeof val === 'object' && val.progress && val.progress.deps) {
                    return val;
                  }
                  if (node.child) queue.push(node.child);
                  if (node.sibling) queue.push(node.sibling);
                  if (node.return) queue.push(node.return);
                }
              }
            }
            return null;
          };

          const appCtx = findAppContext();
          if (
            !appCtx ||
            !appCtx.progress ||
            !appCtx.progress.deps ||
            typeof appCtx.progress.deps.ensureCloud !== 'function'
          ) {
            return { ok: false, error: 'Appsample progress API not ready on tab' };
          }
          const cloud = await appCtx.progress.deps.ensureCloud();
          const resolveCloudUser = async (cloudObj) => {
            if (cloudObj && typeof cloudObj.currentUser === 'function') {
              const u = cloudObj.currentUser();
              return u && u.uid ? u : null;
            }
            if (cloudObj && cloudObj.auth && 'currentUser' in cloudObj.auth) {
              if (!cloudObj.auth.currentUser && typeof cloudObj.auth.authStateReady === 'function') {
                try {
                  await Promise.race([
                    cloudObj.auth.authStateReady(),
                    new Promise((r) => setTimeout(r, 3000))
                  ]);
                } catch (e) {}
              }
              const u = cloudObj.auth.currentUser;
              return u && u.uid ? u : null;
            }
            if (appCtx && appCtx.store && typeof appCtx.store.getState === 'function') {
              try {
                const stUser = appCtx.store.getState().user;
                if (stUser && stUser.uid) return stUser;
              } catch (e) {}
            }
            return null;
          };
          const user = await resolveCloudUser(cloud);
          if (!user || !user.uid) {
            return {
              ok: false,
              authRequired: true,
              error: 'Please sign in on the Appsample tab first'
            };
          }
          if (expectedAcct) {
            let curAcct = null;
            try {
              const raw = `appsample:${String(user.uid).trim()}`;
              const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(raw));
              const hex = Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, '0')).join('');
              curAcct = `appsample:${hex.slice(0, 16)}`;
            } catch (e) {}
            if (!curAcct || curAcct !== expectedAcct) {
              return { ok: false, error: 'account_mismatch' };
            }
          }
          if (typeof cloud.loadFound !== 'function' || typeof cloud.replaceFound !== 'function') {
            return { ok: false, error: 'Appsample cloud progress API unavailable' };
          }
          const existing = await cloud.loadFound(user.uid);
          if (!(existing instanceof Set) && !Array.isArray(existing)) {
            return { ok: false, error: 'Invalid Appsample cloud progress' };
          }
          const nextSet = new Set(Array.from(existing, String));
          const idStrings = ids.map(String);
          let writableIds = idStrings.filter((id) => del ? nextSet.has(id) : !nextSet.has(id));
          let skippedUnmarkable = 0;
          if (!del) {
            // catalog.get only indexes the open map. Use the same full catalog as preview.
            const catalog = appCtx.catalog || {};
            const all = catalog.allMarkers || catalog.officialMarkers || catalog.all;
            const wanted = new Set(writableIds);
            const markers = new Map();
            if (Array.isArray(all)) {
              for (const m of all) {
                if (m && wanted.has(String(m.id))) markers.set(String(m.id), m);
              }
            }
            const cfg = (appCtx.data && appCtx.data.config) || catalog.config || {};
            const minLevel = Number.isFinite(Number(cfg.rules && cfg.rules.progressMinLevel))
              ? Number(cfg.rules.progressMinLevel)
              : 5;
            const canMarkId = (id) => {
              const m = markers.get(id) || (typeof catalog.get === 'function' && catalog.get(id));
              if (!m || typeof m !== 'object') return false;
              if (typeof appCtx.progress.canMarkFound === 'function') {
                try {
                  return Boolean(appCtx.progress.canMarkFound(m));
                } catch (e) {}
              }
              if (cfg.features && cfg.features.progress === false) return false;
              const level = Number(m.level);
              return Number.isFinite(level) && level >= minLevel;
            };
            writableIds = writableIds.filter(canMarkId);
            skippedUnmarkable = wanted.size - writableIds.length;
          }
          for (const s of writableIds) {
            if (del) nextSet.delete(s);
            else nextSet.add(s);
          }
          if (writableIds.length) await cloud.replaceFound(user.uid, Array.from(nextSet));

          if (del) {
            try {
              const rawLocal = localStorage.getItem('gim-local-markers');
              if (rawLocal) {
                const parsed = JSON.parse(rawLocal);
                const delSet = new Set(idStrings);
                if (Array.isArray(parsed)) {
                  localStorage.setItem(
                    'gim-local-markers',
                    JSON.stringify(parsed.filter((v) => !delSet.has(String(v))))
                  );
                } else if (parsed && Array.isArray(parsed.found)) {
                  parsed.found = parsed.found.filter((v) => !delSet.has(String(v)));
                  localStorage.setItem('gim-local-markers', JSON.stringify(parsed));
                }
              }
            } catch (e) {}
          }

          if ((del || writableIds.length) && typeof appCtx.progress.applyFound === 'function') {
            appCtx.progress.applyFound(del ? idStrings : writableIds, !del);
          }
          return { ok: true, appliedIds: writableIds.map(Number), appliedCount: writableIds.length, skippedUnmarkable, totalFound: nextSet.size };
        }
      });
      const payload = results && results[0] && results[0].result;
      return payload || { ok: false, error: 'Appsample batch write failed' };
    })().then(sendResponse).catch((err) => {
      sendResponse({ ok: false, error: (err && err.message) ? err.message : 'Appsample batch failed' });
    });
    return true;
  }

  if (msg.kind === 'KONGYING_BATCH_MARK') {
    (async () => {
      const tabs = await new Promise((res) => {
        chrome.tabs.query({ url: ['https://v3.yuanshen.site/*', 'https://yuanshen.site/*'] }, (list) => {
          void chrome.runtime.lastError;
          res(Array.isArray(list) ? list : []);
        });
      });
      const hasPinnedTabId = typeof msg.tabId === 'number';
      const tab = hasPinnedTabId
        ? tabs.find((t) => t && t.id === msg.tabId)
        : (tabs.find((t) => t && t.active) || tabs[0]);
      if (!tab || typeof tab.id !== 'number') {
        return { ok: false, noTab: true, error: hasPinnedTabId ? 'tab_closed' : 'Kongying Tavern tab was closed' };
      }
      const markerIds = Array.isArray(msg.markerIds)
        ? Array.from(
            new Set(
              msg.markerIds.map((x) => Number(x)).filter((x) => Number.isInteger(x) && x > 0)
            )
          )
        : [];
      const isDelete = Boolean(msg.isDelete);
      if (markerIds.length === 0) {
        return { ok: true, appliedCount: 0 };
      }
      const results = await EXT.scripting.executeScript({
        target: { tabId: tab.id },
        world: 'MAIN',
        args: [markerIds, isDelete],
        func: (ids, del) => {
          const set = new Set();
          try {
            const raw = localStorage.getItem('marked_layers');
            if (raw) {
              const arr = JSON.parse(raw);
              if (Array.isArray(arr)) {
                for (const item of arr) {
                  const n = Number(item);
                  if (Number.isInteger(n) && n > 0) set.add(n);
                }
              }
            }
          } catch (e) {}
          for (const id of ids) {
            if (del) set.delete(id);
            else set.add(id);
          }
          const sorted = Array.from(set).sort((a, b) => a - b);
          try {
            localStorage.setItem('marked_layers', JSON.stringify(sorted));
          } catch (e) {
            return { ok: false, error: 'Failed to persist marked_layers' };
          }
          try {
            const qapp = document.querySelector('#q-app');
            const router =
              qapp &&
              qapp.__vue_app__ &&
              qapp.__vue_app__.config &&
              qapp.__vue_app__.config.globalProperties &&
              qapp.__vue_app__.config.globalProperties.$router;
            const matched =
              router && router.currentRoute && router.currentRoute.value && router.currentRoute.value.matched;
            if (Array.isArray(matched)) {
              for (const r of matched) {
                const def = r && r.instances && r.instances.default;
                if (def && typeof def.refresh_layergroup === 'function') {
                  def.refresh_layergroup();
                  break;
                }
              }
            }
          } catch (e) {}
          return { ok: true, appliedCount: ids.length, totalMarked: sorted.length };
        }
      });
      const payload = results && results[0] && results[0].result;
      return payload || { ok: false, error: 'Kongying batch write failed' };
    })().then(sendResponse).catch((err) => {
      sendResponse({ ok: false, error: (err && err.message) ? err.message : 'Kongying batch failed' });
    });
    return true;
  }

  if (msg.kind === 'HOYOLAB_GET_MARKED') {
    (async () => {
      // `anyOfficialMap`: the ids answer for either site, so prefer the active one and fall back
      // to the other official map tab when only that tab is open.
      const primarySiteId = msg.anyOfficialMap && activeMapProvider() === 'miyoushe' ? 'miyoushe' : officialSiteId(msg);
      const candidateSiteIds = msg.anyOfficialMap
        ? [primarySiteId, primarySiteId === 'miyoushe' ? 'hoyolab' : 'miyoushe']
        : [primarySiteId];
      let siteId = primarySiteId;
      let site = GHMapProviders.getProvider(siteId);
      let mapTab = null;
      for (const candId of candidateSiteIds) {
        const candSite = GHMapProviders.getProvider(candId);
        const tabs = await new Promise((res) => {
          chrome.tabs.query({ url: candSite.tabQueryUrl }, (list) => {
            void chrome.runtime.lastError;
            res(Array.isArray(list) ? list : []);
          });
        });
        const found =
          tabs.find((t) => t && t.active && typeof t.url === 'string' && t.url.includes('/interactive-map/')) ||
          tabs.find((t) => t && typeof t.url === 'string' && t.url.includes('/interactive-map/'));
        if (found && typeof found.id === 'number') {
          siteId = candId;
          site = candSite;
          mapTab = found;
          break;
        }
      }
      if (!mapTab || typeof mapTab.id !== 'number') {
        return {
          ok: false,
          noTab: true,
          error: msg.anyOfficialMap
            ? 'No open HoYoLAB / Miyoushe Interactive Map tab found'
            : `No open ${site.shortName} Interactive Map tab found`
        };
      }
      const mapIds = Array.isArray(msg.mapIds) && msg.mapIds.length > 0
        ? msg.mapIds.map((x) => Number(x)).filter((x) => Number.isInteger(x) && x > 0)
        : [2, 7, 9, 34, 36, 37, 40];
      const results = await EXT.scripting.executeScript({
        target: { tabId: mapTab.id },
        world: 'MAIN',
        args: [mapIds, site.apiBase, siteId],
        func: async (ids, base, provider) => {
          const apiLang = provider === 'miyoushe' ? 'zh-cn' : 'en-us';
          const markedByMap = {};
          let abortErr = null;
          const ac = typeof AbortController === 'function' ? new AbortController() : null;
          const concurrency = Math.max(1, Math.min(4, ids.length));
          let cursor = 0;
          const worker = async () => {
            while (!abortErr) {
              const idx = cursor++;
              if (idx >= ids.length) return;
              const mid = ids[idx];
              const url = `${base}/v1/map/point/mark_map_point_list?map_id=${encodeURIComponent(mid)}&app_sn=ys_obc&lang=${apiLang}`;
              let resp;
              try {
                resp = await fetch(url, {
                  method: 'GET',
                  credentials: 'include',
                  cache: 'no-store',
                  signal: ac ? ac.signal : undefined,
                  headers: { 'x-rpc-map_version': '4.5' }
                });
              } catch (err) {
                if (abortErr) return;
                throw err;
              }
              if (abortErr) return;
              const json = await resp.json().catch(() => null);
              if (!json || json.retcode !== 0) {
                if (!abortErr) {
                  abortErr = {
                    ok: false,
                    loggedIn: false,
                    retcode: json ? json.retcode : resp.status,
                    message: (json && json.message) || `HTTP ${resp.status}`
                  };
                  if (ac) {
                    try { ac.abort(); } catch (_) {}
                  }
                }
                return;
              }
              const rawList = (json.data && (json.data.list || json.data.point_list)) || [];
              const clean = [];
              for (const item of rawList) {
                const pid = Number(typeof item === 'object' && item !== null ? (item.point_id ?? item.id) : item);
                if (Number.isInteger(pid) && pid > 0) clean.push(pid);
              }
              markedByMap[String(mid)] = clean;
            }
          };
          await Promise.all(Array.from({ length: concurrency }, () => worker()));
          if (abortErr) {
            return abortErr;
          }
          let accountId = null;
          try {
            const cookiePairs = (document.cookie || '').split(';');
            let rawUid = '';
            for (const key of ['ltuid_v2', 'account_id_v2', 'ltuid', 'account_id', 'ltmid_v2']) {
              const found = cookiePairs.find((p) => p.trim().startsWith(`${key}=`));
              if (found) {
                rawUid = decodeURIComponent(found.trim().slice(key.length + 1)).trim();
                if (rawUid) break;
              }
            }
            if (rawUid) {
              const digest = await crypto.subtle.digest(
                'SHA-256',
                new TextEncoder().encode(`${provider}:${rawUid}`)
              );
              const hex = Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, '0')).join('');
              accountId = `${provider}:${hex.slice(0, 16)}`;
            }
          } catch (e) {}
          return { ok: true, loggedIn: true, accountId, markedByMap };
        }
      });
      const payload = results && results[0] && results[0].result;
      if (!payload) return { ok: false, error: 'HoYoLAB marked list query failed' };
      return { ...payload, tabId: mapTab.id };
    })().then(sendResponse).catch((err) => {
      sendResponse({ ok: false, error: (err && err.message) ? err.message : 'HoYoLAB query failed' });
    });
    return true;
  }

  if (msg.kind === 'HOYOLAB_BATCH_MARK') {
    (async () => {
      const tabs = await new Promise((res) => {
        chrome.tabs.query({ url: GHMapProviders.getProvider(officialSiteId(msg)).tabQueryUrl }, (list) => {
          void chrome.runtime.lastError;
          res(Array.isArray(list) ? list : []);
        });
      });
      const hasPinnedTabId = typeof msg.tabId === 'number';
      const mapTab = hasPinnedTabId
        ? tabs.find(
            (t) =>
              t &&
              t.id === msg.tabId &&
              typeof t.url === 'string' &&
              t.url.includes('/interactive-map/')
          )
        : (tabs.find((t) => t && t.active && typeof t.url === 'string' && t.url.includes('/interactive-map/')) ||
          tabs.find((t) => t && typeof t.url === 'string' && t.url.includes('/interactive-map/')));
      if (!mapTab || typeof mapTab.id !== 'number') {
        return { ok: false, noTab: true, error: hasPinnedTabId ? 'tab_closed' : 'Interactive Map tab was closed' };
      }
      const mapId = Number(msg.mapId) || 2;
      const pointIds = Array.isArray(msg.pointIds)
        ? msg.pointIds.map((x) => Number(x)).filter((x) => Number.isInteger(x) && x > 0)
        : [];
      const isDelete = Boolean(msg.isDelete);
      const expectedAccountId = typeof msg.expectedAccountId === 'string' && msg.expectedAccountId.trim()
        ? msg.expectedAccountId.trim()
        : null;
      if (pointIds.length === 0) {
        return { ok: true, status: 200, retcode: 0, message: 'OK', ms: 0 };
      }
      const results = await EXT.scripting.executeScript({
        target: { tabId: mapTab.id },
        world: 'MAIN',
        args: [mapId, pointIds, isDelete, expectedAccountId, GHMapProviders.getProvider(officialSiteId(msg)).apiBase, officialSiteId(msg)],
        func: async (mid, ids, del, expectedAcct, apiBase, provider) => {
          if (expectedAcct) {
            let curAcct = null;
            try {
              const cookiePairs = (document.cookie || '').split(';');
              let rawUid = '';
              for (const key of ['ltuid_v2', 'account_id_v2', 'ltuid', 'account_id', 'ltmid_v2']) {
                const found = cookiePairs.find((p) => p.trim().startsWith(`${key}=`));
                if (found) {
                  rawUid = decodeURIComponent(found.trim().slice(key.length + 1)).trim();
                  if (rawUid) break;
                }
              }
              if (rawUid) {
                const digest = await crypto.subtle.digest(
                  'SHA-256',
                  new TextEncoder().encode(`${provider}:${rawUid}`)
                );
                const hex = Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, '0')).join('');
                curAcct = `${provider}:${hex.slice(0, 16)}`;
              }
            } catch (e) {}
            if (!curAcct || curAcct !== expectedAcct) {
              return { ok: false, error: 'account_mismatch' };
            }
          }
          const apiLang = provider === 'miyoushe' ? 'zh-cn' : 'en-us';
          const t0 = performance.now();
          const resp = await fetch(
            `${apiBase}/v1/map/point/batch_mark_map_point?app_sn=ys_obc&lang=${apiLang}`,
            {
              method: 'POST',
              credentials: 'include',
              headers: {
                'Content-Type': 'application/json',
                'x-rpc-map_version': '4.5'
              },
              body: JSON.stringify({
                map_id: mid,
                app_sn: 'ys_obc',
                lang: apiLang,
                list: ids.map((id) => ({ point_id: id, is_delete: del }))
              })
            }
          );
          const json = await resp.json().catch(() => null);
          const ms = Math.round(performance.now() - t0);
          const ok = resp.ok && json && json.retcode === 0;
          return {
            ok,
            status: resp.status,
            retcode: json ? json.retcode : null,
            message: (json && json.message) || `HTTP ${resp.status}`,
            ms
          };
        }
      });
      const payload = results && results[0] && results[0].result;
      return payload || { ok: false, error: 'HoYoLAB batch_mark call failed' };
    })().then(sendResponse).catch((err) => {
      sendResponse({ ok: false, error: (err && err.message) ? err.message : 'HoYoLAB batch_mark failed' });
    });
    return true;
  }

  if (msg.kind === 'HOYOLAB_REFRESH_AFTER_IMPORT') {
    (async () => {
      const tabs = await new Promise((res) => {
        chrome.tabs.query({ url: GHMapProviders.getProvider(officialSiteId(msg)).tabQueryUrl }, (list) => {
          void chrome.runtime.lastError;
          res(Array.isArray(list) ? list : []);
        });
      });
      const mapTab =
        tabs.find((t) => t && t.active && typeof t.url === 'string' && t.url.includes('/interactive-map/')) ||
        tabs.find((t) => t && typeof t.url === 'string' && t.url.includes('/interactive-map/'));
      if (!mapTab || typeof mapTab.id !== 'number') {
        return { ok: false, noTab: true };
      }
      if (msg.reload) {
        await new Promise((res) => {
          chrome.tabs.reload(mapTab.id, {}, () => {
            void chrome.runtime.lastError;
            res();
          });
        });
        return { ok: true, reloaded: true };
      }
      await EXT.scripting.executeScript({
        target: { tabId: mapTab.id },
        world: 'MAIN',
        func: () => {
          if (window.__GH_BRIDGE__ && typeof window.__GH_BRIDGE__.refreshMarkedPins === 'function') {
            window.__GH_BRIDGE__.refreshMarkedPins();
          }
        }
      });
      return { ok: true, reloaded: false };
    })().then(sendResponse).catch(() => sendResponse({ ok: false }));
    return true;
  }

  if (msg.kind === 'GH_CMD_ROUTE_EXPORT' || msg.kind === 'GH_CMD_ROUTE_CLEAR') {
    forwardCommandToMapTab(msg.kind, msg.payload || {}, msg.kind === 'GH_CMD_ROUTE_CLEAR').then(sendResponse);
    return true;
  }

  if (msg.kind === 'GH_CMD_ROUTE_IMPORT') {
    const rawPayload = (msg.payload && typeof msg.payload === 'object') ? msg.payload : {};
    const focusMapTab = Boolean(rawPayload.focusMapTab);
    const requestedProvider = (typeof rawPayload.provider === 'string' && rawPayload.provider.trim())
      ? rawPayload.provider.trim().toLowerCase()
      : null;
    const forwardPayload = { ...rawPayload };
    delete forwardPayload.focusMapTab;

    (async () => {
      const preferredProvider = await officialMapInUse(requestedProvider);
      const fwd = await forwardCommandToMapTab(
        'GH_CMD_ROUTE_IMPORT',
        forwardPayload,
        false,
        preferredProvider ? { preferredProvider } : {}
      );
      if (!focusMapTab) {
        sendResponse(fwd);
        return;
      }
      if (fwd && fwd.ok) {
        const focusedTabId = await focusMapTabForPort(preferredProvider);
        sendResponse({ ...fwd, focused: true, tabId: focusedTabId });
        return;
      }
      if (!fwd || fwd.noTab) {
        pendingRouteDrawerHint = {
          payload: {
            openDrawer: rawPayload.openDrawer !== false,
            fit: rawPayload.fit || 'all',
            provider: preferredProvider
          },
          ts: Date.now()
        };
        const reqProvider = preferredProvider ? GHMapProviders.getProvider(preferredProvider) : null;
        const targetUrl = (reqProvider && reqProvider.defaultUrl) ? reqProvider.defaultUrl : MAP_DEFAULT_URL;
        chrome.tabs.create({ url: targetUrl, active: true }, (created) => {
          const err = chrome.runtime && chrome.runtime.lastError;
          if (err) {
            pendingRouteDrawerHint = null;
            sendResponse({ ok: false, error: err.message || 'Failed to open map tab' });
            return;
          }
          sendResponse({
            ok: true,
            openedTab: true,
            tabId: created && typeof created.id === 'number' ? created.id : null
          });
        });
        return;
      }
      sendResponse(fwd);
    })();
    return true;
  }

  if (msg.kind === 'GH_CMD_OPEN_ROUTE_URL') {
    const rawUrl = typeof msg.url === 'string' ? msg.url.trim() : '';
    const routeProvider = GHMapProviders.routeUrlProvider(rawUrl);
    if (!routeProvider) {
      sendResponse({ ok: false, error: 'Invalid HoYoLAB / Miyoushe route share URL' });
      return false;
    }
    let cleanUrl = rawUrl;
    try {
      const u = new URL(rawUrl);
      for (const k of Array.from(u.searchParams.keys())) {
        if (k.toLowerCase() === 'lang') u.searchParams.delete(k);
      }
      if (u.hash && u.hash.includes('?')) {
        const qIdx = u.hash.indexOf('?');
        const fragBase = u.hash.slice(0, qIdx);
        const params = new URLSearchParams(u.hash.slice(qIdx + 1));
        for (const k of Array.from(params.keys())) {
          if (k.toLowerCase() === 'lang') params.delete(k);
        }
        const qs = params.toString();
        u.hash = qs ? `${fragBase}?${qs}` : fragBase;
      }
      cleanUrl = u.href;
    } catch (_) {}
    try {
      chrome.tabs.query({ url: GHMapProviders.getProvider(routeProvider).tabQueryUrl }, (tabs) => {
        void chrome.runtime.lastError;
        const mapTab = Array.isArray(tabs)
          ? (
              tabs.find((t) => t && t.active && typeof t.url === 'string' && t.url.includes('/interactive-map/')) ||
              tabs.find((t) => t && typeof t.url === 'string' && t.url.includes('/interactive-map/'))
            )
          : null;
        if (mapTab && typeof mapTab.id === 'number') {
          chrome.tabs.update(mapTab.id, { url: cleanUrl, active: true }, () => {
            void chrome.runtime.lastError;
            if (typeof mapTab.windowId === 'number') {
              chrome.windows.update(mapTab.windowId, { focused: true }, () => { void chrome.runtime.lastError; });
            }
            sendResponse({ ok: true, tabId: mapTab.id, updated: true });
          });
        } else {
          chrome.tabs.create({ url: cleanUrl, active: true }, (tab) => {
            void chrome.runtime.lastError;
            sendResponse({ ok: true, tabId: tab && tab.id ? tab.id : null, created: true });
          });
        }
      });
    } catch (err) {
      sendResponse({ ok: false, error: (err && err.message) ? err.message : 'Failed to open route URL' });
    }
    return true;
  }

  if (msg.kind === 'RECONNECT_MAP_TABS') {
    reinjectOpenMapTabs({ forceAll: true }).then(async (res) => {
      if (res.injected > 0 && ports.size === 0) {
        await sleep(220);
      }
      sendResponse({ ...res, tabCount: ports.size });
    });
    return true;
  }

  if (msg.kind === 'GET_STATE') {
    const buildStatePayload = () => {
      if (lastUpdateState && lastUpdateState.phase === 'installing' && !connected) {
        if (postUpdateReconnectUntil > 0 && Date.now() > postUpdateReconnectUntil) {
          markPostUpdateInstallTimedOut();
        } else if (!postUpdateReconnectTimer) {
          startPostUpdateReconnectWatch();
        }
      }
      const prov = getConnectedProvidersSummary();
      return {
        connected,
        engineActive,
        lastStatus,
        lastSync,
        lastUpdateState,
        tabCount: ports.size,
        activeProvider: prov.activeProvider,
        providerCounts: prov.providerCounts
      };
    };
    if (ports.size === 0) {
      reinjectOpenMapTabs().then(async (res) => {
        if ((res.injected > 0 || res.reconnected > 0) && ports.size === 0) {
          await sleep(180);
        }
        sendResponse(buildStatePayload());
      });
      return true;
    }
    sendResponse(buildStatePayload());
    return false;
  }

  if (msg.kind === 'SET_ENGINE_POWER') {
    handleSetEnginePower(Boolean(msg.active)).then(sendResponse);
    return true;
  }

  if (msg.kind === 'HARD_SHUTDOWN') {
    handleHardShutdown(Boolean(msg.preferNative)).then(sendResponse);
    return true;
  }

  if (msg.kind === 'OPEN_MAP_TAB') {
    const reqProvider = typeof msg.providerId === 'string' && msg.providerId.trim()
      ? GHMapProviders.getProvider(msg.providerId)
      : null;
    const queryUrls = reqProvider
      ? (Array.isArray(reqProvider.tabQueryUrls) ? reqProvider.tabQueryUrls : [reqProvider.tabQueryUrl])
      : GHMapProviders.ALL_TAB_QUERY_URLS;
    const defaultUrl = reqProvider ? reqProvider.defaultUrl : MAP_DEFAULT_URL;
    chrome.tabs.query({ url: queryUrls }, (tabs) => {
      if (chrome.runtime.lastError) {
        sendResponse({ ok: false, error: chrome.runtime.lastError.message });
        return;
      }
      const mapTab = Array.isArray(tabs)
        ? tabs.find((t) =>
            t && typeof t.url === 'string' &&
            (reqProvider ? reqProvider.matchesUrl(t.url) : GHMapProviders.isSupportedMapUrl(t.url))
          )
        : null;
      if (mapTab && typeof mapTab.id === 'number') {
        chrome.windows.update(mapTab.windowId, { focused: true }, () => {
          void chrome.runtime.lastError;
          chrome.tabs.update(mapTab.id, { active: true }, () => {
            const err = chrome.runtime.lastError;
            sendResponse(err ? { ok: false, error: err.message } : { ok: true, created: false, tabId: mapTab.id });
          });
        });
      } else {
        chrome.tabs.create({ url: defaultUrl, active: true }, (created) => {
          const err = chrome.runtime.lastError;
          sendResponse(err ? { ok: false, error: err.message } : { ok: true, created: true, tabId: created ? created.id : null });
        });
      }
    });
    return true;
  }

  return false;
});

// ---------------------------------------------------------------------------
// Opt-In In-Game Pin Video Guide (single embedded player + strict URL allowlist)
// ---------------------------------------------------------------------------
//
// Browsers do not play media in a tab that has not been visible yet, so a background tab stays
// black. The embed player runs in guide_video_host.html instead: no tab, no window, always
// "visible". Chromium holds that page in its one offscreen document. Firefox has no offscreen API,
// but its background script runs in a real page, which holds it as a frame. Either way
// guide_video_player.js talks to us over one runtime port.

// Read once: it is undefined on Firefox, and Mozilla's linter reports every direct use of it.
const OFFSCREEN_API = chrome.offscreen;
const TAB_CAPTURE_API = chrome.tabCapture;
const GUIDE_VIDEO_OFFSCREEN = Boolean(OFFSCREEN_API && typeof OFFSCREEN_API.createDocument === 'function');
const GUIDE_VIDEO_BILIBILI_MATCH = 'https://player.bilibili.com/player.html*';
const GUIDE_VIDEO_YOUTUBE_MATCH = 'https://www.youtube.com/embed/*';
const GUIDE_VIDEO_SCRIPT_IDS = ['gh-guide-video-player', 'gh-guide-video-youtube'];
const GUIDE_VIDEO_REFERER_RULE_ID = 1;
const GUIDE_VIDEO_REFERER = 'https://tuanminh26596.github.io/Genshin-helper/';

let guideVideoPort = null;
let guideVideoHostFrame = null; // Firefox only
let guideVideoKey = ''; // "provider:id:page" currently loaded in the player
let guideVideoUrl = ''; // player URL whose script may connect; '' while the player is being replaced
let guideVideoStart = null; // what the player does as soon as it connects
let activeGuideVideoSessionId = 0;
let guideVideoOpSeq = 0;
let guideVideoHostOp = Promise.resolve();

function parseGuideVideoUrl(rawUrl) {
  if (typeof rawUrl !== 'string' || rawUrl.length > 256) return null;
  let m = /^https:\/\/www\.youtube\.com\/watch\?v=([A-Za-z0-9_-]{11})(?:&t=\d{1,6})?$/.exec(rawUrl);
  if (m) return { provider: 'youtube', id: m[1], page: 1 };
  m = /^https:\/\/www\.bilibili\.com\/video\/(BV[A-Za-z0-9]{10}|av\d{1,12})(?:\?(?:p=(\d{1,3})(?:&t=\d{1,6})?|t=\d{1,6}))?$/.exec(rawUrl);
  if (m) return { provider: 'bilibili', id: m[1], page: Number(m[2]) || 1 };
  return null;
}

function guideVideoPlayerUrl(video, startSecs) {
  const t = Math.floor(startSecs);
  if (video.provider === 'bilibili') {
    const id = video.id.startsWith('BV') ? `bvid=${video.id}` : `aid=${video.id.slice(2)}`;
    return `https://player.bilibili.com/player.html?${id}&p=${video.page}&t=${t}&danmaku=0&high_quality=0&autoplay=1&muted=1`;
  }
  return `https://www.youtube.com/embed/${video.id}?autoplay=1&mute=1&playsinline=1&rel=0&start=${t}`;
}

function hasGuideVideoOriginPermission(originPattern) {
  try {
    return Promise.resolve(EXT.permissions.contains({ origins: [originPattern] })).then(Boolean).catch(() => false);
  } catch (e) {
    return Promise.resolve(false);
  }
}

function postToGuideVideoPlayer(payload) {
  if (!guideVideoPort) return;
  try { guideVideoPort.postMessage(payload); } catch (e) {}
}

function clearGuideVideoIdleAlarm() {
  try { chrome.alarms.clear(GUIDE_VIDEO_IDLE_ALARM); } catch (e) {}
}

// Only one player may exist, so opening and closing the player run strictly in order.
function queueGuideVideoHostOp(fn) {
  guideVideoHostOp = guideVideoHostOp.then(fn).catch(() => {});
  return guideVideoHostOp;
}

async function closeGuideVideoHost() {
  guideVideoPort = null;
  guideVideoUrl = '';
  if (GUIDE_VIDEO_OFFSCREEN) {
    if (vfKeepAliveActive) {
      try {
        chrome.runtime.sendMessage({ target: 'gh-offscreen', kind: 'GH_GV_CLEAR_IFRAME' }, () => {
          void (chrome.runtime && chrome.runtime.lastError);
        });
      } catch (e) {}
    } else {
      await OFFSCREEN_API.closeDocument().catch(() => {});
    }
  } else if (guideVideoHostFrame) {
    guideVideoHostFrame.remove();
    guideVideoHostFrame = null;
  }
  await EXT.scripting.unregisterContentScripts({ ids: GUIDE_VIDEO_SCRIPT_IDS }).catch(() => {});
}

async function openGuideVideoHost(video, startSecs) {
  const url = guideVideoPlayerUrl(video, startSecs);
  const common = { allFrames: true, runAt: 'document_start', persistAcrossSessions: false };
  await EXT.scripting.registerContentScripts([
    {
      id: GUIDE_VIDEO_SCRIPT_IDS[0],
      js: ['guide_video_player.js'],
      matches: [GUIDE_VIDEO_BILIBILI_MATCH, GUIDE_VIDEO_YOUTUBE_MATCH],
      ...common
    },
    {
      id: GUIDE_VIDEO_SCRIPT_IDS[1],
      js: ['guide_video_youtube.js'],
      matches: [GUIDE_VIDEO_YOUTUBE_MATCH],
      world: 'MAIN',
      ...common
    }
  ]);
  if (video.provider === 'youtube') {
    // YouTube refuses embeds without a Referer, and extension pages never send one.
    await chrome.declarativeNetRequest.updateSessionRules({
      removeRuleIds: [GUIDE_VIDEO_REFERER_RULE_ID],
      addRules: [{
        id: GUIDE_VIDEO_REFERER_RULE_ID,
        action: {
          type: 'modifyHeaders',
          requestHeaders: [{ header: 'referer', operation: 'set', value: GUIDE_VIDEO_REFERER }]
        },
        condition: {
          urlFilter: '||www.youtube.com/embed/',
          resourceTypes: ['sub_frame'],
          initiatorDomains: [location.hostname]
        }
      }]
    });
  }
  guideVideoUrl = url;
  const hostPage = `guide_video_host.html#${encodeURIComponent(url)}`;
  if (!GUIDE_VIDEO_OFFSCREEN) {
    guideVideoHostFrame = document.createElement('iframe');
    guideVideoHostFrame.src = hostPage;
    document.body.appendChild(guideVideoHostFrame);
    return;
  }
  if (vfKeepAliveActive) {
    const hasDoc = typeof OFFSCREEN_API.hasDocument === 'function'
      ? await OFFSCREEN_API.hasDocument().catch(() => false)
      : false;
    if (hasDoc) {
      await new Promise((resolve) => {
        try {
          chrome.runtime.sendMessage({ target: 'gh-offscreen', kind: 'GH_GV_LOAD_IFRAME', url }, () => {
            void (chrome.runtime && chrome.runtime.lastError);
            resolve();
          });
        } catch (e) { resolve(); }
      });
      return;
    }
  }
  await OFFSCREEN_API.createDocument({
    url: hostPage,
    reasons: ['IFRAME_SCRIPTING', 'USER_MEDIA'],
    justification: 'Plays the pin video guide and keeps the mirrored Video Follow-Play tab decoding at 60 FPS.'
  });
}

function closeGuideVideoPlayerNow() {
  guideVideoOpSeq += 1;
  activeGuideVideoSessionId = 0;
  guideVideoStart = null;
  if (!guideVideoKey) return;
  guideVideoKey = '';
  clearGuideVideoIdleAlarm();
  postToGuideVideoPlayer({ action: 'hold' });
  queueGuideVideoHostOp(closeGuideVideoHost);
}

// sid 0 only gets the video ready: loaded, at its start position, paused.
async function openGuideVideo(cmd, sid) {
  const video = parseGuideVideoUrl(cmd.url);
  if (!video) return;
  if (sid > 0) clearGuideVideoIdleAlarm();
  const op = ++guideVideoOpSeq;
  const startSecs = Math.max(0, Number(cmd.start_secs) || 0);
  activeGuideVideoSessionId = sid;
  const key = `${video.provider}:${video.id}:${video.page}`;
  const pinSecs = Math.max(startSecs, Number(cmd.pin_secs) || 0);
  const endSecs = Math.max(0, Number(cmd.end_secs) || 0);
  guideVideoStart = { action: sid > 0 ? 'start' : 'hold', sessionId: sid, startSecs, pinSecs, endSecs, key };
  if (guideVideoKey === key) {
    // Same video, other pin: seek in the loaded player. A player still loading starts on connect.
    postToGuideVideoPlayer(guideVideoStart);
    return;
  }
  const allowed = await hasGuideVideoOriginPermission(
    video.provider === 'bilibili' ? 'https://player.bilibili.com/*' : 'https://www.youtube.com/*'
  );
  if (op !== guideVideoOpSeq) return;
  if (!allowed) {
    closeGuideVideoPlayerNow();
    if (sid > 0) reportGuideVideoState(sid, 'no_permission');
    return;
  }
  const open = async () => {
    if (op !== guideVideoOpSeq) return;
    guideVideoKey = key;
    await closeGuideVideoHost();
    try {
      await openGuideVideoHost(video, startSecs);
    } catch (e) {
      if (op !== guideVideoOpSeq) return;
      closeGuideVideoPlayerNow();
      if (sid > 0) reportGuideVideoState(sid, 'unavailable');
    }
  };
  queueGuideVideoHostOp(open);
  // The site's page sometimes hangs before it runs anything: load it once more.
  setTimeout(() => {
    if (op === guideVideoOpSeq && guideVideoKey === key && !guideVideoPort) queueGuideVideoHostOp(open);
  }, 5000);
}

async function handleGuideVideoCommand(cmd) {
  if (!cmd || typeof cmd !== 'object') return;
  const action = String(cmd.action || '');
  const sid = Number(cmd.session_id) || 0;

  if (action === 'close') {
    // Keep the paused player for a while: the next pin is often in the same video.
    if (activeGuideVideoSessionId === 0 || !guideVideoStart) return;
    activeGuideVideoSessionId = 0;
    guideVideoStart = { ...guideVideoStart, action: 'hold', sessionId: 0 };
    postToGuideVideoPlayer({ action: 'hold' });
    try { chrome.alarms.create(GUIDE_VIDEO_IDLE_ALARM, { delayInMinutes: 2 }); } catch (e) {}
    return;
  }
  if (action === 'preload') {
    if (guideVideoKey && activeGuideVideoSessionId === 0) await openGuideVideo(cmd, 0);
    return;
  }
  if (action === 'open') {
    if (sid > 0) await openGuideVideo(cmd, sid);
    return;
  }

  // Everything below belongs to the browser that plays this session.
  if (sid <= 0 || sid !== activeGuideVideoSessionId) return;
  if (action === 'open_external') {
    closeGuideVideoPlayerNow();
    if (!parseGuideVideoUrl(cmd.url)) return;
    const tab = await EXT.tabs.create({ url: cmd.url, active: true }).catch(() => null);
    if (tab && typeof tab.windowId === 'number') {
      await EXT.windows.update(tab.windowId, { focused: true }).catch(() => {});
    }
  } else if (action === 'play_pause' || action === 'toggle_mute' || action === 'seek_abs' || action === 'set_rate') {
    postToGuideVideoPlayer({
      action,
      sessionId: sid,
      timeSecs: cmd.time_secs,
      final: cmd.final !== false,
      rate: cmd.rate
    });
  }
}

chrome.runtime.onConnect.addListener((port) => {
  if (!port || port.name !== 'gh-guide-video') return;
  const sender = port.sender || {};
  if (sender.tab || !guideVideoUrl || sender.url !== guideVideoUrl || sender.id !== chrome.runtime.id) {
    port.disconnect();
    return;
  }
  guideVideoPort = port;
  port.onDisconnect.addListener(() => {
    if (port !== guideVideoPort) return;
    // The player went away on its own (crash): hand the HUD back to the image guide.
    guideVideoPort = null;
    const sid = activeGuideVideoSessionId;
    closeGuideVideoPlayerNow();
    if (sid > 0) reportGuideVideoState(sid, 'unavailable');
  });
  // While the user skips through pins, this player may already be waiting for its replacement.
  if (guideVideoStart && guideVideoStart.key === guideVideoKey) postToGuideVideoPlayer(guideVideoStart);
});

// A restarted service worker checks session state first: only drop an orphan Alt+H offscreen
// document if the 60 FPS Video Follow-Play tabCapture keep-alive is not actively using it.
if (GUIDE_VIDEO_OFFSCREEN) {
  queueGuideVideoHostOp(async () => {
    await restoreVideoFollowSession();
    if (videoOverlayEnabled) {
      ensureVfWs();
    }
    if (!vfKeepAliveActive) {
      await closeGuideVideoHost();
    }
  });
}

// Status reports of this script and, on Firefox, the pictures too: guide_video_host.js calls this
// there, because only this script has the app's Firefox token.
async function postGuideVideoFrame(query, bytes = new Uint8Array(0)) {
  try {
    if (IS_FIREFOX_EXT) {
      await ensureFirefoxAuthToken(false);
    }
    const post = () => {
      const headers = { 'Content-Type': 'image/jpeg' };
      if (IS_FIREFOX_EXT && firefoxAuthToken) {
        headers['X-GH-Firefox-Token'] = firefoxAuthToken;
      }
      return fetch(`${API_BASE}/guide_video_frame?${new URLSearchParams(query)}`, {
        method: 'POST',
        headers,
        body: bytes,
        cache: 'no-store',
        credentials: 'omit',
        signal: AbortSignal.timeout(3000)
      });
    };
    const res = await post();
    if (IS_FIREFOX_EXT && res.status === 403 && (await ensureFirefoxAuthToken(true))) {
      await post();
    }
  } catch (e) {}
}

function reportGuideVideoState(sid, state) {
  return postGuideVideoFrame({ session_id: String(sid), state });
}

const GUIDE_VIDEO_PENDING_KEY = 'gh_gv_pending_enable_until';
let pendingGuideVideoEnableUntil = 0;

function hasAnyGuideVideoOrigin(origins) {
  if (!Array.isArray(origins)) return false;
  return origins.some((raw) => {
    const s = String(raw || '').toLowerCase();
    return s.includes('youtube.com') || s.includes('bilibili.com');
  });
}

function setPendingGuideVideoEnable(ttlMs) {
  const until = ttlMs > 0 ? Date.now() + ttlMs : 0;
  pendingGuideVideoEnableUntil = until;
  try {
    if (typeof chrome !== 'undefined' && chrome.storage && chrome.storage.local) {
      if (until > 0) {
        chrome.storage.local.set({ [GUIDE_VIDEO_PENDING_KEY]: until }, () => {
          void (chrome.runtime && chrome.runtime.lastError);
        });
      } else {
        chrome.storage.local.remove(GUIDE_VIDEO_PENDING_KEY, () => {
          void (chrome.runtime && chrome.runtime.lastError);
        });
      }
    }
  } catch (e) {}
}

async function consumePendingGuideVideoEnable() {
  let until = pendingGuideVideoEnableUntil;
  if (until <= 0) {
    try {
      if (typeof chrome !== 'undefined' && chrome.storage && chrome.storage.local) {
        const stored = await new Promise((resolve) => {
          try {
            chrome.storage.local.get([GUIDE_VIDEO_PENDING_KEY], (res) => {
              void (chrome.runtime && chrome.runtime.lastError);
              resolve(res && typeof res[GUIDE_VIDEO_PENDING_KEY] === 'number' ? res[GUIDE_VIDEO_PENDING_KEY] : 0);
            });
          } catch (e) {
            resolve(0);
          }
        });
        until = Number(stored) || 0;
      }
    } catch (e) {}
  }
  setPendingGuideVideoEnable(0);
  return until > Date.now();
}

if (typeof chrome !== 'undefined' && chrome.permissions) {
  if (chrome.permissions.onAdded && typeof chrome.permissions.onAdded.addListener === 'function') {
    chrome.permissions.onAdded.addListener(async (perms) => {
      if (!perms || !Array.isArray(perms.origins) || !hasAnyGuideVideoOrigin(perms.origins)) return;
      const shouldEnable = await consumePendingGuideVideoEnable();
      if (!shouldEnable) return;
      await fetchApi('/set_nav_hud', 'POST', {
        guide_video_enabled: true,
        nav_hud_guide_video_enabled: true
      });
    });
  }
  if (chrome.permissions.onRemoved && typeof chrome.permissions.onRemoved.addListener === 'function') {
    chrome.permissions.onRemoved.addListener((perms) => {
      if (perms && Array.isArray(perms.origins) && hasAnyGuideVideoOrigin(perms.origins)) {
        closeGuideVideoPlayerNow();
        setVideoFollowEnabled(false);
      }
    });
  }
}

// =========================================================================
// Video Follow-Play (opt-in passive YouTube/Bilibili CV-aware single-tab bridge)
// =========================================================================
let videoFollowEnabled = false;
let activeVideoFollowTabId = null;
let pinnedVideoFollowTabId = null;
let verifiedVideoFollowTabId = null;
let autoPausedVideoFollowTabId = null;
let frozenVideoFollowTabId = null;
let videoFollowSessionLoaded = false;
let videoOverlayEnabled = false;
let videoOverlayTabId = null;
let videoOverlayPopupWinId = null;
let videoOverlayOrigWinId = null;
let videoOverlayOrigIndex = null;
let videoOverlayTitleToken = null;
let vfKeepAliveActive = false;
let vfWs = null;
let vfWsReconnectTimer = null;
let vfLastCmdSeq = 0;
let lastVfTelemetry = null;
const videoFollowTabIds = new Set();
const deprioritizedVideoTabs = new Map(); // tabId -> expiresAtMs (music/MV tabs with no Genshin minimap)
const VF_DEPRIORITIZE_MS = 45000;
const VF_SESSION_KEY = 'gh_video_follow_session_v1';

function generateVfTitleToken() {
  try {
    if (typeof crypto !== 'undefined' && typeof crypto.getRandomValues === 'function') {
      const bytes = new Uint8Array(6);
      crypto.getRandomValues(bytes);
      let hex = '';
      for (let i = 0; i < bytes.length; i++) hex += bytes[i].toString(16).padStart(2, '0');
      return `GH-VF-${hex}`;
    }
  } catch (e) {}
  const a = Math.floor(Math.random() * 0xffffff).toString(16).padStart(6, '0');
  const b = Math.floor(Math.random() * 0xffffff).toString(16).padStart(6, '0');
  return `GH-VF-${a}${b}`;
}

function sanitizeVfTelemetry(raw, tabId) {
  if (!raw || typeof raw !== 'object') return null;
  const num = (v, def, min, max) => {
    const n = Number(v);
    return Number.isFinite(n) ? Math.max(min, Math.min(max, n)) : def;
  };
  const arrNums = (v, len) => {
    if (!Array.isArray(v) || v.length !== len) return null;
    const out = [];
    for (let i = 0; i < len; i++) {
      const n = Number(v[i]);
      if (!Number.isFinite(n)) return null;
      out.push(n);
    }
    return out;
  };
  const tok = typeof raw.title_token === 'string' && /^GH-VF-[A-Za-z0-9-]{4,18}$/.test(raw.title_token)
    ? raw.title_token
    : videoOverlayTitleToken;
  return {
    type: 'telemetry',
    tab_id: tabId,
    title_token: tok || null,
    current_time_s: num(raw.current_time_s, 0, 0, 86400),
    duration_s: num(raw.duration_s, 0, 0, 86400),
    paused: Boolean(raw.paused),
    muted: Boolean(raw.muted),
    playback_rate: num(raw.playback_rate, 1.0, 0.25, 4.0),
    video_rect_css: arrNums(raw.video_rect_css, 4),
    viewport_css: arrNums(raw.viewport_css, 2),
    dpr: num(raw.dpr, 1.0, 0.5, 4.0),
    video_res: arrNums(raw.video_res, 2),
    tab_capture_active: Boolean(vfKeepAliveActive || raw.tab_capture_active),
    mirror_active: Boolean(videoOverlayEnabled && raw.mirror_active)
  };
}

function closeVfWs() {
  if (vfWsReconnectTimer !== null) {
    clearTimeout(vfWsReconnectTimer);
    vfWsReconnectTimer = null;
  }
  if (vfWs) {
    try { vfWs.close(); } catch (e) {}
    vfWs = null;
  }
}

async function ensureVfWs() {
  if (!videoOverlayEnabled && !videoFollowEnabled) return;
  if (typeof WebSocket !== 'function') return;
  if (vfWs && (vfWs.readyState === WebSocket.OPEN || vfWs.readyState === WebSocket.CONNECTING)) {
    return;
  }
  try {
    let wsUrl = API_BASE.replace(/^http/, 'ws') + `/ws/video_follow?browser_id=${encodeURIComponent(BROWSER_INSTANCE_ID)}`;
    if (IS_FIREFOX_EXT) {
      await ensureFirefoxAuthToken(false);
      if (firefoxAuthToken) wsUrl += `&firefox_token=${encodeURIComponent(firefoxAuthToken)}`;
    }
    const sock = new WebSocket(wsUrl);
    vfWs = sock;
    sock.onopen = () => {
      if (vfWs === sock && videoOverlayEnabled && lastVfTelemetry) {
        try { sock.send(JSON.stringify(lastVfTelemetry)); } catch (e) {}
      }
    };
    sock.onmessage = (ev) => {
      try {
        const msg = JSON.parse(String(ev.data || ''));
        if (msg && msg.type === 'VIDEO_FOLLOW_CMD') {
          handleVideoFollowCommand(msg);
        }
      } catch (e) {}
    };
    sock.onerror = () => {};
    sock.onclose = () => {
      if (vfWs === sock) vfWs = null;
      if ((videoOverlayEnabled || videoFollowEnabled) && vfWsReconnectTimer === null) {
        vfWsReconnectTimer = setTimeout(() => {
          vfWsReconnectTimer = null;
          ensureVfWs();
        }, 1500);
      }
    };
  } catch (e) {}
}

function sendVfWsTelemetry(payload) {
  if (!payload || typeof payload !== 'object') return;
  lastVfTelemetry = payload;
  if (!vfWs || vfWs.readyState !== WebSocket.OPEN) {
    ensureVfWs();
    return;
  }
  try {
    vfWs.send(JSON.stringify(payload));
  } catch (e) {}
}

async function startVfTabCaptureKeepAlive(tabId, preCapturedStreamId = null) {
  if (!GUIDE_VIDEO_OFFSCREEN || typeof chrome === 'undefined') {
    vfKeepAliveActive = false;
    return false;
  }
  try {
    let streamId = typeof preCapturedStreamId === 'string' && preCapturedStreamId ? preCapturedStreamId : null;
    if (!streamId) {
      if (!TAB_CAPTURE_API || typeof TAB_CAPTURE_API.getMediaStreamId !== 'function') {
        vfKeepAliveActive = false;
        return false;
      }
      streamId = await new Promise((resolve, reject) => {
        TAB_CAPTURE_API.getMediaStreamId({ targetTabId: tabId }, (id) => {
          if (chrome.runtime && chrome.runtime.lastError) {
            reject(new Error(chrome.runtime.lastError.message));
          } else {
            resolve(id);
          }
        });
      });
    }
    if (!streamId) return false;
    const hasDoc = typeof OFFSCREEN_API.hasDocument === 'function'
      ? await OFFSCREEN_API.hasDocument().catch(() => false)
      : false;
    if (!hasDoc) {
      await OFFSCREEN_API.createDocument({
        url: 'guide_video_host.html#vf_keepalive',
        reasons: ['IFRAME_SCRIPTING', 'USER_MEDIA'],
        justification: 'Keeps the mirrored YouTube/Bilibili video tab decoding at 60 FPS behind fullscreen games via 64x36 1 FPS capture.'
      });
    }
    const resp = await new Promise((resolve) => {
      try {
        chrome.runtime.sendMessage(
          { target: 'gh-offscreen', kind: 'GH_VF_KEEPALIVE_START', streamId },
          (r) => {
            void (chrome.runtime && chrome.runtime.lastError);
            resolve(r);
          }
        );
      } catch (e) { resolve({ ok: false }); }
    });
    vfKeepAliveActive = Boolean(resp && resp.ok);
    return vfKeepAliveActive;
  } catch (e) {
    vfKeepAliveActive = false;
    return false;
  }
}

async function stopVfTabCaptureKeepAlive() {
  if (!vfKeepAliveActive) return;
  vfKeepAliveActive = false;
  if (!GUIDE_VIDEO_OFFSCREEN) return;
  await new Promise((resolve) => {
    try {
      chrome.runtime.sendMessage({ target: 'gh-offscreen', kind: 'GH_VF_KEEPALIVE_STOP' }, () => {
        void (chrome.runtime && chrome.runtime.lastError);
        resolve();
      });
    } catch (e) { resolve(); }
  });
  if (!guideVideoKey) {
    await OFFSCREEN_API.closeDocument().catch(() => {});
  }
}

async function enableVideoOverlay(preferredTabId = null, preCapturedStreamId = null) {
  await restoreVideoFollowSession();
  const allTabs = await EXT.tabs.query({}).catch(() => []);
  const matching = (allTabs || []).filter((t) => t && typeof t.id === 'number' && isVideoFollowTabUrl(t.url || ''));
  let target =
    (typeof preferredTabId === 'number' ? matching.find((t) => t.id === preferredTabId) : null) ||
    chooseSingleVideoFollowTab(matching);
  if (!target) {
    return { ok: false, enabled: false, reason: 'no_video_tab' };
  }
  const tabId = target.id;
  if (videoOverlayEnabled && typeof videoOverlayTabId === 'number' && videoOverlayTabId !== tabId) {
    await disableVideoOverlay(false);
  }
  // Prefer streamId captured directly in popup.js click gesture; otherwise acquire before moving tab.
  const tabCaptureOk = await startVfTabCaptureKeepAlive(
    tabId,
    typeof preferredTabId === 'number' && preferredTabId === tabId ? preCapturedStreamId : null
  );

  // Pop out into a clean standalone popup window (1280x790 encourages YouTube 720p60/1080p60)
  // so switching tabs in the user's main Chrome window never hijacks the DWM mirror.
  let popupWinId = target.windowId;
  let origWinId = target.windowId;
  let origIndex = typeof target.index === 'number' ? target.index : undefined;
  try {
    const winTabs = (allTabs || []).filter((t) => t && t.windowId === target.windowId);
    const curWin = EXT.windows && typeof EXT.windows.get === 'function'
      ? await EXT.windows.get(target.windowId).catch(() => null)
      : null;
    if (curWin && curWin.type === 'popup' && winTabs.length === 1) {
      popupWinId = curWin.id;
      origWinId = null;
    } else if (EXT.windows && typeof EXT.windows.create === 'function') {
      const created = await EXT.windows.create({
        tabId,
        type: 'popup',
        width: 1280,
        height: 790,
        focused: false
      }).catch(() => null);
      if (created && typeof created.id === 'number') {
        popupWinId = created.id;
      }
    }
  } catch (e) {}

  videoOverlayEnabled = true;
  videoOverlayTabId = tabId;
  videoOverlayPopupWinId = popupWinId;
  videoOverlayOrigWinId = origWinId;
  videoOverlayOrigIndex = origIndex;
  videoOverlayTitleToken = generateVfTitleToken();
  pinnedVideoFollowTabId = tabId;
  videoFollowEnabled = true;
  persistVideoFollowSession();

  // Start WS handshake & backend overlay before asking content script for initial telemetry.
  ensureVfWs();
  await fetchApi('/set_nav_hud', 'POST', {
    video_follow_enabled: true,
    video_overlay_enabled: true
  }).catch(() => {});

  await injectVideoFollowTab(tabId, target.url || '');
  try {
    chrome.tabs.sendMessage(
      tabId,
      {
        kind: 'GH_VF_SET_MIRROR',
        active: true,
        titleToken: videoOverlayTitleToken,
        tabCaptureActive: tabCaptureOk
      },
      () => { void (chrome.runtime && chrome.runtime.lastError); }
    );
  } catch (e) {}

  return {
    ok: true,
    enabled: true,
    tabId,
    tabCaptureActive: tabCaptureOk,
    titleToken: videoOverlayTitleToken
  };
}

async function disableVideoOverlay(notifyBackend = true) {
  const prevTabId = videoOverlayTabId;
  const prevOrigWinId = videoOverlayOrigWinId;
  const prevOrigIdx = videoOverlayOrigIndex;
  const prevPopupWinId = videoOverlayPopupWinId;
  videoOverlayEnabled = false;
  videoOverlayTabId = null;
  videoOverlayPopupWinId = null;
  videoOverlayOrigWinId = null;
  videoOverlayOrigIndex = null;
  videoOverlayTitleToken = null;
  lastVfTelemetry = null;
  persistVideoFollowSession();

  await stopVfTabCaptureKeepAlive();
  if (typeof prevTabId === 'number') {
    try {
      chrome.tabs.sendMessage(
        prevTabId,
        { kind: 'GH_VF_SET_MIRROR', active: false, titleToken: null, tabCaptureActive: false },
        () => { void (chrome.runtime && chrome.runtime.lastError); }
      );
    } catch (e) {}
    if (
      typeof prevOrigWinId === 'number' &&
      prevOrigWinId !== prevPopupWinId &&
      EXT.tabs && typeof EXT.tabs.move === 'function'
    ) {
      await EXT.tabs.move(prevTabId, {
        windowId: prevOrigWinId,
        index: typeof prevOrigIdx === 'number' ? prevOrigIdx : -1
      }).catch(() => {});
    }
  }
  if (!videoFollowEnabled) closeVfWs();
  if (notifyBackend) {
    await fetchApi('/set_nav_hud', 'POST', { video_overlay_enabled: false }).catch(() => {});
  }
  return { ok: true, enabled: false };
}

function persistVideoFollowSession() {
  try {
    if (chrome.storage && chrome.storage.session && typeof chrome.storage.session.set === 'function') {
      chrome.storage.session.set({
        [VF_SESSION_KEY]: {
          pinnedTabId: pinnedVideoFollowTabId,
          verifiedTabId: verifiedVideoFollowTabId,
          autoPausedTabId: autoPausedVideoFollowTabId,
          overlayEnabled: videoOverlayEnabled,
          overlayTabId: videoOverlayTabId,
          overlayPopupWinId: videoOverlayPopupWinId,
          overlayOrigWinId: videoOverlayOrigWinId,
          overlayOrigIndex: videoOverlayOrigIndex,
          overlayTitleToken: videoOverlayTitleToken,
          keepAliveActive: vfKeepAliveActive
        }
      }, () => { void (chrome.runtime && chrome.runtime.lastError); });
    }
  } catch (e) {}
}

async function restoreVideoFollowSession() {
  if (videoFollowSessionLoaded) return;
  videoFollowSessionLoaded = true;
  try {
    if (!chrome.storage || !chrome.storage.session || typeof chrome.storage.session.get !== 'function') return;
    await new Promise((resolve) => {
      chrome.storage.session.get({ [VF_SESSION_KEY]: null }, (stored) => {
        void (chrome.runtime && chrome.runtime.lastError);
        const s = stored && stored[VF_SESSION_KEY];
        if (s && typeof s === 'object') {
          if (pinnedVideoFollowTabId === null && typeof s.pinnedTabId === 'number' && s.pinnedTabId > 0) {
            pinnedVideoFollowTabId = s.pinnedTabId;
          }
          if (verifiedVideoFollowTabId === null && typeof s.verifiedTabId === 'number' && s.verifiedTabId > 0) {
            verifiedVideoFollowTabId = s.verifiedTabId;
          }
          if (autoPausedVideoFollowTabId === null && typeof s.autoPausedTabId === 'number' && s.autoPausedTabId > 0) {
            autoPausedVideoFollowTabId = s.autoPausedTabId;
          }
          if (!videoOverlayEnabled && s.overlayEnabled === true && typeof s.overlayTabId === 'number' && s.overlayTabId > 0) {
            videoOverlayEnabled = true;
            videoOverlayTabId = s.overlayTabId;
            videoOverlayPopupWinId = typeof s.overlayPopupWinId === 'number' ? s.overlayPopupWinId : null;
            videoOverlayOrigWinId = typeof s.overlayOrigWinId === 'number' ? s.overlayOrigWinId : null;
            videoOverlayOrigIndex = typeof s.overlayOrigIndex === 'number' ? s.overlayOrigIndex : null;
            videoOverlayTitleToken = typeof s.overlayTitleToken === 'string' && /^GH-VF-[A-Za-z0-9-]{4,18}$/.test(s.overlayTitleToken)
              ? s.overlayTitleToken
              : null;
            vfKeepAliveActive = Boolean(s.keepAliveActive);
          }
        }
        resolve();
      });
    });
  } catch (e) {}
}

function isVideoFollowTabUrl(rawUrl) {
  if (typeof rawUrl !== 'string' || rawUrl.length > 512) return false;
  return (
    /^https:\/\/(?:www|m)\.youtube\.com\/(?:watch\b|live\/[^/?#]+)/.test(rawUrl) ||
    // Outside China Bilibili adds a language to the path: /en/video/BV...
    /^https:\/\/(?:www|m)\.bilibili\.com\/(?:[a-z]{2}\/)?video\/(?:BV[A-Za-z0-9]{10}|av\d{1,12})\b/.test(rawUrl) ||
    /^https:\/\/www\.bilibili\.com\/(?:[a-z]{2}\/)?list\/[^/?#]+/.test(rawUrl)
  );
}

function isVideoFollowSender(sender) {
  if (!sender || sender.id !== chrome.runtime.id) return false;
  const tab = sender.tab;
  if (!tab || typeof tab.id !== 'number' || tab.id < 0) return false;
  return isVideoFollowTabUrl(sender.url || tab.url || '');
}

function videoFollowOriginForUrl(rawUrl) {
  if (/^https:\/\/m\.youtube\.com\//.test(rawUrl)) return 'https://m.youtube.com/*';
  if (/^https:\/\/www\.youtube\.com\//.test(rawUrl)) return 'https://www.youtube.com/*';
  if (/^https:\/\/m\.bilibili\.com\//.test(rawUrl)) return 'https://m.bilibili.com/*';
  if (/^https:\/\/www\.bilibili\.com\//.test(rawUrl)) return 'https://www.bilibili.com/*';
  return '';
}

function stopVideoFollowTab(tabId) {
  if (typeof tabId !== 'number') return;
  try {
    chrome.tabs.sendMessage(tabId, { kind: 'GH_VF_STOP' }, () => {
      void (chrome.runtime && chrome.runtime.lastError);
    });
  } catch (e) {}
  videoFollowTabIds.delete(tabId);
  if (frozenVideoFollowTabId === tabId) frozenVideoFollowTabId = null;
}

async function listVideoFollowTabs() {
  await restoreVideoFollowSession();
  const all = await EXT.tabs.query({}).catch(() => []);
  const matching = (all || []).filter((t) => t && typeof t.id === 'number' && isVideoFollowTabUrl(t.url || ''));
  let sessionDirty = false;
  if (pinnedVideoFollowTabId !== null && !matching.some((t) => t.id === pinnedVideoFollowTabId)) {
    pinnedVideoFollowTabId = null;
    sessionDirty = true;
  }
  if (verifiedVideoFollowTabId !== null && !matching.some((t) => t.id === verifiedVideoFollowTabId)) {
    verifiedVideoFollowTabId = null;
    sessionDirty = true;
  }
  if (autoPausedVideoFollowTabId !== null && !matching.some((t) => t.id === autoPausedVideoFollowTabId)) {
    autoPausedVideoFollowTabId = null;
    sessionDirty = true;
  }
  if (sessionDirty) persistVideoFollowSession();
  return {
    activeTabId: activeVideoFollowTabId,
    pinnedTabId: pinnedVideoFollowTabId,
    verifiedTabId: verifiedVideoFollowTabId,
    overlayEnabled: videoOverlayEnabled,
    overlayTabId: videoOverlayTabId,
    tabCaptureActive: vfKeepAliveActive,
    frozen: frozenVideoFollowTabId !== null && frozenVideoFollowTabId === activeVideoFollowTabId,
    tabs: matching.map((t) => ({
      id: t.id,
      title: String(t.title || t.url || '').slice(0, 90),
      audible: Boolean(t.audible),
      active: Boolean(t.active),
      verified: t.id === verifiedVideoFollowTabId
    }))
  };
}

function chooseSingleVideoFollowTab(matching, nowMs = Date.now()) {
  if (!Array.isArray(matching) || matching.length === 0) return null;
  for (const [tid, exp] of deprioritizedVideoTabs.entries()) {
    if (exp <= nowMs) deprioritizedVideoTabs.delete(tid);
  }
  // 1. User-pinned tab always wins.
  if (pinnedVideoFollowTabId !== null) {
    const pinned = matching.find((t) => t.id === pinnedVideoFollowTabId);
    if (pinned) return pinned;
    pinnedVideoFollowTabId = null;
  }
  // 2. Auto-paused guide tab NEVER loses its slot to an audible music tab while waiting for catch-up.
  if (autoPausedVideoFollowTabId !== null) {
    const pausedTab = matching.find((t) => t.id === autoPausedVideoFollowTabId);
    if (pausedTab) return pausedTab;
    autoPausedVideoFollowTabId = null;
  }
  // 3. CV-verified Genshin guide tab keeps sticky ownership even when muted alongside a music tab.
  if (verifiedVideoFollowTabId !== null) {
    const verifiedTab = matching.find((t) => t.id === verifiedVideoFollowTabId);
    if (verifiedTab) return verifiedTab;
    verifiedVideoFollowTabId = null;
  }
  // 4. Filter out recently deprioritized non-Genshin tabs (music/MV/podcast) when another candidate exists.
  const eligible = matching.filter((t) => !(deprioritizedVideoTabs.get(t.id) > nowMs));
  const pool = eligible.length > 0 ? eligible : matching;

  if (activeVideoFollowTabId !== null) {
    const cur = pool.find((t) => t.id === activeVideoFollowTabId);
    if (cur && (cur.audible || !pool.some((t) => t.audible))) return cur;
  }
  const audibleActive = pool.find((t) => t.audible && t.active);
  if (audibleActive) return audibleActive;
  const audible = pool.find((t) => t.audible);
  if (audible) return audible;
  const activeTab = pool.find((t) => t.active);
  return activeTab || pool[0];
}

async function injectVideoFollowTab(tabId, url) {
  if (!videoFollowEnabled || typeof tabId !== 'number' || !isVideoFollowTabUrl(url)) return;
  const origin = videoFollowOriginForUrl(url);
  if (!origin) return;
  const allowed = await hasGuideVideoOriginPermission(origin);
  if (!allowed || !videoFollowEnabled) return;
  // Stop every other video tab so two open YouTube/Bilibili tabs can never collide.
  for (const prevId of Array.from(videoFollowTabIds)) {
    if (prevId !== tabId) stopVideoFollowTab(prevId);
  }
  activeVideoFollowTabId = tabId;
  try {
    await EXT.scripting.executeScript({
      target: { tabId },
      files: ['video_follow.js']
    });
    videoFollowTabIds.add(tabId);
  } catch (e) {}
}

async function syncVideoFollowTabs() {
  if (!videoFollowEnabled) return;
  await restoreVideoFollowSession();
  try {
    const tabs = await EXT.tabs.query({});
    const matching = (tabs || []).filter(
      (tab) => tab && typeof tab.id === 'number' && isVideoFollowTabUrl(tab.url || '')
    );
    const chosen = chooseSingleVideoFollowTab(matching);
    if (!chosen) {
      stopVideoFollowAll();
      return;
    }
    await injectVideoFollowTab(chosen.id, chosen.url || '');
  } catch (e) {}
}

function handleVideoFollowCommand(cmd) {
  if ((!videoFollowEnabled && !videoOverlayEnabled) || !cmd || typeof cmd !== 'object') return;
  if (cmd.browser_id && String(cmd.browser_id) !== BROWSER_INSTANCE_ID) return;
  const seq = Number(cmd.cmd_seq) || 0;
  if (seq > 0) {
    if (seq <= vfLastCmdSeq) return;
    vfLastCmdSeq = seq;
  }
  const action = String(cmd.action || '');
  if (action === 'close_overlay') {
    disableVideoOverlay(false);
    return;
  }
  if (action === 'restore_source') {
    if (typeof videoOverlayPopupWinId === 'number' && EXT.windows && typeof EXT.windows.update === 'function') {
      EXT.windows.update(videoOverlayPopupWinId, { state: 'normal', focused: false }).catch(() => {});
    }
    return;
  }
  const targetId =
    (typeof cmd.tab_id === 'number' && cmd.tab_id > 0 && videoFollowTabIds.has(cmd.tab_id))
      ? cmd.tab_id
      : (videoOverlayTabId || activeVideoFollowTabId);
  if (typeof targetId !== 'number' || targetId <= 0) return;
  if ((action === 'play_pause' || action === 'seek_to') && targetId === autoPausedVideoFollowTabId) {
    autoPausedVideoFollowTabId = null;
    persistVideoFollowSession();
  }
  try {
    chrome.tabs.sendMessage(
      targetId,
      {
        kind: 'GH_VF_CMD',
        action,
        deltaS: Number(cmd.delta_s) || 0,
        timeS: Number(cmd.time_s) || 0,
        rate: Number(cmd.rate) || 1.0
      },
      () => { void (chrome.runtime && chrome.runtime.lastError); }
    );
  } catch (e) {}
}

function stopVideoFollowAll() {
  for (const tabId of Array.from(videoFollowTabIds)) {
    stopVideoFollowTab(tabId);
  }
  videoFollowTabIds.clear();
  activeVideoFollowTabId = null;
  frozenVideoFollowTabId = null;
}

function setVideoFollowEnabled(next) {
  const want = Boolean(next);
  if (want === videoFollowEnabled) {
    if (want) syncVideoFollowTabs();
    return;
  }
  videoFollowEnabled = want;
  if (want) {
    syncVideoFollowTabs();
    ensureVfWs();
  } else {
    if (videoOverlayEnabled) {
      disableVideoOverlay(false);
    }
    closeVfWs();
    pinnedVideoFollowTabId = null;
    verifiedVideoFollowTabId = null;
    autoPausedVideoFollowTabId = null;
    deprioritizedVideoTabs.clear();
    persistVideoFollowSession();
    stopVideoFollowAll();
  }
}

async function forwardVideoFollowFrame(tabId, msg) {
  const b64 = typeof msg.jpegBase64 === 'string' ? msg.jpegBase64 : '';
  let bytes = new Uint8Array(0);
  if (b64.length > 0) {
    if (b64.length > 132000) return { ok: false, enabled: videoFollowEnabled, action: 'none' };
    try {
      const bin = atob(b64);
      bytes = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    } catch (e) {
      return { ok: false, enabled: videoFollowEnabled, action: 'none' };
    }
  }
  const q = new URLSearchParams({
    tab_id: String(tabId),
    browser_id: BROWSER_INSTANCE_ID,
    paused: String(Boolean(msg.paused)),
    manual_resume: String(Boolean(msg.manualResume)),
    cut: String(Boolean(msg.cut)),
    t: (Number.isFinite(Number(msg.t)) ? Number(msg.t) : 0).toFixed(2)
  });
  const headers = { 'Content-Type': 'image/jpeg' };
  if (IS_FIREFOX_EXT) {
    await ensureFirefoxAuthToken(false);
    if (firefoxAuthToken) headers['X-GH-Firefox-Token'] = firefoxAuthToken;
  }
  const res = await fetch(`${API_BASE}/video_follow_frame?${q}`, {
    method: 'POST',
    headers,
    body: bytes
  });
  if (!res.ok) return { ok: false, enabled: videoFollowEnabled, action: 'none' };
  const data = await res.json().catch(() => null);
  if (data && data.enabled === false) {
    setVideoFollowEnabled(false);
  } else if (data && data.ignored_non_owner !== true) {
    let dirty = false;
    if (data.locked === true) {
      deprioritizedVideoTabs.delete(tabId);
      if (verifiedVideoFollowTabId !== tabId) {
        verifiedVideoFollowTabId = tabId;
        dirty = true;
      }
    }
    if (data.action === 'pause') {
      if (autoPausedVideoFollowTabId !== tabId || verifiedVideoFollowTabId !== tabId) {
        autoPausedVideoFollowTabId = tabId;
        verifiedVideoFollowTabId = tabId;
        dirty = true;
      }
    } else if (data.action === 'resume' || msg.manualResume) {
      if (autoPausedVideoFollowTabId === tabId) {
        autoPausedVideoFollowTabId = null;
        dirty = true;
      }
    }
    if (dirty) persistVideoFollowSession();
  }
  return data;
}

if (EXT.tabs && EXT.tabs.onUpdated && typeof EXT.tabs.onUpdated.addListener === 'function') {
  EXT.tabs.onUpdated.addListener((tabId, changeInfo, tab) => {
    if (!videoFollowEnabled && !videoOverlayEnabled) {
      // The app may have started after the browser: ask it now, not at the next one-minute alarm.
      if (changeInfo && changeInfo.status === 'complete' && tab && isVideoFollowTabUrl(tab.url || '')) refreshStatusQuietly();
      return;
    }
    const url = (changeInfo && changeInfo.url) || (tab && tab.url) || '';
    if (videoOverlayEnabled && tabId === videoOverlayTabId) {
      if (changeInfo && changeInfo.url && !isVideoFollowTabUrl(changeInfo.url)) {
        // User navigated away from YouTube/Bilibili inside the mirrored popup: stop mirroring safely.
        disableVideoOverlay(true);
        return;
      }
      if (changeInfo && changeInfo.status === 'complete' && isVideoFollowTabUrl(url)) {
        // Hard reload (F5) or Bilibili next-episode navigation: re-inject and re-attach mirror token.
        injectVideoFollowTab(tabId, url).then(() => {
          if (!videoOverlayEnabled || tabId !== videoOverlayTabId) return;
          try {
            chrome.tabs.sendMessage(
              tabId,
              {
                kind: 'GH_VF_SET_MIRROR',
                active: true,
                titleToken: videoOverlayTitleToken,
                tabCaptureActive: vfKeepAliveActive
              },
              () => { void (chrome.runtime && chrome.runtime.lastError); }
            );
          } catch (e) {}
        }).catch(() => {});
      }
    }
    if (!videoFollowEnabled) return;
    if (changeInfo && changeInfo.url) {
      deprioritizedVideoTabs.delete(tabId);
      if (frozenVideoFollowTabId === tabId) frozenVideoFollowTabId = null;
      let dirty = false;
      if (autoPausedVideoFollowTabId === tabId) {
        autoPausedVideoFollowTabId = null;
        dirty = true;
      }
      if (verifiedVideoFollowTabId === tabId) {
        verifiedVideoFollowTabId = null;
        dirty = true;
      }
      if (dirty) persistVideoFollowSession();
    }
    const relevant =
      Boolean(changeInfo && (changeInfo.status === 'complete' || changeInfo.url || typeof changeInfo.audible === 'boolean'));
    if (relevant && (isVideoFollowTabUrl(url) || tabId === activeVideoFollowTabId || tabId === pinnedVideoFollowTabId)) {
      syncVideoFollowTabs();
    }
  });
}

if (EXT.tabs && EXT.tabs.onRemoved && typeof EXT.tabs.onRemoved.addListener === 'function') {
  EXT.tabs.onRemoved.addListener((tabId) => {
    videoFollowTabIds.delete(tabId);
    deprioritizedVideoTabs.delete(tabId);
    if (frozenVideoFollowTabId === tabId) frozenVideoFollowTabId = null;
    let dirty = false;
    if (pinnedVideoFollowTabId === tabId) { pinnedVideoFollowTabId = null; dirty = true; }
    if (verifiedVideoFollowTabId === tabId) { verifiedVideoFollowTabId = null; dirty = true; }
    if (autoPausedVideoFollowTabId === tabId) { autoPausedVideoFollowTabId = null; dirty = true; }
    if (dirty) persistVideoFollowSession();
    if (activeVideoFollowTabId === tabId) {
      activeVideoFollowTabId = null;
      if (videoFollowEnabled) syncVideoFollowTabs();
    }
    if (videoOverlayEnabled && videoOverlayTabId === tabId) {
      disableVideoOverlay(true);
    }
  });
}

chrome.alarms.onAlarm.addListener((alarm) => {
  if (!alarm) return;
  if (alarm.name === GUIDE_VIDEO_IDLE_ALARM) {
    if (activeGuideVideoSessionId === 0) {
      closeGuideVideoPlayerNow();
    }
    return;
  }
  if (alarm.name !== ALARM_NAME) return;
  if (ports.size > 0) {
    ensurePolling();
  } else {
    refreshStatusQuietly();
    reinjectOpenMapTabs();
  }
});

chrome.runtime.onInstalled.addListener(() => {
  updateBadge(false, false);
  ensureAlarm();
  refreshStatusQuietly();
  reinjectOpenMapTabs();
});

chrome.runtime.onStartup.addListener(() => {
  updateBadge(false, false);
  ensureAlarm();
  refreshStatusQuietly();
  reinjectOpenMapTabs();
});

updateBadge(false, false);
ensureAlarm();
refreshStatusQuietly();
reinjectOpenMapTabs();
