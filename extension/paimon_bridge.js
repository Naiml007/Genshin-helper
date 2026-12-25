// Isolated-world 1-Tap Wish Import bar for https://paimon.moe/wish/import.
//
// Security guarantees:
// - Runs strictly in the extension's ISOLATED world (never MAIN).
// - Never listens to window.postMessage or page-dispatched custom events.
// - Mounts inside a closed Shadow DOM (`mode: 'closed'`) so third-party page/ad
//   scripts cannot inspect or tamper with its controls.
// - Requires `event.isTrusted === true` on user actions and never receives the
//   raw HoYoverse `authkey` URL in message responses.
(function () {
  'use strict';

  if (typeof chrome === 'undefined' || !chrome.runtime || !chrome.runtime.id) return;

  if (window.__gh_paimon_bridge_check && window.__gh_paimon_bridge_check()) {
    return;
  }
  window.__gh_paimon_bridge_check = () => Boolean(typeof chrome !== 'undefined' && chrome.runtime && chrome.runtime.id);

  const HOST_ID = 'gh-paimon-1tap-host';
  const STORAGE_KEY_LANG = 'gh_lang';
  const STORAGE_KEY_PREFS = 'gh_paimon_prefs';
  const SUPPORTED_LANGS = new Set(['vi', 'en', 'ja', 'ru', 'zh-hans']);

  let bundles = { vi: {}, en: {}, ja: {}, ru: {}, 'zh-hans': {} };
  let activeLang = detectBrowserLang();
  let prefs = { server: 'auto', autoSave: false, inPageBtn: true };
  let dismissedForSession = false;
  let hostEl = null;
  let shadowRoot = null;
  let uiRefs = null;
  let busy = false;
  let engineOffline = false;
  let watcherTerminal = false;
  let lastPath = window.location.pathname;
  let routeDebounce = null;

  function detectBrowserLang() {
    try {
      const nav = (navigator.languages && navigator.languages[0]) || navigator.language || 'en';
      const lower = String(nav).toLowerCase();
      if (lower.startsWith('vi')) return 'vi';
      if (lower.startsWith('ja')) return 'ja';
      if (lower.startsWith('ru')) return 'ru';
      if (/^(zh|chs|chinese|zh-(hans|chs|cn|sg|my)(-.*)?)$/.test(lower)) return 'zh-hans';
    } catch (_) {}
    return 'en';
  }

  function t(key, params) {
    const prim = (bundles[activeLang] && bundles[activeLang][key]) || '';
    const fall = (bundles.en && bundles.en[key]) || '';
    let out = prim || fall || key;
    if (params && typeof params === 'object') {
      out = String(out).replace(/\{(\w+)\}/g, (m, k) => (
        Object.prototype.hasOwnProperty.call(params, k) && params[k] !== undefined && params[k] !== null
          ? String(params[k])
          : m
      ));
    }
    return out;
  }

  function isOnWishImportPage() {
    return (
      window.location.protocol === 'https:' &&
      window.location.hostname === 'paimon.moe' &&
      window.location.pathname.startsWith('/wish/import')
    );
  }

  function storageGet(keys) {
    return new Promise((resolve) => {
      try {
        if (chrome.storage && chrome.storage.local) {
          chrome.storage.local.get(keys, (items) => {
            void (chrome.runtime && chrome.runtime.lastError);
            resolve(items || {});
          });
          return;
        }
      } catch (_) {}
      resolve({});
    });
  }

  function sendBg(msg) {
    return new Promise((resolve) => {
      try {
        chrome.runtime.sendMessage(msg, (res) => {
          const err = chrome.runtime && chrome.runtime.lastError;
          if (err) {
            resolve({ ok: false, error: err.message });
            return;
          }
          resolve(res || { ok: false });
        });
      } catch (e) {
        resolve({ ok: false, error: (e && e.message) || 'Extension error' });
      }
    });
  }

  function formatAge(secs) {
    if (typeof secs !== 'number' || !Number.isFinite(secs) || secs < 0) return '';
    if (secs < 60) return t('popup.wish.age_seconds', { n: Math.round(secs) });
    if (secs < 3600) return t('popup.wish.age_minutes', { n: Math.floor(secs / 60) });
    return t('popup.wish.age_hours', { n: Math.floor(secs / 3600) });
  }

  function errorTextFromCode(code) {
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

  function applyStatus(tone, text) {
    if (!uiRefs) return;
    uiRefs.dot.className = `gh-dot ${tone ? `is-${tone}` : ''}`.trim();
    uiRefs.status.textContent = text || '';
  }

  function serverLabel(val) {
    switch (String(val || 'auto').toLowerCase()) {
      case 'asia': return 'Asia';
      case 'na':
      case 'america': return 'NA';
      case 'eu':
      case 'europe': return 'EU';
      case 'tw':
      case 'hk':
      case 'mo': return 'TW/HK/MO';
      case 'cn': return 'CN';
      default: return 'Auto';
    }
  }

  function applyLocalization() {
    if (!uiRefs) return;
    uiRefs.title.textContent = t('paimon.bar.title');
    uiRefs.btnLabel.textContent = busy ? t('paimon.bar.importing_btn') : t('paimon.bar.import_btn');
    uiRefs.btn.disabled = busy || engineOffline;
    uiRefs.btn.classList.toggle('is-offline', engineOffline && !busy);
    uiRefs.closeBtn.setAttribute('aria-label', t('paimon.bar.close_aria'));
    uiRefs.closeBtn.setAttribute('title', t('paimon.bar.close_aria'));
    uiRefs.recheckBtn.setAttribute('aria-label', t('importer.status.recheck_btn'));
    uiRefs.recheckBtn.setAttribute('title', t('importer.status.recheck_btn'));
    uiRefs.chipServer.textContent = serverLabel(prefs.server);
    uiRefs.chipAutoSave.textContent = prefs.autoSave
      ? `${t('popup.wish.auto_save_label')}: ON`
      : `${t('popup.wish.auto_save_label')}: OFF`;
    uiRefs.chipAutoSave.classList.toggle('is-on', Boolean(prefs.autoSave));
  }

  function buildBannerDom(root) {
    const style = document.createElement('style');
    style.textContent = `
      :host {
        all: initial;
        display: block;
        font-family: 'Be Vietnam Pro', 'Segoe UI', -apple-system, BlinkMacSystemFont, Roboto, Arial, sans-serif;
      }
      .gh-bar {
        display: flex;
        align-items: center;
        justify-content: space-between;
        gap: 12px;
        flex-wrap: wrap;
        padding: 10px 14px;
        border-radius: 12px;
        background: linear-gradient(135deg, rgba(26, 30, 40, 0.96), rgba(34, 40, 54, 0.96));
        border: 1px solid rgba(211, 188, 142, 0.45);
        box-shadow: 0 8px 24px rgba(10, 12, 18, 0.42), inset 0 0 0 1px rgba(211, 188, 142, 0.14);
        color: #F2ECE0;
        font-size: 13px;
        line-height: 1.35;
        box-sizing: border-box;
      }
      .gh-bar.is-floating {
        position: fixed;
        right: 20px;
        bottom: 20px;
        z-index: 2147483000;
        max-width: 480px;
      }
      .gh-left {
        display: flex;
        align-items: center;
        gap: 10px;
        min-width: 0;
        flex: 1 1 240px;
      }
      .gh-badge {
        width: 28px;
        height: 28px;
        border-radius: 8px;
        background: #151923;
        border: 1px solid rgba(211, 188, 142, 0.36);
        color: #E4CF9F;
        display: flex;
        align-items: center;
        justify-content: center;
        flex-shrink: 0;
      }
      .gh-meta {
        display: flex;
        flex-direction: column;
        gap: 2px;
        min-width: 0;
      }
      .gh-title-row {
        display: flex;
        align-items: center;
        gap: 7px;
      }
      .gh-title {
        font-size: 13px;
        font-weight: 600;
        color: #F2ECE0;
        white-space: nowrap;
      }
      .gh-dot {
        width: 7px;
        height: 7px;
        border-radius: 50%;
        background: #B0A89A;
        flex-shrink: 0;
      }
      .gh-dot.is-ok { background: #52C4A0; }
      .gh-dot.is-warn { background: #E0AB58; }
      .gh-dot.is-err { background: #EE827D; }
      .gh-status {
        font-size: 12px;
        color: #C2BAAB;
        word-break: break-word;
      }
      .gh-actions {
        display: flex;
        align-items: center;
        gap: 8px;
        flex-shrink: 0;
      }
      .gh-btn {
        appearance: none;
        display: inline-flex;
        align-items: center;
        gap: 7px;
        height: 32px;
        padding: 0 14px 0 6px;
        border-radius: 999px;
        border: 1px solid rgba(228, 207, 159, 0.55);
        background: #D3BC8E;
        color: #1A1E28;
        font-family: inherit;
        font-size: 12.5px;
        font-weight: 700;
        cursor: pointer;
        white-space: nowrap;
        transition: background-color 140ms ease, transform 100ms ease, opacity 140ms ease;
      }
      .gh-btn:hover:not(:disabled) {
        background: #E4CF9F;
      }
      .gh-btn:active:not(:disabled) {
        transform: scale(0.98);
      }
      .gh-btn:disabled {
        opacity: 0.6;
        cursor: wait;
      }
      .gh-btn.is-offline,
      .gh-btn.is-offline:disabled {
        opacity: 0.45;
        cursor: not-allowed;
      }
      .gh-btn:focus-visible,
      .gh-close:focus-visible,
      .gh-recheck:focus-visible {
        outline: 2px solid #E4CF9F;
        outline-offset: 2px;
      }
      .gh-chips {
        display: inline-flex;
        align-items: center;
        gap: 5px;
        flex-wrap: wrap;
      }
      .gh-chip {
        display: inline-flex;
        align-items: center;
        padding: 1px 7px;
        border-radius: 999px;
        border: 1px solid rgba(211, 188, 142, 0.28);
        background: rgba(21, 25, 35, 0.85);
        color: #C2BAAB;
        font-size: 11px;
        font-weight: 600;
        line-height: 1.4;
      }
      .gh-chip.is-on {
        border-color: rgba(82, 196, 160, 0.48);
        color: #A7F3D0;
      }
      .gh-recheck {
        appearance: none;
        width: 28px;
        height: 28px;
        border-radius: 50%;
        border: 1px solid rgba(211, 188, 142, 0.3);
        background: #151923;
        color: #C2BAAB;
        cursor: pointer;
        display: inline-flex;
        align-items: center;
        justify-content: center;
        padding: 0;
      }
      .gh-recheck:hover {
        border-color: rgba(211, 188, 142, 0.65);
        color: #F2ECE0;
      }
      @media (prefers-reduced-motion: reduce) {
        .gh-btn, .gh-close, .gh-recheck {
          transition: none !important;
        }
      }
      .gh-btn-disc {
        width: 22px;
        height: 22px;
        border-radius: 50%;
        background: #1A1E28;
        color: #E4CF9F;
        display: inline-flex;
        align-items: center;
        justify-content: center;
      }
      .gh-close {
        appearance: none;
        width: 24px;
        height: 24px;
        border-radius: 50%;
        border: 1px solid rgba(211, 188, 142, 0.25);
        background: #151923;
        color: #C2BAAB;
        font-size: 14px;
        line-height: 1;
        cursor: pointer;
        display: inline-flex;
        align-items: center;
        justify-content: center;
      }
      .gh-close:hover {
        border-color: rgba(211, 188, 142, 0.6);
        color: #F2ECE0;
      }
    `;

    const bar = document.createElement('div');
    bar.className = 'gh-bar';

    const left = document.createElement('div');
    left.className = 'gh-left';

    const badge = document.createElement('span');
    badge.className = 'gh-badge';
    badge.setAttribute('aria-hidden', 'true');
    const starSvg = createFourPointStarSvg(15);
    badge.appendChild(starSvg);

    const meta = document.createElement('div');
    meta.className = 'gh-meta';

    const titleRow = document.createElement('div');
    titleRow.className = 'gh-title-row';

    const dot = document.createElement('span');
    dot.className = 'gh-dot';

    const title = document.createElement('span');
    title.className = 'gh-title';

    const chips = document.createElement('span');
    chips.className = 'gh-chips';
    const chipServer = document.createElement('span');
    chipServer.className = 'gh-chip';
    const chipAutoSave = document.createElement('span');
    chipAutoSave.className = 'gh-chip';
    chips.append(chipServer, chipAutoSave);

    titleRow.append(dot, title, chips);

    const status = document.createElement('div');
    status.className = 'gh-status';

    meta.append(titleRow, status);
    left.append(badge, meta);

    const actions = document.createElement('div');
    actions.className = 'gh-actions';

    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'gh-btn';
    const disc = document.createElement('span');
    disc.className = 'gh-btn-disc';
    disc.setAttribute('aria-hidden', 'true');
    disc.appendChild(createFourPointStarSvg(12));
    const btnLabel = document.createElement('span');
    btn.append(disc, btnLabel);

    const recheckBtn = document.createElement('button');
    recheckBtn.type = 'button';
    recheckBtn.className = 'gh-recheck';
    recheckBtn.appendChild(createRefreshSvg(13));

    const closeBtn = document.createElement('button');
    closeBtn.type = 'button';
    closeBtn.className = 'gh-close';
    closeBtn.textContent = '×';

    btn.addEventListener('click', (e) => {
      if (!e.isTrusted || busy || engineOffline) return;
      void handleOneTapClick();
    });

    recheckBtn.addEventListener('click', (e) => {
      if (!e.isTrusted || busy) return;
      void refreshCacheProbe();
    });

    closeBtn.addEventListener('click', (e) => {
      if (!e.isTrusted) return;
      dismissedForSession = true;
      unmountBanner();
    });

    actions.append(btn, recheckBtn, closeBtn);
    bar.append(left, actions);
    root.append(style, bar);

    uiRefs = { bar, dot, title, status, btn, btnLabel, recheckBtn, closeBtn, chipServer, chipAutoSave };
    applyLocalization();
  }

  function createRefreshSvg(size) {
    const svgNs = 'http://www.w3.org/2000/svg';
    const svg = document.createElementNS(svgNs, 'svg');
    svg.setAttribute('width', String(size));
    svg.setAttribute('height', String(size));
    svg.setAttribute('viewBox', '0 0 24 24');
    svg.setAttribute('fill', 'none');
    svg.setAttribute('stroke', 'currentColor');
    svg.setAttribute('stroke-width', '2.1');
    svg.setAttribute('stroke-linecap', 'round');
    svg.setAttribute('stroke-linejoin', 'round');
    svg.setAttribute('aria-hidden', 'true');
    const path = document.createElementNS(svgNs, 'path');
    path.setAttribute('d', 'M21 12a9 9 0 1 1-2.64-6.36M21 3v6h-6');
    svg.appendChild(path);
    return svg;
  }

  function createFourPointStarSvg(size) {
    const svgNs = 'http://www.w3.org/2000/svg';
    const svg = document.createElementNS(svgNs, 'svg');
    svg.setAttribute('width', String(size));
    svg.setAttribute('height', String(size));
    svg.setAttribute('viewBox', '0 0 24 24');
    svg.setAttribute('fill', 'currentColor');
    svg.setAttribute('aria-hidden', 'true');
    const path = document.createElementNS(svgNs, 'path');
    path.setAttribute('d', 'M12 2L14.8 9.2L22 12L14.8 14.8L12 22L9.2 14.8L2 12L9.2 9.2Z');
    svg.appendChild(path);
    return svg;
  }

  async function refreshCacheProbe() {
    if (!uiRefs) return;
    applyStatus('warn', t('paimon.bar.checking'));
    const res = await sendBg({
      kind: 'PAIMON_CACHE_STATUS',
      serverHint: prefs.server || 'auto'
    });
    if (!uiRefs) return;
    if (!res || res.engineOffline) {
      engineOffline = true;
      applyLocalization();
      applyStatus('err', t('popup.wish.err_engine_offline'));
      return;
    }
    engineOffline = false;
    applyLocalization();
    if (res.cache_found) {
      const ageLabel = formatAge(res.cache_age_secs);
      applyStatus('ok', ageLabel ? t('paimon.bar.ready_age', { age: ageLabel }) : t('paimon.bar.ready'));
    } else if (res.game_found) {
      applyStatus('warn', t('paimon.bar.need_open_history'));
    } else {
      applyStatus('warn', t('popup.wish.err_game_not_found'));
    }
  }

  async function handleOneTapClick() {
    if (busy || !uiRefs) return;
    busy = true;
    watcherTerminal = false;
    uiRefs.btn.disabled = true;
    applyLocalization();
    applyStatus('warn', t('paimon.bar.extracting'));

    const res = await sendBg({
      kind: 'PAIMON_ONE_TAP_IMPORT',
      serverHint: prefs.server || 'auto',
      autoSave: Boolean(prefs.autoSave),
      uiMsgs: {
        importing: t('paimon.bar.importing_state'),
        readyToSave: t('paimon.bar.ready_to_save'),
        saved: t('paimon.bar.saved_state'),
        noNewData: t('paimon.bar.no_new_data'),
        errorPrefix: t('paimon.bar.page_error')
      }
    });

    busy = false;
    if (uiRefs) {
      uiRefs.btn.disabled = false;
      applyLocalization();
    }

    if (!res || !res.ok) {
      const msg = res && res.error_code
        ? errorTextFromCode(res.error_code)
        : (res && res.engineOffline ? t('popup.wish.err_engine_offline') : t('popup.wish.err_no_url'));
      applyStatus('err', msg);
      return;
    }

    if (!watcherTerminal) {
      applyStatus('ok', t('paimon.bar.started_server', { server: res.paimon_server || 'Asia' }));
    }
  }

  function mountBanner() {
    if (dismissedForSession || !prefs.inPageBtn || !isOnWishImportPage()) {
      unmountBanner();
      return;
    }
    if (hostEl && document.contains(hostEl)) return;

    const container = document.querySelector('div.max-w-screen-lg') || document.querySelector('main');
    const host = document.createElement('div');
    host.id = HOST_ID;
    host.style.marginBottom = '16px';

    shadowRoot = host.attachShadow({ mode: 'closed' });
    buildBannerDom(shadowRoot);

    if (container && container.firstChild) {
      container.insertBefore(host, container.firstChild);
      uiRefs.bar.classList.remove('is-floating');
    } else if (container) {
      container.appendChild(host);
      uiRefs.bar.classList.remove('is-floating');
    } else if (document.body) {
      document.body.appendChild(host);
      uiRefs.bar.classList.add('is-floating');
    } else {
      return;
    }

    hostEl = host;
    void refreshCacheProbe();
  }

  function unmountBanner() {
    if (hostEl && hostEl.parentNode) {
      hostEl.parentNode.removeChild(hostEl);
    }
    hostEl = null;
    shadowRoot = null;
    uiRefs = null;
  }

  function syncMountToRoute() {
    const curPath = window.location.pathname;
    if (curPath !== lastPath) {
      lastPath = curPath;
      dismissedForSession = false;
    }
    if (isOnWishImportPage() && prefs.inPageBtn && !dismissedForSession) {
      mountBanner();
    } else {
      unmountBanner();
    }
  }

  // Private isolated-world callback invoked by background.js executeScript watcher.
  window.__ghPaimonUpdateStatus = function (payload) {
    if (!payload || typeof payload !== 'object' || !uiRefs) return;
    if (payload.phase === 'importing') {
      applyStatus('warn', t('paimon.bar.importing_state'));
    } else if (payload.phase === 'ready_to_save') {
      watcherTerminal = true;
      applyStatus('ok', t('paimon.bar.ready_to_save'));
    } else if (payload.phase === 'saved') {
      watcherTerminal = true;
      applyStatus('ok', t('paimon.bar.saved_state'));
    } else if (payload.phase === 'no_new_data') {
      watcherTerminal = true;
      applyStatus('ok', t('paimon.bar.no_new_data'));
    } else if (payload.phase === 'error') {
      watcherTerminal = true;
      const detail = typeof payload.text === 'string' && payload.text.trim() ? `: ${payload.text.trim()}` : '';
      applyStatus('err', `${t('paimon.bar.page_error')}${detail}`);
    }
  };

  async function init() {
    const [bundleResp, stored] = await Promise.all([
      sendBg({ kind: 'GET_I18N_BUNDLES' }),
      storageGet([STORAGE_KEY_LANG, STORAGE_KEY_PREFS])
    ]);
    if (bundleResp && bundleResp.ok && bundleResp.bundles) {
      bundles = bundleResp.bundles;
    }
    if (stored && typeof stored[STORAGE_KEY_LANG] === 'string' && SUPPORTED_LANGS.has(stored[STORAGE_KEY_LANG])) {
      activeLang = stored[STORAGE_KEY_LANG];
    }
    if (stored && stored[STORAGE_KEY_PREFS] && typeof stored[STORAGE_KEY_PREFS] === 'object') {
      prefs = { ...prefs, ...stored[STORAGE_KEY_PREFS] };
    }

    syncMountToRoute();

    window.addEventListener('popstate', () => syncMountToRoute());
    const observer = new MutationObserver(() => {
      if (routeDebounce) clearTimeout(routeDebounce);
      routeDebounce = setTimeout(() => {
        routeDebounce = null;
        syncMountToRoute();
      }, 150);
    });
    if (document.body) {
      observer.observe(document.body, { childList: true, subtree: true });
    }

    if (chrome.storage && chrome.storage.onChanged) {
      chrome.storage.onChanged.addListener((changes, areaName) => {
        if (areaName !== 'local') return;
        if (changes[STORAGE_KEY_LANG]) {
          const nextLang = changes[STORAGE_KEY_LANG].newValue;
          activeLang = SUPPORTED_LANGS.has(nextLang) ? nextLang : detectBrowserLang();
          applyLocalization();
          if (uiRefs) void refreshCacheProbe();
        }
        if (changes[STORAGE_KEY_PREFS] && changes[STORAGE_KEY_PREFS].newValue) {
          prefs = { ...prefs, ...changes[STORAGE_KEY_PREFS].newValue };
          applyLocalization();
          syncMountToRoute();
        }
      });
    }
  }

  void init();
})();
