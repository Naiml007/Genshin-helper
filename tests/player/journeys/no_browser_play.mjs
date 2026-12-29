// Pure-Rust No-Browser journey: ZERO Chromium processes, local CompactPinIndex + LocalFilterState
// + SyncJournal + Live Radar + Mini-HUD + Alt+F / Alt+T + restart persistence + Diagnostics v3.
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import { homedir, userInfo } from 'node:os';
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

export const id = 'no-browser-play';
export const title = 'No Browser: chạy hoàn toàn không mở trình duyệt, đọc ghim cục bộ, Alt+F/Alt+T, lưu lại sau khởi động và xuất chẩn đoán v3';
export const covers = ['route:GET /local_sync', 'route:POST /local_sync', 'callback:on_local_sync'];
export const world = {
  session: 'sess_20261127_011306',
  browser: false,
  config: { radar_enabled: true, chest_search_radius: 120 },
};

const SEED_PIN_ID = 900101;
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
        point_list: [{
          id: SEED_PIN_ID,
          label_id: 5,
          x_pos: SEED_LNG,
          y_pos: SEED_LAT,
          display_state: 1,
          area_id: 2,
          z_level: 0,
          icon_sign: 0,
          point_group: null,
        }],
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

function findPersonalDataLeaks(dir, appHome) {
  const user = userInfo().username || '';
  const home = homedir() || '';
  const checks = [
    ['usersPath', /:[\\/]users[\\/]/i],
    ...(home.length >= 4 ? [['homedir', new RegExp(home.replace(/[.*+?^${}()|[\]\\]/g, '\\$&').replace(/\\\\/g, '[\\\\/]'), 'i')]] : []),
    ...(appHome.length >= 4 ? [['appHome', new RegExp(appHome.replace(/[.*+?^${}()|[\]\\]/g, '\\$&').replace(/\\\\/g, '[\\\\/]'), 'i')]] : []),
    ...(user.length >= 3 ? [['username', new RegExp(`\\b${user.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\b`, 'i')]] : []),
  ];
  const leaks = [];
  for (const name of ['03_report.json', '05_user_note.txt', '06_app_log.txt']) {
    const full = join(dir, name);
    if (!existsSync(full)) continue;
    const text = readFileSync(full, 'utf8');
    for (const [label, rx] of checks) {
      if (rx.test(text)) leaks.push({ file: name, kind: label });
    }
  }
  return leaks;
}

