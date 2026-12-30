import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { PATHS, ROOT } from '../lib/app.mjs';
import { launchChromium, waitUntil } from '../lib/cdp.mjs';
import { installFakeAccount } from '../lib/fake_hoyolab.mjs';
import { click, untilPage } from '../lib/pages.mjs';
import { CHESTS, overlay, startAtChests, untilReads } from '../lib/pins.mjs';
import { decodePngRgb } from '../lib/png.mjs';
import { closePopup, openConnected, waitReq } from '../lib/popup.mjs';
import { MAP_URL } from '../lib/world.mjs';

export const id = 'guide-video';
export const title = 'Bật Video hướng dẫn trong popup, Alt+H mở video cục bộ trong Mini-HUD (>=10 khung/giây trong 3 giây, chỉ phát đoạn của ghim), Alt+click điều khiển (tạm dừng, tua, âm thanh, chuyển ảnh/video), Alt+H đóng sạch';
export const covers = [
  'popup:toggle-hud-guide-video',
  'popup:toggle-video-follow',
  'route:POST /guide_video_frame',
  'callback:on_guide_video_frame',
  'event:GUIDE_VIDEO_CMD',
];
export const world = { session: 'sess_20261127_011306', url: null, account: false, config: { nav_hud_guide_zoom_mode: 'compact' } };

const ALT = 0x12;

/** Builds a temporary copy of extension/ with optional_host_permissions folded into host_permissions (headless Chromium cannot click permission prompts). */
function makePermittedExtensionCopy() {
  const dir = mkdtempSync(join(tmpdir(), 'gh_gv_ext_'));
  const extDir = join(dir, 'ext');
  cpSync(join(ROOT, 'extension'), extDir, { recursive: true });
  const mfPath = join(extDir, 'manifest.json');
  const mf = JSON.parse(readFileSync(mfPath, 'utf8'));
  mf.host_permissions = [...(mf.host_permissions || []), ...(mf.optional_host_permissions || [])];
  delete mf.optional_host_permissions;
  writeFileSync(mfPath, JSON.stringify(mf));
  return { dir, extDir };
}

/** Local HTML player served via CDP Fetch interception instead of hitting real Bilibili/YouTube. */
function fakePlayerHtml(url) {
  const file = url.includes('p=60')
    ? join(ROOT, 'tests', 'fixtures', 'guide_video', 'chest_count.mp4')
    : join(ROOT, 'docs', 'media', 'guide', 'ingame-underground.mp4');
  const clip = readFileSync(file).toString('base64');
  return `<!doctype html><body><script>
    const bytes = Uint8Array.from(atob('${clip}'), (c) => c.charCodeAt(0));
    const v = document.createElement('video');
    v.muted = true; v.autoplay = true; v.loop = true;
    v.src = URL.createObjectURL(new Blob([bytes], { type: 'video/mp4' }));
    document.body.id = 'movie_player';
    document.body.seekTo = (t) => { v.currentTime = t; };
    document.body.appendChild(v);
  </script></body>`;
}

