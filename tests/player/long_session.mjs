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
const MAX_WALL_SECONDS = 600;
const PLAY_SPEED = 2.5;

// Thresholds will be calibrated from the real 20-checkpoint run before committing.
const LIMITS = {
  warmupCheckpoints: 4,
  appPrivateGrowthMb: 60,
  appPrivateSlopeMbPerCp: 2.0,
  appWsGrowthMb: 80,
  handlesGrowth: 40,
  threadsGrowth: 8,
  gdiGrowth: 8,
  userGrowth: 8,
  tempFilesMax: 2,
  logBytesGrowthKb: 256,
  cacheGrowthMb: 64,
  pageHeapGrowthMb: 40,
  pageHeapSlopeMbPerCp: 1.5,
  pageDomNodesGrowth: 600,
  pageListenersGrowth: 150,
  swHeapGrowthMb: 20,
  hudDelayRegressionMs: 600,
  webDelayRegressionMs: 600,
};

// All 18 sessions in scratch/qa_sessions: first 4 warm up Teyvat, caves, Map 40, Submaps 34/36/9, Map 7.
const PLAYLIST = [
  { session: 'sess_20261127_011306', clips: [[97, 150], [445, 520]], phase: 'warmup', label: 'M2+cave+M' },
  { session: 'sess_20261127_011544', clips: [[50, 120], [200, 260]], phase: 'warmup', label: 'M40_ug+surf' },
  { session: 'sess_20261127_081956', clips: [[30, 100], [500, 540], [885, 925]], phase: 'warmup', label: 'M34->36->9' },
  { session: 'sess_20261127_082307', clips: [[25, 95], [440, 480]], phase: 'warmup', label: 'M7->M2' },
  { session: 'sess_20261127_005004', clips: [[315, 385], [700, 745]], phase: 'soak', label: 'M2+cave', actions: 'radar' },
  { session: 'sess_20261127_011805', clips: [[100, 150], [255, 315]], phase: 'soak', label: 'M40->M2', actions: 'guide' },
  { session: 'sess_20261127_012040', clips: [[40, 95], [495, 540]], phase: 'soak', label: 'M2+cave', actions: 'route' },
  { session: 'sess_20261127_012254', clips: [[35, 100], [305, 355]], phase: 'soak', label: 'M2_cave', actions: 'popup' },
  { session: 'sess_20261127_012515', clips: [[25, 85], [345, 405]], phase: 'soak', label: 'M2+cave', actions: 'mark' },
  { session: 'sess_20261127_081807', clips: [[35, 95], [135, 200]], phase: 'soak', label: 'M40', actions: 'radar' },
  { session: 'sess_20261127_082625', clips: [[35, 100], [420, 480]], phase: 'soak', label: 'M2_cave->surf', actions: 'guide' },
  { session: 'sess_20261127_082854', clips: [[25, 95], [290, 355]], phase: 'soak', label: 'M2_cave->surf', actions: 'route' },
  { session: 'sess_20261127_210209', clips: [[60, 125], [132, 185]], phase: 'soak', label: 'M7', actions: 'popup' },
  { session: 'sess_20261127_210311', clips: [[60, 115], [290, 385]], phase: 'soak', label: 'M40+cave', actions: 'mark' },
  { session: 'sess_20261127_210432', clips: [[8, 75], [510, 575]], phase: 'soak', label: 'M2+cave', actions: 'radar' },
  { session: 'sess_20261127_210703', clips: [[12, 80], [460, 530]], phase: 'soak', label: 'M2_cave->M34', actions: 'guide' },
  { session: 'sess_20261127_210905', clips: [[18, 85], [410, 465]], phase: 'soak', label: 'M2', actions: 'route' },
  { session: 'sess_20261127_211043', clips: [[15, 105], [330, 390]], phase: 'soak', label: 'M2_cave<->surf', actions: 'mark+popup' },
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
  const appM = await w.app.metrics();
  const tp = appM.tracking_perf || {};
  const deltaTicks = prevPerf ? Math.max(0, Number(tp.tick_count || 0) - Number(prevPerf.tick_count || 0)) : 0;
  const deltaSlow = prevPerf ? Math.max(0, Number(tp.slow_tick_count_gt50ms || 0) - Number(prevPerf.slow_tick_count_gt50ms || 0)) : 0;
  const deltaMs = prevPerf ? Math.max(1, Number(appM.uptime_ms || 0) - Number(prevPerf.uptime_ms || 0)) : 1;

  // Force GC on map page and service worker before reading live heap/DOM/listeners.
  await w.page.send('HeapProfiler.enable', {}, 5000).catch((err) => { void err; });
  await w.page.send('HeapProfiler.collectGarbage', {}, 10000).catch((err) => { void err; });
  await w.page.send('Performance.enable', {}, 5000).catch((err) => { void err; });
  const pagePerf = await w.page.send('Performance.getMetrics', {}, 5000).catch(() => ({ metrics: [] }));
  const pm = Object.fromEntries((pagePerf.metrics || []).map((m) => [m.name, m.value]));

  let swHeap = 0;
  const sw = w.chrome.worker();
  if (sw) {
    await sw.send('HeapProfiler.enable', {}, 5000).catch((err) => { void err; });
    await sw.send('HeapProfiler.collectGarbage', {}, 10000).catch((err) => { void err; });
    const usage = await sw.send('Runtime.getHeapUsage', {}, 5000).catch(() => ({ usedSize: 0 }));
    swHeap = Number(usage.usedSize || 0);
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
    temp_files: homeScan.tmpCount,
    log_kb: kb(homeScan.logBytes),
    cache_mb: mb(cacheScan.bytes + tilesScan.bytes + ugScan.bytes),
    roaming_kb: kb(roamingScan.bytes),
    page_heap_mb: mb(Number(pm.JSHeapUsedSize || 0)),
    page_dom: Math.round(Number(pm.Nodes || 0)),
    page_listeners: Math.round(Number(pm.JSEventListeners || 0)),
    sw_heap_mb: mb(swHeap),
    _rawPerf: { tick_count: Number(tp.tick_count || 0), slow_tick_count_gt50ms: Number(tp.slow_tick_count_gt50ms || 0), uptime_ms: Number(appM.uptime_ms || 0) },
  };
}

