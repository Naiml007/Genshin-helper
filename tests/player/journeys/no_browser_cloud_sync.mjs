// Phase 2 E2E journey: Bidirectional Zero-Login Cloud Sync between HoYoLAB (fake_hoyolab.mjs)
// and Rust's SyncJournalStore via /local_sync (snapshot -> close Chrome -> offline Alt+F/Alt+T ->
// reopen auto-flush + 1-click Undo -> 500 failure + retry -> >50 confirmation banner -> mismatch guard).
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import { join } from 'node:path';
import { App } from '../lib/app.mjs';
import { waitUntil } from '../lib/cdp.mjs';

function localHttp(port, method, path, body) {
  return new Promise((resolve, reject) => {
    const payload = body === undefined ? null : Buffer.from(JSON.stringify(body), 'utf8');
    const req = http.request({
      host: '127.0.0.1',
      port,
      method,
      path,
      headers: payload ? {
        'Content-Type': 'application/json',
        'Content-Length': String(payload.length),
      } : {},
      timeout: 15000,
    }, (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => {
        const text = Buffer.concat(chunks).toString('utf8');
        try {
          resolve({ status: res.statusCode, body: JSON.parse(text) });
        } catch {
          resolve({ status: res.statusCode, body: text });
        }
      });
    });
    req.on('error', reject);
    req.on('timeout', () => req.destroy(new Error(`localHttp timeout ${method} ${path}`)));
    if (payload) req.write(payload);
    req.end();
  });
}

function hashHoyolabAccount(uid) {
  return `hoyolab:${createHash('sha256').update(`hoyolab:${uid}`).digest('hex').slice(0, 16)}`;
}

export const id = 'no-browser-cloud-sync';
export const title = 'No Browser Cloud Sync: chụp baseline HoYoLAB, tắt trình duyệt đánh dấu offline, mở lại tự xả + hoàn tác, lỗi mạng + thử lại, xác nhận >50 ghim và chặn lệch tài khoản';
export const covers = ['route:GET /local_sync', 'route:POST /local_sync', 'callback:on_local_sync'];
export const world = {
  session: 'sess_20261127_011306',
  mapId: 2,
  config: { radar_enabled: true, no_browser_fallback_enabled: true, chest_search_radius: 120 },
};

const SEED_PIN_1 = 900101;
const SEED_PIN_2 = 900102;
const SEED_LAT = -7185.0;
const SEED_LNG = -5075.0;

function seedLocalCatalog(app) {
  const cacheDir = join(app.local, 'cache');
  mkdirSync(cacheDir, { recursive: true });
  writeFileSync(
    join(cacheDir, 'crossmap_hoyo_pts_map2_v1.json'),
    JSON.stringify({
      retcode: 0,
      data: {
        point_list: [
          {
            id: SEED_PIN_1,
            label_id: 5,
            x_pos: SEED_LNG,
            y_pos: SEED_LAT,
            display_state: 1,
            area_id: 2,
            z_level: 0,
            icon_sign: 0,
            point_group: null,
          },
          {
            id: SEED_PIN_2,
            label_id: 5,
            x_pos: SEED_LNG + 2.0,
            y_pos: SEED_LAT + 2.0,
            display_state: 1,
            area_id: 2,
            z_level: 0,
            icon_sign: 0,
            point_group: null,
          },
        ],
      },
    }),
  );
  writeFileSync(
    join(cacheDir, 'crossmap_hoyo_tree_map2_v1.json'),
    JSON.stringify({
      retcode: 0,
      data: {
        tree: [{
          id: 1,
          name: 'Oculi',
          icon: '',
          children: [{ id: 5, name: 'Anemoculus', icon: '', children: [] }],
        }],
      },
    }),
  );
}

function writeQueuedJournal(journalPath, accountHash, pinIds, baselineMarked = []) {
  const now = Date.now();
  const account = { provider: 'hoyolab', account_hash: accountHash };
  const ops = pinIds.map((pid, idx) => ({
    op_id: idx + 1,
    account,
    map_id: 2,
    pin_id: String(pid),
    action: 'mark',
    created_at_ms: now,
    status: { state: 'queued' },
  }));
  writeFileSync(
    journalPath,
    JSON.stringify({
      schema_version: 1,
      active_account: account,
      next_op_id: ops.length + 1,
      baselines: [{
        account,
        marked_by_map: { 2: baselineMarked.map(String) },
        snapshot_at_ms: now,
        last_flush_at_ms: null,
        last_sync_error_code: null,
      }],
      ops,
    }, null, 2),
  );
}