/** Seeds fresh KongyingVideoIndex cache files in app.local/cache using all Map 2 statues/waypoints (exact identity affine, offline). */
function seedOfflineVideoCache(app) {
  const db = JSON.parse(readFileSync(join(PATHS.data, 'multimap_v4.json'), 'utf8'));
  const m2 = (db.maps && (db.maps['2'] || db.maps[2])) || {};
  const anchors = (m2.waypoints || []).filter((wp) => Number(wp.label_id) === 2 || Number(wp.label_id) === 3);
  const anchorMarkers = anchors.map((wp, idx) => {
    const isStatue = Number(wp.label_id) === 2;
    const grp = isStatue ? 'Statue' : 'Teleport';
    return {
      id: 900000 + idx,
      title: isStatue ? 'Statue of The Seven' : 'Teleport Waypoint',
      x: Number(wp.x_pos),
      y: Number(wp.y_pos),
      map_id: 2,
      area_code: 'C:TEST',
      primary_group: grp,
      all_groups: [grp],
      item_names: isStatue ? '七天神像' : '传送锚点',
      is_underground: false,
      video_path: '',
    };
  });

  // Map CHESTS.shipment to Bilibili BV1bCpKe7EGz?p=60&t=0 (12.0 s 30 fps clip with live motion)
  // and a second far-away pin on the same page at t=8 so set_part bounds CHESTS.shipment strictly
  // to [0s, 8s] out of the 12.0 s local clip. Map CHESTS.containers to p=1&t=0 so switching pins loads p=1.
  const catalogMarkers = [
    {
      id: 910001,
      title: 'Shipment Chest',
      x: CHESTS.shipment.lng,
      y: CHESTS.shipment.lat,
      map_id: 2,
      area_code: 'C:TEST',
      primary_group: 'CommonChest',
      all_groups: ['CommonChest'],
      item_names: '普通宝箱',
      is_underground: false,
      video_path: 'https://www.bilibili.com/video/BV1bCpKe7EGz?p=60&t=0',
    },
    {
      id: 910002,
      title: 'Next Route Chest',
      x: CHESTS.shipment.lng + 900,
      y: CHESTS.shipment.lat + 900,
      map_id: 2,
      area_code: 'C:TEST',
      primary_group: 'CommonChest',
      all_groups: ['CommonChest'],
      item_names: '普通宝箱',
      is_underground: false,
      video_path: 'https://www.bilibili.com/video/BV1bCpKe7EGz?p=60&t=8',
    },
    {
      id: 910003,
      title: 'Containers Chest',
      x: CHESTS.containers.lng,
      y: CHESTS.containers.lat,
      map_id: 2,
      area_code: 'C:TEST',
      primary_group: 'CommonChest',
      all_groups: ['CommonChest'],
      item_names: '普通宝箱',
      is_underground: false,
      video_path: 'https://www.bilibili.com/video/BV1bCpKe7EGz?p=1&t=0',
    },
  ];

  const cacheDir = join(app.local, 'cache');
  mkdirSync(cacheDir, { recursive: true });
  writeFileSync(join(cacheDir, 'crossmap_kongying_ref_v1.json'), JSON.stringify({ anchor_markers: anchorMarkers }));
  writeFileSync(join(cacheDir, 'crossmap_kongying_catalog_map2_v1.json'), JSON.stringify({ markers: catalogMarkers }));
  writeFileSync(join(cacheDir, 'crossmap_kongying_video_extra_map2_v1.json'), JSON.stringify({ markers: [] }));
}

/** Downsampled signature of the video box inside nav_hud (strictly above the bottom control bar). */
function videoAreaSample(img, barRect) {
  const x0 = barRect ? barRect.barX + 8 : Math.max(20, Math.round(img.width * 0.08));
  const x1 = barRect ? barRect.barR - 8 : Math.min(img.width - 20, Math.round(img.width * 0.92));
  const y0 = 104;
  const y1 = barRect ? Math.max(y0 + 30, barRect.barY - 6) : Math.max(y0 + 30, img.height - 130);
  const step = 4;
  const out = [];
  for (let y = y0; y < y1; y += step) {
    for (let x = x0; x < x1; x += step) {
      const i = (y * img.width + x) * img.bpp;
      out.push(img.data[i], img.data[i + 1], img.data[i + 2]);
    }
  }
  return Uint8Array.from(out);
}

function sampleDiffShare(a, b) {
  if (!a || !b || a.length !== b.length || !a.length) return 1;
  let diff = 0;
  const n = a.length / 3;
  for (let i = 0; i < a.length; i += 3) {
    if (Math.abs(a[i] - b[i]) + Math.abs(a[i + 1] - b[i + 1]) + Math.abs(a[i + 2] - b[i + 2]) > 20) diff += 1;
  }
  return diff / n;
}

/** Parses query params from a /guide_video_frame link request entry. */
function frameParams(req) {
  const q = new URL(req.path, 'http://127.0.0.1').searchParams;
  return {
    at: req.t,
    sid: Number(q.get('session_id')),
    t: Number(q.get('t')),
    dur: Number(q.get('dur')),
    paused: q.get('paused') === 'true',
    muted: q.get('muted') === 'true',
    rate: Number(q.get('rate') || '1'),
    end: Number(q.get('end')),
    state: q.get('state') || '',
  };
}