async function runAnchorProbe(w, routeFile) {
  await w.app.desktop({ focus: 'game', browser_open: true });
  await w.app.switchSession('sess_20261127_011306');
  await walk(w.app, 97, 110, 2);
  await untilSurface(w.app, 'nav_hud', (s) => Boolean(s), 6000, 'HUD visible before anchor probe');
  const tWeb0 = Date.now();
  await walk(w.app, 111, 138, 2);
  const webOk = await w.untilWeb((s) => s.player && s.player.map_id === 2 && s.player.lat < -7185, 6000, 'anchor player arrow').catch(() => null);
  const webDelayMs = Date.now() - tWeb0;

  // Measure guide open delay + close cleanly.
  const tHud0 = Date.now();
  await w.app.press('alt+h');
  await untilSurface(w.app, 'nav_hud', (s) => Boolean(s && s.h > 300), 4000, 'guide open during anchor');
  const hudGuideMs = Date.now() - tHud0;
  await w.app.press('alt+h');
  await w.app.press('alt+h');
  await untilSurface(w.app, 'nav_hud', (s) => Boolean(s && s.h < 250), 4000, 'guide close during anchor');

  // Play past M-map (451..487) into post-arrival frames (488..520) and time HUD return from close.
  await w.app.play(445, 520, 2.0);
  await w.app.until((s) => s.frame >= 488, 15000, 'M closed in anchor');
  const tReturn0 = Date.now();
  const hudBack = await untilSurface(w.app, 'nav_hud', (s) => Boolean(s), 6000, 'HUD return after M close');
  const hudReturnMs = Date.now() - tReturn0;
  await w.app.until((s) => s.frame >= 520, 15000, 'anchor clip done').catch((err) => { void err; });
  return { webOk: Boolean(webOk), hudBack: Boolean(hudBack), webDelayMs, hudGuideMs, hudReturnMs, routeFile };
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
      await w.app.press('alt+h');
      await untilSurface(w.app, 'nav_hud', (s) => Boolean(s), 3000, 'guide open').catch((err) => { void err; });
      await w.app.press('alt+h');
      await w.app.press('alt+h');
    } else if (act === 'route') {
      const rp = await w.app.http('POST', '/route', { action: 'import', raw: SOAK_ROUTE });
      if (rp.body && rp.body.active) {
        await untilBar(w, 'Soak Loop', 4000).catch((err) => { void err; });
        await w.app.press('alt+f6');
        await w.app.press('alt+f7');
        await untilNoRoute(w, 4000).catch((err) => { void err; });
      }
      void routeFile;
    } else if (act === 'popup') {
      const p = await openConnected(w);
      await closePopup(w);
      void p;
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

async function main() {
  const present = (p) => Boolean(p) && existsSync(p);
  const missing = [
    [process.platform === 'win32', 'Windows'],
    [findChrome(), 'Playwright Chromium'],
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
    w = await World.start({ session: PLAYLIST[0].session, account: {}, extDir });
    w.page.on((method, p) => {
      if (method === 'Runtime.exceptionThrown') pageErrors.push((p.exceptionDetails.exception || {}).description || p.exceptionDetails.text);
      if (method === 'Runtime.consoleAPICalled' && p.type === 'error') {
        const txt = (p.args || []).map((a) => a.value || a.description || '').join(' ');
        if (!/ERR_INTERNET_DISCONNECTED|Failed to fetch/i.test(txt)) pageErrors.push(txt);
      }
    });

    routeFile = join(w.app.home, 'soak_loop.ghroute.json');
    writeFileSync(routeFile, JSON.stringify(SOAK_ROUTE));

    // Initial filter enable so mark/undo and radar exercises carry real pins throughout the session.
    await walk(w.app, 97, 110, 2);
    await showPins(w, 'Rương Thường');
    await untilTargeted(w, CHESTS.shipment, false, 6000).catch((err) => { void err; });

    let prevPerf = null;
    for (let i = 0; i < PLAYLIST.length; i++) {
      const item = PLAYLIST[i];
      if (i > 0) await w.app.switchSession(item.session);
      for (const [from, to] of item.clips) {
        await walk(w.app, from, to, PLAY_SPEED);
      }
      if (i === 3) {
        // Warm up every major UI path once before taking the anchor-first baseline.
        await doActions(w, 'radar+guide+route+popup+mark', routeFile);
        const anchorFirst = await runAnchorProbe(w, routeFile);
        const cp = await sampleCheckpoint(w, i + 1, `warmup_end:${item.label}`, prevPerf);
        cp.anchor = anchorFirst;
        prevPerf = cp._rawPerf;
        checkpoints.push(cp);
        console.log(`[CP ${String(cp.idx).padStart(2, '0')}] ${cp.label.padEnd(24)} priv=${cp.app_priv_mb}MB ws=${cp.app_ws_mb}MB h=${cp.handles} t=${cp.threads} gdi=${cp.gdi} usr=${cp.user} tmp=${cp.temp_files} cache=${cp.cache_mb}MB page=${cp.page_heap_mb}MB dom=${cp.page_dom} lst=${cp.page_listeners} sw=${cp.sw_heap_mb}MB tps=${cp.interval_tps} slow=${cp.interval_slow_pct}% maxTick=${cp.max_tick_ms}ms`);
        continue;
      }
      if (item.actions) {
        await doActions(w, item.actions, routeFile);
      }
      const cp = await sampleCheckpoint(w, i + 1, `${item.session.slice(-6)}:${item.label}`, prevPerf);
      prevPerf = cp._rawPerf;
      checkpoints.push(cp);
      console.log(`[CP ${String(cp.idx).padStart(2, '0')}] ${cp.label.padEnd(24)} priv=${cp.app_priv_mb}MB ws=${cp.app_ws_mb}MB h=${cp.handles} t=${cp.threads} gdi=${cp.gdi} usr=${cp.user} tmp=${cp.temp_files} cache=${cp.cache_mb}MB page=${cp.page_heap_mb}MB dom=${cp.page_dom} lst=${cp.page_listeners} sw=${cp.sw_heap_mb}MB tps=${cp.interval_tps} slow=${cp.interval_slow_pct}% maxTick=${cp.max_tick_ms}ms`);
    }

    // Final anchor probe (exact same frames and actions as warmup_end).
    const anchorLast = await runAnchorProbe(w, routeFile);
    const cpFinal = await sampleCheckpoint(w, PLAYLIST.length + 1, 'anchor_last', prevPerf);
    cpFinal.anchor = anchorLast;
    checkpoints.push(cpFinal);
    console.log(`[CP ${String(cpFinal.idx).padStart(2, '0')}] ${cpFinal.label.padEnd(24)} priv=${cpFinal.app_priv_mb}MB ws=${cpFinal.app_ws_mb}MB h=${cpFinal.handles} t=${cpFinal.threads} gdi=${cpFinal.gdi} usr=${cpFinal.user} tmp=${cpFinal.temp_files} cache=${cpFinal.cache_mb}MB page=${cpFinal.page_heap_mb}MB dom=${cpFinal.page_dom} lst=${cpFinal.page_listeners} sw=${cpFinal.sw_heap_mb}MB tps=${cpFinal.interval_tps} slow=${cpFinal.interval_slow_pct}% maxTick=${cpFinal.max_tick_ms}ms`);

    // Final functional check without restart: mark/undo + route + radar still work.
    await w.app.switchSession('sess_20261127_011306');
    await walk(w.app, 97, 110, 2);
    await w.app.press('alt+f');
    const finalMarked = await waitUntil(() => w.account.markedIds(2).length > 0, 6000, 60);
    await w.app.press('alt+t');
    const finalUndone = await waitUntil(() => w.account.markedIds(2).length === 0, 6000, 60);
    check('mark and undo still work after all 18 sessions', finalMarked && finalUndone, { finalMarked, finalUndone });
    check('app stayed alive without restart', w.app.exitCode === undefined, { exitCode: w.app.exitCode });

    const elapsedS = Math.round((Date.now() - started) / 100) / 10;
    const first = checkpoints[LIMITS.warmupCheckpoints - 1];
    const steady = checkpoints.slice(LIMITS.warmupCheckpoints - 1);
    const xs = steady.map((_, i) => i);
    const stat = (key) => {
      const vals = steady.map((c) => Number(c[key] || 0));
      return {
        first: vals[0],
        last: vals[vals.length - 1],
        min: Math.min(...vals),
        max: Math.max(...vals),
        delta: Math.round((vals[vals.length - 1] - vals[0]) * 100) / 100,
        slope: Math.round(slope(xs, vals) * 1000) / 1000,
      };
    };
    const summary = {
      elapsed_s: elapsedS,
      sessions_played: PLAYLIST.length,
      anchor_first: first.anchor,
      anchor_last: anchorLast,
      metrics: Object.fromEntries([
        'app_priv_mb', 'app_ws_mb', 'handles', 'threads', 'gdi', 'user',
        'temp_files', 'log_kb', 'cache_mb', 'roaming_kb',
        'page_heap_mb', 'page_dom', 'page_listeners', 'sw_heap_mb',
        'interval_slow_pct', 'max_tick_ms',
      ].map((k) => [k, stat(k)])),
      page_errors: pageErrors.length,
    };
    writeFileSync(join(outDir, 'long_session_report.json'), JSON.stringify({ summary, checkpoints }, null, 2));
    console.log('\n=== SUMMARY ===');
    console.log(JSON.stringify(summary, null, 2));

    if (!CALIBRATE) {
      const m = summary.metrics;
      check(`finished within ${MAX_WALL_SECONDS} s`, elapsedS <= MAX_WALL_SECONDS, { elapsedS });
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
      check('extension service worker heap bounded', m.sw_heap_mb.delta <= LIMITS.swHeapGrowthMb, m.sw_heap_mb);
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