async function waitForMode(port, mode, timeoutMs = 15000) {
  return waitUntil(async () => {
    const r = await localHttp(port, 'GET', '/local_sync').catch(() => null);
    return r && r.status === 200 && r.body.mode === mode ? r.body : null;
  }, timeoutMs, 250);
}

async function restartAppOnSameHome(w, savedHome, savedCfg) {
  w.app = await App.start({
    session: world.session,
    home: savedHome,
    config: savedCfg,
  });
  if (w.link) w.link.pointTo(w.app);
  return w.app;
}

async function reloadMapTab(w) {
  await w.page.eval('window.__gh_reload_marker = 1; true').catch(() => {});
  await w.page.send('Page.reload', { ignoreCache: false });
  await waitUntil(() => w.page.eval('window.__gh_reload_marker !== 1').catch(() => false), 15000, 50);
  await w.mapReady();
}

export async function run(w, t) {
  const acctA = w.account;
  const acctHashA = hashHoyolabAccount(acctA.uid);
  const journalPath = join(w.app.roaming, 'sync_journal.json');
  seedLocalCatalog(w.app);

  // 1. Initial HoYoLAB web snapshot captured with hashed account key (zero raw UID/cookie).
  const initialSynced = await waitUntil(async () => {
    const r = await localHttp(w.app.port, 'GET', '/local_sync').catch(() => null);
    return r && r.status === 200 && r.body.active_provider === 'hoyolab' && r.body.account_hash_present === true ? r.body : null;
  }, 15000, 150);
  t.check('Scenario 1: initial HoYoLAB snapshot ingested with hashed account', Boolean(initialSynced), initialSynced);
  const rawJournal1 = await waitUntil(() => {
    if (!existsSync(journalPath)) return null;
    const text = readFileSync(journalPath, 'utf8');
    return text.includes(acctHashA) ? text : null;
  }, 4000, 50).catch(() => (existsSync(journalPath) ? readFileSync(journalPath, 'utf8') : ''));
  t.check('Scenario 1: sync_journal.json stores SHA-256 hash and never raw UID',
    rawJournal1.includes(acctHashA) && !rawJournal1.includes(acctA.uid),
    { hasHash: rawJournal1.includes(acctHashA), leakedUid: rawJournal1.includes(acctA.uid) });

  const setRes = await localHttp(w.app.port, 'POST', '/local_sync', {
    action: 'set_filters',
    map_id: 2,
    label_ids: [5],
  });
  t.check('Scenario 1: local_filters set to Anemoculus (5)', setRes.status === 200 && setRes.body.active_label_count === 1, setRes);

  // 2. Close browser completely -> wait for no_browser_local -> Alt+F x2, Alt+T x1 -> 1 queued op.
  await w.closeBrowser();
  const offlineMode = await waitForMode(w.app.port, 'no_browser_local', 15000);
  t.check('Scenario 2: closing browser switches app to no_browser_local', Boolean(offlineMode && w.chrome === null), offlineMode);

  await w.app.play(290, 315);
  const firstTarget = await w.app.until((s) => {
    const tid = String(s?.guidance?.target?.id || s?.nav?.target_id || s?.nav?.target?.id || '');
    return tid === String(SEED_PIN_1) || tid === String(SEED_PIN_2) ? tid : null;
  }, 20000, 'first local pin targeted offline');
  const secondPinId = firstTarget === String(SEED_PIN_1) ? String(SEED_PIN_2) : String(SEED_PIN_1);

  await w.app.press('alt+f');
  await waitUntil(async () => {
    const r = await localHttp(w.app.port, 'GET', '/local_sync').catch(() => null);
    return r && r.body.pending_ops === 1;
  }, 5000, 80);
  await w.app.until((s) => {
    const tid = String(s?.guidance?.target?.id || s?.nav?.target_id || s?.nav?.target?.id || '');
    return tid === secondPinId;
  }, 6000, `second local pin ${secondPinId} targeted`);
  await w.app.press('alt+f');
  await waitUntil(async () => {
    const r = await localHttp(w.app.port, 'GET', '/local_sync').catch(() => null);
    return r && r.body.pending_ops === 2;
  }, 5000, 80);
  await w.app.press('alt+t');
  const afterUndo = await waitUntil(async () => {
    const r = await localHttp(w.app.port, 'GET', '/local_sync').catch(() => null);
    return r && r.body.pending_ops === 1 ? r.body : null;
  }, 5000, 80);
  t.check('Scenario 2: offline Alt+F x2 + Alt+T leaves 1 queued HoYoLAB op', Boolean(afterUndo), afterUndo);

  // 3. Reopen browser on Account A -> automatic batch_mark_map_point flush + toast with Undo.
  await w.openBrowser({ mapId: 2, account: { shared: acctA.shared } });
  const flushedA = await waitUntil(async () => {
    const r = await localHttp(w.app.port, 'GET', '/local_sync').catch(() => null);
    return r && r.body.pending_ops === 0 && acctA.markedIds(2).map(String).includes(firstTarget) ? r.body : null;
  }, 15000, 120);
  t.check('Scenario 3: reopening Account A auto-flushes 1 pending op to HoYoLAB', Boolean(flushedA), {
    flushedA,
    marked: acctA.markedIds(2),
  });
  const toastInfo = await waitUntil(
    () => w.page.eval(`(() => {
      const t = document.getElementById('gh-local-sync-toast');
      const u = document.getElementById('gh-local-sync-toast-undo');
      return t && u ? { text: t.textContent, hasUndo: true } : null;
    })()`),
    5000,
    80,
  );
  t.check('Scenario 3: synced toast with 1-click Undo button is shown', Boolean(toastInfo && toastInfo.hasUndo), toastInfo);
  await w.page.eval(`document.getElementById('gh-local-sync-toast-undo').click()`);
  const undoneA = await waitUntil(
    () => acctA.markedIds(2).length === 0,
    8000,
    100,
  );
  const statusAfterUndo = await localHttp(w.app.port, 'GET', '/local_sync');
  t.check('Scenario 3: clicking Undo reverts cloud mark and keeps pending_ops at 0',
    Boolean(undoneA) && statusAfterUndo.body.pending_ops === 0,
    { marked: acctA.markedIds(2), statusAfterUndo: statusAfterUndo.body });

  // 4. Network failure mid-flush -> FailedRetryable -> retry succeeds cleanly.
  await w.closeBrowser();
  await waitForMode(w.app.port, 'no_browser_local', 15000);
  await w.app.play(290, 315);
  await w.app.until((s) => {
    const tid = String(s?.guidance?.target?.id || s?.nav?.target_id || s?.nav?.target?.id || '');
    return tid === String(SEED_PIN_1) || tid === String(SEED_PIN_2);
  }, 10000, 'local pin ready for retry scenario');
  await w.app.press('alt+f');
  await waitUntil(async () => {
    const r = await localHttp(w.app.port, 'GET', '/local_sync').catch(() => null);
    return r && r.body.pending_ops === 1;
  }, 5000, 80);

  const callsBeforeFail = acctA.calls.filter((c) => c.endpoint === 'batch_mark_map_point').length;
  acctA.failNext('batch_mark_map_point', { status: 500, message: 'simulated outage' });
  await w.openBrowser({ mapId: 2, account: { shared: acctA.shared } });

  const retryBanner = await waitUntil(
    () => w.page.eval(`(() => {
      const b = document.getElementById('gh-local-sync-banner');
      const btn = document.getElementById('gh-local-sync-retry-btn');
      return b && b.getAttribute('data-state') === 'retry' && btn ? { state: 'retry', text: b.textContent } : null;
    })()`),
    15000,
    120,
  );
  const failedStatus = await localHttp(w.app.port, 'GET', '/local_sync');
  const callsAfterFail = acctA.calls.filter((c) => c.endpoint === 'batch_mark_map_point').length;
  t.check('Scenario 4: HTTP 500 leaves op queued and displays retry banner',
    Boolean(retryBanner) && callsAfterFail === callsBeforeFail + 1 && failedStatus.body.pending_ops === 1,
    { retryBanner, callsBeforeFail, callsAfterFail, pending: failedStatus.body.pending_ops });

  await w.page.eval(`document.getElementById('gh-local-sync-retry-btn').click()`);
  const retriedOk = await waitUntil(async () => {
    const r = await localHttp(w.app.port, 'GET', '/local_sync').catch(() => null);
    return r && r.body.pending_ops === 0 && acctA.markedIds(2).length === 1 ? r.body : null;
  }, 10000, 100);
  t.check('Scenario 4: Retry button flushes op cleanly with zero loss', Boolean(retriedOk), {
    retriedOk,
    marked: acctA.markedIds(2),
  });

  // 5. > 50 ops require 1-click confirmation banner and flush in 50 + 1 chunks.
  // Reuse the open Chromium instance and reload the map tab after restarting the app on the same home.
  const savedHome = w.app.home;
  const savedCfg = w.app.config();
  await w.app.close({ keepHome: true });

  const largePins = Array.from({ length: 51 }, (_, i) => 910001 + i);
  writeQueuedJournal(journalPath, acctHashA, largePins, []);
  await restartAppOnSameHome(w, savedHome, savedCfg);
  const callsBeforeLarge = acctA.calls.filter((c) => c.endpoint === 'batch_mark_map_point').length;
  await reloadMapTab(w);

  const confirmBanner = await waitUntil(
    () => w.page.eval(`(() => {
      const b = document.getElementById('gh-local-sync-banner');
      const btn = document.getElementById('gh-local-sync-confirm-btn');
      return b && b.getAttribute('data-state') === 'confirm-large' && btn ? { text: b.textContent, btn: btn.textContent } : null;
    })()`),
    15000,
    120,
  );
  await new Promise((r) => setTimeout(r, 800));
  const callsWhileWaiting = acctA.calls.filter((c) => c.endpoint === 'batch_mark_map_point').length;
  t.check('Scenario 5: 51 queued ops do NOT auto-flush and show confirm banner',
    Boolean(confirmBanner) && confirmBanner.text.includes('51') && callsWhileWaiting === callsBeforeLarge,
    { confirmBanner, callsBeforeLarge, callsWhileWaiting });

  await w.page.eval(`document.getElementById('gh-local-sync-confirm-btn').click()`);
  const largeDone = await waitUntil(async () => {
    const r = await localHttp(w.app.port, 'GET', '/local_sync').catch(() => null);
    return r && r.body.pending_ops === 0 ? r.body : null;
  }, 15000, 120);
  const largeBatchCalls = acctA.calls.slice(callsBeforeLarge).filter((c) => c.endpoint === 'batch_mark_map_point');
  const markedSetA = new Set(acctA.markedIds(2).map(Number));
  const all51Marked = largePins.every((pid) => markedSetA.has(pid));
  t.check('Scenario 5: confirmed 51 ops flush in 50 + 1 chunks and mark every pin',
    Boolean(largeDone)
      && largeBatchCalls.length === 2
      && largeBatchCalls[0].ids.length === 50
      && largeBatchCalls[1].ids.length === 1
      && all51Marked,
    {
      chunkSizes: largeBatchCalls.map((c) => c.ids.length),
      all51Marked,
      pending: largeDone?.pending_ops,
    });

  // 6. account_mismatch guard blocks writes to Account B and preserves Account A's pending ops.
  // Reuse the open Chromium instance by switching the fake account cookie/identity and reloading.
  await w.app.close({ keepHome: true });

  const mismatchPins = [920001, 920002];
  writeQueuedJournal(journalPath, acctHashA, mismatchPins, []);
  await restartAppOnSameHome(w, savedHome, savedCfg);
  const callsBeforeB = acctA.calls.filter((c) => c.endpoint === 'batch_mark_map_point').length;
  await w.account.setAccount('gh-fake-account-b', { marked: {} });
  await reloadMapTab(w);

  const mismatchBanner = await waitUntil(
    () => w.page.eval(`(() => {
      const b = document.getElementById('gh-local-sync-banner');
      return b && b.getAttribute('data-state') === 'mismatch' ? { text: b.textContent } : null;
    })()`),
    15000,
    120,
  );
  await new Promise((r) => setTimeout(r, 800));
  const callsToB = acctA.calls.filter((c) => c.endpoint === 'batch_mark_map_point').length - callsBeforeB;
  const mismatchStatus = await localHttp(w.app.port, 'GET', '/local_sync');
  t.check('Scenario 6: account_mismatch blocks cloud writes to Account B and preserves Account A ops',
    Boolean(mismatchBanner)
      && callsToB === 0
      && mismatchStatus.body.pending_ops === 2
      && mismatchStatus.body.conflicts >= 1,
    { mismatchBanner, callsToB, status: mismatchStatus.body });
}