/** Finds a gold-bordered pill/button in the right half of nav_hud (either [Images] in video mode or [Video] in image mode). */
function findRightGoldPill(img) {
  const isGold = (x, y) => {
    const i = (y * img.width + x) * img.bpp;
    return img.data[i] > 175 && img.data[i + 1] > 145 && img.data[i + 2] < 185;
  };
  const rightMinX = Math.round(img.width * 0.58);
  let btnBottom = -1;
  let imgX0 = img.width;
  let imgX1 = 0;
  for (let y = img.height - 12; y >= 110; y--) {
    let cnt = 0;
    let fx = img.width;
    let lx = 0;
    for (let x = rightMinX; x < img.width - 8; x++) {
      if (isGold(x, y)) {
        cnt += 1;
        if (x < fx) fx = x;
        if (x > lx) lx = x;
      }
    }
    if (cnt >= 16) {
      btnBottom = y;
      imgX0 = fx;
      imgX1 = lx;
      break;
    }
  }
  if (btnBottom < 0) return null;
  let btnTop = -1;
  for (let y = btnBottom - 12; y >= Math.max(90, btnBottom - 44); y--) {
    let cnt = 0;
    for (let x = imgX0; x <= imgX1; x++) {
      if (isGold(x, y)) cnt += 1;
    }
    if (cnt >= 16) { btnTop = y; break; }
  }
  if (btnTop < 0) return null;
  return { x0: imgX0, x1: imgX1, top: btnTop, bottom: btnBottom, cx: Math.round((imgX0 + imgX1) / 2), cy: Math.round((btnTop + btnBottom) / 2) };
}

/**
 * Locates the video control bar and every button center inside nav_hud directly from the rendered
 * button borders along `btnTop` (scale-invariant across 1080p/1440p).
 */
function findControlBarRect(img) {
  const imgBtn = findRightGoldPill(img);
  if (!imgBtn) return null;
  const btnH = imgBtn.bottom - imgBtn.top;
  const btnY = imgBtn.cy;
  const seekH = Math.max(13, Math.round(btnH * 0.75));
  const barY = imgBtn.top - seekH;
  const seekY = imgBtn.top - Math.round(seekH * 0.5);

  // Scan button top borders along y = imgBtn.top to read the exact
  // [Play/Pause, -5, +5, Restart, Mute] ... [Rate, Images, Ext] spans.
  const spans = [];
  let cur = null;
  for (let x = 6; x < img.width - 6; x++) {
    const i = (imgBtn.top * img.width + x) * img.bpp;
    const isBorder = img.data[i] > 70 && img.data[i + 1] > 65;
    if (isBorder && !cur) cur = [x, x];
    else if (isBorder) cur[1] = x;
    else if (cur) {
      if (cur[1] - cur[0] >= 10) spans.push(cur);
      cur = null;
    }
  }
  if (cur && cur[1] - cur[0] >= 10) spans.push(cur);
  // Find the span matching imgBtn ([Images]) to split left vs right groups reliably at any card width.
  const imgIdx = spans.findIndex(([x0, x1]) => imgBtn.cx >= x0 - 2 && imgBtn.cx <= x1 + 2);
  if (imgIdx < 6) return null;
  const leftSpans = spans.slice(0, 5);
  const rateSpan = spans[imgIdx - 1];
  const rightEnd = spans[spans.length - 1];

  const mid = ([a, b]) => Math.round((a + b) / 2);
  const barX = leftSpans[0][0] - 6;
  const barR = rightEnd[1] + 6;
  return {
    barX, barR, barY, barW: barR - barX, seekY, btnY,
    pauseX: mid(leftSpans[0]),
    back5X: mid(leftSpans[1]),
    fwd5X: mid(leftSpans[2]),
    restartX: mid(leftSpans[3]),
    muteX: mid(leftSpans[4]),
    rateX: mid(rateSpan),
    imagesX: imgBtn.cx,
  };
}

