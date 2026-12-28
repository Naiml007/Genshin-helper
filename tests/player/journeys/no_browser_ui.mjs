// Phase 3 E2E journey: Pure-Rust Teyvat Craft v4 Control Center & Pin Filter UI (0 Chrome).
// Opens via tray("open_control_center"), uses diacritic-folding Vietnamese search ("than dong"),
// enables Anemoculus (label_id=5), verifies live Mini-HUD target + all 4 tabs + 02_native_ui.png
// diagnostic capture, and confirms full resource teardown on close.
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import { homedir, userInfo } from 'node:os';
import { join } from 'node:path';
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

export const id = 'no-browser-ui';
export const title = 'No Browser UI: mở Bảng Điều Khiển thuần Rust từ khay hệ thống, tìm không dấu "than dong", lọc ghim, chụp 02_native_ui.png và đóng sạch tài nguyên';
export const covers = ['tray:on_open_control_center', 'route:GET /local_sync', 'route:POST /local_sync', 'callback:on_local_sync'];
export const world = {
  session: 'sess_20261127_011306',
  browser: false,
  frames: 'full',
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
        point_list: [
          {
            id: SEED_PIN_ID,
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
            id: 900202,
            label_id: 17,
            x_pos: SEED_LNG + 5.0,
            y_pos: SEED_LAT + 5.0,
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
        tree: [
          {
            id: 1,
            name: 'Thần Đồng',
            icon: '',
            children: [{ id: 5, name: 'Phong Thần Đồng', icon: '', children: [] }],
          },
          {
            id: 2,
            name: 'Rương Báu',
            icon: '',
            children: [{ id: 17, name: 'Rương Thường', icon: '', children: [] }],
          },
        ],
      },
    }),
  );
}

