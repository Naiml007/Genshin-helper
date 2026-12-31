/*
 * Shared Zero-Login Local Sync Coordinator for No-Browser Mode (Phase 2).
 *
 * Security invariants:
 * - Zero raw UID / cookie transmission or logging (only SHA-256 "{provider}:{16 lowercase hex}"
 *   or "local" for Kongying Tavern).
 * - Zero innerHTML / outerHTML / insertAdjacentHTML / eval (all UI built via DOM APIs).
 * - Fail-closed when logged out or on account_mismatch (zero cloud writes to wrong accounts).
 * - Auto-flush only when Rust approves flush_decision.kind === 'auto_flush' (<= 50 ops);
 *   > 50 ops requires explicit 1-click confirmation banner.
 * - TOCTOU auth re-check before every cloud write batch.
 * - Idempotent across RECONNECT_MAP_TABS re-injection (preserves existing global instance).
 */
(function (globalScope) {
  'use strict';

  const MODULE_VERSION = 1;
  const MAX_FLUSH_CHUNKS = 100;
  const MAX_FLUSH_BATCH_SIZE = 50;
  const MAX_ACTIVE_LABEL_IDS = 512;
  const RETRY_BACKOFF_MS = 15000;
  const TOAST_AUTO_HIDE_MS = 10000;
  const STYLE_ID = 'gh-local-sync-style';
  const BANNER_ID = 'gh-local-sync-banner';
  const TOAST_ID = 'gh-local-sync-toast';
  const HOYOLAB_COOKIE_KEYS = Object.freeze([
    'ltuid_v2',
    'account_id_v2',
    'ltuid',
    'account_id',
    'ltmid_v2'
  ]);

  function tr(key, params) {
    try {
      if (globalScope && globalScope.GHI18n && typeof globalScope.GHI18n.t === 'function') {
        return globalScope.GHI18n.t(key, params);
      }
    } catch (e) {}
    let out = String(key);
    if (params && typeof params === 'object') {
      for (const [k, v] of Object.entries(params)) {
        out = out.replace(new RegExp(`\\{${k}\\}`, 'g'), String(v));
      }
    }
    return out;
  }

  function bytesToHex(buffer) {
    const bytes = new Uint8Array(buffer);
    let hex = '';
    for (let i = 0; i < bytes.length; i++) {
      hex += bytes[i].toString(16).padStart(2, '0');
    }
    return hex;
  }

  async function hashAccountId(provider, rawId) {
    const prov = String(provider || '').trim().toLowerCase();
    const cleaned = rawId !== undefined && rawId !== null ? String(rawId).trim() : '';
    if (!prov || !cleaned) return null;
    if (prov === 'kongying' || prov === 'offline') return 'local';
    if (
      typeof crypto === 'undefined' ||
      !crypto.subtle ||
      typeof crypto.subtle.digest !== 'function' ||
      typeof TextEncoder === 'undefined'
    ) {
      return null;
    }
    try {
      const digest = await crypto.subtle.digest(
        'SHA-256',
        new TextEncoder().encode(`${prov}:${cleaned}`)
      );
      return `${prov}:${bytesToHex(digest).slice(0, 16)}`;
    } catch (e) {
      return null;
    }
  }

  function extractHoyolabRawAccountCookie(cookieStr) {
    const raw = typeof cookieStr === 'string' ? cookieStr : '';
    if (!raw) return '';
    const pairs = raw.split(';');
    for (const key of HOYOLAB_COOKIE_KEYS) {
      const prefix = `${key}=`;
      for (const pair of pairs) {
        const trimmed = pair.trim();
        if (trimmed.startsWith(prefix)) {
          let val = trimmed.slice(prefix.length).trim();
          try {
            val = decodeURIComponent(val).trim();
          } catch (e) {}
          if (val) return val;
        }
      }
    }
    return '';
  }

  async function readHoyolabAccountHash(cookieStr, provider = 'hoyolab') {
    const prov = String(provider || 'hoyolab').trim().toLowerCase() === 'miyoushe'
      ? 'miyoushe'
      : 'hoyolab';
    const src = typeof cookieStr === 'string'
      ? cookieStr
      : (typeof document !== 'undefined' ? (document.cookie || '') : '');
    const rawUid = extractHoyolabRawAccountCookie(src);
    if (!rawUid) return null;
    return hashAccountId(prov, rawUid);
  }

  function normalizeProviderPinId(provider, rawPinId) {
    const prov = String(provider || '').trim().toLowerCase();
    const text = rawPinId !== undefined && rawPinId !== null ? String(rawPinId).trim() : '';
    if (!text) return null;
    if (prov === 'hoyolab' || prov === 'miyoushe') {
      if (text.includes(':')) return null;
      const n = Number(text);
      return Number.isInteger(n) && n > 0 ? String(n) : null;
    }
    if (prov === 'kongying' || prov === 'appsample') {
      const prefix = `${prov}:`;
      const bare = text.startsWith(prefix) ? text.slice(prefix.length).trim() : text;
      if (!bare || bare.includes(':')) return null;
      if (bare.length > 64 || /[\s\u0000-\u001f]/.test(bare)) return null;
      return `${prefix}${bare}`;
    }
    return null;
  }

  function stripProviderPrefix(provider, pinId) {
    const prov = String(provider || '').trim().toLowerCase();
    const text = pinId !== undefined && pinId !== null ? String(pinId).trim() : '';
    if (!text) return '';
    const prefix = `${prov}:`;
    return text.startsWith(prefix) ? text.slice(prefix.length).trim() : text;
  }

  function fnv1aUpdate(hash, str) {
    let h = hash >>> 0;
    for (let i = 0; i < str.length; i++) {
      h ^= str.charCodeAt(i);
      h = Math.imul(h, 0x01000193) >>> 0;
    }
    return h >>> 0;
  }

  function normalizeLabelIds(rawLabels) {
    if (!Array.isArray(rawLabels)) return [];
    const seen = new Set();
    for (let i = 0; i < rawLabels.length && seen.size < MAX_ACTIVE_LABEL_IDS; i++) {
      const n = Number(rawLabels[i]);
      if (Number.isInteger(n) && n > 0) seen.add(n);
    }
    return Array.from(seen).sort((a, b) => a - b);
  }

  function computeSnapshotSignature(provider, accountHash, mapId, markedIds, activeLabelIds) {
    const sortedMarked = Array.isArray(markedIds)
      ? Array.from(new Set(markedIds.map((x) => String(x)).filter(Boolean))).sort()
      : [];
    const sortedLabels = normalizeLabelIds(activeLabelIds);
    let h = 0x811c9dc5;
    h = fnv1aUpdate(h, `${provider}|${accountHash}|${Number(mapId) || 0}|`);
    for (let i = 0; i < sortedMarked.length; i++) {
      h = fnv1aUpdate(h, sortedMarked[i]);
      h = fnv1aUpdate(h, ',');
    }
    h = fnv1aUpdate(h, '|L:');
    for (let i = 0; i < sortedLabels.length; i++) {
      h = fnv1aUpdate(h, String(sortedLabels[i]));
      h = fnv1aUpdate(h, ',');
    }
    return `${provider}:${accountHash}:${Number(mapId) || 0}:${sortedMarked.length}:${sortedLabels.length}:${h.toString(16)}`;
  }

  function sanitizeErrorCode(raw) {
    const cleaned = String(raw || '')
      .trim()
      .replace(/[^A-Za-z0-9_:-]/g, '')
      .slice(0, 48);
    return cleaned || 'sync_error';
  }

  function injectStyles() {
    if (typeof document === 'undefined' || !document.head) return;
    if (document.getElementById(STYLE_ID)) return;
    const style = document.createElement('style');
    style.id = STYLE_ID;
    style.textContent = `
      #${BANNER_ID}, #${TOAST_ID} {
        position: fixed;
        top: 16px;
        left: 50%;
        transform: translateX(-50%);
        z-index: 2147483645;
        display: flex;
        align-items: center;
        gap: 10px;
        max-width: min(640px, calc(100vw - 28px));
        padding: 9px 14px;
        border-radius: 10px;
        background: rgba(20, 23, 32, 0.95);
        border: 1px solid rgba(212, 179, 117, 0.45);
        box-shadow: 0 12px 32px rgba(0, 0, 0, 0.52), 0 0 0 1px rgba(255, 255, 255, 0.04) inset;
        color: #f3ead8;
        font-family: 'Be Vietnam Pro', -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Arial, sans-serif !important;
        font-size: 13px;
        line-height: 1.35;
        backdrop-filter: blur(12px);
        box-sizing: border-box;
      }
      body.gh-has-route-bar #${BANNER_ID},
      body.gh-has-route-bar #${TOAST_ID} {
        top: 64px;
      }
      body.gh-has-route-bar.gh-appsample-native-route #${BANNER_ID},
      body.gh-has-route-bar.gh-appsample-native-route #${TOAST_ID} {
        top: 106px;
      }
      #${BANNER_ID}[data-state="mismatch"],
      #${BANNER_ID}[data-state="retry"] {
        border-color: rgba(229, 169, 59, 0.65);
      }
      .gh-ls-dot {
        width: 8px;
        height: 8px;
        border-radius: 999px;
        flex: 0 0 8px;
        background: #d4b375;
        box-shadow: 0 0 0 3px rgba(212, 179, 117, 0.18);
      }
      #${BANNER_ID}[data-state="mismatch"] .gh-ls-dot,
      #${BANNER_ID}[data-state="retry"] .gh-ls-dot {
        background: #e5a93b;
        box-shadow: 0 0 0 3px rgba(229, 169, 59, 0.2);
      }
      #${TOAST_ID} .gh-ls-dot {
        background: #52c4a0;
        box-shadow: 0 0 0 3px rgba(82, 196, 160, 0.18);
      }
      .gh-ls-text {
        flex: 1 1 auto;
        min-width: 0;
        color: #f3ead8;
        font-weight: 500;
      }
      .gh-ls-actions {
        display: inline-flex;
        align-items: center;
        gap: 6px;
        flex: 0 0 auto;
      }
      .gh-ls-btn {
        appearance: none;
        border: 1px solid rgba(255, 255, 255, 0.16);
        background: rgba(255, 255, 255, 0.06);
        color: #f3ead8;
        border-radius: 7px;
        padding: 5px 10px;
        font-size: 12px;
        font-weight: 600;
        font-family: inherit;
        cursor: pointer;
        white-space: nowrap;
        transition: background 120ms ease, border-color 120ms ease, opacity 120ms ease;
      }
      .gh-ls-btn:hover:not(:disabled) {
        background: rgba(255, 255, 255, 0.13);
        border-color: rgba(255, 255, 255, 0.28);
      }
      .gh-ls-btn:disabled {
        opacity: 0.55;
        cursor: default;
      }
      .gh-ls-btn-primary {
        background: rgba(212, 179, 117, 0.22);
        border-color: rgba(212, 179, 117, 0.62);
        color: #f7e6bf;
      }
      .gh-ls-btn-primary:hover:not(:disabled) {
        background: rgba(212, 179, 117, 0.34);
        border-color: rgba(212, 179, 117, 0.85);
      }
    `;
    document.head.appendChild(style);
  }

  function removeEl(id) {
    if (typeof document === 'undefined') return;
    const el = document.getElementById(id);
    if (el && el.parentNode) el.parentNode.removeChild(el);
  }

  function createController(adapter) {
    if (!adapter || typeof adapter !== 'object') {
      throw new Error('GHLocalSync.createController requires an adapter object');
    }
    const provider = String(adapter.provider || '').trim().toLowerCase();
    const displayName = String(adapter.displayName || provider);

    let lastIngestedSig = null;
    let lastAccountHash = null;
    let lastDecision = null;
    let lastAckedCount = 0;
    let bannerState = null;
    let toastVisible = false;
    let loggedOutNotified = false;
    let scheduleTimer = null;
    let pendingScheduleOpts = null;
    let syncPromise = null;
    let flushing = false;
    let retryTimer = null;
    let toastTimer = null;
    let lastPendingCount = 0;
    let lastOfflinePendingOps = 0;
    let lastFlushedHistory = [];
    let lastAllowConfirmedLarge = false;
    let lastAuthSnapshot = null;
    let secondaryRetryCount = 0;
    let destroyed = false;

    function clearRetryTimer() {
      if (retryTimer) {
        clearTimeout(retryTimer);
        retryTimer = null;
      }
    }

    function clearToastTimer() {
      if (toastTimer) {
        clearTimeout(toastTimer);
        toastTimer = null;
      }
    }

    function hideBanner() {
      bannerState = null;
      removeEl(BANNER_ID);
    }

    function hideToast() {
      toastVisible = false;
      clearToastTimer();
      removeEl(TOAST_ID);
    }

    function makeButton(id, text, className, onClick) {
      const btn = document.createElement('button');
      btn.type = 'button';
      if (id) btn.id = id;
      btn.className = className ? `gh-ls-btn ${className}` : 'gh-ls-btn';
      btn.textContent = text;
      btn.addEventListener('click', onClick);
      return btn;
    }

    function renderBanner(stateName, text, buttons) {
      if (destroyed || typeof document === 'undefined' || !document.body) return;
      injectStyles();
      hideBanner();
      bannerState = stateName;
      const root = document.createElement('div');
      root.id = BANNER_ID;
      root.className = 'gh-root';
      root.setAttribute('data-state', stateName);
      root.setAttribute('role', 'status');
      root.setAttribute('aria-live', 'polite');

      const dot = document.createElement('span');
      dot.className = 'gh-ls-dot';
      const label = document.createElement('span');
      label.className = 'gh-ls-text';
      label.textContent = text;
      const actions = document.createElement('div');
      actions.className = 'gh-ls-actions';
      for (const b of buttons) actions.appendChild(b);

      root.appendChild(dot);
      root.appendChild(label);
      root.appendChild(actions);
      document.body.appendChild(root);
    }

    function updateBannerProgress(done, total) {
      if (typeof document === 'undefined') return;
      const root = document.getElementById(BANNER_ID);
      if (!root) return;
      const label = root.querySelector('.gh-ls-text');
      if (label) {
        label.textContent = tr('page.local_sync.syncing_progress', {
          done,
          total,
          provider: displayName
        });
      }
    }

    function showSyncedToast(count, historyEntries) {
      if (destroyed || typeof document === 'undefined' || !document.body) return;
      injectStyles();
      hideToast();
      toastVisible = true;
      lastFlushedHistory = historyEntries.slice();

      const root = document.createElement('div');
      root.id = TOAST_ID;
      root.className = 'gh-root';
      root.setAttribute('role', 'status');
      root.setAttribute('aria-live', 'polite');

      const dot = document.createElement('span');
      dot.className = 'gh-ls-dot';
      const label = document.createElement('span');
      label.className = 'gh-ls-text';
      label.textContent = tr('page.local_sync.synced_toast', {
        count,
        provider: displayName
      });
      const actions = document.createElement('div');
      actions.className = 'gh-ls-actions';

      const undoBtn = makeButton(
        'gh-local-sync-toast-undo',
        tr('page.local_sync.undo_btn'),
        'gh-ls-btn-primary',
        async () => {
          undoBtn.disabled = true;
          clearToastTimer();
          await runUndo(lastFlushedHistory);
        }
      );
      actions.appendChild(undoBtn);

      root.appendChild(dot);
      root.appendChild(label);
      root.appendChild(actions);

      const armHide = () => {
        clearToastTimer();
        toastTimer = setTimeout(() => {
          hideToast();
        }, TOAST_AUTO_HIDE_MS);
      };
      root.addEventListener('mouseenter', clearToastTimer);
      root.addEventListener('mouseleave', armHide);

      document.body.appendChild(root);
      armHide();
    }

    function showSimpleToast(text) {
      if (destroyed || typeof document === 'undefined' || !document.body) return;
      injectStyles();
      hideToast();
      toastVisible = true;

      const root = document.createElement('div');
      root.id = TOAST_ID;
      root.className = 'gh-root';
      root.setAttribute('role', 'status');
      root.setAttribute('aria-live', 'polite');

      const dot = document.createElement('span');
      dot.className = 'gh-ls-dot';
      const label = document.createElement('span');
      label.className = 'gh-ls-text';
      label.textContent = text;
      root.appendChild(dot);
      root.appendChild(label);
      document.body.appendChild(root);

      toastTimer = setTimeout(() => {
        hideToast();
      }, 6000);
    }

    async function runUndo(historyEntries) {
      if (!Array.isArray(historyEntries) || historyEntries.length === 0) {
        hideToast();
        return false;
      }
      let allOk = true;
      let totalPins = 0;
      const affectedMaps = new Set();
      for (let i = historyEntries.length - 1; i >= 0; i--) {
        const entry = historyEntries[i];
        if (!entry || !Array.isArray(entry.pinIds) || entry.pinIds.length === 0) continue;
        totalPins += entry.pinIds.length;
        affectedMaps.add(entry.mapId);
        let ok = false;
        try {
          ok = Boolean(await adapter.revertBatch(entry));
        } catch (e) {
          ok = false;
        }
        if (!ok) allOk = false;
      }
      try {
        if (affectedMaps.size > 0 && typeof adapter.onAfterCloudWrite === 'function') {
          await adapter.onAfterCloudWrite(Array.from(affectedMaps));
        }
      } catch (e) {}
      lastIngestedSig = null;
      if (allOk) {
        showSimpleToast(
          tr('page.local_sync.undone_toast', { count: totalPins, provider: displayName })
        );
      } else {
        showSimpleToast(tr('page.local_sync.undo_failed', { provider: displayName }));
      }
      try {
        await syncSnapshot({ force: true });
      } catch (e) {}
      return allOk;
    }

    function showConfirmLargeBanner(count, auth) {
      lastPendingCount = count;
      const confirmBtn = makeButton(
        'gh-local-sync-confirm-btn',
        tr('page.local_sync.confirm_btn', { count }),
        'gh-ls-btn-primary',
        async () => {
          confirmBtn.disabled = true;
          updateBannerProgress(0, count);
          await runFlushLoop({ allowConfirmedLarge: true, auth, totalHint: count });
        }
      );
      const dismissBtn = makeButton(
        'gh-local-sync-dismiss-btn',
        tr('page.local_sync.dismiss_btn'),
        '',
        () => {
          clearRetryTimer();
          hideBanner();
        }
      );
      renderBanner(
        'confirm-large',
        tr('page.local_sync.confirm_large', { count, provider: displayName }),
        [confirmBtn, dismissBtn]
      );
    }

    function showMismatchBanner(count) {
      lastPendingCount = count;
      clearRetryTimer();
      const keepBtn = makeButton(
        'gh-local-sync-dismiss-btn',
        tr('page.local_sync.mismatch_keep_btn'),
        '',
        () => hideBanner()
      );
      renderBanner(
        'mismatch',
        tr('page.local_sync.mismatch_warn', { count, provider: displayName }),
        [keepBtn]
      );
    }

    function showAdoptOfflineBanner(count, auth) {
      lastPendingCount = count;
      lastAuthSnapshot = auth;
      clearRetryTimer();
      const adoptBtn = makeButton(
        'gh-local-sync-adopt-btn',
        tr('page.local_sync.adopt_offline_btn', { count }),
        'gh-ls-btn-primary',
        async () => {
          adoptBtn.disabled = true;
          discardBtn.disabled = true;
          const res = await callLocalSync('POST', {
            action: 'adopt_offline_ops',
            provider,
            account_hash: auth.accountHash,
            tab_visible: typeof document !== 'undefined' ? !document.hidden : false,
            tab_focused: typeof document !== 'undefined' && typeof document.hasFocus === 'function' ? Boolean(document.hasFocus()) : false,
            user_initiated: true
          });
          if (!res.ok || !res.data || res.data.ignored_secondary_tab || res.data.ignored_secondary_client) {
            adoptBtn.disabled = false;
            discardBtn.disabled = false;
            return;
          }
          lastOfflinePendingOps = 0;
          const adopted = Number(res.data.adopted || 0);
          if (adopted > 0) {
            updateBannerProgress(0, adopted);
            await runFlushLoop({ allowConfirmedLarge: true, auth, totalHint: adopted });
          } else {
            hideBanner();
          }
        }
      );
      const discardBtn = makeButton(
        'gh-local-sync-discard-offline-btn',
        tr('page.local_sync.adopt_offline_discard_btn'),
        '',
        async () => {
          adoptBtn.disabled = true;
          discardBtn.disabled = true;
          const res = await callLocalSync('POST', {
            action: 'discard_offline_ops',
            provider,
            account_hash: auth.accountHash,
            tab_visible: typeof document !== 'undefined' ? !document.hidden : false,
            tab_focused: typeof document !== 'undefined' && typeof document.hasFocus === 'function' ? Boolean(document.hasFocus()) : false,
            user_initiated: true
          });
          if (!res.ok || (res.data && (res.data.ignored_secondary_tab || res.data.ignored_secondary_client))) {
            adoptBtn.disabled = false;
            discardBtn.disabled = false;
            return;
          }
          lastOfflinePendingOps = 0;
          hideBanner();
        }
      );
      renderBanner(
        'adopt-offline',
        tr('page.local_sync.adopt_offline_prompt', { count, provider: displayName }),
        [adoptBtn, discardBtn]
      );
    }

    function showRetryBanner(count, auth, allowConfirmedLarge, notLoggedIn) {
      lastPendingCount = count;
      lastAllowConfirmedLarge = Boolean(allowConfirmedLarge);
      lastAuthSnapshot = auth;
      const msgKey = notLoggedIn ? 'page.local_sync.login_required' : 'page.local_sync.retry_warn';
      const buttons = [];
      if (!notLoggedIn) {
        const retryBtn = makeButton(
          'gh-local-sync-retry-btn',
          tr('page.local_sync.retry_btn'),
          'gh-ls-btn-primary',
          async () => {
            clearRetryTimer();
            retryBtn.disabled = true;
            await runFlushLoop({
              allowConfirmedLarge: lastAllowConfirmedLarge,
              auth: lastAuthSnapshot,
              totalHint: lastPendingCount
            });
          }
        );
        buttons.push(retryBtn);
      }
      const dismissBtn = makeButton(
        'gh-local-sync-dismiss-btn',
        tr('page.local_sync.dismiss_btn'),
        '',
        () => {
          clearRetryTimer();
          hideBanner();
        }
      );
      buttons.push(dismissBtn);
      renderBanner(
        'retry',
        tr(msgKey, { count, provider: displayName }),
        buttons
      );
      clearRetryTimer();
      if (!notLoggedIn && !destroyed) {
        retryTimer = setTimeout(() => {
          retryTimer = null;
          if (!destroyed && !flushing && bannerState === 'retry') {
            retryFlush();
          }
        }, RETRY_BACKOFF_MS);
      }
    }

    async function callLocalSync(method, body) {
      try {
        const res = await adapter.requestLocalSync(method, body);
        if (res && typeof res === 'object' && 'ok' in res && 'status' in res && 'data' in res) {
          return res;
        }
        return { ok: true, status: 200, data: res, error: null };
      } catch (e) {
        return {
          ok: false,
          status: (e && typeof e.status === 'number') ? e.status : 0,
          data: (e && e.data) || null,
          error: (e && e.message) ? e.message : 'request_failed'
        };
      }
    }

    async function runFlushLoop(opts = {}) {
      if (destroyed || flushing) return { acked: 0, failed: false };
      flushing = true;
      clearRetryTimer();
      const allowConfirmedLarge = Boolean(opts.allowConfirmedLarge);
      const auth = opts.auth || (await adapter.getAuthContext());
      if (!auth || !auth.loggedIn || !auth.accountHash) {
        flushing = false;
        showRetryBanner(opts.totalHint || lastPendingCount || 1, null, allowConfirmedLarge, true);
        return { acked: 0, failed: true, notLoggedIn: true };
      }

      const totalHint = Number(opts.totalHint) || lastPendingCount || 0;
      const historyEntries = [];
      const affectedMaps = new Set();
      let totalAcked = 0;
      let hadFailure = false;
      let sawNotLoggedIn = false;
      let sawMismatch = false;
      let sawIgnoredSecondary = false;

      try {
        for (let chunk = 0; chunk < MAX_FLUSH_CHUNKS; chunk++) {
          if (destroyed) break;
          const claimRes = await callLocalSync('POST', {
            action: 'claim_flush_batch',
            provider,
            account_hash: auth.accountHash,
            map_id: null,
            max_batch: MAX_FLUSH_BATCH_SIZE,
            allow_confirmed_large: allowConfirmedLarge,
            tab_visible: typeof document !== 'undefined' ? !document.hidden : false,
            tab_focused: typeof document !== 'undefined' && typeof document.hasFocus === 'function' ? Boolean(document.hasFocus()) : false
          });
          if (!claimRes.ok || !claimRes.data) {
            if (claimRes.error === 'account_mismatch' || (claimRes.data && claimRes.data.error === 'account_mismatch')) {
              sawMismatch = true;
            }
            hadFailure = true;
            break;
          }
          if (claimRes.data.ignored_secondary_tab || claimRes.data.ignored_secondary_client) {
            sawIgnoredSecondary = true;
            break;
          }
          const batch = claimRes.data.batch;
          if (!batch || !batch.lease_id || !Array.isArray(batch.op_ids) || batch.op_ids.length === 0) {
            break;
          }

          // TOCTOU auth guard right before any cloud write.
          const liveAuth = await adapter.getAuthContext();
          const expectedHash = batch.account && batch.account.account_hash;
          if (!liveAuth || !liveAuth.loggedIn || !liveAuth.accountHash || (expectedHash && liveAuth.accountHash !== expectedHash)) {
            const errCode = (liveAuth && liveAuth.loggedIn) ? 'account_mismatch' : 'not_logged_in';
            await callLocalSync('POST', {
              action: 'ack_flush_batch',
              lease_id: batch.lease_id,
              acked_op_ids: [],
              failed_op_ids: batch.op_ids.map((opId) => ({ op_id: opId, error_code: errCode }))
            });
            hadFailure = true;
            if (errCode === 'account_mismatch') sawMismatch = true;
            else sawNotLoggedIn = true;
            break;
          }

          let applyRes;
          try {
            applyRes = await adapter.applyFlushBatch(batch);
          } catch (e) {
            applyRes = {
              ackedOpIds: [],
              failedOps: batch.op_ids.map((opId) => ({
                op_id: opId,
                error_code: sanitizeErrorCode((e && e.message) || 'apply_failed')
              }))
            };
          }

          const ackedOpIds = Array.isArray(applyRes && applyRes.ackedOpIds) ? applyRes.ackedOpIds : [];
          const failedOps = Array.isArray(applyRes && applyRes.failedOps)
            ? applyRes.failedOps.map((f) => ({
                op_id: f.op_id,
                error_code: sanitizeErrorCode(f.error_code)
              }))
            : [];
          const ackSet = new Set(ackedOpIds);
          const ackedPinIds = [];
          for (let i = 0; i < batch.op_ids.length; i++) {
            if (ackSet.has(batch.op_ids[i]) && batch.pin_ids[i] !== undefined) {
              ackedPinIds.push(batch.pin_ids[i]);
            }
          }

          await callLocalSync('POST', {
            action: 'ack_flush_batch',
            lease_id: batch.lease_id,
            acked_op_ids: ackedOpIds,
            failed_op_ids: failedOps
          });

          if (ackedPinIds.length > 0) {
            historyEntries.push({
              mapId: batch.map_id,
              action: batch.action,
              pinIds: ackedPinIds
            });
            affectedMaps.add(batch.map_id);
            totalAcked += ackedPinIds.length;
            lastAckedCount += ackedPinIds.length;
            if (bannerState === 'confirm-large' && totalHint > 0) {
              updateBannerProgress(totalAcked, totalHint);
            }
          }

          if (failedOps.length > 0 || (applyRes && (applyRes.notLoggedIn || applyRes.accountMismatch))) {
            hadFailure = true;
            if (applyRes && applyRes.notLoggedIn) sawNotLoggedIn = true;
            if (applyRes && applyRes.accountMismatch) sawMismatch = true;
            break;
          }
        }
      } finally {
        flushing = false;
      }

      if (totalAcked > 0) {
        lastIngestedSig = null;
        try {
          if (typeof adapter.onAfterCloudWrite === 'function') {
            await adapter.onAfterCloudWrite(Array.from(affectedMaps));
          }
        } catch (e) {}
      }

      if (sawMismatch) {
        showMismatchBanner(Math.max(1, totalHint - totalAcked));
      } else if (hadFailure) {
        const remaining = Math.max(1, totalHint - totalAcked);
        showRetryBanner(remaining, auth, allowConfirmedLarge, sawNotLoggedIn);
      } else if (totalAcked > 0) {
        hideBanner();
        showSyncedToast(totalAcked, historyEntries);
      } else {
        hideBanner();
      }
      if (!destroyed && !hadFailure && !sawMismatch && !sawNotLoggedIn && !sawIgnoredSecondary && lastOfflinePendingOps > 0) {
        lastOfflinePendingOps = 0;
        scheduleSnapshot({ force: true }, 0);
      }
      return { acked: totalAcked, failed: hadFailure, notLoggedIn: sawNotLoggedIn, accountMismatch: sawMismatch };
    }

    async function doSyncSnapshot(opts = {}) {
      if (destroyed || flushing) return null;
      let auth;
      try {
        auth = await adapter.getAuthContext();
      } catch (e) {
        return null;
      }
      if (!auth || !auth.loggedIn || !auth.accountHash) {
        if (!loggedOutNotified && provider !== 'kongying') {
          const statusRes = await callLocalSync('GET');
          const pending = statusRes.ok && statusRes.data
            ? Number(statusRes.data.pending_ops || (statusRes.data.sync_journal && statusRes.data.sync_journal.pending_ops) || 0)
            : 0;
          const activeProv = statusRes.ok && statusRes.data
            ? (statusRes.data.active_provider || (statusRes.data.sync_journal && statusRes.data.sync_journal.active_provider) || '')
            : '';
          if (pending > 0 && activeProv === provider) {
            loggedOutNotified = true;
            showRetryBanner(pending, null, false, true);
          }
        }
        return null;
      }
      loggedOutNotified = false;
      lastAccountHash = auth.accountHash;

      let snap;
      try {
        snap = await adapter.getSnapshot(opts);
      } catch (e) {
        return null;
      }
      if (!snap || !snap.loggedIn || !Number.isInteger(Number(snap.mapId)) || Number(snap.mapId) <= 0) {
        return null;
      }
      const mapId = Number(snap.mapId);
      const rawMarked = Array.isArray(snap.markedIds) ? snap.markedIds : [];
      const markedIds = [];
      const seen = new Set();
      for (let i = 0; i < rawMarked.length; i++) {
        const norm = normalizeProviderPinId(provider, rawMarked[i]);
        if (norm && !seen.has(norm)) {
          seen.add(norm);
          markedIds.push(norm);
        }
      }
      const activeLabelIds = normalizeLabelIds(opts.activeLabelIds || snap.activeLabelIds);
      const sig = computeSnapshotSignature(provider, auth.accountHash, mapId, markedIds, activeLabelIds);
      if (!opts.force && sig === lastIngestedSig) {
        return null;
      }

      const payload = {
        action: 'ingest_snapshot',
        provider,
        account_hash: auth.accountHash,
        map_id: mapId,
        logged_in: true,
        marked_ids: markedIds,
        tab_visible: typeof document !== 'undefined' ? !document.hidden : false,
        tab_focused: typeof document !== 'undefined' && typeof document.hasFocus === 'function' ? Boolean(document.hasFocus()) : false
      };
      if (activeLabelIds.length > 0) {
        payload.active_label_ids = activeLabelIds;
      }
      const res = await callLocalSync('POST', payload);
      if (!res.ok || !res.data) {
        return res;
      }
      if (res.data.ignored_secondary_tab || res.data.ignored_secondary_client) {
        if (secondaryRetryCount < 4 && !destroyed) {
          secondaryRetryCount += 1;
          scheduleSnapshot({ force: true }, 2000);
        }
        return res;
      }
      secondaryRetryCount = 0;
      lastIngestedSig = sig;
      const decision = res.data.flush_decision || { kind: 'nothing_to_flush' };
      lastDecision = decision;
      const rawOfflinePending = Number(res.data.offline_pending_ops);
      lastOfflinePendingOps = Number.isFinite(rawOfflinePending) && rawOfflinePending >= 0
        ? rawOfflinePending
        : (decision.kind === 'confirm_adopt_offline' ? Number(decision.count || 0) : 0);

      if (decision.kind === 'nothing_to_flush') {
        if (bannerState === 'confirm-large' || bannerState === 'mismatch' || bannerState === 'retry' || bannerState === 'adopt-offline') {
          hideBanner();
        }
      } else if (decision.kind === 'confirm_adopt_offline') {
        const count = Number(decision.count || res.data.offline_pending_ops || 0);
        if (count > 0) {
          showAdoptOfflineBanner(count, auth);
        }
      } else if (decision.kind === 'auto_flush') {
        const count = Number(decision.count || res.data.retained_pending_ops || 0);
        if (bannerState === 'retry' && retryTimer) {
          // Respect active retry backoff after a transient cloud failure; wait for retryTimer
          // or an explicit click on the Retry button instead of hammering the API immediately.
          lastPendingCount = count;
          lastAuthSnapshot = auth;
        } else {
          await runFlushLoop({ allowConfirmedLarge: false, auth, totalHint: count });
        }
      } else if (decision.kind === 'require_user_confirm') {
        const count = Number(decision.count || res.data.retained_pending_ops || 0);
        showConfirmLargeBanner(count, auth);
      } else if (decision.kind === 'blocked_account_mismatch') {
        const count = Number(decision.pending_count || res.data.retained_pending_ops || 0);
        showMismatchBanner(count);
      }
      return res;
    }

    function syncSnapshot(opts = {}) {
      if (destroyed) return Promise.resolve(null);
      if (syncPromise) {
        const nextOpts = { ...opts };
        syncPromise = syncPromise.then(
          () => doSyncSnapshot(nextOpts),
          () => doSyncSnapshot(nextOpts)
        );
        return syncPromise;
      }
      syncPromise = doSyncSnapshot(opts).finally(() => {
        syncPromise = null;
      });
      return syncPromise;
    }

    function scheduleSnapshot(opts = {}, delayMs = 250) {
      if (destroyed) return;
      pendingScheduleOpts = pendingScheduleOpts
        ? {
            ...pendingScheduleOpts,
            ...opts,
            force: Boolean(pendingScheduleOpts.force || opts.force)
          }
        : { ...opts };
      if (scheduleTimer) return;
      scheduleTimer = setTimeout(() => {
        scheduleTimer = null;
        const next = pendingScheduleOpts || {};
        pendingScheduleOpts = null;
        syncSnapshot(next);
      }, delayMs);
    }

    function onReconnect() {
      secondaryRetryCount = 0;
      lastIngestedSig = null;
      scheduleSnapshot({ force: true }, 180);
    }

    function retryFlush() {
      clearRetryTimer();
      return runFlushLoop({
        allowConfirmedLarge: lastAllowConfirmedLarge,
        auth: lastAuthSnapshot,
        totalHint: lastPendingCount
      });
    }

    function getState() {
      return {
        provider,
        accountHash: lastAccountHash,
        lastDecision,
        bannerState,
        toastVisible,
        lastAckedCount,
        pendingCount: lastPendingCount,
        flushing
      };
    }

    function destroy() {
      destroyed = true;
      if (scheduleTimer) {
        clearTimeout(scheduleTimer);
        scheduleTimer = null;
      }
      clearRetryTimer();
      clearToastTimer();
      hideBanner();
      hideToast();
    }

    const ctrl = {
      provider,
      syncSnapshot,
      scheduleSnapshot,
      onReconnect,
      retryFlush,
      getState,
      destroy
    };
    if (globalScope && globalScope.__GHLocalSync) {
      globalScope.__GHLocalSync.activeController = ctrl;
    }
    return ctrl;
  }

  const api = {
    __version: MODULE_VERSION,
    hashAccountId,
    extractHoyolabRawAccountCookie,
    readHoyolabAccountHash,
    normalizeProviderPinId,
    stripProviderPrefix,
    normalizeLabelIds,
    computeSnapshotSignature,
    sanitizeErrorCode,
    createController,
    activeController: null
  };

  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  }

  if (globalScope) {
    if (!globalScope.__GHLocalSync || globalScope.__GHLocalSync.__version !== MODULE_VERSION) {
      globalScope.__GHLocalSync = api;
    }
  }
})(typeof window !== 'undefined' ? window : (typeof globalThis !== 'undefined' ? globalThis : this));