async function altClickHud(w, lx, ly) {
  const { app, page } = w;
  const hud = await overlay(app, 'nav_hud');
  if (!hud) throw new Error('nav_hud is hidden before Alt+click');
  const sx = hud.x + Math.round(lx);
  const sy = hud.y + Math.round(ly);
  await app.send('key', { vk: ALT, down: true });
  try {
    // Move into the control across animation frames. Windows polls the Alt hit area on a timer.
    for (const offset of [-3, -2, -1, 0]) {
      await app.mouse(sx + offset, sy, 'move');
      await page.eval('new Promise(resolve => requestAnimationFrame(resolve))');
    }
    await app.mouse(sx, sy, 'down');
    await app.mouse(sx, sy, 'up');
    await page.eval('new Promise(resolve => requestAnimationFrame(resolve))');
  } finally {
    await app.send('key', { vk: ALT, down: false });
  }
}

export async function run(w, t) {
  const { app } = w;
  seedOfflineVideoCache(app);

  // Replace default Chromium with one running a temp copy of extension/ that has YouTube/Bilibili
  // host permissions pre-granted and intercepts the offscreen document's embed with local MP4s.
  const extCopy = makePermittedExtensionCopy();
  const interceptedEmbeds = [];
  await w.chrome.close();
  try {
    w.chrome = await launchChromium({
      extDir: extCopy.extDir,
      lang: 'vi',
      extraArgs: [`--host-resolver-rules=MAP 127.0.0.1:8765 127.0.0.1:${w.link.port},MAP *.bilibili.com ~NOTFOUND,MAP *.youtube.com ~NOTFOUND`],
    });
    w.page = w.chrome.page;

    // Intercept offscreen document's embed iframe navigation (type === 'other') and serve local MP4s.
    w.chrome.browser.on((method, p) => {
      if (method === 'Target.attachedToTarget' && p.waitingForDebugger && p.targetInfo.type === 'other') {
        const sess = w.chrome.browser.session(p.sessionId);
        sess.on((ev, ep) => {
          if (ev !== 'Fetch.requestPaused') return;
          interceptedEmbeds.push(ep.request.url);
          sess.send('Fetch.fulfillRequest', {
            requestId: ep.requestId,
            responseCode: 200,
            responseHeaders: [{ name: 'Content-Type', value: 'text/html' }],
            body: Buffer.from(fakePlayerHtml(ep.request.url)).toString('base64'),
          }).catch((err) => void err);
        });
        (async () => {
          await sess.send('Fetch.enable', {
            patterns: [
              { urlPattern: 'https://player.bilibili.com/*', resourceType: 'Document' },
              { urlPattern: 'https://www.youtube.com/embed/*', resourceType: 'Document' },
            ],
          });
          await sess.send('Runtime.runIfWaitingForDebugger');
        })().catch((err) => void err);
      }
    });
    await w.chrome.browser.send('Target.setAutoAttach', {
      autoAttach: true, waitForDebuggerOnStart: true, flatten: true,
      filter: [{ type: 'service_worker', exclude: false }, { type: 'other', exclude: false }, { exclude: true }],
    });

    w.account = await installFakeAccount(w.page, {});
    await w.page.send('Page.navigate', { url: MAP_URL(2, 'vi-vn') });
    await w.mapReady();
    await startAtChests(w);

    // 1. Switch opt-in Video Guide ON in popup, and verify Video Follow-Play toggles cleanly.
    const popup = await openConnected(w);
    const vfBefore = w.link.log.length;
    await click(popup, 'label[for="toggle-video-follow"]');
    await waitReq(w, '/set_nav_hud', vfBefore, 'POST', 5000);
    const vfOn = await waitUntil(() => app.config().video_follow_enabled === true, 4000, 60);
    t.check('switching Video Follow-Play ON in popup saves video_follow_enabled=true', Boolean(vfOn), app.config().video_follow_enabled);
    const vfOffBefore = w.link.log.length;
    await click(popup, 'label[for="toggle-video-follow"]');
    await waitReq(w, '/set_nav_hud', vfOffBefore, 'POST', 5000);
    const vfOff = await waitUntil(() => app.config().video_follow_enabled === false, 4000, 60);
    t.check('switching Video Follow-Play OFF in popup restores video_follow_enabled=false', Boolean(vfOff), app.config().video_follow_enabled);

    const cfgBefore = w.link.log.length;
    await click(popup, 'label[for="toggle-hud-guide-video"]');
    await waitReq(w, '/set_nav_hud', cfgBefore, 'POST', 5000);
    const videoEnabled = await waitUntil(() => app.config().nav_hud_guide_video_enabled === true, 4000, 60);
    t.check('switching Video Guide ON in popup saves nav_hud_guide_video_enabled=true', Boolean(videoEnabled), app.config().nav_hud_guide_video_enabled);
    await closePopup(w);

    // 2. Press Alt+H on CHESTS.shipment: local video starts streaming into the Mini-HUD.
    await app.desktop({ focus: 'game' });
    const framesBefore = w.link.log.length;
    const hKey = await app.press('alt+h');
    t.check('Alt+H is intercepted by the app', hKey.swallowed && hKey.up_swallowed, hKey);

    const firstPlaying = await waitUntil(
      () => w.link.requests('/guide_video_frame', framesBefore).map(frameParams).find((f) => f.state === 'playing'),
      15000,
      80,
    );
    t.check('local guide video starts streaming frames to POST /guide_video_frame with zero external video fetches',
      Boolean(firstPlaying) && interceptedEmbeds.length >= 1,
      { firstPlaying, embeds: interceptedEmbeds });
    if (!firstPlaying) return;

    // Wait for Mini-HUD to expand for the video guide card.
    const hudRect = await waitUntil(async () => {
      const o = await overlay(app, 'nav_hud');
      return o && o.h > 250 ? o : null;
    }, 5000, 50);
    t.check('Mini-HUD opens the video guide card', Boolean(hudRect), hudRect);
    await t.photo('video_playing');

    // 3. Measure live moving pictures in the Mini-HUD overlay over 3 seconds (>= 10 different pictures/s).
    // A second 3 s window is allowed only when sampling itself stalled (< 15 samples in a bad second).
    const shotPath = join(t.dir, 'gv_sample.png');
    let pictures = [0, 0, 0];
    let samples = [0, 0, 0];
    let totalSamples = 0;
    let barRect = null;
    for (let attempt = 0; attempt < 2; attempt++) {
      const unique = [[], [], []];
      pictures = [0, 0, 0];
      samples = [0, 0, 0];
      totalSamples = 0;
      const tStart = Date.now();
      while (Date.now() - tStart < 3000) {
        const second = Math.floor((Date.now() - tStart) / 1000);
        await app.screenshot(shotPath, 'nav_hud');
        const img = decodePngRgb(readFileSync(shotPath));
        if (!barRect) barRect = findControlBarRect(img);
        const sig = videoAreaSample(img, barRect);
        totalSamples += 1;
        if (second < 3) {
          samples[second] += 1;
          if (unique[second].every(other => sampleDiffShare(sig, other) > 0.002)) {
            pictures[second] += 1;
            unique[second].push(sig);
          }
        }
      }
      if (pictures.every((n) => n >= 10)) break;
      const stalledOnly = pictures.every((n, i) => n >= 10 || samples[i] < 15);
      if (!stalledOnly) break;
    }
    t.note('HUD frames/s (samples/s)', `${pictures.join(', ')} (${samples.join(', ')})`);
    t.check('Mini-HUD shows >= 10 distinct video pictures per second over 3 s',
      pictures.every((n) => n >= 10), { pictures, samples, totalSamples });
    t.check('located video control bar inside Mini-HUD pixels', Boolean(barRect), barRect);
    if (!barRect) return;

    // 4. Alt+click Pause -> frames report paused=true & overlay stops changing; Alt+click again -> resumes.
    const { pauseX, back5X, fwd5X, restartX, muteX, rateX, imagesX } = barRect;

    const pauseReqIdx = w.link.log.length;
    await altClickHud(w, pauseX, barRect.btnY);
    const pausedFrame = await waitUntil(
      () => w.link.requests('/guide_video_frame', pauseReqIdx).filter(r => r.status === 200)
        .map(frameParams).find(f => f.state === 'paused' && f.paused),
      4000,
      60,
    );
    // The last JPEG is painted asynchronously after the link has received the pause ACK.
    const sample = async () => {
      await app.screenshot(shotPath, 'nav_hud');
      return videoAreaSample(decodePngRgb(readFileSync(shotPath)), barRect);
    };
    let last = await sample();
    const frozen1 = await waitUntil(async () => {
      const current = await sample();
      const same = sampleDiffShare(last, current) < 0.01;
      last = current;
      return same && current;
    }, 500, 50);
    const changed = await waitUntil(async () => {
      return sampleDiffShare(frozen1, await sample()) >= 0.01
        || w.link.requests('/guide_video_frame', pauseReqIdx).map(frameParams)
          .some(f => f.at > pausedFrame?.at && !f.paused);
    }, 450, 50);
    const frozen2 = await sample();
    t.check('Alt+click Pause pauses playback and freezes the HUD picture',
      Boolean(pausedFrame) && !changed && sampleDiffShare(frozen1, frozen2) < 0.01,
      { pausedFrame, frozenDiff: Number(sampleDiffShare(frozen1, frozen2).toFixed(4)) });

    // Resume playback.
    const resumeReqIdx = w.link.log.length;
    await altClickHud(w, pauseX, barRect.btnY);
    const resumedFrame = await waitUntil(
      () => w.link.requests('/guide_video_frame', resumeReqIdx).map(frameParams).find((f) => f.paused === false),
      4000,
      60,
    );
    t.check('second Alt+click on Play/Pause resumes playback', Boolean(resumedFrame), resumedFrame);

    // 5. Alt+click Volume (Mute/Unmute) -> toggles muted=false then back to muted=true.
    const muteIdx1 = w.link.log.length;
    await altClickHud(w, muteX, barRect.btnY);
    const unmuted = await waitUntil(
      () => w.link.requests('/guide_video_frame', muteIdx1).map(frameParams).find((f) => f.muted === false),
      4000,
      60,
    );
    const muteIdx2 = w.link.log.length;
    await altClickHud(w, muteX, barRect.btnY);
    const remuted = await waitUntil(
      () => w.link.requests('/guide_video_frame', muteIdx2).map(frameParams).find((f) => f.muted === true),
      4000,
      60,
    );
    t.check('Alt+click Volume toggles video audio mute off and back on', Boolean(unmuted && remuted), { unmuted, remuted });

    // 6. Alt+click Seek bar (~82% of the 0..8s pin segment -> ~6.5s) AND verify only pin's own part [0..8s] plays.
    const seekIdx = w.link.log.length;
    const seekX = barRect.barX + 12 + Math.round((barRect.barW - 24) * 0.82);
    await altClickHud(w, seekX, barRect.seekY);
    const sought = await waitUntil(
      () => w.link.requests('/guide_video_frame', seekIdx).map(frameParams).find((f) => f.t >= 6 && f.t <= 7.1 && f.end === 8),
      1000,
      30,
    );
    t.check('Alt+click on the seek track jumps playback to the requested point in the pin segment', Boolean(sought), sought);

    // Let playback run past 8.0s: guide_video_player.js must wrap back to start (0s) and never show pictures beyond the boundary.
    const wrapIdx = w.link.log.length;
    const wrapped = await waitUntil(
      () => w.link.requests('/guide_video_frame', wrapIdx).map(frameParams).find((f) => f.t < 2.2),
      5000,
      60,
    );
    const afterSeekFrames = w.link.requests('/guide_video_frame', framesBefore).map(frameParams).filter(f => f.state === 'playing');
    const maxT = afterSeekFrames.reduce((m, f) => Math.max(m, f.t), 0);
    t.check('only the pin own segment [0..8s] plays and loops back without running into the next pin',
      Boolean(wrapped) && maxT <= 8 && maxT >= 7.7, { wrapped, maxT: Number(maxT.toFixed(2)), endSecs: sought && sought.end });

    // Also test Alt+click Restart (?t=) after seeking forward to ~4.4s.
    const seekMidIdx = w.link.log.length;
    await altClickHud(w, barRect.barX + 12 + Math.round((barRect.barW - 24) * 0.55), barRect.seekY);
    t.check('seek to the middle of the pin clip', await waitUntil(() => w.link.requests('/guide_video_frame', seekMidIdx).map(frameParams).find(f => f.t >= 4 && f.t <= 5), 1000, 30));
    const restartIdx = w.link.log.length;
    await altClickHud(w, restartX, barRect.btnY);
    const restarted = await waitUntil(
      () => w.link.requests('/guide_video_frame', restartIdx).map(frameParams).find((f) => f.t < 1.5),
      4000,
      60,
    );
    t.check('Alt+click Restart jumps back to the pin start timestamp', Boolean(restarted), restarted);

    // 6b. Alt+click +5s and -5s quick seek (clamped inside [0..8s]) and cycle playback speed 1x -> 1.5x -> 2x -> 0.75x -> 1x.
    const fwdIdx = w.link.log.length;
    await altClickHud(w, fwd5X, barRect.btnY);
    const jumpedFwd = await waitUntil(
      () => w.link.requests('/guide_video_frame', fwdIdx).map(frameParams).find((f) => f.t >= 4.2 && f.t <= 7.8),
      3500,
      50,
    );
    t.check('Alt+click +5s jumps forward inside the pin segment', Boolean(jumpedFwd), jumpedFwd);

    const backIdx = w.link.log.length;
    await altClickHud(w, back5X, barRect.btnY);
    const jumpedBack = await waitUntil(
      () => w.link.requests('/guide_video_frame', backIdx).map(frameParams).find((f) => f.t < 2.5),
      3500,
      50,
    );
    t.check('Alt+click -5s jumps backward clamped to pin segment start', Boolean(jumpedBack), jumpedBack);

    const ratesSeen = [];
    for (const wantRate of [1.5, 2.0, 0.75, 1.0]) {
      const rIdx = w.link.log.length;
      await altClickHud(w, rateX, barRect.btnY);
      const hit = await waitUntil(
        () => w.link.requests('/guide_video_frame', rIdx).map(frameParams).find((f) => Math.abs(f.rate - wantRate) < 0.02),
        3500,
        50,
      );
      if (hit) ratesSeen.push(hit.rate);
    }
    t.check('Alt+click speed button cycles 1.5x -> 2x -> 0.75x -> 1x',
      ratesSeen.length === 4, { ratesSeen });

    // 7. Alt+click Images (SwitchToImage) -> switches to official image guide, then Alt+click [▶ Video] switches back.
    await altClickHud(w, imagesX, barRect.btnY);
    const toImageOk = await untilReads(app, 'nav_hud', 'batch of ship', 4000);
    const imgOffscreenGone = await waitUntil(async () => {
      const { targetInfos } = await w.chrome.browser.send('Target.getTargets');
      return !targetInfos.some((x) => x.type === 'other' && x.url.includes('guide_video_host.html'));
    }, 5000, 60);
    const imgFramesMark = w.link.log.length;
    await waitUntil(() => w.link.requests('/guide_video_frame', imgFramesMark).length > 0, 600, 120);
    const framesInImgMode = w.link.requests('/guide_video_frame', imgFramesMark).length;
    t.check('Alt+click Images switches the card to the official image guide and stops video frames',
      Boolean(toImageOk && imgOffscreenGone) && framesInImgMode === 0, { toImageOk, imgOffscreenGone, framesInImgMode });

    // Switch back to Video via the bottom-right [▶ Video] pill (measure its live rect in image mode).
    await app.screenshot(shotPath, 'nav_hud');
    const vidPill = findRightGoldPill(decodePngRgb(readFileSync(shotPath)));
    const backVidMark = w.link.log.length;
    if (vidPill) await altClickHud(w, vidPill.cx, vidPill.cy);
    const backVidPlaying = await waitUntil(
      () => w.link.requests('/guide_video_frame', backVidMark).map(frameParams).find((f) => f.state === 'playing'),
      8000,
      80,
    );
    t.check('Alt+click [Video] pill resumes video guide mode', Boolean(vidPill && backVidPlaying), { vidPill, backVidPlaying });

    // Next pin (Alt+E twice -> CHESTS.containers) switches the video player to the next pin's video (p=1).
    const nextEmbedCount = interceptedEmbeds.length;
    const nextFrame = w.link.log.length;
    const tSwitch0 = Date.now();
    await app.press('alt+e');
    await app.press('alt+e');
    const tPress2 = Date.now() - tSwitch0;
    let tTarget = null;
    const nextTargetNav = await waitUntil(async () => {
      const nav = (await app.state()).nav;
      if (nav && nav.target_id === CHESTS.containers.id) {
        tTarget = Date.now() - tSwitch0;
        return nav;
      }
      return null;
    }, 4000, 50);
    let embedAt = null;
    const switchedPinVideo = await waitUntil(() => {
      const hit = interceptedEmbeds.slice(nextEmbedCount).find((u) => u.includes('p=1'));
      if (hit) embedAt = Date.now();
      return hit;
    }, 4000, 60);
    const tEmbed = embedAt !== null ? embedAt - tSwitch0 : null;
    // Count 4000 ms strictly from the embed request.
    const playBudget = embedAt !== null ? Math.max(200, 4000 - (Date.now() - embedAt)) : 4000;
    let tAnyFrame = null;
    let tPlaying = null;
    let playAfterEmbed = null;
    const nextPlaying = await waitUntil(() => {
      const frames = w.link.requests('/guide_video_frame', nextFrame).map(frameParams);
      if (tAnyFrame === null) {
        const anyNew = frames.find((f) => f.sid !== backVidPlaying?.sid);
        if (anyNew) tAnyFrame = anyNew.at - tSwitch0;
      }
      const playing = frames.find((f) => f.state === 'playing' && f.sid !== backVidPlaying?.sid);
      if (playing) {
        tPlaying = playing.at - tSwitch0;
        if (embedAt !== null) playAfterEmbed = playing.at - embedAt;
      }
      return playing;
    }, playBudget, 60);
    const timeline = { press2: tPress2, target: tTarget, embed: tEmbed, firstFrame: tAnyFrame, playing: tPlaying, playAfterEmbed };
    t.note('next pin video switch, ms (press2, target, embed, firstFrame, playing, playAfterEmbed)',
      [tPress2, tTarget, tEmbed, tAnyFrame, tPlaying, playAfterEmbed].join(', '));
    t.check('switching to the next pin plays its video',
      Boolean(nextTargetNav && switchedPinVideo && nextPlaying),
      { switchedPinVideo, nextPlaying, timeline, target: nextTargetNav || (await app.state()).nav, embeds: interceptedEmbeds });

    // 8. Alt+H closes the guide card, and nothing keeps playing or sending frames afterwards.
    await app.press('alt+h');
    const closedRect = await waitUntil(async () => {
      const cur = await overlay(app, 'nav_hud');
      return cur && cur.h < 250 && cur;
    }, 3000, 50);
    t.check('Alt+H closes the guide video card', Boolean(closedRect && closedRect.h < 250), closedRect);

    // Wait briefly for in-flight close command, then verify zero frames arrive over the next 1.5 s and offscreen doc is gone.
    const offscreenGone = await waitUntil(async () => {
      const { targetInfos } = await w.chrome.browser.send('Target.getTargets');
      return !targetInfos.some((x) => x.type === 'other' && x.url.includes('guide_video_host.html'));
    }, 6000, 80);
    const afterCloseMark = w.link.log.length;
    const lateFrame = await waitUntil(
      () => w.link.requests('/guide_video_frame', afterCloseMark).length > 0,
      1500,
      100,
    );
    t.check('nothing keeps playing or sending frames after Alt+H closes the guide',
      Boolean(offscreenGone) && !lateFrame,
      { offscreenGone, lateFrames: w.link.requests('/guide_video_frame', afterCloseMark).length });
  } finally {
    rmSync(extCopy.dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
}
