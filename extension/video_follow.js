/*
 * Genshin Helper — Video Follow-Play content bridge (opt-in, injected into ONE active tab only).
 *
 * Zero-config universal minimap circle auto-detector across full-chest guide creators:
 *   - Standard PC 1x (16:9 / 16:10 / 21:9 ultrawide inset, 218x218 @1080p)
 *   - Gamepad HUD (0.835x, 182x182 shifted inward)
 *   - Zoomed walkthrough overlays (1.5x - 2.6x: Kú Đêm Gamer, DuyTD, KyoStinV, 你的影月月, 莴苣某人, Taka GG, 穿山甲)
 *   - Sticky geometry lock (0.0 ms detection cost once Rust confirms Tracking) + closed-loop
 *     `span_adjust` calibration from Rust `confirmed_span_world`
 *   - Local pre-filter rejects black title cards, NPC cutscenes, and Map M before JPEG/HTTP
 *   - Hands-free in-game control handler (`GH_VF_CMD`: `play_pause`, `seek_rel ±5s`)
 */
(() => {
  'use strict';

  if (window.top !== window) return;
  if (window.__GH_VIDEO_FOLLOW__ && typeof window.__GH_VIDEO_FOLLOW__.ping === 'function') {
    window.__GH_VIDEO_FOLLOW__.ping();
    return;
  }

  const CROP_SIZE = 192;
  const JPEG_QUALITY = 0.75;
  const JPEG_PREFIX = 'data:image/jpeg;base64,';
  const MAX_B64_CHARS = 128000; // <= 96 KiB decoded
  const INTERVAL_MS = 400; // ~2.5 FPS
  const INFLIGHT_WATCHDOG_MS = 2500;
  const MAX_UNLOCKED_LOST_BEFORE_RESCAN = 6;
  const NO_MINIMAP_MISS_THRESHOLD = 5;
  const CV_UNMATCHED_MISS_THRESHOLD = 6;
  const FROZEN_HIDDEN_FRAME_THRESHOLD = 5;
  const REF_ASPECT_16_9 = 16 / 9;

  let active = true;
  let video = null;
  let unbindVideo = null;
  let cropCtx = null;
  let probeCanvas = null;
  let probeCtx = null;
  let canvasTainted = false;
  let inFlightSince = 0;
  let autoPausedByApp = false;
  let suppressPlayUntil = 0;
  let pendingCut = true;
  let timer = null;

  // SPA navigation, non-minimap probe, and Chrome background-tab frozen-decoder tracking.
  let lastVideoKey = '';
  let noMinimapStreak = 0;
  let unlockedStreak = 0;
  let frozenStreak = 0;
  let lastCropSig = '';
  let lastCropTime = -1;
  let reportedFrozen = false;

  // Sticky geometry lock: once Rust confirms Tracking on a detected circle, reuse it at 0 ms cost.
  let lockedGeo = null; // { cx, cy, r, vw, vh, mode, spanCalibrated }
  let pendingGeo = null; // Last detected circle awaiting Rust `locked: true` confirmation.
  let lostWhileLocked = 0;

  // 60 FPS Zero-Copy DWM floating overlay mirror state (title token + 2-way WebSocket telemetry).
  let mirrorActive = false;
  let mirrorTitleToken = null;
  let mirrorTabCaptureActive = false;
  let titleObserver = null;
  let videoResizeObserver = null;
  let telemetryTimer = null;
  let lastTelemetrySentAt = 0;
  let lastTelemetrySig = '';
  let lastTelemetryTimeSent = -1;

  function ensureVideoVisibleInPopup() {
    const v = video && video.isConnected ? video : findPrimaryVideo();
    if (!v || typeof v.getBoundingClientRect !== 'function') return;
    try {
      const r = v.getBoundingClientRect();
      const ih = Number(window.innerHeight) || 0;
      if (ih > 0 && (r.top < 0 || r.bottom > ih)) {
        if (typeof window.scrollTo === 'function') window.scrollTo(0, 0);
        const r2 = v.getBoundingClientRect();
        if ((r2.top < 0 || r2.bottom > ih) && typeof v.scrollIntoView === 'function') {
          v.scrollIntoView({ block: 'nearest', inline: 'nearest' });
        }
      }
    } catch (e) {}
  }

  function stripTitleToken(raw) {
    return String(raw || '').replace(/\s*\[GH-VF-[A-Za-z0-9-]{2,18}\]\s*/g, ' ').trim();
  }

  function applyTitleToken() {
    try {
      const base = stripTitleToken(document.title || '');
      if (mirrorActive && mirrorTitleToken) {
        const want = base ? `${base} [${mirrorTitleToken}]` : `[${mirrorTitleToken}]`;
        if (document.title !== want) document.title = want;
      } else if (document.title && /\[GH-VF-[A-Za-z0-9-]{2,18}\]/.test(document.title)) {
        document.title = base;
      }
    } catch (e) {}
  }

  function startTitleObserver() {
    stopTitleObserver();
    try {
      const titleEl = document.querySelector('title');
      if (titleEl && typeof MutationObserver === 'function') {
        titleObserver = new MutationObserver(() => {
          if (mirrorActive && mirrorTitleToken) applyTitleToken();
        });
        titleObserver.observe(titleEl, { childList: true, characterData: true, subtree: true });
      }
    } catch (e) {}
  }

  function stopTitleObserver() {
    if (titleObserver) {
      try { titleObserver.disconnect(); } catch (e) {}
      titleObserver = null;
    }
  }

  function collectVideoTelemetry() {
    const v = video && video.isConnected ? video : findPrimaryVideo();
    let videoRectCss = null;
    let videoRes = null;
    if (v && typeof v.getBoundingClientRect === 'function') {
      try {
        const r = v.getBoundingClientRect();
        if (r && r.width > 0 && r.height > 0) {
          videoRectCss = [
            Math.round(r.left * 10) / 10,
            Math.round(r.top * 10) / 10,
            Math.round(r.width * 10) / 10,
            Math.round(r.height * 10) / 10
          ];
        }
        if (v.videoWidth > 0 && v.videoHeight > 0) {
          videoRes = [v.videoWidth, v.videoHeight];
        }
      } catch (e) {}
    }
    const iw = Number(window.innerWidth) || 0;
    const ih = Number(window.innerHeight) || 0;
    const dpr = Number(window.devicePixelRatio) || 1;
    const curT = v && Number.isFinite(v.currentTime) ? v.currentTime : 0;
    const durS = v && Number.isFinite(v.duration) && v.duration > 0 ? v.duration : 0;
    return {
      type: 'telemetry',
      title_token: mirrorActive ? mirrorTitleToken : null,
      current_time_s: Math.round(curT * 100) / 100,
      duration_s: Math.round(durS * 100) / 100,
      paused: Boolean(!v || v.paused),
      muted: Boolean(v && v.muted),
      playback_rate: v && Number.isFinite(v.playbackRate) ? v.playbackRate : 1.0,
      video_rect_css: videoRectCss,
      viewport_css: iw > 0 && ih > 0 ? [iw, ih] : null,
      dpr: Math.round(dpr * 1000) / 1000,
      video_res: videoRes,
      tab_capture_active: Boolean(mirrorTabCaptureActive),
      mirror_active: Boolean(mirrorActive)
    };
  }

  function pushVideoTelemetry(force) {
    if (!active || !mirrorActive) return;
    const now = performance.now();
    if (!force && now - lastTelemetrySentAt < 900) return;
    const tel = collectVideoTelemetry();
    const sig = [
      tel.title_token || '',
      tel.duration_s,
      tel.paused ? 1 : 0,
      tel.muted ? 1 : 0,
      tel.playback_rate,
      tel.video_rect_css ? tel.video_rect_css.join(',') : '',
      tel.viewport_css ? tel.viewport_css.join(',') : '',
      tel.dpr,
      tel.video_res ? tel.video_res.join('x') : '',
      tel.tab_capture_active ? 1 : 0
    ].join('|');
    const timeMoved = Math.abs(tel.current_time_s - lastTelemetryTimeSent) >= 0.5;
    const heartbeatDue = now - lastTelemetrySentAt >= 10000;
    if (!force && sig === lastTelemetrySig && !timeMoved && !heartbeatDue) return;
    lastTelemetrySentAt = now;
    lastTelemetrySig = sig;
    lastTelemetryTimeSent = tel.current_time_s;
    try {
      chrome.runtime.sendMessage(
        { kind: 'GH_VF_TELEMETRY', telemetry: tel },
        () => { void (chrome.runtime && chrome.runtime.lastError); }
      );
    } catch (e) {}
  }

  function setMirrorState(opts) {
    const o = opts && typeof opts === 'object' ? opts : {};
    mirrorActive = Boolean(o.active);
    mirrorTitleToken = mirrorActive && typeof o.titleToken === 'string' && o.titleToken
      ? o.titleToken
      : null;
    mirrorTabCaptureActive = Boolean(o.tabCaptureActive);
    applyTitleToken();
    if (mirrorActive) {
      ensureVideoVisibleInPopup();
      startTitleObserver();
      lastTelemetrySig = '';
      if (telemetryTimer === null) {
        telemetryTimer = setInterval(() => {
          if (active && mirrorActive) pushVideoTelemetry(false);
        }, 1000);
      }
      pushVideoTelemetry(true);
    } else {
      stopTitleObserver();
      lastTelemetrySig = '';
      lastTelemetryTimeSent = -1;
      if (telemetryTimer !== null) {
        clearInterval(telemetryTimer);
        telemetryTimer = null;
      }
    }
  }

  function currentVideoKey() {
    try {
      return `${location.pathname || ''}${location.search || ''}`;
    } catch (e) {
      return '';
    }
  }

  function reportFrozenState(frozen) {
    const next = Boolean(frozen);
    if (next === reportedFrozen) return;
    reportedFrozen = next;
    try {
      chrome.runtime.sendMessage({ kind: 'GH_VF_FROZEN', frozen: next }, () => {
        void (chrome.runtime && chrome.runtime.lastError);
      });
    } catch (e) {}
  }

  function reportProbeMiss(reason) {
    try {
      chrome.runtime.sendMessage({ kind: 'GH_VF_PROBE_MISS', reason }, () => {
        void (chrome.runtime && chrome.runtime.lastError);
      });
    } catch (e) {}
  }

  function resetVideoStateForNav() {
    lockedGeo = null;
    pendingGeo = null;
    lostWhileLocked = 0;
    autoPausedByApp = false;
    pendingCut = true;
    noMinimapStreak = 0;
    unlockedStreak = 0;
    frozenStreak = 0;
    lastCropSig = '';
    lastCropTime = -1;
    reportFrozenState(false);
  }

  // Preallocated BFS & radial-rim scratch buffers (zero per-tick GC churn).
  const MAX_PROBE_PIXELS = 320 * 280;
  const bfsVisited = new Uint8Array(MAX_PROBE_PIXELS);
  const bfsCyan = new Uint8Array(MAX_PROBE_PIXELS);
  const bfsGray = new Float32Array(MAX_PROBE_PIXELS);
  const bfsQueue = new Int32Array(MAX_PROBE_PIXELS);
  const RIM_N_ANG = 48;
  const RIM_COS = new Float32Array(RIM_N_ANG);
  const RIM_SIN = new Float32Array(RIM_N_ANG);
  for (let i = 0; i < RIM_N_ANG; i++) {
    const ang = (2 * Math.PI * i) / RIM_N_ANG;
    RIM_COS[i] = Math.cos(ang);
    RIM_SIN[i] = Math.sin(ang);
  }
  const rimGrads = new Float32Array(RIM_N_ANG);
  const rimRingR = new Float32Array(RIM_N_ANG);
  const rimRingG = new Float32Array(RIM_N_ANG);
  const rimRingB = new Float32Array(RIM_N_ANG);
  const rimDists = new Float32Array(RIM_N_ANG);
  const rimSortBuf = new Float32Array(RIM_N_ANG);

  function videoDrawableSource(v) {
    if (!v) return null;
    if (String(v.tagName || '').toUpperCase() === 'BWP-VIDEO') {
      const inner =
        (typeof v.querySelector === 'function' && v.querySelector('canvas')) ||
        (v.shadowRoot && typeof v.shadowRoot.querySelector === 'function' && v.shadowRoot.querySelector('canvas')) ||
        null;
      return inner;
    }
    return v;
  }

  function findPrimaryVideo() {
    let best = null;
    let bestScore = -1;
    for (const v of document.querySelectorAll('video, bwp-video')) {
      const isBwp = String(v.tagName || '').toUpperCase() === 'BWP-VIDEO';
      const rect = typeof v.getBoundingClientRect === 'function' ? v.getBoundingClientRect() : { width: 0, height: 0 };
      const w = v.videoWidth || (isBwp ? Math.round(rect.width) : 0);
      const h = v.videoHeight || (isBwp ? Math.round(rect.height) : 0);
      if (w < 320 || h < 180 || (!isBwp && v.readyState < 2)) continue;
      const visArea = Math.max(0, rect.width) * Math.max(0, rect.height);
      const score = (visArea > 0 ? 10_000_000 : 0) + visArea + w * h;
      if (score > bestScore) {
        bestScore = score;
        best = v;
      }
    }
    return best;
  }

  function ultrawideInsetCanvasX(vw, vh) {
    const aspect = vw / Math.max(1, vh);
    if (aspect <= REF_ASPECT_16_9 + 1e-4) return 0;
    const cwExact = vw / (vh / 1080);
    return Math.min(72, Math.max(0, (cwExact - 1920) * (72 / 640)));
  }

  function percentileFloat(arr, len, p) {
    if (len <= 0) return 0;
    for (let i = 0; i < len; i++) rimSortBuf[i] = arr[i];
    rimSortBuf.subarray(0, len).sort();
    const idx = Math.min(len - 1, Math.max(0, Math.floor((p / 100) * (len - 1))));
    return rimSortBuf[idx];
  }

  /**
   * Pure universal minimap circle detector operating on a 0.5x canonical-1080p RGBA probe of the
   * top-left `(0..640, 0..560)` region. Exported on `window.__GH_VIDEO_FOLLOW__.detectCircle` for
   * deterministic unit/regression verification.
   */
  function detectMinimapCircleFromRgba(rgba, pw, ph, vw, vh) {
    // The player arrow is far more vivid than snow, water or icons. Old, pale videos lack such an
    // arrow: there the looser rule decides, and also where it sees a clearly better standard circle or
    // knows the exact size of the one around the same arrow.
    const vivid = detectCircleAroundCyan(rgba, pw, ph, vw, vh, 165, false);
    const any = detectCircleAroundCyan(rgba, pw, ph, vw, vh, 70, true);
    if (!vivid) return any;
    const standard = any && any.area > 0 && !any.mode.startsWith('zoom');
    const sameArrow = standard && Math.hypot(any.cx - vivid.cx, any.cy - vivid.cy) <= 20;
    return standard && (sameArrow || any.score > vivid.score + 20) ? any : vivid;
  }

  function detectCircleAroundCyan(rgba, pw, ph, vw, vh, minBlueOverRed, allowHiddenArrow) {
    const n = pw * ph;
    if (pw < 32 || ph < 32 || n > MAX_PROBE_PIXELS || rgba.length < n * 4) return null;

    bfsVisited.fill(0, 0, n);
    let cyanTotal = 0;
    for (let i = 0; i < n; i++) {
      const o = i * 4;
      const r = rgba[o];
      const g = rgba[o + 1];
      const b = rgba[o + 2];
      bfsGray[i] = 0.299 * r + 0.587 * g + 0.114 * b;
      const isCyan =
        b >= 170 &&
        g >= 165 &&
        r <= 140 &&
        b - r >= minBlueOverRed &&
        g - r >= 55 &&
        b - g <= 55 &&
        g - b <= 40;
      bfsCyan[i] = isCyan ? 1 : 0;
      if (isCyan) cyanTotal++;
    }

    const scoreRadialRim = (cx1080, cy1080, rad1080) => {
      const cxp = cx1080 * 0.5;
      const cyp = cy1080 * 0.5;
      const rp = rad1080 * 0.5;
      const rpIn = rp - 3.5;
      const rpOut = rp + 3.5;
      let gCount = 0;
      let rCount = 0;
      for (let i = 0; i < RIM_N_ANG; i++) {
        const ca = RIM_COS[i];
        const sa = RIM_SIN[i];
        const xiIn = Math.round(cxp + rpIn * ca);
        const yiIn = Math.round(cyp + rpIn * sa);
        const xiOn = Math.round(cxp + rp * ca);
        const yiOn = Math.round(cyp + rp * sa);
        const xiOut = Math.round(cxp + rpOut * ca);
        const yiOut = Math.round(cyp + rpOut * sa);
        if (
          xiIn >= 0 && xiIn < pw && yiIn >= 0 && yiIn < ph &&
          xiOut >= 0 && xiOut < pw && yiOut >= 0 && yiOut < ph
        ) {
          const gin = bfsGray[yiIn * pw + xiIn];
          const gout = bfsGray[yiOut * pw + xiOut];
          const gIo = Math.abs(gout - gin);
          let gRing = 0;
          if (xiOn >= 0 && xiOn < pw && yiOn >= 0 && yiOn < ph) {
            const onIdx = yiOn * pw + xiOn;
            gRing = Math.abs(bfsGray[onIdx] - 0.5 * (gin + gout));
            const oo = onIdx * 4;
            rimRingR[rCount] = rgba[oo];
            rimRingG[rCount] = rgba[oo + 1];
            rimRingB[rCount] = rgba[oo + 2];
            rCount++;
          }
          rimGrads[gCount++] = Math.max(gIo, gRing * 1.4);
        }
      }
      if (gCount < 24) return -1;
      const p40 = percentileFloat(rimGrads, gCount, 40);
      const med = percentileFloat(rimGrads, gCount, 50);
      let unifBonus = 0;
      // Uniform-border bonus ONLY applies when an actual circular edge exists (never on blank/solid frames!).
      if (rCount >= 20 && med >= 10 && p40 >= 6) {
        const mr = percentileFloat(rimRingR, rCount, 50);
        const mg = percentileFloat(rimRingG, rCount, 50);
        const mb = percentileFloat(rimRingB, rCount, 50);
        for (let i = 0; i < rCount; i++) {
          const dr = rimRingR[i] - mr;
          const dg = rimRingG[i] - mg;
          const db = rimRingB[i] - mb;
          rimDists[i] = Math.sqrt(dr * dr + dg * dg + db * db);
        }
        const q45 = percentileFloat(rimDists, rCount, 45);
        if (q45 < 28) unifBonus = (28 - q45) * 0.9;
      }
      return p40 * 0.7 + med * 0.5 + unifBonus;
    };

    const insetX = ultrawideInsetCanvasX(vw, vh);
    const pcCx = 168 + insetX;
    const pcCy = 124;
    const pcR = 109;
    const gpCx = 208 + insetX;
    const gpCy = 136;
    const gpR = 91;

    // 4-connected BFS for compact Genshin cyan-turquoise player arrow components.
    const comps = [];
    if (cyanTotal >= 10) {
      for (let y0 = 12; y0 < ph - 4; y0++) {
        const rowOff = y0 * pw;
        for (let x0 = 12; x0 < pw - 4; x0++) {
          const startIdx = rowOff + x0;
          if (!bfsCyan[startIdx] || bfsVisited[startIdx]) continue;
          let head = 0;
          let tail = 0;
          bfsQueue[tail++] = startIdx;
          bfsVisited[startIdx] = 1;
          let minX = x0, maxX = x0, minY = y0, maxY = y0;
          let sumX = 0, sumY = 0, cnt = 0;
          while (head < tail) {
            const idx = bfsQueue[head++];
            const y = (idx / pw) | 0;
            const x = idx - y * pw;
            cnt++;
            sumX += x;
            sumY += y;
            if (x < minX) minX = x;
            if (x > maxX) maxX = x;
            if (y < minY) minY = y;
            if (y > maxY) maxY = y;
            if (x + 1 < pw && bfsCyan[idx + 1] && !bfsVisited[idx + 1]) {
              bfsVisited[idx + 1] = 1;
              bfsQueue[tail++] = idx + 1;
            }
            if (x > 0 && bfsCyan[idx - 1] && !bfsVisited[idx - 1]) {
              bfsVisited[idx - 1] = 1;
              bfsQueue[tail++] = idx - 1;
            }
            if (y + 1 < ph && bfsCyan[idx + pw] && !bfsVisited[idx + pw]) {
              bfsVisited[idx + pw] = 1;
              bfsQueue[tail++] = idx + pw;
            }
            if (y > 0 && bfsCyan[idx - pw] && !bfsVisited[idx - pw]) {
              bfsVisited[idx - pw] = 1;
              bfsQueue[tail++] = idx - pw;
            }
          }
          const bw = maxX - minX + 1;
          const bh = maxY - minY + 1;
          if (cnt < 10 || cnt > 900) continue;
          if (bw < 4 || bh < 4 || bw > 44 || bh > 44) continue;
          const asp = bw / bh;
          if (asp < 0.42 || asp > 2.4) continue;
          const fill = cnt / (bw * bh);
          if (fill < 0.16 || fill > 0.90) continue;
          const cx1080 = (sumX / cnt) * 2;
          const cy1080 = (sumY / cnt) * 2;
          if (cx1080 < 70 || cx1080 > 440 || cy1080 < 65 || cy1080 > 380) continue;

          // Reject cyan water pools (arrow must have non-cyan surroundings).
          const pad = Math.max(bw, bh);
          const rx0 = Math.max(0, minX - pad);
          const rx1 = Math.min(pw, maxX + pad + 1);
          const ry0 = Math.max(0, minY - pad);
          const ry1 = Math.min(ph, maxY + pad + 1);
          let surrCyan = 0;
          for (let yy = ry0; yy < ry1; yy++) {
            const ro = yy * pw;
            for (let xx = rx0; xx < rx1; xx++) surrCyan += bfsCyan[ro + xx];
          }
          if (surrCyan / Math.max(1, (rx1 - rx0) * (ry1 - ry0)) > 0.42) continue;

          comps.push({
            cx: cx1080,
            cy: cy1080,
            area: cnt * 4,
            diag: Math.hypot(bw * 2, bh * 2)
          });
        }
      }
    }

    // Sort largest cyan components first and cap zoomed rim sweeps to keep worst-case snowy frames < 5 ms.
    if (comps.length > 12) {
      comps.sort((a, b) => b.area - a.area);
    }
    let bestZoomed = null;
    let bestStandard = null;
    let zoomedTested = 0;
    for (const c of comps) {
      const dPc = Math.hypot(c.cx - pcCx, c.cy - pcCy);
      const dGp = Math.hypot(c.cx - gpCx, c.cy - gpCy);
      if (dPc <= 18 && c.area >= 120 && c.area <= 460 && c.diag <= 42) {
        const sc = 80 + scoreRadialRim(pcCx, pcCy, pcR);
        if (!bestStandard || sc > bestStandard.score) {
          bestStandard = { cx: pcCx, cy: pcCy, r: pcR, mode: 'pc_1x', score: sc, area: c.area };
        }
      } else if (dGp <= 18 && c.area >= 95 && c.area <= 340 && c.diag <= 36) {
        const sc = 78 + scoreRadialRim(gpCx, gpCy, gpR);
        if (!bestStandard || sc > bestStandard.score) {
          bestStandard = { cx: gpCx, cy: gpCy, r: gpR, mode: 'gamepad', score: sc, area: c.area };
        }
      } else {
        if (c.area < 300 && c.cy > 180) continue;
        if (zoomedTested >= 12) continue;
        zoomedTested++;
        const minEdge = Math.min(c.cx, c.cy);
        const rArrow = Math.max(90, Math.min(285, Math.sqrt(c.area) * 5.8));
        const rGeomMax = Math.min(290, minEdge * 1.03);
        const rLo = Math.max(85, Math.min(rArrow * 0.72, minEdge * 0.80));
        const rHi = Math.max(rLo + 10, Math.min(rGeomMax, Math.max(rArrow * 1.32, minEdge * 1.01)));
        const rPrior = 0.55 * (minEdge * 0.96) + 0.45 * Math.min(rGeomMax, rArrow);
        let bestR = Math.min(rHi, Math.max(rLo, minEdge * 0.95));
        let bestRs = -1e9;
        for (let rCur = rLo; rCur <= rHi + 0.5; rCur += 4) {
          const rs = scoreRadialRim(c.cx, c.cy, rCur);
          const tot = rs - Math.abs(rCur - rPrior) * 0.14;
          if (tot > bestRs) {
            bestRs = tot;
            bestR = rCur;
          }
        }
        const sc = bestRs + Math.min(45, Math.sqrt(c.area) * 0.7);
        if (!bestZoomed || sc > bestZoomed.score) {
          bestZoomed = {
            cx: c.cx,
            cy: c.cy,
            r: bestR,
            mode: `zoom_${(bestR / 109).toFixed(2)}x`,
            score: sc,
            area: c.area
          };
        }
      }
    }

    // Prefer genuine large zoomed minimap over a small stray icon inside it, but not over a clearly
    // better standard circle: icy map areas look like the big arrow of a zoomed minimap.
    let chosen = null;
    if (bestZoomed && bestZoomed.area >= 480 && bestZoomed.score >= 40) {
      if (bestStandard && bestStandard.score > bestZoomed.score + 20) {
        chosen = bestStandard;
      } else {
        chosen = bestZoomed;
      }
    } else if (bestStandard && bestStandard.score >= 15) {
      chosen = bestStandard;
    } else if (bestZoomed && bestZoomed.score >= 15) {
      chosen = bestZoomed;
    } else if (allowHiddenArrow) {
      // Fallback when a waypoint briefly hides the cyan arrow on standard 1x PC minimap.
      const rimPc = scoreRadialRim(pcCx, pcCy, pcR);
      if (rimPc >= 22) {
        chosen = { cx: pcCx, cy: pcCy, r: pcR, mode: 'pc_1x_rim', score: rimPc, area: 0 };
      }
    }

    return chosen;
  }

  function detectVideoCircle(v) {
    const vw = v.videoWidth || v.width || 0;
    const vh = v.videoHeight || v.height || 0;
    const scale = Math.min(vw / 1920, vh / 1080);
    if (scale <= 0) return null;
    const roiW = Math.min(vw, Math.max(64, Math.round(640 * scale)));
    const roiH = Math.min(vh, Math.max(64, Math.round(560 * scale)));
    const pw = Math.min(320, Math.max(64, Math.round(roiW / (2 * scale))));
    const ph = Math.min(280, Math.max(64, Math.round(roiH / (2 * scale))));
    if (!probeCanvas) {
      probeCanvas = document.createElement('canvas');
    }
    if (probeCanvas.width !== pw || probeCanvas.height !== ph) {
      probeCanvas.width = pw;
      probeCanvas.height = ph;
      probeCtx = probeCanvas.getContext('2d', { alpha: false, willReadFrequently: true });
    }
    if (!probeCtx) return null;
    probeCtx.drawImage(v, 0, 0, roiW, roiH, 0, 0, pw, ph);
    const imgData = probeCtx.getImageData(0, 0, pw, ph);
    const det = detectMinimapCircleFromRgba(imgData.data, pw, ph, vw, vh);
    if (!det) return null;
    return {
      cx: det.cx * scale,
      cy: det.cy * scale,
      r: det.r * scale,
      vw,
      vh,
      mode: det.mode,
      spanCalibrated: false
    };
  }

  function captureMinimapBase64(v) {
    if (canvasTainted) return '';
    const drawable = videoDrawableSource(v);
    if (!drawable) return '';
    const vw = drawable.videoWidth || drawable.width || 0;
    const vh = drawable.videoHeight || drawable.height || 0;
    if (vw < 320 || vh < 180) return '';

    if (lockedGeo && (lockedGeo.vw !== vw || lockedGeo.vh !== vh)) {
      lockedGeo = null;
      pendingGeo = null;
      lostWhileLocked = 0;
    }

    let geo = lockedGeo;
    try {
      if (!geo) {
        geo = detectVideoCircle(drawable);
        if (!geo) return '';
        pendingGeo = geo;
      }
      if (!cropCtx) {
        const c = document.createElement('canvas');
        c.width = CROP_SIZE;
        c.height = CROP_SIZE;
        cropCtx = c.getContext('2d', { alpha: false });
        if (!cropCtx) return '';
      }

      // Draw centered circle into 192x192, padding cleanly with black if top/left clips slightly
      // so the player arrow stays dead-center at (96, 96) for gh-cv.
      const side = Math.max(32, Math.round(geo.r * 2));
      const sx = Math.round(geo.cx - side * 0.5);
      const sy = Math.round(geo.cy - side * 0.5);
      const srcX0 = Math.max(0, sx);
      const srcY0 = Math.max(0, sy);
      const srcX1 = Math.min(vw, sx + side);
      const srcY1 = Math.min(vh, sy + side);
      const srcW = srcX1 - srcX0;
      const srcH = srcY1 - srcY0;
      if (srcW < 24 || srcH < 24) return '';

      if (srcX0 !== sx || srcY0 !== sy || srcW !== side || srcH !== side) {
        cropCtx.fillStyle = '#000';
        cropCtx.fillRect(0, 0, CROP_SIZE, CROP_SIZE);
        const dstX = ((srcX0 - sx) / side) * CROP_SIZE;
        const dstY = ((srcY0 - sy) / side) * CROP_SIZE;
        const dstW = (srcW / side) * CROP_SIZE;
        const dstH = (srcH / side) * CROP_SIZE;
        cropCtx.drawImage(drawable, srcX0, srcY0, srcW, srcH, dstX, dstY, dstW, dstH);
      } else {
        cropCtx.drawImage(drawable, sx, sy, side, side, 0, 0, CROP_SIZE, CROP_SIZE);
      }

      const url = cropCtx.canvas.toDataURL('image/jpeg', JPEG_QUALITY);
      if (!url.startsWith(JPEG_PREFIX)) return '';
      const b64 = url.slice(JPEG_PREFIX.length);
      if (b64.length > MAX_B64_CHARS) return '';

      // Detect Chrome background-tab video decoder freeze (hidden tab where currentTime advances
      // while the rendered video frame stays bit-for-bit identical across >=5 ticks).
      const curT = Number(v.currentTime);
      if (document.hidden === true && !v.paused && Number.isFinite(curT)) {
        const sig = `${b64.length}:${b64.slice(64, 192)}:${b64.slice(-96)}`;
        if (lastCropSig && sig === lastCropSig && lastCropTime >= 0 && curT - lastCropTime >= 0.25) {
          frozenStreak += 1;
          lastCropTime = curT;
          if (frozenStreak >= FROZEN_HIDDEN_FRAME_THRESHOLD) {
            reportFrozenState(true);
          }
        } else if (sig !== lastCropSig) {
          frozenStreak = 0;
          lastCropSig = sig;
          lastCropTime = curT;
          reportFrozenState(false);
        }
      } else {
        frozenStreak = 0;
        lastCropSig = '';
        lastCropTime = -1;
        reportFrozenState(false);
      }
      return b64;
    } catch (e) {
      if (e && e.name === 'SecurityError') canvasTainted = true;
      return '';
    }
  }

  function applyDecision(resp) {
    if (!active || !resp || typeof resp !== 'object') return;
    if (resp.enabled === false) {
      stop();
      return;
    }
    if (resp.ignored_non_owner === true) {
      return;
    }

    // Sticky geometry lock & closed-loop scale calibration from Rust `gh-cv`.
    if (resp.locked === true) {
      lostWhileLocked = 0;
      unlockedStreak = 0;
      noMinimapStreak = 0;
      if (!lockedGeo && pendingGeo) {
        lockedGeo = { ...pendingGeo };
      }
      if (
        lockedGeo &&
        !lockedGeo.spanCalibrated &&
        typeof resp.span_adjust === 'number' &&
        Number.isFinite(resp.span_adjust) &&
        resp.span_adjust >= 0.84 &&
        resp.span_adjust <= 1.18 &&
        Math.abs(resp.span_adjust - 1.0) >= 0.05
      ) {
        // span_world > 315 -> crop was too wide -> span_adjust < 1 -> shrink radius cleanly.
        lockedGeo.r = Math.max(32, lockedGeo.r * resp.span_adjust);
        lockedGeo.spanCalibrated = true;
      }
    } else {
      if (lockedGeo) {
        lostWhileLocked += 1;
        if (lostWhileLocked >= MAX_UNLOCKED_LOST_BEFORE_RESCAN) {
          lockedGeo = null;
          pendingGeo = null;
          lostWhileLocked = 0;
        }
      }
      if (video && !video.paused && !autoPausedByApp) {
        unlockedStreak += 1;
        if (
          unlockedStreak >= CV_UNMATCHED_MISS_THRESHOLD &&
          unlockedStreak % CV_UNMATCHED_MISS_THRESHOLD === 0
        ) {
          reportProbeMiss('cv_unmatched');
        }
      }
    }

    if (!video || !video.isConnected) return;
    const action = String(resp.action || 'none');
    if (action === 'pause' && !video.paused) {
      autoPausedByApp = true;
      try { video.pause(); } catch (e) {}
    } else if (action === 'resume' && video.paused && autoPausedByApp) {
      autoPausedByApp = false;
      suppressPlayUntil = performance.now() + 650;
      try {
        const p = video.play();
        if (p && typeof p.catch === 'function') p.catch(() => {});
      } catch (e) {}
    }
  }

  function handleHandsFreeCommand(msg) {
    if (!active || !video || !video.isConnected) return;
    const action = String(msg.action || '');
    if (action === 'play_pause') {
      if (video.paused || video.ended) {
        autoPausedByApp = false;
        suppressPlayUntil = performance.now() + 650;
        try {
          const p = video.play();
          if (p && typeof p.catch === 'function') p.catch(() => {});
        } catch (e) {}
      } else {
        autoPausedByApp = false;
        try { video.pause(); } catch (e) {}
      }
    } else if (action === 'seek_rel') {
      const delta = Number(msg.deltaS);
      if (!Number.isFinite(delta) || Math.abs(delta) < 0.1) return;
      const cur = Number.isFinite(video.currentTime) ? video.currentTime : 0;
      const dur = Number.isFinite(video.duration) && video.duration > 0 ? video.duration : Infinity;
      const next = Math.max(0, Math.min(dur, cur + delta));
      pendingCut = true;
      try { video.currentTime = next; } catch (e) {}
    } else if (action === 'seek_to') {
      const targetS = Number(msg.timeS);
      if (!Number.isFinite(targetS) || targetS < 0) return;
      const dur = Number.isFinite(video.duration) && video.duration > 0 ? video.duration : Infinity;
      const next = Math.max(0, Math.min(dur, targetS));
      pendingCut = true;
      try { video.currentTime = next; } catch (e) {}
    } else if (action === 'toggle_mute') {
      try { video.muted = !video.muted; } catch (e) {}
    } else if (action === 'set_rate') {
      const rate = Number(msg.rate);
      if (!Number.isFinite(rate)) return;
      try { video.playbackRate = Math.max(0.5, Math.min(2.5, rate)); } catch (e) {}
    }
    if (mirrorActive) pushVideoTelemetry(true);
  }

  function sendFrame(jpegBase64, manualResume) {
    if (!active) return;
    const cut = pendingCut;
    pendingCut = false;
    inFlightSince = performance.now();
    const payload = {
      kind: 'GH_VF_FRAME',
      jpegBase64,
      paused: Boolean(video && video.paused),
      manualResume: Boolean(manualResume),
      cut: Boolean(cut),
      t: Number(video && Number.isFinite(video.currentTime) ? video.currentTime : 0)
    };
    try {
      chrome.runtime.sendMessage(payload, (resp) => {
        void (chrome.runtime && chrome.runtime.lastError);
        inFlightSince = 0;
        applyDecision(resp);
      });
    } catch (e) {
      inFlightSince = 0;
      stop();
    }
  }

  function bindVideo(next) {
    if (next === video) return;
    if (unbindVideo) unbindVideo();
    unbindVideo = null;
    video = next;
    pendingCut = true;
    autoPausedByApp = false;
    lockedGeo = null;
    pendingGeo = null;
    lostWhileLocked = 0;
    if (!next) return;

    const onSeeked = () => {
      pendingCut = true;
      if (mirrorActive) pushVideoTelemetry(true);
    };
    const onPlay = () => {
      if (autoPausedByApp && performance.now() > suppressPlayUntil) {
        autoPausedByApp = false;
        sendFrame('', true);
      }
      if (mirrorActive) pushVideoTelemetry(true);
    };
    const onMetaOrState = () => {
      if (mirrorActive) pushVideoTelemetry(true);
    };
    next.addEventListener('seeked', onSeeked, { passive: true });
    next.addEventListener('play', onPlay, { passive: true });
    next.addEventListener('pause', onMetaOrState, { passive: true });
    next.addEventListener('volumechange', onMetaOrState, { passive: true });
    next.addEventListener('ratechange', onMetaOrState, { passive: true });
    next.addEventListener('loadedmetadata', onMetaOrState, { passive: true });
    if (videoResizeObserver) {
      try { videoResizeObserver.disconnect(); } catch (e) {}
      videoResizeObserver = null;
    }
    if (typeof ResizeObserver === 'function') {
      try {
        videoResizeObserver = new ResizeObserver(() => {
          if (mirrorActive) pushVideoTelemetry(true);
        });
        videoResizeObserver.observe(next);
      } catch (e) {}
    }
    unbindVideo = () => {
      next.removeEventListener('seeked', onSeeked);
      next.removeEventListener('play', onPlay);
      next.removeEventListener('pause', onMetaOrState);
      next.removeEventListener('volumechange', onMetaOrState);
      next.removeEventListener('ratechange', onMetaOrState);
      next.removeEventListener('loadedmetadata', onMetaOrState);
      if (videoResizeObserver) {
        try { videoResizeObserver.disconnect(); } catch (e) {}
        videoResizeObserver = null;
      }
    };
    if (mirrorActive) pushVideoTelemetry(true);
  }

  function tick() {
    if (!active) return;
    const navKey = currentVideoKey();
    if (navKey && lastVideoKey && navKey !== lastVideoKey) {
      lastVideoKey = navKey;
      resetVideoStateForNav();
    } else if (!lastVideoKey && navKey) {
      lastVideoKey = navKey;
    }
    const now = performance.now();
    if (inFlightSince > 0 && now - inFlightSince < INFLIGHT_WATCHDOG_MS) return;
    if (!video || !video.isConnected || video.readyState < 2) bindVideo(findPrimaryVideo());
    if (!video || video.ended) return;

    // Self-heal if video is already playing outside our own resume window.
    if (!video.paused && autoPausedByApp && now > suppressPlayUntil) {
      autoPausedByApp = false;
    }

    // While paused by the user (not by us), do not burn CPU decoding frames.
    if (video.paused && !autoPausedByApp) {
      noMinimapStreak = 0;
      return;
    }

    const b64 = captureMinimapBase64(video);
    if (!b64) {
      if (!video.paused && !autoPausedByApp) {
        noMinimapStreak += 1;
        if (
          noMinimapStreak >= NO_MINIMAP_MISS_THRESHOLD &&
          noMinimapStreak % NO_MINIMAP_MISS_THRESHOLD === 0
        ) {
          reportProbeMiss('no_minimap');
        }
      }
      return;
    }
    noMinimapStreak = 0;
    sendFrame(b64, false);
  }

  function onSpaNavigate() {
    const navKey = currentVideoKey();
    if (navKey && navKey !== lastVideoKey) {
      lastVideoKey = navKey;
      resetVideoStateForNav();
    }
  }

  function onRuntimeMessage(msg) {
    if (!msg || typeof msg !== 'object') return;
    if (msg.kind === 'GH_VF_STOP') {
      stop();
    } else if (msg.kind === 'GH_VF_CMD') {
      handleHandsFreeCommand(msg);
    } else if (msg.kind === 'GH_VF_SET_MIRROR') {
      setMirrorState(msg);
    }
  }

  function onWindowResize() {
    if (mirrorActive) pushVideoTelemetry(true);
  }

  function onBeforeUnload() {
    if (mirrorActive || mirrorTitleToken) {
      mirrorActive = false;
      mirrorTitleToken = null;
      applyTitleToken();
    }
  }

  function stop() {
    if (!active) return;
    active = false;
    setMirrorState({ active: false, titleToken: null, tabCaptureActive: false });
    if (timer !== null) {
      clearInterval(timer);
      timer = null;
    }
    if (unbindVideo) {
      unbindVideo();
      unbindVideo = null;
    }
    video = null;
    autoPausedByApp = false;
    lockedGeo = null;
    pendingGeo = null;
    lostWhileLocked = 0;
    noMinimapStreak = 0;
    unlockedStreak = 0;
    frozenStreak = 0;
    lastCropSig = '';
    lastCropTime = -1;
    reportedFrozen = false;
    try { window.removeEventListener('yt-navigate-finish', onSpaNavigate); } catch (e) {}
    try { window.removeEventListener('popstate', onSpaNavigate); } catch (e) {}
    try { window.removeEventListener('resize', onWindowResize); } catch (e) {}
    try { window.removeEventListener('beforeunload', onBeforeUnload); } catch (e) {}
    try { chrome.runtime.onMessage.removeListener(onRuntimeMessage); } catch (e) {}
    try { delete window.__GH_VIDEO_FOLLOW__; } catch (e) { window.__GH_VIDEO_FOLLOW__ = null; }
  }

  lastVideoKey = currentVideoKey();
  try { window.addEventListener('yt-navigate-finish', onSpaNavigate, { passive: true }); } catch (e) {}
  try { window.addEventListener('popstate', onSpaNavigate, { passive: true }); } catch (e) {}
  try { window.addEventListener('resize', onWindowResize, { passive: true }); } catch (e) {}
  try { window.addEventListener('beforeunload', onBeforeUnload, { passive: true }); } catch (e) {}
  chrome.runtime.onMessage.addListener(onRuntimeMessage);
  timer = setInterval(tick, INTERVAL_MS);
  window.__GH_VIDEO_FOLLOW__ = {
    ping: () => { if (active) tick(); },
    stop,
    setMirror: setMirrorState,
    detectCircle: detectMinimapCircleFromRgba,
    getLockedGeo: () => (lockedGeo ? { ...lockedGeo } : null),
    isAutoPaused: () => autoPausedByApp
  };
  tick();
})();