async function clickTarget(app, targetStr) {
  const st = await app.send('ui_state');
  const hit = (st.hits || []).find((h) => h.target === targetStr);
  if (!hit) {
    throw new Error(`control_center hit target not found: ${targetStr}; available=${(st.hits || []).map((h) => h.target).join(', ')}`);
  }
  return app.send('ui_click', { x: hit.x + hit.w * 0.5, y: hit.y + hit.h * 0.5 });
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
  t.check('zero Chromium launched', w.chrome === null && w.link === null && w.page === null);
  seedLocalCatalog(w.app);

  // Trigger tray -> open pure-Rust Control Center.
  await w.app.send('tray', { action: 'open_control_center' });
  const uiOpen = await w.app.send('ui_state');
  const appStateOpen = await w.app.state();
  const ccSurf = (appStateOpen.surfaces || []).find((s) => s.name === 'control_center');
  t.check('Control Center opens on virtual desktop with presents >= 1',
    Boolean(ccSurf && ccSurf.visible && ccSurf.presents >= 1 && uiOpen.perf?.window_open === true),
    { ccSurf, perf: uiOpen.perf });

  // Load map 2 explicitly via SelectMap(2) so disk JSON compiles into CompactPinIndex.
  await clickTarget(w.app, 'SelectMap(2)');
  await waitUntil(async () => {
    const st = await w.app.send('ui_state');
    return (st.hits || []).some((h) => h.target === 'ToggleLabel(5)');
  }, 8000, 100);

  // Focus search input and type unaccented Vietnamese "than dong".
  await clickTarget(w.app, 'FocusSearch');
  await w.app.send('ui_type', { text: 'than dong' });
  const afterSearch = await w.app.send('ui_state');
  const hasOculi = (afterSearch.hits || []).some((h) => h.target === 'ToggleLabel(5)');
  const hidesChest = !(afterSearch.hits || []).some((h) => h.target === 'ToggleLabel(17)');
  t.check('Vietnamese diacritic-folding search filters "than dong" accurately',
    hasOculi && hidesChest,
    { hasOculi, hidesChest, targets: (afterSearch.hits || []).map((h) => h.target) });

  // Enable Anemoculus (label_id=5) via real UI checkbox click.
  await clickTarget(w.app, 'ToggleLabel(5)');
  const syncAfterFilter = await localHttp(w.app.port, 'GET', '/local_sync');
  t.check('clicking checkbox saves active_filters_by_map[2] = 1',
    syncAfterFilter.status === 200 && syncAfterFilter.body.active_filters_by_map?.['2'] === 1,
    syncAfterFilter.body);

  // Walk in-game and verify Mini-HUD targets the local Anemoculus pin.
  await w.app.play(290, 315);
  const targeted = await w.app.until((s) => {
    const tid = String(s?.guidance?.target?.id || s?.nav?.target_id || s?.nav?.target?.id || '');
    return tid === String(SEED_PIN_ID) ? s : null;
  }, 20000, `local pin ${SEED_PIN_ID} targeted after UI filter click`);
  t.check('Mini-HUD targets Anemoculus pin selected in Control Center', Boolean(targeted));

  // Visit Control, Hotkeys, and Routes & Diag tabs, toggle ShowMarked / Audio, capture diag bundle.
  await clickTarget(w.app, 'Tab(Control)');
  const ctrlState = await w.app.send('ui_state');
  t.check('Control tab renders tracking and audio controls',
    (ctrlState.hits || []).some((h) => h.target === 'ToggleAudioMaster')
    && (ctrlState.hits || []).some((h) => h.target === 'ToggleLiveRadar'),
    { hits: (ctrlState.hits || []).map((h) => h.target) });

  await clickTarget(w.app, 'Tab(Hotkeys)');
  const hkState = await w.app.send('ui_state');
  t.check('Hotkeys tab renders 14 hotkey slots',
    (hkState.hits || []).filter((h) => h.target.startsWith('RecordHotkey(')).length === 14,
    { count: (hkState.hits || []).filter((h) => h.target.startsWith('RecordHotkey(')).length });

  await clickTarget(w.app, 'Tab(RoutesDiag)');
  const diagRoot = join(w.app.roaming, 'diagnostics');
  const beforeDiag = new Set(existsSync(diagRoot) ? readdirSync(diagRoot) : []);
  await clickTarget(w.app, 'DiagCapture');
  const folder = await waitUntil(
    () => (existsSync(diagRoot) ? readdirSync(diagRoot).find((f) => /^diag_/.test(f) && !f.endsWith('.zip') && !beforeDiag.has(f) && existsSync(join(diagRoot, f, '03_report.json'))) : null),
    10000,
    60,
  );
  t.check('DiagCapture creates bundle while Control Center is open', Boolean(folder), { folder });
  if (folder) {
    const bdir = join(diagRoot, folder);
    const hasNativePng = existsSync(join(bdir, '02_native_ui.png'));
    const report = JSON.parse(readFileSync(join(bdir, '03_report.json'), 'utf8'));
    const leaks = findPersonalDataLeaks(bdir, w.app.home);
    t.check('02_native_ui.png included with native_ui_perf telemetry and zero PII leaks',
      hasNativePng
      && report.native_ui_capture?.included === true
      && report.engine_health?.native_ui_perf?.window_open === true
      && Number(report.engine_health?.native_ui_perf?.last_paint_ms || 0) > 0
      && leaks.length === 0,
      {
        hasNativePng,
        native_ui_capture: report.native_ui_capture,
        native_ui_perf: report.engine_health?.native_ui_perf,
        leaks,
      });
  }

  // Close Control Center and verify full teardown (surface removed, 0 surface_bytes).
  await w.app.send('ui_close');
  const afterCloseState = await w.app.state();
  const afterCloseUi = await w.app.send('ui_state');
  const ccGone = !(afterCloseState.surfaces || []).some((s) => s.name === 'control_center');
  t.check('closing Control Center destroys surface and frees surface_bytes to 0',
    ccGone
    && afterCloseUi.perf?.window_open === false
    && Number(afterCloseUi.perf?.surface_bytes || 0) === 0,
    { ccGone, perf: afterCloseUi.perf });
}