export async function run(w, t) {
  t.check('no browser process or link was launched', w.chrome === null && w.link === null && w.page === null);

  seedLocalCatalog(w.app);

  // Set filter for Anemoculus (label_id=5) via POST /local_sync (must NOT mark browser active).
  const setRes = await localHttp(w.app.port, 'POST', '/local_sync', {
    action: 'set_filters',
    map_id: 2,
    label_ids: [5],
  });
  t.check('POST /local_sync set_filters succeeds', setRes.status === 200 && setRes.body.active_label_count === 1, setRes);

  const getRes = await localHttp(w.app.port, 'GET', '/local_sync');
  t.check('GET /local_sync stays in no_browser_local mode', getRes.status === 200 && getRes.body.mode === 'no_browser_local', getRes);

  // Walk in-game so tracking locates player near (-7185, -5075) and feeds local pin into HUD + Radar.
  await w.app.play(290, 315);
  const targeted = await w.app.until((s) => {
    const id = s?.guidance?.target?.id || s?.nav?.target_id || s?.nav?.target?.id || '';
    return String(id) === String(SEED_PIN_ID) ? s : null;
  }, 20000, `local pin ${SEED_PIN_ID} targeted without a browser`);
  const withSurfaces = await w.app.until((s) => {
    const arr = Array.isArray(s?.surfaces) ? s.surfaces : [];
    const hasHud = arr.some((x) => x.name === 'nav_hud' && x.visible);
    const hasRadar = arr.some((x) => x.name === 'radar' && x.visible);
    return hasHud && hasRadar ? arr : null;
  }, 8000, 'Mini-HUD and Live Radar visible in No-Browser mode').catch(() => targeted.surfaces);
  const arr = Array.isArray(withSurfaces) ? withSurfaces : [];
  t.check('Mini-HUD and Radar appear with local pin active',
    arr.some((x) => x.name === 'nav_hud' && x.visible)
    && arr.some((x) => x.name === 'radar' && x.visible),
    withSurfaces);

  // Alt+F marks locally (at frame 290..315 player is within 25m of (-7185, -5075)) and persists sync_journal.json.
  const journalPath = join(w.app.roaming, 'sync_journal.json');
  await w.app.press('alt+f');
  t.check('Alt+F persists sync_journal.json', await waitUntil(() => existsSync(journalPath), 5000, 50));
  const afterMark = await localHttp(w.app.port, 'GET', '/local_sync');
  const savedAfterMark = existsSync(journalPath) ? JSON.parse(readFileSync(journalPath, 'utf8')) : null;
  const offlineCountAfterMark = savedAfterMark?.baselines?.find((b) => b.account?.provider === 'offline')?.marked_by_map?.['2']?.length ?? 0;
  t.check('mark is reflected in local sync state and offline baseline',
    afterMark.status === 200 && afterMark.body.active_provider === 'offline' && offlineCountAfterMark === 1,
    { afterMark, offlineCountAfterMark });

  // Alt+T undoes cleanly and restores the pin target.
  await w.app.press('alt+t');
  await w.app.play(295, 310);
  await w.app.until((s) => {
    const id = s?.guidance?.target?.id || s?.nav?.target_id || s?.nav?.target?.id || '';
    return String(id) === String(SEED_PIN_ID);
  }, 6000, `pin ${SEED_PIN_ID} restored after Alt+T`);

  // Mark again, restart app keeping temp home, and verify persistence across restart.
  await w.app.press('alt+f');
  await waitUntil(() => {
    if (!existsSync(journalPath)) return false;
    try {
      const doc = JSON.parse(readFileSync(journalPath, 'utf8'));
      return (doc?.baselines?.find((b) => b.account?.provider === 'offline')?.marked_by_map?.['2']?.length ?? 0) === 1;
    } catch { return false; }
  }, 5000, 50);
  const savedHome = w.app.home;
  const savedCfg = w.app.config();
  await w.app.close({ keepHome: true });

  const restarted = await App.start({
    session: world.session,
    home: savedHome,
    config: savedCfg,
  });
  w.app = restarted;
  const postRestart = await localHttp(restarted.port, 'GET', '/local_sync');
  t.check('local_filters and sync_journal survive restart',
    postRestart.status === 200
    && postRestart.body.mode === 'no_browser_local'
    && postRestart.body.active_filters_by_map?.['2'] === 1,
    postRestart);

  // Alt+F12 diagnostic produces schema_version 3 report with zero personal data leaks.
  const diagRoot = join(restarted.roaming, 'diagnostics');
  const beforeDiag = new Set(existsSync(diagRoot) ? readdirSync(diagRoot) : []);
  await restarted.play(295, 312);
  const afterRestartState = await restarted.until((s) => s.frame >= 303 ? s : null, 15000, 'post-restart frame 303');
  const postRestartTarget = afterRestartState?.guidance?.target?.id || afterRestartState?.nav?.target_id || afterRestartState?.nav?.target?.id || '';
  t.check('marked pin stays collected and is not re-targeted after restart', String(postRestartTarget) !== String(SEED_PIN_ID), { postRestartTarget });
  await restarted.press('alt+f12');
  const folder = await waitUntil(
    () => (existsSync(diagRoot) ? readdirSync(diagRoot).find((f) => /^diag_/.test(f) && !f.endsWith('.zip') && !beforeDiag.has(f) && existsSync(join(diagRoot, f, '03_report.json'))) : null),
    10000,
    50,
  );
  t.check('Alt+F12 creates diagnostic bundle in No-Browser mode', Boolean(folder), { folder });
  if (folder) {
    const report = JSON.parse(readFileSync(join(diagRoot, folder, '03_report.json'), 'utf8'));
    t.check('03_report.json uses schema_version >= 3 with local_pin_store, sync_journal, native_ui_perf',
      report.schema_version >= 3
      && report.engine_health?.local_pin_store?.mode === 'no_browser_local'
      && typeof report.engine_health?.sync_journal === 'object'
      && typeof report.engine_health?.native_ui_perf === 'object',
      {
        schema_version: report.schema_version,
        has_local: Boolean(report.engine_health?.local_pin_store),
        has_journal: Boolean(report.engine_health?.sync_journal),
        has_ui: Boolean(report.engine_health?.native_ui_perf),
      });
    const leaks = findPersonalDataLeaks(join(diagRoot, folder), savedHome);
    t.check('No-Browser diagnostic bundle contains no personal data', leaks.length === 0, leaks);
  }
}
