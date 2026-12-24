/*
 * Genshin Helper — Pin Video Guide streamer
 * Registered by background.js only while its own player is open: in the embed frame of the
 * offscreen document (Chromium) or in the managed background tab (Firefox). It does nothing until
 * background.js accepts the port and sends 'start' or 'hold'.
 *
 * While the video plays, about 30 pictures per second are sent as small JPEGs, one at a time:
 * the next one waits for the app's answer, so a slow machine gets fewer pictures, never a queue.
 */
(() => {
  'use strict';

  const EXT_BASE = chrome.runtime.getURL('');
  const EMBEDDED = window.top !== window;
  // A player embedded by any other page is not ours.
  if (EMBEDDED && location.ancestorOrigins && `${location.ancestorOrigins[0]}/` !== EXT_BASE) return;

  const ON_YOUTUBE = location.hostname === 'www.youtube.com';
  const CAPTURE_W = 640;
  const CAPTURE_H = 360;
  const JPEG_QUALITY = 0.72;
  const JPEG_PREFIX = 'data:image/jpeg;base64,';
  const MAX_DATAURL_CHARS = 340000; // ~255 KiB decoded cap
  const TICK_MS = 4;
  const PICTURES_PER_SEC = 30; // on a fixed grid of video time, so they are evenly spaced
  const STATUS_EVERY_MS = 450;
  const PLAY_RETRY_MS = 250;
  const INFLIGHT_WATCHDOG_MS = 1500;
  const ALIVE_EVERY_MS = 20000;

  let mode = 'idle'; // 'play' streams a session, 'hold' loads the video and pauses it
  let sessionId = 0;
  let startSecs = 0;
  let startApplied = false;
  let queuedSeekSecs = null;
  let userPaused = false;
  let soundOn = false;
  let lastPlayTryAt = 0;

  let video = null;
  let unbindVideo = null;
  let forcePicture = false;
  let lastPictureSlot = -1;
  let pinSecs = 0; // the player character arrives at the pin
  let endSecs = 0; // the pin's part is over here; 0 = play on
  let lastSecs = 0;
  let firstReadyAt = 0;
  let settled = false; // the site has built its page; until then it blocks everything for ~0.3 s
  let runningSince = 0;
  let runningFromSecs = 0;
  let blockedAt = 0;
  let lastTickAt = 0;
  let longestBlockMs = 0; // since the last picture
  let lastStatusKey = '';
  let lastStatusAt = 0;
  let inFlightSince = 0; // 0 = nothing in flight

  let ctx2d = null;
  let canvasTainted = false;
  let tickTimer = null;
  let tickWorker = null;

  function findPrimaryVideo() {
    let best = null;
    let bestScore = -1;
    for (const v of document.querySelectorAll('video')) {
      const area = (v.videoWidth || 0) * (v.videoHeight || 0);
      const score = (area > 0 ? 1000000 : 0) + area + v.readyState * 1000;
      if (score > bestScore) {
        bestScore = score;
        best = v;
      }
    }
    return best;
  }

  function bindVideo(next) {
    if (next === video) return;
    if (unbindVideo) unbindVideo();
    unbindVideo = null;
    video = next;
    if (!next) return;
    if (!soundOn) next.muted = true;
    const onChange = () => {
      if (mode === 'idle') {
        if (!next.paused) next.pause();
        return;
      }
      forcePicture = true;
      tick();
      if (queuedSeekSecs !== null && !next.seeking) {
        const target = queuedSeekSecs;
        queuedSeekSecs = null;
        seekTo(target);
      }
    };
    const events = ['loadeddata', 'seeked', 'play', 'pause', 'volumechange'];
    for (const ev of events) next.addEventListener(ev, onChange, { passive: true });
    unbindVideo = () => {
      for (const ev of events) next.removeEventListener(ev, onChange);
    };
  }

  function isYouTubeAdShowing() {
    if (!ON_YOUTUBE) return false;
    const player = document.getElementById('movie_player') || document.querySelector('.html5-video-player');
    return Boolean(player && (player.classList.contains('ad-showing') || player.classList.contains('ad-interrupting')));
  }

  function seekTo(secs) {
    try {
      if (ON_YOUTUBE) document.dispatchEvent(new CustomEvent('gh-guide-video-seek', { detail: secs }));
      else video.currentTime = secs;
    } catch (e) {}
  }

  function tryPlay() {
    try {
      const p = video.play();
      if (p && typeof p.catch === 'function') p.catch(() => {});
    } catch (e) {}
  }

  function applyStart() {
    if (startApplied || video.readyState < 1) return;
    startApplied = true;
    const pastEnd = Number.isFinite(video.duration) && startSecs >= video.duration - 0.5;
    if (!pastEnd && Math.abs(video.currentTime - startSecs) > 0.75) seekTo(startSecs);
  }

  function bufferedSecs() {
    const b = video ? video.buffered : [];
    for (let i = 0; i < b.length; i++) {
      if (b.start(i) <= video.currentTime + 0.1 && b.end(i) > video.currentTime) return b.end(i) - video.currentTime;
    }
    return 0;
  }

  function send(state, picture) {
    const query = new URLSearchParams({
      session_id: String(sessionId),
      t: (video && startApplied ? video.currentTime : startSecs).toFixed(2),
      dur: (video && Number.isFinite(video.duration) ? video.duration : 0).toFixed(2),
      paused: String(userPaused || Boolean(video && video.ended)),
      muted: String(!video || video.muted || video.volume === 0),
      end: endSecs.toFixed(2),
      block: longestBlockMs.toFixed(0),
      buf: bufferedSecs().toFixed(1),
      state
    }).toString();
    longestBlockMs = 0;
    inFlightSince = performance.now();
    if (!EMBEDDED) {
      port.postMessage({ type: 'GH_GV_FRAME', query, dataUrl: picture });
      return;
    }
    let jpeg = null;
    if (picture) {
      const bin = atob(picture.slice(JPEG_PREFIX.length));
      const bytes = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
      jpeg = bytes.buffer;
    }
    hostChannel.port1.postMessage({ query, jpeg }, jpeg ? [jpeg] : []);
  }

  // Status without a picture: on every change, else at most once per `everyMs`.
  function sendStatus(state, everyMs, now) {
    const key = `${state}:${userPaused}:${soundOn}`;
    if (key === lastStatusKey && now - lastStatusAt < everyMs) return;
    lastStatusKey = key;
    lastStatusAt = now;
    send(state, '');
  }

  // Nearly all pin videos are one uploader's routes with a running chest count at the top right.
  // It goes up the moment the pin's chest is opened; everything after that is the way to the next
  // chest. `box` is the count in the 640x360 picture, `last` and `tens` are its right two digits.
  const COUNT = {
    box: { x: 527, y: 44, w: 59, h: 46 },
    last: { x: 26, y: 6, w: 27, h: 34 },
    tens: { x: 6, y: 6, w: 22, h: 34 },
    everySecs: 0.24,
    looks: 5, // the digits are the middle value of this many looks, so moving scenery drops out
    slowLooks: 16, // when more than the last digit changed: a 9 -> 10, or something covering it
    afterSecs: 3 // the chest opens and shows what was in it
  };
  let countLooks = [];
  let countBefore = null;
  let countChangedLooks = 0;
  let countChangedAt = 0;

  // Thin bright strokes: how much each pixel's darkest channel exceeds its 11x11 surroundings.
  function strokes(rgba, w, h) {
    const min = new Float32Array(w * h);
    for (let i = 0; i < min.length; i++) min[i] = Math.min(rgba[i * 4], rgba[i * 4 + 1], rgba[i * 4 + 2]);
    const sum = new Float64Array((w + 1) * (h + 1));
    for (let y = 0; y < h; y++) {
      for (let x = 0, row = 0; x < w; x++) {
        row += min[y * w + x];
        sum[(y + 1) * (w + 1) + x + 1] = sum[y * (w + 1) + x + 1] + row;
      }
    }
    const out = new Float32Array(w * h);
    for (let y = 0; y < h; y++) {
      const y0 = Math.max(0, y - 5);
      const y1 = Math.min(h, y + 6);
      for (let x = 0; x < w; x++) {
        const x0 = Math.max(0, x - 5);
        const x1 = Math.min(w, x + 6);
        const mean = (sum[y1 * (w + 1) + x1] - sum[y0 * (w + 1) + x1] - sum[y1 * (w + 1) + x0] + sum[y0 * (w + 1) + x0]) / ((y1 - y0) * (x1 - x0));
        out[y * w + x] = Math.min(60, Math.max(0, min[y * w + x] - mean));
      }
    }
    return out;
  }

  function cut(img, w, r) {
    const out = new Float32Array(r.w * r.h);
    for (let y = 0; y < r.h; y++) out.set(img.subarray((r.y + y) * w + r.x, (r.y + y) * w + r.x + r.w), y * r.w);
    return out;
  }

  function likeness(a, b) {
    let ma = 0;
    let mb = 0;
    for (let i = 0; i < a.length; i++) { ma += a[i]; mb += b[i]; }
    ma /= a.length;
    mb /= b.length;
    let ab = 0;
    let aa = 0;
    let bb = 0;
    for (let i = 0; i < a.length; i++) {
      ab += (a[i] - ma) * (b[i] - mb);
      aa += (a[i] - ma) ** 2;
      bb += (b[i] - mb) ** 2;
    }
    return ab / Math.sqrt(aa * bb + 1e-6);
  }

  function middleOf(list) {
    const out = new Float32Array(list[0].length);
    for (let i = 0; i < out.length; i++) out[i] = list.map((l) => l[i]).sort((a, b) => a - b)[list.length >> 1];
    return out;
  }

  function resetCount() {
    countLooks = [];
    countBefore = null;
    countChangedLooks = 0;
  }

  // Looks at the count in the picture just taken; sets endSecs once the pin's chest is opened.
  function watchCount(secs) {
    if (!(pinSecs > 0) || video.videoWidth * 9 !== video.videoHeight * 16) return;
    const prev = countLooks.at(-1);
    if (prev && secs >= prev.secs && secs - prev.secs < COUNT.everySecs) return;
    if (prev && (secs < prev.secs || secs - prev.secs > 1.5)) resetCount();
    const b = COUNT.box;
    const img = strokes(ctx2d.getImageData(b.x, b.y, b.w, b.h).data, b.w, b.h);
    countLooks.push({ secs, last: cut(img, b.w, COUNT.last), tens: cut(img, b.w, COUNT.tens) });
    if (countLooks.length > COUNT.looks) countLooks.shift();
    if (countLooks.length < COUNT.looks) return;
    const last = middleOf(countLooks.map((l) => l.last));
    if (Math.max(...last) < 25 || countLooks.filter((l) => likeness(l.last, last) >= 0.88).length < 4) return;
    const tens = middleOf(countLooks.map((l) => l.tens));
    // Before the arrival the count may still go up for the chest before this one.
    if (!countBefore || countLooks[0].secs < pinSecs - 0.5) {
      countBefore = { last, tens };
      return;
    }
    if (likeness(last, countBefore.last) >= 0.8) {
      countChangedLooks = 0;
      return;
    }
    if (countChangedLooks++ === 0) countChangedAt = countLooks[0].secs;
    const sameTens = Math.max(...countBefore.tens) < 25 || likeness(tens, countBefore.tens) >= 0.8;
    if (!sameTens && countChangedLooks < COUNT.slowLooks - COUNT.looks) return;
    const end = Math.max(secs, countChangedAt + COUNT.afterSecs);
    if (!endSecs || end < endSecs) endSecs = end;
    pinSecs = 0; // found
  }

  function takePicture() {
    if (canvasTainted) return '';
    if (!ctx2d) {
      const canvas = document.createElement('canvas');
      canvas.width = CAPTURE_W;
      canvas.height = CAPTURE_H;
      ctx2d = canvas.getContext('2d', { alpha: false });
      if (!ctx2d) return '';
    }
    try {
      const fit = Math.min(CAPTURE_W / video.videoWidth, CAPTURE_H / video.videoHeight);
      const w = Math.max(1, Math.round(video.videoWidth * fit));
      const h = Math.max(1, Math.round(video.videoHeight * fit));
      if (w < CAPTURE_W || h < CAPTURE_H) {
        ctx2d.fillStyle = '#0e1118';
        ctx2d.fillRect(0, 0, CAPTURE_W, CAPTURE_H);
      }
      ctx2d.drawImage(video, Math.floor((CAPTURE_W - w) / 2), Math.floor((CAPTURE_H - h) / 2), w, h);
      const url = ctx2d.canvas.toDataURL('image/jpeg', JPEG_QUALITY);
      return url.startsWith(JPEG_PREFIX) && url.length <= MAX_DATAURL_CHARS ? url : '';
    } catch (e) {
      if (e && e.name === 'SecurityError') canvasTainted = true;
      return '';
    }
  }

  // The first picture is ready before the video runs, and shortly after it starts to run the site
  // blocks the page once more. A video shown before that visibly stalls right at its start.
  function hasSettled(now) {
    if (firstReadyAt === 0) {
      firstReadyAt = now;
      runningFromSecs = video.currentTime;
    }
    if (now - firstReadyAt > 1000) return true;
    if (runningSince === 0) {
      if (video.currentTime !== runningFromSecs) runningSince = now;
      return false;
    }
    return blockedAt > runningSince ? now - blockedAt > 150 : now - runningSince > 650;
  }

  function tick() {
    if (mode === 'idle') return;
    const now = performance.now();
    if (lastTickAt > 0 && now - lastTickAt > 150) blockedAt = now;
    longestBlockMs = lastTickAt > 0 ? Math.max(longestBlockMs, now - lastTickAt) : 0;
    lastTickAt = now;
    if (!video || !video.isConnected || video.readyState < 2) bindVideo(findPrimaryVideo());
    const adShowing = isYouTubeAdShowing();
    if (video && !adShowing) applyStart();
    const ready = Boolean(video && !adShowing && video.readyState >= 2 && video.videoWidth > 0 && !video.seeking);

    if (mode === 'hold') {
      if (!ready) return;
      if (firstReadyAt === 0) firstReadyAt = now;
      setMode('idle');
      video.pause();
      return;
    }

    // The user did not pause, so neither may the site: play on, muted, which browsers always allow.
    if (ready && video.paused && !video.ended && !userPaused && now - lastPlayTryAt >= PLAY_RETRY_MS) {
      lastPlayTryAt = now;
      soundOn = false;
      video.muted = true;
      tryPlay();
    }

    // Repeat the pin's part when the video runs into the next one, not when the user seeks there.
    if (ready) {
      const secs = video.currentTime;
      const ranIntoNext = endSecs > 0 && lastSecs < endSecs && secs >= endSecs && secs - lastSecs < 3;
      lastSecs = secs;
      if (ranIntoNext) {
        seekTo(startSecs);
        return;
      }
    }

    if (inFlightSince > 0 && now - inFlightSince < INFLIGHT_WATCHDOG_MS) return;
    if (adShowing) {
      sendStatus('ad', STATUS_EVERY_MS, now);
      return;
    }
    if (!ready) {
      const refused = Boolean(document.querySelector('.ytp-error'));
      sendStatus(refused ? 'unavailable' : 'loading', STATUS_EVERY_MS, now);
      return;
    }

    if (!settled && !userPaused && !hasSettled(now)) {
      sendStatus('loading', STATUS_EVERY_MS, now);
      return;
    }
    settled = true;

    const slot = Math.floor(video.currentTime * PICTURES_PER_SEC);
    if (!forcePicture && slot === lastPictureSlot) return;
    forcePicture = false;
    lastPictureSlot = slot;
    lastStatusKey = '';
    const picture = takePicture();
    if (picture) watchCount(video.currentTime);
    send(canvasTainted ? 'unavailable' : (userPaused || video.ended ? 'paused' : 'playing'), picture);
  }

  function stopTicks() {
    lastTickAt = 0;
    if (tickTimer !== null) clearInterval(tickTimer);
    if (tickWorker) tickWorker.terminate();
    tickTimer = null;
    tickWorker = null;
  }

  function startTicks() {
    if (tickTimer !== null || tickWorker) return;
    if (EMBEDDED) {
      tickTimer = setInterval(tick, TICK_MS);
      return;
    }
    // A hidden tab runs page timers once per second; a worker keeps the pace where the site allows it.
    const fallback = () => {
      stopTicks();
      if (mode !== 'idle') tickTimer = setInterval(tick, TICK_MS);
    };
    try {
      const url = URL.createObjectURL(new Blob([`setInterval(() => postMessage(1), ${TICK_MS});`], { type: 'application/javascript' }));
      tickWorker = new Worker(url);
      URL.revokeObjectURL(url);
      tickWorker.onmessage = tick;
      tickWorker.onerror = fallback;
    } catch (e) {
      fallback();
    }
  }

  function setMode(next) {
    mode = next;
    if (next === 'idle') stopTicks();
    else startTicks();
  }

  function begin(msg, nextMode) {
    sessionId = Number(msg.sessionId) || 0;
    queuedSeekSecs = null;
    inFlightSince = 0;
    lastStatusKey = '';
    forcePicture = true;
    userPaused = false;
    soundOn = false;
    if (video) video.muted = true;
    if (Number.isFinite(msg.startSecs)) {
      startSecs = msg.startSecs;
      pinSecs = Number(msg.pinSecs) || 0;
      endSecs = Number(msg.endSecs) || 0;
      startApplied = false;
      resetCount();
    }
    setMode(nextMode);
    tick();
  }

  function onCommand(msg) {
    if (!msg || typeof msg !== 'object') return;
    const action = String(msg.action || '');
    if (action === 'ack') {
      inFlightSince = 0;
      return;
    }
    if (action === 'start') {
      begin(msg, 'play');
      return;
    }
    if (action === 'hold') {
      begin(msg, 'hold');
      return;
    }
    if (mode !== 'play' || !video || Number(msg.sessionId) !== sessionId) return;

    if (action === 'play_pause') {
      userPaused = !(video.paused || video.ended);
      if (userPaused) video.pause();
      else tryPlay();
    } else if (action === 'toggle_mute') {
      video.muted = !video.muted;
      if (!video.muted && video.volume === 0) video.volume = 0.7;
      soundOn = !video.muted;
    } else if (action === 'seek_abs') {
      const target = Number(msg.timeSecs);
      if (!Number.isFinite(target) || target < 0 || isYouTubeAdShowing()) return;
      startApplied = true;
      if (video.seeking && !msg.final) {
        // While the user drags, let the running seek finish so its picture shows, then jump to
        // the newest position.
        queuedSeekSecs = target;
        return;
      }
      queuedSeekSecs = null;
      seekTo(target);
    }
  }

  const port = chrome.runtime.connect({ name: 'gh-guide-video' });
  port.onMessage.addListener(onCommand);
  // Port traffic keeps the MV3 service worker, and with it this session, alive.
  const aliveTimer = setInterval(() => port.postMessage({ type: 'GH_GV_ALIVE' }), ALIVE_EVERY_MS);
  port.onDisconnect.addListener(() => {
    clearInterval(aliveTimer);
    setMode('idle');
    if (video) video.pause();
  });

  // Pictures skip the service worker: they go to the offscreen page that embeds us, as bytes.
  const hostChannel = EMBEDDED ? new MessageChannel() : null;
  if (hostChannel) {
    hostChannel.port1.onmessage = () => { inFlightSince = 0; };
    window.parent.postMessage('gh-guide-video', EXT_BASE.slice(0, -1), [hostChannel.port2]);
  }
})();
