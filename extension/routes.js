(function () {
  'use strict';

  const t = (key, params) => (window.GHI18n ? window.GHI18n.t(key, params) : key);

  function sendBg(msg) {
    return new Promise((resolve) => {
      if (typeof chrome === 'undefined' || !chrome.runtime || typeof chrome.runtime.sendMessage !== 'function') {
        resolve({ ok: false, error: 'Extension runtime unavailable' });
        return;
      }
      try {
        chrome.runtime.sendMessage(msg, (res) => {
          const err = chrome.runtime.lastError;
          resolve(err ? { ok: false, error: err.message } : (res || { ok: false, error: 'Empty response' }));
        });
      } catch (err) {
        resolve({ ok: false, error: (err && err.message) ? err.message : 'sendMessage failed' });
      }
    });
  }

  function apiRequest(path, method = 'GET', body = null) {
    return sendBg({ kind: 'API_REQUEST', path, method, body });
  }

  function el(tag, className = '', text = '') {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text) node.textContent = text;
    return node;
  }

  function armInlineConfirm(btn, getIdleLabel, getConfirmLabel, onConfirm) {
    if (!btn) return;
    let timer = null;
    const disarm = () => {
      if (timer) {
        clearTimeout(timer);
        timer = null;
      }
      delete btn.dataset.confirmArmed;
      btn.classList.remove('is-confirm-armed');
      btn.textContent = getIdleLabel();
    };
    btn.addEventListener('click', async () => {
      if (btn.dataset.confirmArmed !== '1') {
        btn.dataset.confirmArmed = '1';
        btn.classList.add('is-confirm-armed');
        btn.textContent = getConfirmLabel();
        timer = setTimeout(disarm, 3000);
        return;
      }
      disarm();
      await onConfirm();
    });
  }

  function mapLevelToClass(level) {
    if (level === 'ok' || level === 'success') return 'is-success';
    if (level === 'err' || level === 'error') return 'is-error';
    if (level === 'warn' || level === 'warning') return 'is-warn';
    return '';
  }

  function showBanner(msg, level = 'info', progress = null) {
    const box = document.getElementById('global-banner');
    if (!box) return;
    if (!msg) {
      box.hidden = true;
      box.textContent = '';
      box.className = 'banner';
      return;
    }
    const cls = mapLevelToClass(level);
    box.className = cls ? `banner ${cls}` : 'banner';
    const textNode = el('span', 'banner-msg', msg);
    if (progress && typeof progress.total === 'number' && progress.total > 0) {
      const pct = Math.max(0, Math.min(100, Math.round((Number(progress.done || 0) / progress.total) * 100)));
      const track = el('div', 'banner-progress');
      track.setAttribute('role', 'progressbar');
      track.setAttribute('aria-valuemin', '0');
      track.setAttribute('aria-valuemax', '100');
      track.setAttribute('aria-valuenow', String(pct));
      const fill = el('div', 'banner-progress-fill');
      fill.style.width = `${pct}%`;
      track.appendChild(fill);
      box.replaceChildren(textNode, track);
    } else {
      box.replaceChildren(textNode);
    }
    box.hidden = false;
  }

  function inferRespawnHoursClient(title, filename) {
    const hay = `${title || ''} ${filename || ''}`.toLowerCase();
    if (/artifact|investigation|dogfood|fodder|di vat|di vật|tdv|圣遗物|狗粮|聖遺物|артефакт/.test(hay)) return 12;
    if (/mora|elite|monster|mob|quai|quái|锄地|精英|摩拉|モラ|精鋭|мора|элит/.test(hay)) return 24;
    if (/mineral|crystal|ore|mining|quang|quặng|khoang|khoáng|矿|水晶|鉱石|руда|кристалл/.test(hay)) return 72;
    return 48;
  }

  function resolveRespawnHours(r) {
    const n = Number(r && r.respawn_hours);
    if (Number.isFinite(n) && n > 0) return n;
    return inferRespawnHoursClient(r && r.title, r && r.filename);
  }

  function showToast(msg, level = 'info', durationMs = 3600) {
    if (!msg) return;
    const container = document.getElementById('toast-container');
    if (!container) return;
    while (container.children.length >= 4 && container.firstElementChild) {
      container.firstElementChild.remove();
    }
    const cls = mapLevelToClass(level);
    const toast = el('div', cls ? `toast-item ${cls}` : 'toast-item', msg);
    toast.setAttribute('role', 'status');
    toast.addEventListener('click', () => toast.remove());
    container.appendChild(toast);
    if (durationMs > 0) {
      setTimeout(() => {
        if (toast.isConnected) toast.remove();
      }, durationMs);
    }
  }

  function foldSearchText(str) {
    const katakanaFolded = String(str || '')
      .normalize('NFKC')
      .replace(/[\u30A1-\u30F6]/g, (ch) => String.fromCharCode(ch.charCodeAt(0) - 0x60));
    return katakanaFolded
      .replace(/đ/g, 'd')
      .replace(/Đ/g, 'd')
      .normalize('NFD')
      .replace(/[\u0300-\u036f]/g, '')
      .toLowerCase()
      .replace(/[^\p{L}\p{N}]+/gu, ' ')
      .trim();
  }

  function formatApiError(rawErr) {
    const msg = String(rawErr || '').trim();
    if (!msg) return t('routes.err.request_failed');
    const low = msg.toLowerCase();
    if (
      msg.includes('GITHUB_RATE_LIMIT')
      || low.includes('rate limit')
      || (low.includes('403') && low.includes('github'))
    ) {
      return t('routes.err.github_rate_limit');
    }
    if (low.includes('no matching route sections to merge')) {
      return t('routes.err.no_matching_sections');
    }
    return msg;
  }

  function stripHoyolabLangParam(urlObj) {
    for (const key of Array.from(urlObj.searchParams.keys())) {
      if (key.toLowerCase() === 'lang') {
        urlObj.searchParams.delete(key);
      }
    }
    if (urlObj.hash && urlObj.hash.includes('?')) {
      const qIdx = urlObj.hash.indexOf('?');
      const fragBase = urlObj.hash.slice(0, qIdx);
      const fragParams = new URLSearchParams(urlObj.hash.slice(qIdx + 1));
      for (const key of Array.from(fragParams.keys())) {
        if (key.toLowerCase() === 'lang') {
          fragParams.delete(key);
        }
      }
      const fragQs = fragParams.toString();
      urlObj.hash = fragQs ? `${fragBase}?${fragQs}` : fragBase;
    }
    return urlObj.href;
  }

  // Share links of the two official maps (HoYoLAB and Miyoushe).
  const ROUTE_SHARE_URL_PREFIXES = [
    'https://act.hoyolab.com/ys/app/interactive-map/',
    'https://act.mihoyo.com/ys/app/interactive-map/'
  ];

  function safeExternalUrl(rawUrl) {
    const raw = String(rawUrl || '').trim();
    if (!raw) return '';
    try {
      const u = new URL(raw);
      if (u.protocol !== 'https:' || u.username || u.password) return '';
      if (u.href.startsWith('https://github.com/babalae/bettergi-scripts-list/')) {
        return u.href;
      }
      if (['https://act.hoyolab.com', 'https://act.mihoyo.com'].includes(u.origin)) {
        return stripHoyolabLangParam(u);
      }
      return '';
    } catch (_e) {
      return '';
    }
  }

  function safeIconUrl(rawUrl) {
    const raw = String(rawUrl || '').trim();
    if (!raw) return '';
    try {
      const u = new URL(raw);
      if (u.protocol !== 'https:' || u.username || u.password) return '';
      const host = u.hostname.toLowerCase();
      if (
        host === 'hoyolab.com'
        || host.endsWith('.hoyolab.com')
        || host === 'hoyoverse.com'
        || host.endsWith('.hoyoverse.com')
        || host === 'mihoyo.com'
        || host.endsWith('.mihoyo.com')
      ) {
        return u.href;
      }
      return '';
    } catch (_e) {
      return '';
    }
  }

  function downloadJsonFile(filename, dataObj) {
    const cleanName = String(filename || 'route.ghroute.json').trim() || 'route.ghroute.json';
    const blob = new Blob([JSON.stringify(dataObj, null, 2)], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = cleanName;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1500);
  }

  function mapLabel(mapId) {
    const mid = Number(mapId || 2);
    switch (mid) {
      case 2: return t('routes.map.teyvat');
      case 7: return t('routes.map.enkanomiya');
      case 9: return t('routes.map.chasm');
      case 34: return t('routes.map.bygone');
      case 36: return t('routes.map.mountain');
      case 37: return t('routes.map.space');
      case 40: return t('routes.map.nodkrai');
      default: return `Map ${mid}`;
    }
  }

  // State
  let savedRoutes = [];
  let stagedImportFiles = [];
  let loadedPins = [];
  let loadedPinMapId = 2;
  let loadedPinProvider = 'hoyolab';
  let communityPacks = [];
  let communityTotalCount = 0;
  let communityHasMore = false;
  let communitySearchHint = '';
  let communityLoadingMore = false;
  let communityFetchedOnce = false;
  let engineOnline = false;
  let userPickedTab = false;
  let activeRouteStatus = null;
  let activePreviewPack = null;
  let activePreviewData = null;
  let previewReturnFocusEl = null;

  // Header & Status elements
  const btnLangToggle = document.getElementById('btn-lang-toggle');
  const dotEngine = document.getElementById('dot-engine');
  const engineStatusVal = document.getElementById('engine-status-val');
  const dotRoute = document.getElementById('dot-route');
  const activeRouteVal = document.getElementById('active-route-val');
  const activeRouteScopeBadge = document.getElementById('active-route-scope-badge');
  const chkRouteAutoPass = document.getElementById('chk-route-auto-pass');
  const chkRouteAutoDetour = document.getElementById('chk-route-auto-detour');
  const btnResetActiveTop = document.getElementById('btn-reset-active-top');
  const btnSaveActiveTop = document.getElementById('btn-save-active-top');
  const btnExportActiveTop = document.getElementById('btn-export-active-top');
  const btnClearActiveTop = document.getElementById('btn-clear-active-top');

  function syncLangTogglePill() {
    if (btnLangToggle && window.GHI18n) btnLangToggle.value = window.GHI18n.getLang();
  }

  async function refreshStatus() {
    const [stRes, rtRes] = await Promise.all([
      apiRequest('/status', 'GET'),
      apiRequest('/route', 'GET')
    ]);
    const online = Boolean(stRes && stRes.ok);
    engineOnline = online;
    if (dotEngine) {
      dotEngine.className = `dot ${online ? 'is-ok' : 'is-err'}`;
    }
    if (engineStatusVal) {
      engineStatusVal.textContent = online ? t('routes.status.engine_online') : t('routes.status.engine_offline');
    }
    const r = rtRes && rtRes.ok && rtRes.data ? rtRes.data : null;
    activeRouteStatus = (r && r.active) ? r : null;
    if (dotRoute) {
      dotRoute.className = `dot ${activeRouteStatus ? 'is-ok' : 'is-warn'}`;
    }
    if (activeRouteVal) {
      activeRouteVal.textContent = activeRouteStatus
        ? t('routes.status.active_fmt', {
            title: activeRouteStatus.title || 'Route',
            sec: Number(activeRouteStatus.active_section || 0) + 1,
            secs: Number(activeRouteStatus.section_count || 1),
            done: Number(activeRouteStatus.route_done ?? activeRouteStatus.collectibles_done ?? 0),
            total: Number(activeRouteStatus.route_total ?? activeRouteStatus.collectibles_total ?? 0)
          })
        : t('routes.status.none_active');
    }
    const hasRoute = Boolean(activeRouteStatus);
    if (activeRouteScopeBadge) {
      activeRouteScopeBadge.hidden = !(activeRouteStatus && activeRouteStatus.is_repeatable_farm);
    }
    if (chkRouteAutoPass) {
      let autoPass = false;
      if (activeRouteStatus && typeof activeRouteStatus.auto_pass_farm === 'boolean') {
        autoPass = activeRouteStatus.auto_pass_farm;
      } else if (stRes && stRes.ok && stRes.data && typeof stRes.data.route_auto_pass_farm === 'boolean') {
        autoPass = stRes.data.route_auto_pass_farm;
      }
      chkRouteAutoPass.checked = autoPass;
      chkRouteAutoPass.disabled = !online;
    }
    if (chkRouteAutoDetour) {
      let autoDetour = false;
      if (activeRouteStatus && typeof activeRouteStatus.auto_detour_nearby === 'boolean') {
        autoDetour = activeRouteStatus.auto_detour_nearby;
      } else if (stRes && stRes.ok && stRes.data && typeof stRes.data.route_auto_detour_nearby === 'boolean') {
        autoDetour = stRes.data.route_auto_detour_nearby;
      }
      chkRouteAutoDetour.checked = autoDetour;
      chkRouteAutoDetour.disabled = !online;
    }
    if (btnResetActiveTop) btnResetActiveTop.disabled = !hasRoute;
    if (btnSaveActiveTop) btnSaveActiveTop.disabled = !hasRoute;
    if (btnExportActiveTop) btnExportActiveTop.disabled = !hasRoute;
    if (btnClearActiveTop) btnClearActiveTop.disabled = !hasRoute;
  }

  // Tab switcher
  const tabButtons = Array.from(document.querySelectorAll('.hub-tab[data-tab]'));
  const tabPanels = {
    library: document.getElementById('panel-library'),
    import: document.getElementById('panel-import'),
    builder: document.getElementById('panel-builder'),
    community: document.getElementById('panel-community')
  };

  function activateTab(tabName) {
    for (const btn of tabButtons) {
      const name = btn.getAttribute('data-tab');
      const isActive = name === tabName;
      btn.classList.toggle('is-active', isActive);
      btn.setAttribute('aria-selected', isActive ? 'true' : 'false');
    }
    for (const [name, panel] of Object.entries(tabPanels)) {
      if (panel) panel.hidden = name !== tabName;
    }
    if (tabName === 'community' && !communityFetchedOnce) {
      loadCommunityCatalog(false);
    }
    if (tabName === 'library') {
      loadSavedLibrary();
    }
  }

  for (const btn of tabButtons) {
    btn.addEventListener('click', () => {
      userPickedTab = true;
      activateTab(btn.getAttribute('data-tab'));
    });
  }

  // Active route header buttons
  if (chkRouteAutoPass) {
    chkRouteAutoPass.addEventListener('change', async () => {
      const enabled = chkRouteAutoPass.checked;
      chkRouteAutoPass.disabled = true;
      const res = await apiRequest('/route', 'POST', { action: 'set_auto_pass', enabled });
      chkRouteAutoPass.disabled = false;
      if (res && res.ok) {
        showToast(t(enabled ? 'routes.autopass.updated_on' : 'routes.autopass.updated_off'), 'ok', 2400);
        refreshStatus();
      } else {
        chkRouteAutoPass.checked = !enabled;
        showToast(formatApiError(res && res.error), 'err');
      }
    });
  }

  if (chkRouteAutoDetour) {
    chkRouteAutoDetour.addEventListener('change', async () => {
      const enabled = chkRouteAutoDetour.checked;
      chkRouteAutoDetour.disabled = true;
      const res = await apiRequest('/route', 'POST', { action: 'set_auto_detour', enabled });
      chkRouteAutoDetour.disabled = false;
      if (res && res.ok) {
        showToast(t(enabled ? 'routes.autodetr.updated_on' : 'routes.autodetr.updated_off'), 'ok', 2400);
        refreshStatus();
      } else {
        chkRouteAutoDetour.checked = !enabled;
        showToast(formatApiError(res && res.error), 'err');
      }
    });
  }

  if (btnResetActiveTop) {
    armInlineConfirm(
      btnResetActiveTop,
      () => t('routes.lib.reset_btn'),
      () => t('routes.lib.reset_confirm'),
      async () => {
        btnResetActiveTop.disabled = true;
        const res = await apiRequest('/route', 'POST', { action: 'reset' });
        btnResetActiveTop.disabled = false;
        if (res && res.ok) {
          await Promise.all([refreshStatus(), loadSavedLibrary()]);
          showToast(t('routes.msg.reset_ok'), 'ok');
          showBanner(t('routes.msg.reset_ok'), 'ok');
        } else {
          const err = formatApiError(res && res.error);
          showBanner(err, 'err');
          showToast(err, 'err');
        }
      }
    );
  }

  if (btnSaveActiveTop) {
    btnSaveActiveTop.addEventListener('click', async () => {
      btnSaveActiveTop.disabled = true;
      const res = await apiRequest('/route', 'POST', { action: 'save' });
      btnSaveActiveTop.disabled = false;
      if (res && res.ok && res.data) {
        await loadSavedLibrary();
        const msg = t('routes.msg.saved', { file: res.data.filename || 'route.ghroute.json' });
        showBanner(msg, 'ok');
        showToast(msg, 'ok');
      } else {
        const err = formatApiError(res && res.error);
        showBanner(err, 'err');
        showToast(err, 'err');
      }
    });
  }

  if (btnExportActiveTop) {
    btnExportActiveTop.addEventListener('click', async () => {
      if (btnExportActiveTop.disabled) return;
      btnExportActiveTop.disabled = true;
      try {
        const res = await apiRequest('/route', 'POST', { action: 'export' });
        if (res && res.ok && res.data && res.data.doc) {
          const fname = res.data.filename || 'route.ghroute.json';
          downloadJsonFile(fname, res.data.doc);
          const msg = t('routes.msg.exported', { file: fname });
          showBanner(msg, 'ok');
          showToast(msg, 'ok');
        } else {
          const err = formatApiError(res && res.error);
          showBanner(err, 'err');
          showToast(err, 'err');
        }
      } finally {
        btnExportActiveTop.disabled = !activeRouteStatus;
      }
    });
  }

  if (btnClearActiveTop) {
    btnClearActiveTop.addEventListener('click', async () => {
      btnClearActiveTop.disabled = true;
      try {
        await apiRequest('/route', 'POST', { action: 'clear' });
        await sendBg({ kind: 'GH_CMD_ROUTE_CLEAR' }).catch((err) => void err);
        await Promise.all([refreshStatus(), loadSavedLibrary()]);
        showBanner(t('routes.msg.cleared'), 'info');
        showToast(t('routes.msg.cleared'), 'info', 2200);
      } finally {
        btnClearActiveTop.disabled = !activeRouteStatus;
      }
    });
  }

  // Tab 1: Saved Library
  const libSearch = document.getElementById('lib-search');
  const libList = document.getElementById('lib-list');
  const btnLibOpenFolder = document.getElementById('btn-lib-open-folder');
  const btnLibRefresh = document.getElementById('btn-lib-refresh');

  function renderSavedLibrary() {
    if (!libList) return;
    const q = foldSearchText(libSearch && libSearch.value ? libSearch.value : '');
    const qCompact = /[\u3040-\u9FFF]/.test(q) ? q.replace(/\s+/g, '') : '';
    const filtered = savedRoutes.filter((r) => {
      if (!q) return true;
      const fields = [foldSearchText(r.title), foldSearchText(r.filename), foldSearchText(r.provider)];
      if (fields.some((f) => f.includes(q))) return true;
      if (qCompact.length >= 2) {
        return fields.some((f) => f.replace(/\s+/g, '').includes(qCompact));
      }
      return false;
    });
    if (filtered.length === 0) {
      if (!engineOnline && savedRoutes.length === 0 && !q) {
        const offCard = el('div', 'offline-state-card');
        offCard.appendChild(el('p', 'offline-state-title', t('routes.lib.offline_title')));
        offCard.appendChild(el('p', 'offline-state-desc', t('routes.lib.offline_desc')));
        const retryBtn = el('button', 'btn btn-primary btn-sm', t('routes.lib.retry_btn'));
        retryBtn.type = 'button';
        retryBtn.addEventListener('click', async () => {
          retryBtn.disabled = true;
          await Promise.all([refreshStatus(), loadSavedLibrary()]);
          retryBtn.disabled = false;
        });
        offCard.appendChild(retryBtn);
        libList.replaceChildren(offCard);
        return;
      }
      const empty = el('div', 'empty-state');
      empty.appendChild(el('p', 'empty-title', t('routes.lib.empty')));
      libList.replaceChildren(empty);
      return;
    }

    const cards = filtered.map((r) => {
      const card = el('article', r.is_active ? 'route-item-card is-active' : 'route-item-card');
      const head = el('div', 'route-item-head');
      head.appendChild(el('div', 'route-item-title', r.title || r.filename));
      head.appendChild(el('div', 'route-item-sub', r.filename || ''));
      const badges = el('div', 'badge-row');
      if (r.is_active) badges.appendChild(el('span', 'badge badge--teal', t('routes.lib.active_badge')));
      badges.appendChild(el('span', 'badge badge--brass', mapLabel(r.map_id)));
      badges.appendChild(el('span', 'badge', t('routes.badge.sections', { count: Number(r.section_count || 0) })));
      badges.appendChild(el('span', 'badge badge--teal', t('routes.badge.stops', { count: Number(r.collectible_count || 0) })));
      if (r.repeatable) badges.appendChild(el('span', 'badge badge--brass', t('routes.lib.repeatable_badge')));
      const lastCompletedAt = Number(r.last_completed_at_ms || 0);
      if (lastCompletedAt > 0 && Number.isFinite(lastCompletedAt)) {
        const ageMs = Math.max(0, Date.now() - lastCompletedAt);
        const ageLabel = ageMs < 3600000
          ? t('page.route.age_min', { n: Math.max(1, Math.floor(ageMs / 60000)) })
          : (ageMs < 72 * 3600000
            ? t('page.route.age_hour', { n: Math.max(1, Math.floor(ageMs / 3600000)) })
            : t('page.route.age_day', { n: Math.max(1, Math.floor(ageMs / 86400000)) }));
        const respawnMs = resolveRespawnHours(r) * 3600000;
        const doneBadge = el(
          'span',
          (r.repeatable && ageMs >= respawnMs) ? 'badge badge--teal' : 'badge',
          `✓ ${ageLabel}`
        );
        try {
          doneBadge.title = t('routes.lib.last_done_title', {
            time: new Date(lastCompletedAt).toLocaleString(),
          });
        } catch (_) {
          doneBadge.title = ageLabel;
        }
        badges.appendChild(doneBadge);
      }
      if (r.provider) badges.appendChild(el('span', 'badge', r.provider));
      head.appendChild(badges);

      const totalStops = Number(r.collectible_count || 0);
      const doneStops = Math.min(Number(r.done_count || 0), totalStops);
      if (totalStops > 0) {
        const pct = Math.round((doneStops / totalStops) * 100);
        const progWrap = el('div', 'lib-progress-wrap');
        const bar = el('div', 'lib-progress-bar');
        const fill = el('div', 'lib-progress-fill');
        fill.style.width = `${pct}%`;
        bar.appendChild(fill);
        progWrap.appendChild(bar);
        progWrap.appendChild(el('span', '', t('routes.lib.progress_fmt', { done: doneStops, total: totalStops, pct })));
        head.appendChild(progWrap);
      }
      card.appendChild(head);

      const actions = el('div', 'route-item-actions');
      const btnLoad = el('button', 'btn btn-primary btn-sm', t('routes.lib.load_btn'));
      btnLoad.type = 'button';
      btnLoad.addEventListener('click', async () => {
        btnLoad.disabled = true;
        const res = await apiRequest('/route', 'POST', { action: 'load_saved', filename: r.filename });
        btnLoad.disabled = false;
        if (res && res.ok) {
          await sendBg({ kind: 'GH_CMD_ROUTE_IMPORT', payload: { fit: true } }).catch((err) => void err);
          await Promise.all([refreshStatus(), loadSavedLibrary()]);
          const msg = t('routes.msg.loaded', { title: r.title || r.filename });
          showBanner(msg, 'ok');
          showToast(msg, 'ok');
        } else {
          const err = formatApiError(res && res.error);
          showBanner(err, 'err');
          showToast(err, 'err');
        }
      });

      let btnReset = null;
      if (doneStops > 0 || r.is_active) {
        btnReset = el('button', 'btn btn-neutral btn-sm', t('routes.lib.reset_btn'));
        btnReset.type = 'button';
        armInlineConfirm(
          btnReset,
          () => t('routes.lib.reset_btn'),
          () => t('routes.lib.reset_confirm'),
          async () => {
            btnReset.disabled = true;
            const res = await apiRequest('/route', 'POST', { action: 'reset_saved', filename: r.filename });
            btnReset.disabled = false;
            if (res && res.ok) {
              await Promise.all([refreshStatus(), loadSavedLibrary()]);
              showBanner(t('routes.msg.reset_ok'), 'ok');
              showToast(t('routes.msg.reset_ok'), 'ok');
            } else {
              const err = formatApiError(res && res.error);
              showBanner(err, 'err');
              showToast(err, 'err');
            }
          }
        );
      }

      const btnExp = el('button', 'btn btn-secondary btn-sm', t('routes.lib.export_btn'));
      btnExp.type = 'button';
      btnExp.title = t('routes.lib.export_hint');
      btnExp.addEventListener('click', async () => {
        btnExp.disabled = true;
        const expRes = await apiRequest('/route', 'POST', { action: 'export', filename: r.filename });
        btnExp.disabled = false;
        if (expRes && expRes.ok && expRes.data && expRes.data.doc) {
          const outName = expRes.data.filename || r.filename;
          downloadJsonFile(outName, expRes.data.doc);
          const msg = t('routes.msg.exported', { file: outName });
          showBanner(msg, 'ok');
          showToast(msg, 'ok');
        } else {
          const err = formatApiError(expRes && expRes.error);
          showBanner(err, 'err');
          showToast(err, 'err');
        }
      });

      const btnDel = el('button', 'btn btn-danger btn-sm', t('routes.lib.delete_btn'));
      btnDel.type = 'button';
      armInlineConfirm(
        btnDel,
        () => t('routes.lib.delete_btn'),
        () => t('routes.lib.delete_confirm'),
        async () => {
          btnDel.disabled = true;
          const res = await apiRequest('/route', 'POST', { action: 'delete_saved', filename: r.filename });
          btnDel.disabled = false;
          if (res && res.ok) {
            await Promise.all([refreshStatus(), loadSavedLibrary()]);
            const msg = t('routes.msg.deleted', { file: r.filename });
            showBanner(msg, 'info');
            showToast(msg, 'info', 2200);
          } else {
            const err = formatApiError(res && res.error);
            showBanner(err, 'err');
            showToast(err, 'err');
          }
        }
      );

      actions.appendChild(btnLoad);
      if (btnReset) actions.appendChild(btnReset);
      actions.appendChild(btnExp);
      if (Number(r.section_count || 0) > 1) {
        const btnPickOnMap = el('button', 'btn btn-map btn-sm', t('routes.lib.pick_on_map_btn'));
        btnPickOnMap.type = 'button';
        btnPickOnMap.addEventListener('click', async () => {
          btnPickOnMap.disabled = true;
          const res = await apiRequest('/route', 'POST', { action: 'load_saved', filename: r.filename });
          btnPickOnMap.disabled = false;
          if (res && res.ok) {
            await sendBg({
              kind: 'GH_CMD_ROUTE_IMPORT',
              payload: {
                fit: 'all',
                openDrawer: true,
                focusMapTab: true,
                provider: r.provider || null
              }
            }).catch(() => {});
            await Promise.all([refreshStatus(), loadSavedLibrary()]);
            const msg = t('routes.msg.loaded', { title: r.title || r.filename });
            showBanner(msg, 'ok');
            showToast(msg, 'ok');
          } else {
            const err = formatApiError(res && res.error);
            showBanner(err, 'err');
            showToast(err, 'err');
          }
        });
        actions.appendChild(btnPickOnMap);
      }
      actions.appendChild(btnDel);
      card.appendChild(actions);
      return card;
    });
    libList.replaceChildren(...cards);
  }

  async function loadSavedLibrary() {
    const res = await apiRequest('/route', 'POST', { action: 'list_saved' });
    if (res && res.ok && res.data && Array.isArray(res.data.routes)) {
      savedRoutes = res.data.routes;
    } else {
      savedRoutes = [];
    }
    renderSavedLibrary();
  }

  if (libSearch) libSearch.addEventListener('input', renderSavedLibrary);
  if (btnLibRefresh) {
    btnLibRefresh.addEventListener('click', async () => {
      if (btnLibRefresh.disabled) return;
      btnLibRefresh.disabled = true;
      try {
        await loadSavedLibrary();
      } finally {
        btnLibRefresh.disabled = false;
      }
    });
  }
  if (btnLibOpenFolder) {
    btnLibOpenFolder.addEventListener('click', async () => {
      const res = await apiRequest('/route', 'POST', { action: 'open_routes_dir' });
      if (res && res.ok) {
        showToast(t('routes.msg.folder_opened'), 'ok', 2200);
      } else {
        showToast(formatApiError(res && res.error), 'err');
      }
    });
  }

  // Tab 2: Import / Merge Multi-File & Share URL
  const importDropzone = document.getElementById('import-dropzone');
  const importFilesInput = document.getElementById('import-files');
  const importChipRow = document.getElementById('import-chip-row');
  const importTitleInput = document.getElementById('import-title');
  const importMapFilter = document.getElementById('import-map-filter');
  const importSaveChk = document.getElementById('import-save-chk');
  const importActivateChk = document.getElementById('import-activate-chk');
  const btnImportMerge = document.getElementById('btn-import-merge');
  const btnImportExport = document.getElementById('btn-import-export');
  const btnImportClearFiles = document.getElementById('btn-import-clear-files');
  const importShareUrlInput = document.getElementById('import-share-url');
  const btnImportOpenUrl = document.getElementById('btn-import-open-url');

  function syncImportUi() {
    const hasFiles = stagedImportFiles.length > 0;
    if (btnImportMerge) btnImportMerge.disabled = !hasFiles;
    if (btnImportExport) btnImportExport.disabled = !hasFiles;
    if (btnImportClearFiles) btnImportClearFiles.disabled = !hasFiles;
    if (!importChipRow) return;
    importChipRow.hidden = !hasFiles;
    const chips = stagedImportFiles.map((item, idx) => {
      const chip = el('span', 'file-chip');
      chip.appendChild(el('span', '', item.filename));
      const rm = el('button', 'file-chip-rm', '×');
      rm.type = 'button';
      rm.addEventListener('click', () => {
        stagedImportFiles.splice(idx, 1);
        syncImportUi();
      });
      chip.appendChild(rm);
      return chip;
    });
    importChipRow.replaceChildren(...chips);
  }

  function extractRouteDocTitle(parsed) {
    if (!parsed || typeof parsed !== 'object') return '';
    if (typeof parsed.title === 'string' && parsed.title.trim()) return parsed.title.trim();
    if (parsed.info && typeof parsed.info.name === 'string' && parsed.info.name.trim()) {
      return parsed.info.name.trim();
    }
    return '';
  }

  async function ingestSelectedFiles(fileList) {
    if (!fileList || fileList.length === 0) return;
    let added = 0;
    for (const f of fileList) {
      try {
        const text = await f.text();
        const parsed = JSON.parse(text);
        stagedImportFiles.push({ filename: f.name, parsed });
        added += 1;
      } catch (err) {
        showBanner(t('routes.err.invalid_json', { file: f.name }), 'err');
      }
    }
    if (added > 0 && importTitleInput && !importTitleInput.value.trim()) {
      const base = stagedImportFiles[0].filename.replace(/\.(ghroute\.)?json$/i, '');
      if (stagedImportFiles.length === 1) {
        importTitleInput.value = extractRouteDocTitle(stagedImportFiles[0].parsed) || base;
      } else {
        importTitleInput.value = `${base} (+${stagedImportFiles.length - 1})`;
      }
    }
    syncImportUi();
  }

  if (importDropzone && importFilesInput) {
    importDropzone.addEventListener('click', () => {
      importFilesInput.value = '';
      importFilesInput.click();
    });
    importDropzone.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' || e.key === ' ') {
        e.preventDefault();
        importFilesInput.value = '';
        importFilesInput.click();
      }
    });
    importDropzone.addEventListener('dragover', (e) => {
      e.preventDefault();
      importDropzone.classList.add('is-dragover');
    });
    importDropzone.addEventListener('dragleave', () => importDropzone.classList.remove('is-dragover'));
    importDropzone.addEventListener('drop', (e) => {
      e.preventDefault();
      importDropzone.classList.remove('is-dragover');
      if (e.dataTransfer && e.dataTransfer.files) ingestSelectedFiles(e.dataTransfer.files);
    });
    importFilesInput.addEventListener('change', (e) => {
      if (e.target && e.target.files) ingestSelectedFiles(e.target.files);
    });
  }

  if (btnImportClearFiles) {
    btnImportClearFiles.addEventListener('click', () => {
      stagedImportFiles = [];
      syncImportUi();
    });
  }

  async function submitMultiImport(exportOnly) {
    if (stagedImportFiles.length === 0) return;
    const rawMap = importMapFilter ? Number(importMapFilter.value) : 0;
    const payload = {
      action: 'import_multi',
      items: stagedImportFiles.map((x) => x.parsed),
      title: importTitleInput ? importTitleInput.value.trim() : '',
      map_id: Number.isFinite(rawMap) && rawMap > 0 ? rawMap : null,
      save: exportOnly ? false : Boolean(importSaveChk && importSaveChk.checked),
      activate: exportOnly ? false : Boolean(importActivateChk && importActivateChk.checked)
    };
    if (btnImportMerge) btnImportMerge.disabled = true;
    if (btnImportExport) btnImportExport.disabled = true;
    const res = await apiRequest('/route', 'POST', payload);
    syncImportUi();
    if (res && res.ok && res.data && res.data.document) {
      if (exportOnly) {
        const fname = `${res.data.document.title || 'merged'}.ghroute.json`;
        downloadJsonFile(fname, res.data.document);
        const msg = t('routes.msg.exported', { file: fname });
        showBanner(msg, 'ok');
        showToast(msg, 'ok');
      } else {
        if (res.data.route && res.data.route.active) {
          await sendBg({ kind: 'GH_CMD_ROUTE_IMPORT', payload: { fit: true } }).catch(() => {});
        }
        const msg = t('routes.msg.imported', { title: res.data.document.title || 'Route', secs: res.data.document.sections.length });
        showBanner(msg, 'ok');
        showToast(msg, 'ok');
        refreshStatus();
        loadSavedLibrary();
      }
    } else {
      const err = formatApiError(res && res.error);
      showBanner(err, 'err');
      showToast(err, 'err');
    }
  }

  if (btnImportMerge) btnImportMerge.addEventListener('click', () => submitMultiImport(false));
  if (btnImportExport) btnImportExport.addEventListener('click', () => submitMultiImport(true));

  if (btnImportOpenUrl && importShareUrlInput) {
    btnImportOpenUrl.addEventListener('click', async () => {
      const rawUrl = importShareUrlInput.value.trim();
      if (!ROUTE_SHARE_URL_PREFIXES.some((prefix) => rawUrl.startsWith(prefix))) {
        showBanner(t('routes.err.invalid_url'), 'warn');
        return;
      }
      const res = await sendBg({ kind: 'GH_CMD_OPEN_ROUTE_URL', url: rawUrl });
      if (res && res.ok) {
        showBanner(t('routes.msg.opening_url'), 'ok');
      } else {
        showBanner((res && res.error) || t('routes.err.invalid_url'), 'err');
      }
    });
  }

  // Tab 3: Build from Pins (TSP)
  const builderProvider = document.getElementById('builder-provider');
  const builderMode = document.getElementById('builder-mode');
  const btnReadPins = document.getElementById('btn-read-pins');
  const builderPinSummary = document.getElementById('builder-pin-summary');
  const builderPinPreview = document.getElementById('builder-pin-preview');
  const builderTitle = document.getElementById('builder-title');
  const builderMaxStops = document.getElementById('builder-max-stops');
  const builderOptTsp = document.getElementById('builder-opt-tsp');
  const builderClusterTp = document.getElementById('builder-cluster-tp');
  const builderSaveChk = document.getElementById('builder-save-chk');
  const btnBuildActivate = document.getElementById('btn-build-activate');
  const btnBuildExport = document.getElementById('btn-build-export');

  function renderBuilderPins() {
    const count = loadedPins.length;
    if (btnBuildActivate) btnBuildActivate.disabled = count === 0;
    if (btnBuildExport) btnBuildExport.disabled = count === 0;
    if (builderPinSummary) {
      builderPinSummary.textContent = count > 0
        ? t('routes.builder.pin_summary', { count, map: mapLabel(loadedPinMapId), provider: loadedPinProvider })
        : '';
    }
    if (!builderPinPreview) return;
    if (count === 0) {
      builderPinPreview.hidden = true;
      builderPinPreview.replaceChildren();
      return;
    }
    builderPinPreview.hidden = false;
    const rows = loadedPins.slice(0, 12).map((p) => {
      const row = el('div', 'pin-preview-row');
      row.appendChild(el('span', '', p.name || p.id));
      row.appendChild(el('span', '', `(${Number(p.lat).toFixed(1)}, ${Number(p.lng).toFixed(1)})${p.is_custom ? ' ★' : ''}`));
      return row;
    });
    if (count > 12) {
      rows.push(el('div', 'pin-preview-row', t('routes.builder.more_pins', { count: count - 12 })));
    }
    builderPinPreview.replaceChildren(...rows);
  }

  if (btnReadPins) {
    btnReadPins.addEventListener('click', async () => {
      btnReadPins.disabled = true;
      showBanner('');
      const provider = builderProvider ? builderProvider.value : 'auto';
      const mode = builderMode ? builderMode.value : 'custom';
      const res = await sendBg({ kind: 'READ_MAP_TAB_PINS', provider, mode });
      if (res && res.ok && Array.isArray(res.pins)) {
        const unread = mode === 'custom' ? await fetchPinDetails(res.tabId, res.pins) : 0;
        loadedPins = res.pins;
        loadedPinMapId = Number(res.map_id || 2);
        loadedPinProvider = String(res.provider || provider || 'hoyolab');
        if (builderTitle && !builderTitle.value.trim()) {
          builderTitle.value = `${loadedPinProvider.toUpperCase()} ${mode === 'custom' ? 'Custom' : 'Visible'} Route (${mapLabel(loadedPinMapId)})`;
        }
        renderBuilderPins();
        if (loadedPins.length === 0) {
          showBanner(t('routes.builder.zero_pins'), 'warn');
        } else if (res.truncated) {
          showBanner(t('routes.builder.truncated', { count: loadedPins.length }), 'warn');
        } else if (unread > 0) {
          showBanner(t('routes.pins.details_missing', { count: unread }), 'warn');
        } else {
          showBanner(t('routes.builder.read_ok', { count: loadedPins.length }), 'ok');
        }
      } else {
        showPinReadError(res, provider);
      }
      btnReadPins.disabled = false;
    });
  }

  // The banner sits at the top of the page and the pin export at the bottom: say it in both places.
  function notify(msg, level) {
    showBanner(msg, level);
    showToast(msg, level, level === 'ok' ? 3600 : 10000);
  }

  function showPinReadError(res, provider) {
    if (res && res.noTab) notify(t('routes.err.no_map_tab'), 'err');
    else if (res && res.unsupported) notify(t('routes.pins.unsupported'), 'warn');
    else if (res && res.authRequired) {
      const site = { appsample: 'AppSample', miyoushe: t('popup.provider.miyoushe') }[res.provider || provider] || 'HoYoLAB';
      notify(t('routes.pins.auth_required', { site }), 'warn');
    } else notify((res && res.error) || t('routes.err.no_map_tab'), 'err');
  }

  // Fills in the notes and pictures HoYoLAB leaves out of its pin list, a small batch at a time so
  // the banner shows progress. Stops after a batch where every pin failed (the site is refusing) and
  // returns how many pins still lack them.
  async function fetchPinDetails(tabId, pins, onProgress = () => {}) {
    const todo = pins.filter((p) => p.needs_detail);
    const size = 40;
    for (let i = 0; i < todo.length; i += size) {
      const progress = t('routes.pins.details_progress', { done: i, total: todo.length });
      showBanner(progress, 'info', { done: i, total: todo.length });
      onProgress(progress);
      const batch = todo.slice(i, i + size);
      const res = await sendBg({ kind: 'CUSTOM_PINS_DETAILS', tabId, refs: batch.map((p) => ({ id: p.id, map_id: p.map_id })) });
      const items = (res && res.ok && res.items) || {};
      let read = 0;
      for (const p of batch) {
        const d = items[p.id];
        if (!d) continue;
        p.name = d.name || p.name;
        p.note = d.note;
        p.img_url = d.img_url;
        p.needs_detail = false;
        read += 1;
      }
      if (read === 0) break;
    }
    return todo.filter((p) => p.needs_detail).length;
  }

  // Raw export of every pin the player created (all maps, no route)
  const pinsProvider = document.getElementById('pins-provider');
  const btnPinsScan = document.getElementById('btn-pins-scan');
  const btnPinsExport = document.getElementById('btn-pins-export');
  const pinsSummary = document.getElementById('pins-summary');
  const pinsGroups = document.getElementById('pins-groups');
  let pinScan = null;

  function selectedPins() {
    return pinScan ? pinScan.pins.filter((p) => pinScan.selected.has(p.group)) : [];
  }

  function pinGroupName(g) {
    const name = g.name || t('routes.pins.unnamed_group');
    return g.in_game ? `${name} (${t('routes.pins.in_game')})` : name;
  }

  function renderPinScan() {
    const count = selectedPins().length;
    if (pinsSummary) {
      pinsSummary.textContent = pinScan
        ? t('routes.pins.summary', { count, total: pinScan.pins.length })
        : '';
    }
    if (btnPinsExport) btnPinsExport.disabled = count === 0;
    if (!pinsGroups) return;
    pinsGroups.hidden = !pinScan || pinScan.groups.length === 0;
    pinsGroups.replaceChildren(...(pinScan ? pinScan.groups : []).map((g) => {
      const row = el('div', 'pin-preview-row pin-group-row');
      const label = el('label', 'chk-label');
      const box = el('input');
      box.type = 'checkbox';
      box.checked = pinScan.selected.has(g.key);
      box.disabled = g.count === 0;
      box.addEventListener('change', () => {
        if (box.checked) pinScan.selected.add(g.key);
        else pinScan.selected.delete(g.key);
        pinsSummary.textContent = t('routes.pins.summary', { count: selectedPins().length, total: pinScan.pins.length });
        btnPinsExport.disabled = selectedPins().length === 0;
      });
      label.append(box);
      // HoYoLAB groups have no name of their own: the icon is what tells them apart.
      if (g.icon_url) {
        const icon = el('img', 'pin-group-icon');
        icon.src = g.icon_url;
        icon.alt = '';
        label.append(icon);
      }
      label.append(el('span', '', `${mapLabel(g.map_id)} · ${pinGroupName(g)}`));
      row.append(label, el('span', '', String(g.count)));
      return row;
    }));
  }

  function pinScanProblems(scan) {
    const out = scan.maps.filter((m) => m.error)
      .map((m) => t('routes.pins.map_failed', { map: mapLabel(m.map_id), error: m.error }));
    const unplaced = scan.maps.reduce((n, m) => n + m.unplaced, 0);
    if (unplaced > 0) out.push(t('routes.pins.unplaced', { count: unplaced }));
    if (scan.skipped_routes > 0) out.push(t('routes.pins.skipped_routes', { count: scan.skipped_routes }));
    return out;
  }

  if (btnPinsScan) {
    btnPinsScan.addEventListener('click', async () => {
      const provider = pinsProvider.value;
      btnPinsScan.disabled = true;
      pinScan = null;
      renderPinScan();
      showBanner(t('routes.pins.scanning'));
      pinsSummary.textContent = t('routes.pins.scanning');
      const res = await sendBg({ kind: 'CUSTOM_PINS_SCAN', provider });
      pinsSummary.textContent = '';
      btnPinsScan.disabled = false;
      if (!res || !res.ok) {
        showPinReadError(res, provider);
        return;
      }
      pinScan = {
        ...res,
        selected: new Set(res.groups.filter((g) => !g.in_game && g.count > 0).map((g) => g.key))
      };
      renderPinScan();
      const problems = pinScanProblems(res);
      if (problems.length > 0) notify(problems.join(' '), 'warn');
      else if (res.pins.length === 0) notify(t('routes.pins.none'), 'warn');
      else notify(t('routes.pins.scan_ok', { count: res.pins.length }), 'ok');
    });
  }

  if (btnPinsExport) {
    btnPinsExport.addEventListener('click', async () => {
      const scan = pinScan;
      const pins = selectedPins();
      if (pins.length === 0) return;
      btnPinsScan.disabled = true;
      btnPinsExport.disabled = true;
      const unread = await fetchPinDetails(scan.tabId, pins, (msg) => { pinsSummary.textContent = msg; });
      pinsSummary.textContent = t('routes.pins.summary', { count: pins.length, total: scan.pins.length });
      const groups = scan.groups.filter((g) => scan.selected.has(g.key));
      const now = new Date();
      const doc = {
        format: 'genshin-helper-custom-pins',
        version: 1,
        exported_at: now.toISOString(),
        provider: scan.provider,
        coordinates: 'hoyolab',
        maps: scan.maps.map((m) => ({
          map_id: m.map_id,
          name: mapLabel(m.map_id),
          count: pins.filter((p) => p.map_id === m.map_id).length,
          ...(m.error ? { error: m.error } : {}),
          ...(m.unplaced > 0 ? { unplaced: m.unplaced } : {})
        })),
        groups,
        pins: pins.map(({ needs_detail: missing, ...p }) => (missing ? { ...p, details_missing: true } : p))
      };
      const stamp = `${now.getFullYear()}-${String(now.getMonth() + 1).padStart(2, '0')}-${String(now.getDate()).padStart(2, '0')}`;
      const fname = `custom-pins_${scan.provider}_${stamp}.ghpins.json`;
      downloadJsonFile(fname, doc);
      btnPinsScan.disabled = false;
      btnPinsExport.disabled = false;
      const problems = pinScanProblems(scan);
      if (unread > 0) problems.unshift(t('routes.pins.details_missing', { count: unread }));
      const done = t('routes.pins.exported', { count: pins.length, file: fname });
      notify([done, ...problems].join(' '), problems.length > 0 ? 'warn' : 'ok');
    });
  }

  async function submitBuildFromPins(exportOnly) {
    if (loadedPins.length === 0) return;
    const maxStops = Math.max(3, Math.min(80, Number(builderMaxStops ? builderMaxStops.value : 18) || 18));
    const payload = {
      action: 'build_from_pins',
      title: builderTitle ? builderTitle.value.trim() : '',
      map_id: loadedPinMapId,
      provider: loadedPinProvider,
      pins: loadedPins,
      optimize: Boolean(builderOptTsp && builderOptTsp.checked),
      cluster_by_teleport: Boolean(builderClusterTp && builderClusterTp.checked),
      max_stops_per_section: maxStops,
      save: exportOnly ? false : Boolean(builderSaveChk && builderSaveChk.checked),
      activate: !exportOnly
    };
    if (btnBuildActivate) btnBuildActivate.disabled = true;
    if (btnBuildExport) btnBuildExport.disabled = true;
    const res = await apiRequest('/route', 'POST', payload);
    renderBuilderPins();
    if (res && res.ok && res.data && res.data.document) {
      if (exportOnly) {
        const fname = `${res.data.document.title || 'tsp-route'}.ghroute.json`;
        downloadJsonFile(fname, res.data.document);
        const msg = t('routes.msg.exported', { file: fname });
        showBanner(msg, 'ok');
        showToast(msg, 'ok');
      } else {
        await sendBg({ kind: 'GH_CMD_ROUTE_IMPORT', payload: { fit: true } }).catch(() => {});
        const msg = t('routes.msg.imported', { title: res.data.document.title || 'Route', secs: res.data.document.sections.length });
        showBanner(msg, 'ok');
        showToast(msg, 'ok');
        refreshStatus();
        loadSavedLibrary();
      }
    } else {
      const err = formatApiError(res && res.error);
      showBanner(err, 'err');
      showToast(err, 'err');
    }
  }

  if (btnBuildActivate) btnBuildActivate.addEventListener('click', () => submitBuildFromPins(false));
  if (btnBuildExport) btnBuildExport.addEventListener('click', () => submitBuildFromPins(true));

  // Tab 4: Community Farming Packs (On-Demand)
  const commCategory = document.getElementById('comm-category');
  const commMap = document.getElementById('comm-map');
  const commSearch = document.getElementById('comm-search');
  const btnCommRefresh = document.getElementById('btn-comm-refresh');
  const commQuickChips = document.getElementById('comm-quick-chips');
  const commCountSummary = document.getElementById('comm-count-summary');
  const commSearchHint = document.getElementById('comm-search-hint');
  const commOculiSkipWrap = document.getElementById('comm-oculi-skip-wrap');
  const commOculiSkipMarked = document.getElementById('comm-oculi-skip-marked');
  const commList = document.getElementById('comm-list');
  const commLoadMoreWrap = document.getElementById('comm-load-more-wrap');
  const btnCommLoadMore = document.getElementById('btn-comm-load-more');

  // Preview Modal elements
  const previewModal = document.getElementById('preview-modal');
  const previewModalTitle = document.getElementById('preview-modal-title');
  const previewSourceLink = document.getElementById('preview-source-link');
  const btnPreviewClose = document.getElementById('btn-preview-close');
  const previewCustomTitle = document.getElementById('preview-custom-title');
  const btnPreviewRecommended = document.getElementById('btn-preview-recommended');
  const btnPreviewAll = document.getElementById('btn-preview-all');
  const btnPreviewNone = document.getElementById('btn-preview-none');
  const previewBranchList = document.getElementById('preview-branch-list');
  const previewCountLabel = document.getElementById('preview-count-label');
  const btnPreviewExport = document.getElementById('btn-preview-export');
  const btnPreviewPickOnMap = document.getElementById('btn-preview-pick-on-map');
  const btnPreviewActivate = document.getElementById('btn-preview-activate');

  function categoryBadgeLabel(cat) {
    switch (cat) {
      case 'oculi':
      case 'artifacts':
      case 'mora':
      case 'monsters':
      case 'hoyolab':
      case 'specialties':
      case 'minerals':
      case 'ingredients':
      case 'other':
        return t(`routes.comm.badge_${cat}`);
      default:
        return String(cat || '');
    }
  }

  function syncQuickChips() {
    if (!commQuickChips || !commCategory) return;
    const cur = commCategory.value;
    for (const chip of commQuickChips.querySelectorAll('.quick-chip[data-quick-cat]')) {
      chip.classList.toggle('is-active', chip.getAttribute('data-quick-cat') === cur);
    }
  }

  function renderCommunitySkeletons(count = 6) {
    if (!commList) return;
    const nodes = [];
    for (let i = 0; i < count; i += 1) {
      const sk = el('div', 'skeleton-card');
      sk.setAttribute('aria-hidden', 'true');
      nodes.push(sk);
    }
    commList.replaceChildren(...nodes);
  }

  function closePreviewModal() {
    if (previewModal) previewModal.hidden = true;
    activePreviewPack = null;
    activePreviewData = null;
    if (previewReturnFocusEl && typeof previewReturnFocusEl.focus === 'function' && previewReturnFocusEl.isConnected) {
      try { previewReturnFocusEl.focus(); } catch (_) {}
    }
    previewReturnFocusEl = null;
  }

  function syncPreviewSelectionCount() {
    if (!previewBranchList) return;
    const allSegs = Array.from(previewBranchList.querySelectorAll('input[type="checkbox"][data-rel-path]'));
    const checked = allSegs.filter((c) => c.checked);
    if (previewCountLabel) {
      previewCountLabel.textContent = t('routes.preview.selected_count', {
        count: checked.length,
        total: allSegs.length
      });
    }
    const noneSelected = checked.length === 0;
    if (btnPreviewActivate) btnPreviewActivate.disabled = noneSelected;
    if (btnPreviewExport) btnPreviewExport.disabled = noneSelected;
    if (btnPreviewPickOnMap) btnPreviewPickOnMap.disabled = noneSelected;
  }

  function applyPreviewPreset(mode) {
    if (!previewBranchList) return;
    for (const grp of previewBranchList.querySelectorAll('.branch-group')) {
      const segChecks = Array.from(grp.querySelectorAll('input[type="checkbox"][data-rel-path]'));
      let anyChecked = false;
      for (const chk of segChecks) {
        if (mode === 'all') chk.checked = true;
        else if (mode === 'none') chk.checked = false;
        else chk.checked = chk.getAttribute('data-default-selected') === '1';
        if (chk.checked) anyChecked = true;
      }
      const grpChk = grp.querySelector('input[type="checkbox"][data-branch-toggle]');
      if (grpChk) {
        grpChk.checked = segChecks.length > 0 && segChecks.every((c) => c.checked);
        grpChk.indeterminate = anyChecked && !grpChk.checked;
      }
    }
    syncPreviewSelectionCount();
  }

  async function executeCommunityDownload(pack, opts = {}) {
    const exportOnly = Boolean(opts.exportOnly);
    const openOnMap = Boolean(opts.openOnMap);
    const triggerBtn = opts.triggerBtn || null;
    const extraBtns = Array.isArray(opts.disableBtns) ? opts.disableBtns : [];
    const selectedPaths = Array.isArray(opts.selectedPaths) ? opts.selectedPaths : [];
    const titleOverride = typeof opts.titleOverride === 'string' && opts.titleOverride.trim()
      ? opts.titleOverride.trim()
      : pack.title;

    const jobId = `dl_${Date.now()}_${Math.random().toString(36).slice(2, 8)}`;
    const lang = window.GHI18n ? window.GHI18n.getLang() : 'vi';
    const origLabel = triggerBtn ? triggerBtn.textContent : '';
    const lockBtns = [triggerBtn, ...extraBtns].filter(Boolean);
    for (const b of lockBtns) b.disabled = true;
    if (triggerBtn) triggerBtn.classList.add('is-loading');

    showBanner(t('routes.comm.downloading', { title: titleOverride }), 'info');
    let pollActive = true;
    const pollTimer = setInterval(async () => {
      if (!pollActive) return;
      const pRes = await apiRequest('/route', 'POST', { action: 'community_progress', job_id: jobId });
      if (!pollActive) return;
      if (pRes && pRes.ok && pRes.data) {
        const total = Number(pRes.data.total || 0);
        const done = Number(pRes.data.done || 0);
        if (total > 0) {
          const progText = t('routes.comm.downloading_progress', { done, total });
          showBanner(`${titleOverride} — ${progText}`, 'info', { done, total });
          if (triggerBtn && triggerBtn.isConnected) {
            triggerBtn.textContent = progText;
          }
        }
      }
    }, 350);
    const stopProgressPoll = () => {
      pollActive = false;
      clearInterval(pollTimer);
    };

    try {
      let excludePinIds = [];
      let usedFullOculiFallback = false;
      if (pack.source === 'hoyolab_oculi' && commOculiSkipMarked && commOculiSkipMarked.checked) {
        const mRes = await sendBg({ kind: 'HOYOLAB_GET_MARKED', mapIds: [pack.map_id], anyOfficialMap: true });
        const mapKey = String(pack.map_id);
        if (mRes && mRes.ok && mRes.loggedIn && mRes.markedByMap && Array.isArray(mRes.markedByMap[mapKey])) {
          excludePinIds = mRes.markedByMap[mapKey];
        } else {
          usedFullOculiFallback = true;
        }
      }
      const res = await apiRequest('/route', 'POST', {
        action: 'community_download',
        source: pack.source,
        pack_id: pack.pack_id,
        map_id: pack.map_id,
        lang,
        title: titleOverride,
        share_url: pack.share_url || '',
        selected_paths: selectedPaths,
        exclude_pin_ids: excludePinIds,
        job_id: jobId,
        save: !exportOnly,
        activate: !exportOnly
      });
      stopProgressPoll();
      if (res && res.ok && res.data && res.data.document) {
        pack.cached = true;
        renderCommunityCatalog();
        const docTitle = res.data.document.title || titleOverride;
        const secCount = Array.isArray(res.data.document.sections) ? res.data.document.sections.length : 0;
        if (exportOnly) {
          const fname = `${docTitle || pack.pack_id}.ghroute.json`;
          downloadJsonFile(fname, res.data.document);
          const msg = t('routes.msg.exported', { file: fname });
          showBanner(msg, 'ok');
          showToast(msg, 'ok');
        } else {
          const docProvider = (res.data.document.source && res.data.document.source.provider)
            ? String(res.data.document.source.provider)
            : null;
          await sendBg({
            kind: 'GH_CMD_ROUTE_IMPORT',
            payload: openOnMap
              ? { fit: 'all', openDrawer: true, focusMapTab: true, provider: docProvider }
              : { fit: true }
          }).catch(() => {});
          const excludedCount = Number(res.data.excluded_pin_count || 0);
          const totalBefore = Number(res.data.total_pins_before_exclude || 0);
          const msg = (pack.source === 'hoyolab_oculi' && excludedCount > 0 && totalBefore > 0)
            ? t('routes.comm.oculi_ready_filtered', {
                title: docTitle,
                remaining: Math.max(0, totalBefore - excludedCount),
                total: totalBefore,
                secs: secCount
              })
            : ((pack.source === 'hoyolab_oculi' && usedFullOculiFallback)
              ? t('routes.comm.oculi_ready_full_hint', { title: docTitle, secs: secCount })
              : t('routes.msg.downloaded_ready', { title: docTitle, secs: secCount }));
          await Promise.all([refreshStatus(), loadSavedLibrary()]);
          showBanner(msg, 'ok');
          showToast(msg, 'ok');
        }
      } else {
        const rawErr = res && res.error ? String(res.error) : '';
        if (rawErr.includes('ALL_OCULI_MARKED')) {
          const doneMsg = t('routes.comm.oculi_all_marked', { title: pack.title || titleOverride });
          showBanner(doneMsg, 'ok');
          showToast(doneMsg, 'ok');
        } else {
          const err = formatApiError(rawErr);
          showBanner(err, 'err');
          showToast(err, 'err');
        }
      }
    } finally {
      stopProgressPoll();
      for (const b of lockBtns) {
        if (b && b.isConnected) b.disabled = false;
      }
      if (triggerBtn && triggerBtn.isConnected) {
        triggerBtn.classList.remove('is-loading');
        triggerBtn.textContent = origLabel;
      }
    }
  }

  async function openPreviewModal(pack) {
    if (!previewModal || !previewBranchList) return;
    activePreviewPack = pack;
    activePreviewData = null;
    const lang = window.GHI18n ? window.GHI18n.getLang() : 'vi';
    if (previewModalTitle) previewModalTitle.textContent = pack.title || pack.pack_id;
    if (previewCustomTitle) previewCustomTitle.value = pack.title || '';
    const safeWeb = safeExternalUrl(pack.web_url);
    if (previewSourceLink) {
      if (safeWeb) {
        previewSourceLink.href = safeWeb;
        previewSourceLink.hidden = false;
      } else {
        previewSourceLink.removeAttribute('href');
        previewSourceLink.hidden = true;
      }
    }
    if (btnPreviewActivate) btnPreviewActivate.disabled = true;
    if (btnPreviewExport) btnPreviewExport.disabled = true;
    if (btnPreviewPickOnMap) btnPreviewPickOnMap.disabled = true;
    if (previewCountLabel) previewCountLabel.textContent = '';

    const skNodes = [];
    for (let i = 0; i < 3; i += 1) {
      const sk = el('div', 'skeleton-card');
      sk.setAttribute('aria-hidden', 'true');
      skNodes.push(sk);
    }
    previewBranchList.replaceChildren(...skNodes);
    previewReturnFocusEl = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    previewModal.hidden = false;
    if (btnPreviewClose && typeof btnPreviewClose.focus === 'function') {
      try { btnPreviewClose.focus(); } catch (_) {}
    }

    const res = await apiRequest('/route', 'POST', {
      action: 'community_preview',
      source: pack.source,
      pack_id: pack.pack_id,
      map_id: pack.map_id,
      lang
    });
    if (!previewModal || previewModal.hidden || activePreviewPack !== pack) return;

    if (!res || !res.ok || !res.data || !Array.isArray(res.data.branches)) {
      closePreviewModal();
      const err = formatApiError(res && res.error);
      showBanner(err, 'err');
      showToast(err, 'err');
      return;
    }

    activePreviewData = res.data;
    const modalWeb = safeExternalUrl(res.data.web_url || pack.web_url);
    if (previewSourceLink && modalWeb) {
      previewSourceLink.href = modalWeb;
      previewSourceLink.hidden = false;
    }
    if (previewModalTitle && res.data.title) {
      previewModalTitle.textContent = res.data.title;
    }

    const branchNodes = res.data.branches.map((br) => {
      const grp = el('div', 'branch-group');
      const head = el('div', 'branch-head');
      const lbl = el('label', 'chk-label');
      const grpChk = document.createElement('input');
      grpChk.type = 'checkbox';
      grpChk.setAttribute('data-branch-toggle', br.branch_id || '');
      lbl.appendChild(grpChk);
      lbl.appendChild(el('span', '', br.label || br.branch_id));
      lbl.appendChild(el('span', 'badge', String(br.segment_count || (br.segments ? br.segments.length : 0))));
      head.appendChild(lbl);

      const segList = el('div', 'segment-list');
      segList.hidden = !br.default_selected;
      const toggleBtn = el('button', 'branch-toggle-btn', segList.hidden ? '▸' : '▾');
      toggleBtn.type = 'button';
      toggleBtn.addEventListener('click', () => {
        segList.hidden = !segList.hidden;
        toggleBtn.textContent = segList.hidden ? '▸' : '▾';
      });
      head.appendChild(toggleBtn);
      grp.appendChild(head);

      const segs = Array.isArray(br.segments) ? br.segments : [];
      const segInputs = [];
      for (const seg of segs) {
        const sLbl = el('label', 'segment-row');
        const sChk = document.createElement('input');
        sChk.type = 'checkbox';
        sChk.checked = Boolean(seg.default_selected);
        sChk.setAttribute('data-rel-path', seg.rel_path || '');
        sChk.setAttribute('data-default-selected', seg.default_selected ? '1' : '0');
        sChk.addEventListener('change', () => {
          const allChecked = segInputs.length > 0 && segInputs.every((c) => c.checked);
          const anyChecked = segInputs.some((c) => c.checked);
          grpChk.checked = allChecked;
          grpChk.indeterminate = anyChecked && !allChecked;
          syncPreviewSelectionCount();
        });
        segInputs.push(sChk);
        sLbl.appendChild(sChk);
        sLbl.appendChild(el('span', '', seg.label || seg.rel_path));
        if (Number(seg.spot_count_hint || 0) > 0) {
          sLbl.appendChild(el('span', 'muted-meta', `(${seg.spot_count_hint})`));
        }
        segList.appendChild(sLbl);
      }

      const allInit = segInputs.length > 0 && segInputs.every((c) => c.checked);
      const anyInit = segInputs.some((c) => c.checked);
      grpChk.checked = allInit;
      grpChk.indeterminate = anyInit && !allInit;
      grpChk.addEventListener('change', () => {
        for (const c of segInputs) c.checked = grpChk.checked;
        grpChk.indeterminate = false;
        syncPreviewSelectionCount();
      });

      grp.appendChild(segList);
      return grp;
    });
    previewBranchList.replaceChildren(...branchNodes);
    syncPreviewSelectionCount();
  }

  function collectPreviewSelectedPaths() {
    if (!previewBranchList) return [];
    return Array.from(previewBranchList.querySelectorAll('input[type="checkbox"][data-rel-path]:checked'))
      .map((c) => c.getAttribute('data-rel-path'))
      .filter(Boolean);
  }

  if (btnPreviewClose) btnPreviewClose.addEventListener('click', closePreviewModal);
  if (previewModal) {
    previewModal.addEventListener('click', (evt) => {
      if (evt.target === previewModal) closePreviewModal();
    });
  }
  document.addEventListener('keydown', (evt) => {
    if (evt.key === 'Escape' && previewModal && !previewModal.hidden) {
      closePreviewModal();
    }
  });
  if (btnPreviewRecommended) btnPreviewRecommended.addEventListener('click', () => applyPreviewPreset('recommended'));
  if (btnPreviewAll) btnPreviewAll.addEventListener('click', () => applyPreviewPreset('all'));
  if (btnPreviewNone) btnPreviewNone.addEventListener('click', () => applyPreviewPreset('none'));

  if (btnPreviewActivate) {
    btnPreviewActivate.addEventListener('click', () => {
      if (!activePreviewPack) return;
      const pack = activePreviewPack;
      const selectedPaths = collectPreviewSelectedPaths();
      const titleOverride = previewCustomTitle ? previewCustomTitle.value.trim() : '';
      closePreviewModal();
      executeCommunityDownload(pack, { exportOnly: false, selectedPaths, titleOverride });
    });
  }

  if (btnPreviewPickOnMap) {
    btnPreviewPickOnMap.addEventListener('click', () => {
      if (!activePreviewPack) return;
      const pack = activePreviewPack;
      const selectedPaths = collectPreviewSelectedPaths();
      const titleOverride = previewCustomTitle ? previewCustomTitle.value.trim() : '';
      closePreviewModal();
      executeCommunityDownload(pack, { exportOnly: false, selectedPaths, titleOverride, openOnMap: true });
    });
  }

  if (btnPreviewExport) {
    btnPreviewExport.addEventListener('click', () => {
      if (!activePreviewPack) return;
      const pack = activePreviewPack;
      const selectedPaths = collectPreviewSelectedPaths();
      const titleOverride = previewCustomTitle ? previewCustomTitle.value.trim() : '';
      closePreviewModal();
      executeCommunityDownload(pack, { exportOnly: true, selectedPaths, titleOverride });
    });
  }

  function syncCommunityMetaBar() {
    if (commCountSummary) {
      if (communityTotalCount > 0) {
        commCountSummary.textContent = t('routes.comm.count_summary', {
          shown: communityPacks.length,
          total: communityTotalCount
        });
      } else {
        commCountSummary.textContent = '';
      }
    }
    if (commSearchHint) {
      if (communitySearchHint) {
        commSearchHint.textContent = communitySearchHint;
        commSearchHint.hidden = false;
      } else {
        commSearchHint.textContent = '';
        commSearchHint.hidden = true;
      }
    }
    if (commOculiSkipWrap) {
      const cat = commCategory ? commCategory.value : 'all';
      const hasOculi = cat === 'oculi' || communityPacks.some((p) => p && p.source === 'hoyolab_oculi');
      commOculiSkipWrap.hidden = !hasOculi;
    }
    if (commLoadMoreWrap && btnCommLoadMore) {
      const remaining = Math.max(0, communityTotalCount - communityPacks.length);
      if (communityHasMore && remaining > 0) {
        btnCommLoadMore.textContent = t('routes.comm.load_more_btn', { remaining });
        commLoadMoreWrap.hidden = false;
      } else {
        commLoadMoreWrap.hidden = true;
      }
    }
  }

  function renderCommunityCatalog() {
    if (!commList) return;
    syncCommunityMetaBar();
    if (communityPacks.length === 0) {
      const empty = el('div', 'empty-state');
      empty.appendChild(el('p', 'empty-title', t('routes.comm.empty')));
      commList.replaceChildren(empty);
      return;
    }
    const cards = communityPacks.map((pack) => {
      const card = el('article', 'route-item-card');
      const head = el('div', 'route-item-head');

      const titleRow = el('div', 'route-item-title-row');
      const safeIcon = safeIconUrl(pack.icon_url);
      if (safeIcon) {
        const icon = document.createElement('img');
        icon.className = 'route-pack-icon';
        icon.src = safeIcon;
        icon.alt = '';
        icon.loading = 'lazy';
        icon.decoding = 'async';
        icon.addEventListener('error', () => icon.remove());
        titleRow.appendChild(icon);
      }
      const titleCol = el('div', 'route-item-title-col');
      titleCol.appendChild(el('div', 'route-item-title', pack.title || pack.pack_id));
      if (pack.orig_title && pack.orig_title !== pack.title) {
        titleCol.appendChild(el('div', 'route-item-orig', pack.orig_title));
      }
      titleRow.appendChild(titleCol);
      head.appendChild(titleRow);

      if (pack.subtitle) head.appendChild(el('div', 'route-item-sub', pack.subtitle));
      const badges = el('div', 'badge-row');
      badges.appendChild(el('span', 'badge badge--brass', mapLabel(pack.map_id)));
      const srcBadge = pack.source === 'hoyolab'
        ? 'HoYoLAB'
        : (pack.source === 'hoyolab_oculi' ? t('routes.comm.src_oculi') : 'BetterGI');
      badges.appendChild(el('span', 'badge', srcBadge));
      if (pack.category) badges.appendChild(el('span', 'badge badge--teal', categoryBadgeLabel(pack.category)));
      if (Number(pack.section_hint || 0) > 0) {
        const hintKey = (pack.source === 'hoyolab_oculi' || pack.source === 'hoyolab')
          ? 'routes.badge.stops'
          : 'routes.badge.sections';
        badges.appendChild(el('span', 'badge', t(hintKey, { count: Number(pack.section_hint) })));
      }
      if (pack.lang_badge) badges.appendChild(el('span', 'badge badge--lang', pack.lang_badge));
      if (pack.author) badges.appendChild(el('span', 'badge', pack.author));
      if (pack.cached) badges.appendChild(el('span', 'badge badge--teal', t('routes.comm.cached_badge')));
      const safeWeb = safeExternalUrl(pack.web_url);
      if (safeWeb) {
        const extLink = el('a', 'source-ext-link', t('routes.comm.source_link'));
        extLink.href = safeWeb;
        extLink.target = '_blank';
        extLink.rel = 'noopener noreferrer';
        badges.appendChild(extLink);
      }
      head.appendChild(badges);
      card.appendChild(head);

      const actions = el('div', 'route-item-actions');
      const btnDownload = el('button', 'btn btn-primary btn-sm', t('routes.comm.download_activate_btn'));
      btnDownload.type = 'button';
      const btnExport = el('button', 'btn btn-secondary btn-sm', t('routes.comm.download_export_btn'));
      btnExport.type = 'button';

      btnDownload.addEventListener('click', () => {
        executeCommunityDownload(pack, { exportOnly: false, triggerBtn: btnDownload, disableBtns: [btnExport] });
      });
      btnExport.addEventListener('click', () => {
        executeCommunityDownload(pack, { exportOnly: true, triggerBtn: btnExport, disableBtns: [btnDownload] });
      });
      actions.appendChild(btnDownload);
      actions.appendChild(btnExport);

      if (pack.has_branches || (pack.source === 'bettergi' && Number(pack.section_hint || 0) > 1)) {
        const btnPreview = el('button', 'btn btn-neutral btn-sm', t('routes.comm.preview_btn'));
        btnPreview.type = 'button';
        btnPreview.addEventListener('click', () => openPreviewModal(pack));
        actions.appendChild(btnPreview);
      }
      if (pack.has_branches || Number(pack.section_hint || 0) > 1) {
        const btnPickOnMap = el('button', 'btn btn-map btn-sm', t('routes.comm.pick_on_map_btn'));
        btnPickOnMap.type = 'button';
        btnPickOnMap.addEventListener('click', () => {
          executeCommunityDownload(pack, {
            exportOnly: false,
            triggerBtn: btnPickOnMap,
            disableBtns: [btnDownload, btnExport],
            openOnMap: true
          });
        });
        actions.appendChild(btnPickOnMap);
      }
      card.appendChild(actions);
      return card;
    });
    commList.replaceChildren(...cards);
  }

  async function loadCommunityCatalog(forceRefresh, opts = {}) {
    const append = Boolean(opts && opts.append);
    if (append && communityLoadingMore) return;
    communityFetchedOnce = true;
    syncQuickChips();
    const category = commCategory ? commCategory.value : 'all';
    const rawMap = commMap ? Number(commMap.value) : 0;
    const mapId = Number.isFinite(rawMap) ? rawMap : 0;
    const query = commSearch ? commSearch.value.trim() : '';
    const lang = window.GHI18n ? window.GHI18n.getLang() : 'vi';
    const offset = append ? communityPacks.length : 0;
    if (append) {
      communityLoadingMore = true;
      if (btnCommLoadMore) btnCommLoadMore.disabled = true;
    } else {
      if (btnCommRefresh) btnCommRefresh.disabled = true;
      communitySearchHint = '';
      communityTotalCount = 0;
      communityHasMore = false;
      syncCommunityMetaBar();
      renderCommunitySkeletons(6);
    }

    const res = await apiRequest('/route', 'POST', {
      action: 'community_catalog',
      category,
      map_id: mapId,
      query,
      lang,
      offset,
      limit: 60,
      refresh: Boolean(forceRefresh)
    });
    if (append) {
      communityLoadingMore = false;
      if (btnCommLoadMore) btnCommLoadMore.disabled = false;
    } else if (btnCommRefresh) {
      btnCommRefresh.disabled = false;
    }
    if (res && res.ok && res.data) {
      const incoming = Array.isArray(res.data.packs) ? res.data.packs : [];
      if (append) {
        const seen = new Set(communityPacks.map((p) => `${p.source}:${p.pack_id}:${p.map_id}`));
        for (const p of incoming) {
          const key = `${p.source}:${p.pack_id}:${p.map_id}`;
          if (!seen.has(key)) {
            seen.add(key);
            communityPacks.push(p);
          }
        }
      } else {
        communityPacks = incoming;
      }
      communityTotalCount = Number.isFinite(Number(res.data.total_count))
        ? Number(res.data.total_count)
        : communityPacks.length;
      communityHasMore = Boolean(res.data.has_more);
      communitySearchHint = String(res.data.search_hint || '');
      if (res.data.hoyolab_error || res.data.repo_error) {
        const msg = [res.data.hoyolab_error, res.data.repo_error]
          .filter(Boolean)
          .map(formatApiError)
          .join(' · ');
        showBanner(msg, 'warn');
      } else {
        showBanner('');
      }
    } else if (!append) {
      communityPacks = [];
      communityTotalCount = 0;
      communityHasMore = false;
      communitySearchHint = '';
      showBanner(formatApiError(res && res.error), 'err');
    } else {
      showToast(formatApiError(res && res.error), 'err');
    }
    renderCommunityCatalog();
  }

  if (btnCommLoadMore) {
    btnCommLoadMore.addEventListener('click', () => loadCommunityCatalog(false, { append: true }));
  }

  if (commCategory) {
    commCategory.addEventListener('change', () => {
      syncQuickChips();
      loadCommunityCatalog(false);
    });
  }
  if (commMap) commMap.addEventListener('change', () => loadCommunityCatalog(false));
  if (btnCommRefresh) btnCommRefresh.addEventListener('click', () => loadCommunityCatalog(true));
  if (commQuickChips && commCategory) {
    commQuickChips.addEventListener('click', (evt) => {
      const chip = evt && evt.target && evt.target.closest ? evt.target.closest('.quick-chip[data-quick-cat]') : null;
      if (!chip) return;
      const targetCat = chip.getAttribute('data-quick-cat') || 'all';
      commCategory.value = commCategory.value === targetCat ? 'all' : targetCat;
      syncQuickChips();
      loadCommunityCatalog(false);
    });
  }
  if (commSearch) {
    let searchTimer = null;
    commSearch.addEventListener('input', () => {
      clearTimeout(searchTimer);
      searchTimer = setTimeout(() => loadCommunityCatalog(false), 300);
    });
  }

  if (btnLangToggle) {
    btnLangToggle.addEventListener('change', async () => {
      if (!window.GHI18n) return;
      const next = btnLangToggle.value;
      if (!next || next === window.GHI18n.getLang()) return;
      await window.GHI18n.setLang(next);
      window.GHI18n.applyDom(document);
      syncLangTogglePill();
      await apiRequest('/set_language', 'POST', { language: next }).catch(() => null);
      renderSavedLibrary();
      renderBuilderPins();
      renderPinScan();
      renderCommunityCatalog();
      refreshStatus();
      if (communityFetchedOnce) {
        loadCommunityCatalog(false);
      }
    });
  }

  async function boot() {
    if (window.GHI18n && typeof window.GHI18n.init === 'function') {
      await window.GHI18n.init();
      window.GHI18n.applyDom(document);
    }
    syncLangTogglePill();
    syncQuickChips();
    await Promise.all([refreshStatus(), loadSavedLibrary()]);
    if (!userPickedTab && engineOnline && savedRoutes.length === 0) {
      activateTab('community');
    }
  }

  boot();
})();
