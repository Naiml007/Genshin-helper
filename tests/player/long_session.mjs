// Pre-release long-session soak test: plays ALL 18 recorded sessions back-to-back in ONE app
// and ONE headless browser without restarting, while regularly doing real player actions
// (M-map, filter switches, mark/undo, radar on/off, guide card, routes, browser/popup switches).
//
// Deliberately NOT inside tests/player/journeys/ so the everyday gate stays <= 5 minutes.
//
//   node tests/player/long_session.mjs [--calibrate] [--ext-dir DIR] [--out DIR] [--check-tools]
//
// Exit codes: 0 pass, 1 fail, 2 skipped (a tool or recording is missing).
import { existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { App, PATHS, ROOT } from './lib/app.mjs';
import { findChrome, waitUntil } from './lib/cdp.mjs';
import { click, pickFiles, untilPage } from './lib/pages.mjs';
import { CHESTS, overlay, showPins, untilTargeted } from './lib/pins.mjs';
import { closePopup, openConnected, untilSurface } from './lib/popup.mjs';
import { backToGame, untilBar, untilLeadsTo, untilNoRoute, walk } from './lib/routes.mjs';
import { World } from './lib/world.mjs';

const argv = process.argv.slice(2);
const has = (f) => argv.includes(f);
const val = (f, d) => (has(f) ? argv[argv.indexOf(f) + 1] : d);

const CALIBRATE = has('--calibrate');
const NO_BROWSER = has('--no-browser');
const MAX_WALL_SECONDS = 600;
const PLAY_SPEED = 2.5;

// Limits calibrated from the clean 19-checkpoint Map 2 steady-state run (CP 09..19, 259.5 s):
//   app_priv_mb +34.62 (slope +1.88/CP, range 223.61..293.52)  app_ws_mb +34.90
//   handles -1 (354..364)  threads -2 (25..28)  gdi 0 (const 4)  user 0 (22..24)
//   temp_files 0  log_kb 0  cache_mb +0.07  roaming_kb 0
//   page_heap_mb +20.58 (slope +2.31/CP, 165.67..201.91)  page_dom +166 (20601..23573)
//   page_listeners +70 (1835..2085)  gh_dom 0 (all +15, 14..37)  sw_heap_mb +0.02
//   anchor loop.med_ms 1.9->1.9  hudGuide 62->61ms  hudReturn 576->544ms  webDelay 1193->1198ms
const LIMITS = {
  warmupCheckpoints: 9,
  appPrivateGrowthMb: 80,
  appPrivateSlopeMbPerCp: 5.0,
  appWsGrowthMb: 100,
  handlesGrowth: 30,
  threadsGrowth: 6,
  gdiGrowth: 4,
  userGrowth: 6,
  tempFilesMax: 2,
  logBytesGrowthKb: 256,
  cacheGrowthMb: 32,
  pageHeapGrowthMb: 55,
  pageHeapSlopeMbPerCp: 5.0,
  pageDomNodesGrowth: 3500,
  pageListenersGrowth: 350,
  ghDomGrowth: 15,
  ghDomAllGrowth: 30,
  swHeapGrowthMb: 8,
  loopMedRegressionMs: 5.0,
  hudDelayRegressionMs: 600,
  webDelayRegressionMs: 600,
};

// All 18 sessions in scratch/qa_sessions.
// Warm-up (CP 01..09) visits all 8 sub-map / multi-map sessions first because HoYoLAB's own
// Vue SPA leaks ~61 MB heap / ~14k detached DOM nodes per M2<->submap round-trip even without
// extensions (verified by A/B probe). Steady state (CP 09..19) then stays on Map 2 across the
// remaining 9 sessions plus anchor_last so our extension and app growth are measured cleanly.
const PLAYLIST = [
  { session: 'sess_20261127_011544', clips: [[50, 120], [200, 260]], phase: 'warmup', label: 'M40_ug+surf' },
  { session: 'sess_20261127_081807', clips: [[35, 95], [135, 200]], phase: 'warmup', label: 'M40' },
  { session: 'sess_20261127_210311', clips: [[60, 115], [290, 385]], phase: 'warmup', label: 'M40+cave' },
  { session: 'sess_20261127_081956', clips: [[30, 100], [500, 540], [885, 925]], phase: 'warmup', label: 'M34->36->9' },
  { session: 'sess_20261127_210209', clips: [[60, 125], [132, 185]], phase: 'warmup', label: 'M7' },
  { session: 'sess_20261127_082307', clips: [[25, 95], [440, 480]], phase: 'warmup', label: 'M7->M2' },
  { session: 'sess_20261127_011805', clips: [[100, 150], [255, 315]], phase: 'warmup', label: 'M40->M2' },
  { session: 'sess_20261127_210703', clips: [[12, 80], [460, 530]], phase: 'warmup', label: 'M2_cave->M34' },
  { session: 'sess_20261127_011306', clips: [[97, 150], [445, 485], [510, 525]], phase: 'warmup', label: 'M2+cave+M' },
  { session: 'sess_20261127_005004', clips: [[315, 385], [700, 745]], phase: 'soak', label: 'M2+cave', actions: 'radar' },
  { session: 'sess_20261127_012040', clips: [[40, 95], [495, 540]], phase: 'soak', label: 'M2+cave', actions: 'route' },
  { session: 'sess_20261127_012254', clips: [[35, 100], [305, 355]], phase: 'soak', label: 'M2_cave', actions: 'popup' },
  { session: 'sess_20261127_012515', clips: [[25, 85], [345, 405]], phase: 'soak', label: 'M2+cave', actions: 'mark' },
  { session: 'sess_20261127_082625', clips: [[35, 100], [420, 480]], phase: 'soak', label: 'M2_cave->surf', actions: 'guide' },
  { session: 'sess_20261127_082854', clips: [[25, 95], [290, 355]], phase: 'soak', label: 'M2_cave->surf', actions: 'route' },
  { session: 'sess_20261127_210432', clips: [[8, 75], [510, 575]], phase: 'soak', label: 'M2+cave', actions: 'radar+filter' },
  { session: 'sess_20261127_210905', clips: [[18, 85], [410, 465]], phase: 'soak', label: 'M2', actions: 'mark' },
  { session: 'sess_20261127_211043', clips: [[15, 105], [330, 390]], phase: 'soak', label: 'M2_cave<->surf', actions: 'guide+popup' },
];

const SOAK_ROUTE = {
  format: 'genshin-helper-route',
  version: 1,
  title: 'Soak Loop',
  description: '',
  map_id: 2,
  source: { provider: 'manual' },
  sections: [
    { name: 'One', stops: [{ id: 's1', kind: 'collectible', name: 'Pin A', map_id: 2, lat: -7190, lng: -5112 }] },
    { name: 'Two', stops: [{ id: 's2', kind: 'collectible', name: 'Pin B', map_id: 2, lat: -7225, lng: -5105 }] },
  ],
};

function scanDir(dir) {
  let bytes = 0;
  let tmpCount = 0;
  let logBytes = 0;
  if (!existsSync(dir)) return { bytes, tmpCount, logBytes };
  const stack = [dir];
  while (stack.length > 0) {
    const cur = stack.pop();
    let entries = [];
    try { entries = readdirSync(cur, { withFileTypes: true }); } catch (err) { void err; continue; }
    for (const e of entries) {
      const full = join(cur, e.name);
      if (e.isDirectory()) {
        stack.push(full);
      } else {
        let size = 0;
        try { size = statSync(full).size; } catch (err) { void err; }
        bytes += size;
        if (/\.tmp$/i.test(e.name)) tmpCount += 1;
        if (/\.log$/i.test(e.name)) logBytes += size;
      }
    }
  }
  return { bytes, tmpCount, logBytes };
}

function slope(xs, ys) {
  const n = xs.length;
  if (n < 2) return 0;
  const mx = xs.reduce((a, b) => a + b, 0) / n;
  const my = ys.reduce((a, b) => a + b, 0) / n;
  let num = 0;
  let den = 0;
  for (let i = 0; i < n; i++) {
    num += (xs[i] - mx) * (ys[i] - my);
    den += (xs[i] - mx) * (xs[i] - mx);
  }
  return den > 0 ? num / den : 0;
}

const mb = (b) => Math.round((b / (1024 * 1024)) * 100) / 100;
const kb = (b) => Math.round((b / 1024) * 10) / 10;

async function sampleCheckpoint(w, idx, label, prevPerf = null) {
  // Stop active playback before reading counters so transient play-feed/prefetch buffers do not
  // skew steady-state memory or thread counts.
  await w.app.send('hold');
  const appM = await w.app.metrics();
  const tp = appM.tracking_perf || {};
  const deltaTicks = prevPerf ? Math.max(0, Number(tp.tick_count || 0) - Number(prevPerf.tick_count || 0)) : 0;
  const deltaSlow = prevPerf ? Math.max(0, Number(tp.slow_tick_count_gt50ms || 0) - Number(prevPerf.slow_tick_count_gt50ms || 0)) : 0;
  const deltaMs = prevPerf ? Math.max(1, Number(appM.uptime_ms || 0) - Number(prevPerf.uptime_ms || 0)) : 1;

  let pm = {};
  let ghDom = 0;
  let swHeap = 0;
  if (!NO_BROWSER && w.page) {
    // Force GC on map page and service worker before reading live heap/DOM/listeners.
    await w.page.send('HeapProfiler.enable', {}, 5000).catch((err) => { void err; });
    await w.page.send('HeapProfiler.collectGarbage', {}, 10000).catch((err) => { void err; });
    await w.page.send('Performance.enable', {}, 5000).catch((err) => { void err; });
    const pagePerf = await w.page.send('Performance.getMetrics', {}, 5000).catch(() => ({ metrics: [] }));
    pm = Object.fromEntries((pagePerf.metrics || []).map((m) => [m.name, m.value]));
    ghDom = await w.page.eval(`document.querySelectorAll('[id^="gh-"], [class*="gh-"]').length`).catch(() => 0);

    const sw = w.chrome && w.chrome.worker();
    if (sw) {
      await sw.send('HeapProfiler.enable', {}, 5000).catch((err) => { void err; });
      await sw.send('HeapProfiler.collectGarbage', {}, 10000).catch((err) => { void err; });
      const usage = await sw.send('Runtime.getHeapUsage', {}, 5000).catch(() => ({ usedSize: 0 }));
      swHeap = Number(usage.usedSize || 0);
    }
  }

  const homeScan = scanDir(w.app.home);
  const cacheScan = scanDir(join(w.app.local, 'cache'));
  const tilesScan = scanDir(join(w.app.local, 'tiles'));
  const ugScan = scanDir(join(w.app.local, 'ug_overlays'));
  const roamingScan = scanDir(w.app.roaming);

  return {
    idx,
    label,
    uptime_s: Math.round(Number(appM.uptime_ms || 0) / 100) / 10,
    app_priv_mb: mb(Number(appM.private_bytes || 0)),
    app_ws_mb: mb(Number(appM.working_set_bytes || 0)),
    handles: Number(appM.handles || 0),
    threads: Number(appM.threads || 0),
    gdi: Number(appM.gdi_objects || 0),
    user: Number(appM.user_objects || 0),
    tick_count: Number(tp.tick_count || 0),
    slow_ticks: Number(tp.slow_tick_count_gt50ms || 0),
    max_tick_ms: Number(tp.max_tick_ms || 0),
    interval_tps: Math.round((deltaTicks / (deltaMs / 1000)) * 10) / 10,
    interval_slow_pct: deltaTicks > 0 ? Math.round((deltaSlow / deltaTicks) * 1000) / 10 : 0,
    roi_cache_miss: Boolean(appM.playback && appM.playback.roi_cache_miss),
    temp_files: homeScan.tmpCount,
    log_kb: kb(homeScan.logBytes),
    cache_mb: mb(cacheScan.bytes + tilesScan.bytes + ugScan.bytes),
    roaming_kb: kb(roamingScan.bytes),
    page_heap_mb: mb(Number(pm.JSHeapUsedSize || 0)),
    page_dom: Math.round(Number(pm.Nodes || 0)),
    page_listeners: Math.round(Number(pm.JSEventListeners || 0)),
    gh_dom: Number(ghDom || 0),
    sw_heap_mb: mb(swHeap),
    _rawPerf: { tick_count: Number(tp.tick_count || 0), slow_tick_count_gt50ms: Number(tp.slow_tick_count_gt50ms || 0), uptime_ms: Number(appM.uptime_ms || 0) },
  };
}

async function ensureFilterSelected(w, label) {
  let prev = '';
  const settled = await waitUntil(async () => {
    const state = await w.page.eval(`(() => {
      const mist = document.querySelector('.map-loading');
      if (mist && getComputedStyle(mist).display !== 'none') return null;
      const el = [...document.querySelectorAll('.filter-item')].find((e) => (e.textContent || '').includes(${JSON.stringify(label)}));
      if (!el) return null;
      const r = el.getBoundingClientRect();
      const sc = document.querySelector('.filter-panel__body-right');
      return [sc ? sc.scrollHeight : 0, Math.round(r.x), Math.round(r.y), el.classList.contains('filter-item--selected') ? 1 : 0].join(',');
    })()`);
    const ok = Boolean(state && state === prev);
    prev = state || '';
    return ok ? state : null;
  }, 15000, 100);
  if (!settled) throw new Error(`filter item ${label} did not settle within 15000 ms`);
  if (settled.endsWith(',1')) return;
  await showPins(w, label);
}

async function toggleExtraFilter(w) {
  const picked = await w.page.eval(`(() => {
    const items = [...document.querySelectorAll('.filter-item')];
    const pref = items.find((el) => /Rương Tinh Xảo/.test(el.textContent || '') && !el.classList.contains('filter-item--selected'));
    const fallback = items.find((el) => !(el.textContent || '').includes('Rương Thường') && !el.classList.contains('filter-item--selected'));
    const el = pref || fallback;
    if (!el) return null;
    el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
    return (el.textContent || '').trim().split(/\\s+\\d+$/)[0];
  })()`).catch(() => null);
  if (!picked) return;
  await click(w.page, '.filter-item', { text: picked, timeoutMs: 8000 });
  await untilPage(w.page, `[...document.querySelectorAll('.filter-item--selected')].some((e) => (e.textContent || '').includes(${JSON.stringify(picked)}))`, 8000, `${picked} ON`).catch((err) => { void err; });
  await click(w.page, '.filter-item', { text: picked, timeoutMs: 8000 });
  await untilPage(w.page, `![...document.querySelectorAll('.filter-item--selected')].some((e) => (e.textContent || '').includes(${JSON.stringify(picked)}))`, 8000, `${picked} OFF`).catch((err) => { void err; });
}

async function closeGuideCleanly(w) {
  for (let i = 0; i < 3; i++) {
    const st = await w.app.state();
    if (!st.ui || !st.ui.guide_open) return true;
    await w.app.press('alt+h');
    const prevZoom = Boolean(st.ui.guide_zoomed);
    await w.app.until((s) => !s.ui.guide_open || Boolean(s.ui.guide_zoomed) !== prevZoom, 3000, 'guide cycle step').catch((err) => { void err; });
  }
  const finalSt = await w.app.state();
  return !(finalSt.ui && finalSt.ui.guide_open);
}

async function runAnchorProbe(w, routeFile) {
  await w.app.desktop({ focus: 'game', browser_open: true });
  await w.app.switchSession('sess_20261127_011306');
  await walk(w.app, 97, 110, 2);
  await untilSurface(w.app, 'nav_hud', (s) => Boolean(s), 6000, 'HUD visible before anchor probe');
  const webSince = w.app.mark();
  await w.app.play(111, 138, 2);
  const tWeb0 = Date.now();
  await w.app.waitEvent((e) => e.ev === 'play_done', 60000, 'the walk to frame 138', webSince);
  const webOk = await w.untilWeb((s) => s.player && s.player.map_id === 2 && s.player.lat < -7185, 6000, 'anchor player arrow').catch(() => null);
  const webDelayMs = Date.now() - tWeb0;

  // Ensure Map 2 target pin is active before measuring guide open delay so Alt+H renders the full card.
  await w.untilWeb((s) => s.mapId === 2 && s.player && s.player.map_id === 2, 10000, 'Map 2 active and synced in anchor probe').catch((err) => { void err; });
  await ensureFilterSelected(w, 'Rương Thường');
  await w.app.until((s) => Boolean(s.nav && s.nav.target_id), 8000, 'target pin before anchor guide');
  await closeGuideCleanly(w);
  const tHud0 = Date.now();
  await w.app.press('alt+h');
  await untilSurface(w.app, 'nav_hud', (s) => Boolean(s && s.h > 300), 4000, 'guide open during anchor');
  const hudGuideMs = Date.now() - tHud0;
  const guideClosed = await closeGuideCleanly(w);
  if (!guideClosed) throw new Error('guide did not close cleanly after Alt+H cycle during anchor');

  // Play up to M-map open (534..548), then start the post-close cave clip directly at 551 so
  // play-host decodes a real full frame at clip start and never trips a .ghfc MultiRoi miss.
  await walk(w.app, 525, 548, 2.0);
  const since = w.app.mark();
  await w.app.play(551, 570, 2.0);
  const tReturn0 = Date.now();
  const hudBack = await untilSurface(w.app, 'nav_hud', (s) => Boolean(s), 6000, 'HUD return after M close');
  const hudReturnMs = Date.now() - tReturn0;
  await w.app.waitEvent((e) => e.ev === 'play_done', 15000, 'anchor clip done', since).catch((err) => { void err; });
  await w.app.send('hold');
  const loopSamples = parseLoopMetrics(w.app.log);
  const lastLoop = loopSamples.length ? loopSamples[loopSamples.length - 1] : null;
  return { webOk: Boolean(webOk), hudBack: Boolean(hudBack), webDelayMs, hudGuideMs, hudReturnMs, loop: lastLoop, routeFile };
}

function parseLoopMetrics(logLines) {
  const out = [];
  for (const line of logLines || []) {
    const m = /\[Loop\] minimap ([\d.]+) Hz .*?tick work med ([\d.]+) ms \/ p90 ([\d.]+) ms/.exec(String(line));
    if (m) out.push({ hz: Number(m[1]), med_ms: Number(m[2]), p90_ms: Number(m[3]) });
  }
  return out;
}

async function doActions(w, kind, routeFile) {
  const parts = String(kind || '').split('+').filter(Boolean);
  for (const act of parts) {
    if (act === 'radar') {
      await w.app.press('alt+`');
      await untilSurface(w.app, 'radar', (s) => Boolean(s), 4000, 'radar ON').catch((err) => { void err; });
      await w.app.press('alt+`');
      await untilSurface(w.app, 'radar', (s) => !s, 3000, 'radar OFF').catch((err) => { void err; });
    } else if (act === 'guide') {
      await closeGuideCleanly(w);
      await w.app.press('alt+h');
      await untilSurface(w.app, 'nav_hud', (s) => Boolean(s && s.h > 300), 3000, 'guide open').catch((err) => { void err; });
      await closeGuideCleanly(w);
    } else if (act === 'route') {
      const p = await openConnected(w);
      await click(p, '#tab-btn-tools');
      await click(p, '#btn-route-import');
      await pickFiles(p, '#input-route-file', [routeFile]);
      await untilPage(p, `/Soak Loop/.test(document.querySelector('#route-status-text').textContent)`, 5000, 'Soak Loop imported in popup').catch((err) => { void err; });
      await closePopup(w);
      await untilBar(w, 'Soak Loop', 4000).catch((err) => { void err; });
      await w.app.press('alt+f6');
      await w.app.press('alt+f7');
      await untilNoRoute(w, 4000).catch((err) => { void err; });
    } else if (act === 'popup') {
      const p = await openConnected(w);
      await closePopup(w);
      void p;
    } else if (act === 'filter') {
      await toggleExtraFilter(w);
    } else if (act === 'mark') {
      await w.app.switchSession('sess_20261127_011306');
      await walk(w.app, 97, 110, 2);
      if (await untilLeadsTo(w.app, '', 2500).then(() => true, () => false)) {
        await w.app.press('alt+f');
        await waitUntil(() => w.account.markedIds(2).length > 0, 4000, 60);
        await w.app.press('alt+t');
        await waitUntil(() => w.account.markedIds(2).length === 0, 4000, 60);
      }
    }
  }
}

async function doActionsNoBrowser(w) {
  await w.app.send('tray', { action: 'open_world_map' });
  const clickTarget = async (target) => {
    const cur = await w.app.send('wm_state');
    const hit = (cur.hits || []).find((h) => h.target === target);
    if (hit) await w.app.send('wm_click', { x: hit.x + hit.w * 0.5, y: hit.y + hit.h * 0.5 });
  };
  await clickTarget('ToggleSettingsDrawer');
  for (const target of ['SettingsTab(Hotkeys)', 'SettingsTab(RoutesDiag)', 'SettingsTab(Control)']) {
    await clickTarget(target);
  }
  await w.app.send('wm_close');
  await w.app.press('alt+`');
  await untilSurface(w.app, 'radar', (s) => Boolean(s), 3000, 'radar ON').catch((err) => { void err; });
  await w.app.press('alt+`');
  await untilSurface(w.app, 'radar', (s) => !s, 3000, 'radar OFF').catch((err) => { void err; });
}

async function main() {
  const present = (p) => Boolean(p) && existsSync(p);
  const missing = [
    [process.platform === 'win32', 'Windows'],
    ...(NO_BROWSER ? [] : [[findChrome(), 'Playwright Chromium']]),
    [present(PATHS.ffmpeg), 'ffmpeg on PATH'],
    [present(PATHS.sessions), 'recorded sessions (scratch/qa_sessions)'],
    [present(PATHS.data), 'map data (data/)'],
  ].filter(([ok]) => !ok);
  if (missing.length) {
    console.log(`[SKIP] missing: ${missing.map(([, n]) => n).join(', ')}`);
    return 2;
  }
  if (has('--check-tools')) return 0;
  if (!PATHS.sim) {
    throw new Error('set GH_PLAYER_SIM to the built gh-sim.exe path (or run via scripts/check.ps1 -LongSession)');
  }

  const extDir = val('--ext-dir', join(ROOT, 'extension'));
  const outDir = val('--out') || mkdtempSync(join(tmpdir(), 'gh-player-long-'));
  mkdirSync(outDir, { recursive: true });

  const started = Date.now();
  const checkpoints = [];
  const pageErrors = [];
  const checks = [];
  const check = (name, ok, detail) => {
    checks.push({ name, ok: Boolean(ok), detail });
    if (!ok) console.log(`  [FAIL] ${name} -> ${JSON.stringify(detail)}`);
    return Boolean(ok);
  };

  let w = null;
  let routeFile = null;
  try {
    // Real frames: the .ghfc cache holds only the screen regions its own replay asked for, so after a
    // change of recording the app can look at a big map it cannot see.
    w = await World.start({
      session: PLAYLIST[0].session,
      mapId: 40,
      account: {},
      extDir,
      frames: 'full',
      browser: !NO_BROWSER,
    });
    if (!NO_BROWSER && w.page) {
      w.page.on((method, p) => {
        if (method === 'Runtime.exceptionThrown') pageErrors.push((p.exceptionDetails.exception || {}).description || p.exceptionDetails.text);
        if (method === 'Runtime.consoleAPICalled' && p.type === 'error') {
          const txt = (p.args || []).map((a) => a.value || a.description || '').join(' ');
          if (!/ERR_INTERNET_DISCONNECTED|Failed to fetch/i.test(txt)) pageErrors.push(txt);
        }
      });
    }

    routeFile = join(w.app.home, 'soak_loop.ghroute.json');
    writeFileSync(routeFile, JSON.stringify(SOAK_ROUTE));

    const printCp = (cp) => {
      console.log(`[CP ${String(cp.idx).padStart(2, '0')}] ${cp.label.padEnd(24)} priv=${cp.app_priv_mb}MB ws=${cp.app_ws_mb}MB h=${cp.handles} t=${cp.threads} gdi=${cp.gdi} usr=${cp.user} tmp=${cp.temp_files} cache=${cp.cache_mb}MB page=${cp.page_heap_mb}MB dom=${cp.page_dom} lst=${cp.page_listeners} gh=${cp.gh_dom} sw=${cp.sw_heap_mb}MB tps=${cp.interval_tps} slow=${cp.interval_slow_pct}% maxTick=${cp.max_tick_ms}ms`);
    };

    let prevPerf = null;
    for (let i = 0; i < PLAYLIST.length; i++) {
      const item = PLAYLIST[i];
      if (i > 0) await w.app.switchSession(item.session);
      for (const [from, to] of item.clips) {
        await walk(w.app, from, to, PLAY_SPEED);
      }
      if (i === LIMITS.warmupCheckpoints - 1) {
        if (NO_BROWSER) {
          await doActionsNoBrowser(w);
          const cp = await sampleCheckpoint(w, i + 1, `warmup_end:${item.label}`, prevPerf);
          cp.anchor = { webOk: true, hudBack: true, webDelayMs: 0, hudGuideMs: 0, hudReturnMs: 0, loop: null };
          prevPerf = cp._rawPerf;
          checkpoints.push(cp);
          printCp(cp);
          continue;
        }
        // Warm up Map 2 pin filter and every major UI path once before taking the steady-state baseline.
        await walk(w.app, 97, 110, 2);
        await w.untilWeb((s) => s.mapId === 2 && s.player && s.player.map_id === 2, 15000, 'Map 2 active and synced at warmup_end');
        await ensureFilterSelected(w, 'Rương Thường');
        await untilTargeted(w, CHESTS.shipment, false, 6000).catch((err) => { void err; });
        await doActions(w, 'radar+guide+route+popup+mark+filter', routeFile);
        const anchorFirst = await runAnchorProbe(w, routeFile);
        const cp = await sampleCheckpoint(w, i + 1, `warmup_end:${item.label}`, prevPerf);
        cp.anchor = anchorFirst;
        prevPerf = cp._rawPerf;
        checkpoints.push(cp);
        printCp(cp);
        continue;
      }
      if (item.actions) {
        if (NO_BROWSER) await doActionsNoBrowser(w);
        else await doActions(w, item.actions, routeFile);
      }
      const cp = await sampleCheckpoint(w, i + 1, `${item.session.slice(-6)}:${item.label}`, prevPerf);
      prevPerf = cp._rawPerf;
      checkpoints.push(cp);
      printCp(cp);
    }

    // Final anchor probe (exact same frames and actions as warmup_end).
    let anchorLast;
    if (NO_BROWSER) {
      await doActionsNoBrowser(w);
      anchorLast = { webOk: true, hudBack: true, webDelayMs: 0, hudGuideMs: 0, hudReturnMs: 0, loop: null };
    } else {
      anchorLast = await runAnchorProbe(w, routeFile);
    }
    const cpFinal = await sampleCheckpoint(w, PLAYLIST.length + 1, 'anchor_last', prevPerf);
    cpFinal.anchor = anchorLast;
    checkpoints.push(cpFinal);
    printCp(cpFinal);

    // Final functional check without restart: wait until surface target is back after cave anchor.
    if (!NO_BROWSER) {
      await w.app.switchSession('sess_20261127_011306');
      await walk(w.app, 97, 110, 2);
      await w.untilWeb((s) => s.mapId === 2 && s.player && s.player.map_id === 2, 10000, 'Map 2 active and synced for final mark/undo');
      await ensureFilterSelected(w, 'Rương Thường');
      await untilTargeted(w, CHESTS.shipment, false, 6000);
      await w.app.press('alt+f');
      const finalMarked = await waitUntil(() => w.account.markedIds(2).length > 0, 6000, 60);
      await w.app.press('alt+t');
      const finalUndone = await waitUntil(() => w.account.markedIds(2).length === 0, 6000, 60);
      check('mark and undo still work after all 18 sessions', finalMarked && finalUndone, { finalMarked, finalUndone });
    } else {
      const wmAfter = await w.app.send('wm_state');
      check('World Map torn down cleanly after all 18 sessions',
        wmAfter.open === false
        && wmAfter.perf?.window_open === false
        && Number(wmAfter.perf?.surface_bytes || 0) === 0
        && Number(wmAfter.perf?.cache_bytes || 0) === 0,
        wmAfter.perf);
    }
    check('app stayed alive without restart', w.app.exitCode === undefined, { exitCode: w.app.exitCode });

    const elapsedS = Math.round((Date.now() - started) / 100) / 10;
    const first = checkpoints[LIMITS.warmupCheckpoints - 1];
    const steady = checkpoints.slice(LIMITS.warmupCheckpoints - 1);
    const xs = steady.map((_, i) => i);
    const stat = (key, arr = steady) => {
      const xVals = arr.map((_, i) => i);
      const vals = arr.map((c) => Number(c[key] || 0));
      return {
        first: vals[0],
        last: vals[vals.length - 1],
        min: Math.min(...vals),
        max: Math.max(...vals),
        delta: Math.round((vals[vals.length - 1] - vals[0]) * 100) / 100,
        slope: Math.round(slope(xVals, vals) * 1000) / 1000,
      };
    };
    void xs;
    const loopSamples = parseLoopMetrics(w.app.log);
    const summary = {
      elapsed_s: elapsedS,
      sessions_played: PLAYLIST.length,
      warmup_checkpoints: LIMITS.warmupCheckpoints,
      steady_checkpoints: steady.length,
      anchor_first: first.anchor,
      anchor_last: anchorLast,
      loop_first: loopSamples[0] || null,
      loop_last: loopSamples[loopSamples.length - 1] || null,
      loop_samples: loopSamples.length,
      roi_cache_miss: checkpoints.some((c) => c.roi_cache_miss),
      gh_dom_all: stat('gh_dom', checkpoints),
      metrics: Object.fromEntries([
        'app_priv_mb', 'app_ws_mb', 'handles', 'threads', 'gdi', 'user',
        'temp_files', 'log_kb', 'cache_mb', 'roaming_kb',
        'page_heap_mb', 'page_dom', 'page_listeners', 'gh_dom', 'sw_heap_mb',
        'interval_slow_pct', 'max_tick_ms',
      ].map((k) => [k, stat(k)])),
      page_errors: pageErrors.length,
      page_error_samples: pageErrors.slice(0, 5),
    };
    writeFileSync(join(outDir, 'long_session_report.json'), JSON.stringify({ summary, checkpoints }, null, 2));
    console.log('\n=== SUMMARY ===');
    console.log(JSON.stringify(summary, null, 2));

    if (!CALIBRATE) {
      const m = summary.metrics;
      check(`finished within ${MAX_WALL_SECONDS} s`, elapsedS <= MAX_WALL_SECONDS, { elapsedS });
      check('the app saw every frame it asked for', !checkpoints.some((c) => c.roi_cache_miss));
      check('app private memory delta bounded', m.app_priv_mb.delta <= LIMITS.appPrivateGrowthMb, m.app_priv_mb);
      check('app private memory slope bounded', m.app_priv_mb.slope <= LIMITS.appPrivateSlopeMbPerCp, m.app_priv_mb);
      check('app working set delta bounded', m.app_ws_mb.delta <= LIMITS.appWsGrowthMb, m.app_ws_mb);
      check('app handles bounded', m.handles.delta <= LIMITS.handlesGrowth, m.handles);
      check('app threads bounded', m.threads.delta <= LIMITS.threadsGrowth, m.threads);
      check('app GDI objects bounded', m.gdi.delta <= LIMITS.gdiGrowth, m.gdi);
      check('app USER objects bounded', m.user.delta <= LIMITS.userGrowth, m.user);
      check('temp files bounded', m.temp_files.max <= LIMITS.tempFilesMax, m.temp_files);
      check('log size bounded', m.log_kb.delta <= LIMITS.logBytesGrowthKb, m.log_kb);
      check('disk cache growth bounded', m.cache_mb.delta <= LIMITS.cacheGrowthMb, m.cache_mb);
      check('extension page JS heap delta bounded', m.page_heap_mb.delta <= LIMITS.pageHeapGrowthMb, m.page_heap_mb);
      check('extension page JS heap slope bounded', m.page_heap_mb.slope <= LIMITS.pageHeapSlopeMbPerCp, m.page_heap_mb);
      check('extension page DOM nodes bounded', m.page_dom.delta <= LIMITS.pageDomNodesGrowth, m.page_dom);
      check('extension page event listeners bounded', m.page_listeners.delta <= LIMITS.pageListenersGrowth, m.page_listeners);
      check('extension-owned DOM nodes bounded', m.gh_dom.delta <= LIMITS.ghDomGrowth && summary.gh_dom_all.delta <= LIMITS.ghDomAllGrowth, { steady: m.gh_dom, all: summary.gh_dom_all });
      check('extension service worker heap bounded', m.sw_heap_mb.delta <= LIMITS.swHeapGrowthMb, m.sw_heap_mb);
      const loopRegOk = (!first.anchor.loop || !anchorLast.loop)
        || (anchorLast.loop.med_ms - first.anchor.loop.med_ms) <= LIMITS.loopMedRegressionMs;
      check('tracking loop median work did not regress', loopRegOk, { first: first.anchor.loop, last: anchorLast.loop });
      check('HUD guide delay did not regress',
        (anchorLast.hudGuideMs - first.anchor.hudGuideMs) <= LIMITS.hudDelayRegressionMs
        && (anchorLast.hudReturnMs - first.anchor.hudReturnMs) <= LIMITS.hudDelayRegressionMs,
        { first: first.anchor, last: anchorLast });
      check('web map delay did not regress',
        (anchorLast.webDelayMs - first.anchor.webDelayMs) <= LIMITS.webDelayRegressionMs,
        { first: first.anchor, last: anchorLast });
    }
    const ok = checks.every((c) => c.ok);
    console.log(`\nLONG SESSION ${ok ? 'PASS' : 'FAIL'} (${checks.filter((c) => c.ok).length}/${checks.length} checks, ${elapsedS} s)`);
    console.log(`report: ${join(outDir, 'long_session_report.json')}`);
    return ok ? 0 : 1;
  } finally {
    if (w) await w.close().catch((err) => { void err; });
    if (!has('--out') && checks.every((c) => c.ok) && !CALIBRATE) {
      rmSync(outDir, { recursive: true, force: true });
    }
  }
}

main().then((code) => process.exit(code), (err) => { console.error(`[ERROR] ${err.stack || err}`); process.exit(1); });
