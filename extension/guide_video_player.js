/*
 * Genshin Helper — Managed-Tab Pin Video Guide Streamer
 * Programmatically injected ONLY into the single Extension-managed background tab.
 * Streams bounded 480x270 JPEG frames (~15 FPS while playing, 0 FPS while paused)
 * with strict 1-in-flight backpressure, instant frame refresh on seek/pause/mute,
 * YouTube ad awareness (deferred ?t= seek), and zero audio leak on stop.
 */
(() => {
  'use strict';

  const PREV = window.__GH_GUIDE_VIDEO__;
  if (PREV && typeof PREV.destroy === 'function') {
    try { PREV.destroy(); } catch (e) {}
  }

  const CAPTURE_W = 480;
  const CAPTURE_H = 270;
  const JPEG_QUALITY = 0.72;
  const PLAY_INTERVAL_MS = 66; // ~15 FPS while actively playing
  const INFLIGHT_WATCHDOG_MS = 1500;
  const MAX_DATAURL_CHARS = 340000; // ~255 KiB decoded cap

  let active = false;
  let sessionId = 0;
  let pendingStartSecs = null;
  let appliedInitialSeek = false;
  let userPaused = false;
  let autoplayAttempts = 0;
  let forceNextFrame = false;
  let inFlight = false;
  let inFlightSince = 0;
  let lastSentTime = -1;
  let lastSentMetaKey = '';
  let lastMetaHeartbeatMs = 0;
  let tickTimer = null;
  let tickWorker = null;
  let workerBlobUrl = null;
  let boundVideo = null;
  let boundCleanup = null;
  let canvas = null;
  let ctx2d = null;
  let canvasTainted = false;

  function ensureCanvas() {
    if (!canvas) {
      canvas = document.createElement('canvas');
      canvas.width = CAPTURE_W;
      canvas.height = CAPTURE_H;
      ctx2d = canvas.getContext('2d', { alpha: false });
    }
    return Boolean(canvas && ctx2d);
  }

  function findPrimaryVideo() {
    const vids = document.querySelectorAll('video');
    let best = null;
    let bestScore = -1;
    for (let i = 0; i < vids.length; i++) {
      const v = vids[i];
      const area = (v.videoWidth || 0) * (v.videoHeight || 0);
      const ready = Number(v.readyState || 0);
      const score = (area > 0 ? 1000000 : 0) + area + ready * 1000;
      if (score > bestScore) {
        bestScore = score;
        best = v;
      }
    }
    return best;
  }

  function isYouTubeAdShowing() {
    if (!location.hostname.includes('youtube.com')) return false;
    const player = document.getElementById('movie_player') || document.querySelector('.html5-video-player');
    if (!player) return false;
    return player.classList.contains('ad-showing') || player.classList.contains('ad-interrupting');
  }

  function unbindVideoListeners() {
    if (typeof boundCleanup === 'function') {
      try { boundCleanup(); } catch (e) {}
    }
    boundCleanup = null;
    boundVideo = null;
  }

  function bindVideo(video) {
    if (!video || video === boundVideo) return;
    unbindVideoListeners();
    boundVideo = video;
    const onImmediateChange = () => {
      if (!active) return;
      forceNextFrame = true;
      captureTick();
    };
    const events = ['loadeddata', 'seeked', 'play', 'pause', 'volumechange'];
    for (const ev of events) {
      video.addEventListener(ev, onImmediateChange, { passive: true });
    }
    boundCleanup = () => {
      for (const ev of events) {
        try { video.removeEventListener(ev, onImmediateChange); } catch (e) {}
      }
    };
  }

  function sendFrameMessage(payload) {
    if (!active || !sessionId) return;
    inFlight = true;
    inFlightSince = Date.now();
    try {
      chrome.runtime.sendMessage(payload, () => {
        void (chrome.runtime && chrome.runtime.lastError);
        inFlight = false;
      });
    } catch (e) {
      inFlight = false;
    }
  }

  function tryApplyInitialStart(video, adShowing) {
    if (adShowing || appliedInitialSeek) return;
    if (pendingStartSecs === null || pendingStartSecs <= 0) {
      appliedInitialSeek = true;
      return;
    }
    if (video.readyState < 1) return;
    const dur = Number(video.duration);
    if (Number.isFinite(dur) && dur > 1 && pendingStartSecs >= dur - 0.5) {
      appliedInitialSeek = true;
      return;
    }
    if (Math.abs((video.currentTime || 0) - pendingStartSecs) > 2.0) {
      try { video.currentTime = pendingStartSecs; } catch (e) {}
    }
    appliedInitialSeek = true;
  }

  function captureTick() {
    if (!active || !sessionId) return;
    const now = Date.now();
    if (inFlight) {
      if (now - inFlightSince > INFLIGHT_WATCHDOG_MS) {
        inFlight = false;
      } else {
        return;
      }
    }

    const video = findPrimaryVideo();
    if (!video) {
      if (now - lastMetaHeartbeatMs >= 450) {
        lastMetaHeartbeatMs = now;
        sendFrameMessage({
          type: 'GH_GV_FRAME',
          sessionId,
          t: pendingStartSecs || 0,
          dur: 0,
          paused: false,
          muted: true,
          state: 'loading',
          dataUrl: ''
        });
      }
      return;
    }

    bindVideo(video);
    const adShowing = isYouTubeAdShowing();
    tryApplyInitialStart(video, adShowing);

    // Gently trigger muted autoplay once MSE attaches on SPA players (e.g. Bilibili),
    // never fighting an explicit user Pause.
    if (!userPaused && !adShowing && video.paused && video.readyState >= 2 && autoplayAttempts < 6) {
      autoplayAttempts += 1;
      try {
        video.muted = true;
        const p = video.play();
        if (p && typeof p.catch === 'function') p.catch(() => {});
      } catch (e) {}
    }

    const curTime = Number.isFinite(video.currentTime) ? video.currentTime : 0;
    const dur = Number.isFinite(video.duration) ? video.duration : 0;
    const paused = Boolean(video.paused || video.ended);
    const muted = Boolean(video.muted || video.volume === 0);

    if (adShowing) {
      const adKey = `ad:${Math.floor(curTime)}:${paused ? 1 : 0}:${muted ? 1 : 0}`;
      if (adKey !== lastSentMetaKey || now - lastMetaHeartbeatMs >= 500) {
        lastSentMetaKey = adKey;
        lastMetaHeartbeatMs = now;
        sendFrameMessage({
          type: 'GH_GV_FRAME',
          sessionId,
          t: curTime,
          dur,
          paused,
          muted,
          state: 'ad',
          dataUrl: ''
        });
      }
      return;
    }

    const hasPixels = video.readyState >= 2 && video.videoWidth > 0 && video.videoHeight > 0;
    if (!hasPixels) {
      if (now - lastMetaHeartbeatMs >= 450) {
        lastMetaHeartbeatMs = now;
        sendFrameMessage({
          type: 'GH_GV_FRAME',
          sessionId,
          t: curTime,
          dur,
          paused,
          muted,
          state: 'loading',
          dataUrl: ''
        });
      }
      return;
    }

    const stateTag = paused ? 'paused' : 'playing';
    const metaKey = `${stateTag}:${Math.floor(curTime)}:${Math.floor(dur)}:${muted ? 1 : 0}`;

    // Zero wasted CPU when paused or stalled: only encode when forceNextFrame or video advanced.
    if (!forceNextFrame) {
      if (paused) {
        if (metaKey !== lastSentMetaKey) {
          lastSentMetaKey = metaKey;
          sendFrameMessage({
            type: 'GH_GV_FRAME',
            sessionId,
            t: curTime,
            dur,
            paused,
            muted,
            state: stateTag,
            dataUrl: ''
          });
        }
        return;
      }
      if (Math.abs(curTime - lastSentTime) < 0.025 && metaKey === lastSentMetaKey) {
        return;
      }
    }

    let dataUrl = '';
    if (!canvasTainted && ensureCanvas()) {
      try {
        const vw = video.videoWidth;
        const vh = video.videoHeight;
        const fit = Math.min(CAPTURE_W / vw, CAPTURE_H / vh);
        const dw = Math.max(1, Math.round(vw * fit));
        const dh = Math.max(1, Math.round(vh * fit));
        const dx = Math.floor((CAPTURE_W - dw) / 2);
        const dy = Math.floor((CAPTURE_H - dh) / 2);
        if (dx > 0 || dy > 0) {
          ctx2d.fillStyle = '#0e1118';
          ctx2d.fillRect(0, 0, CAPTURE_W, CAPTURE_H);
        }
        ctx2d.drawImage(video, dx, dy, dw, dh);
        const encoded = canvas.toDataURL('image/jpeg', JPEG_QUALITY);
        if (typeof encoded === 'string' && encoded.startsWith('data:image/jpeg;base64,') && encoded.length <= MAX_DATAURL_CHARS) {
          dataUrl = encoded;
        }
      } catch (err) {
        if (err && err.name === 'SecurityError') {
          canvasTainted = true;
        }
      }
    }

    forceNextFrame = false;
    lastSentTime = curTime;
    lastSentMetaKey = metaKey;
    lastMetaHeartbeatMs = now;

    sendFrameMessage({
      type: 'GH_GV_FRAME',
      sessionId,
      t: curTime,
      dur,
      paused,
      muted,
      state: canvasTainted ? 'unavailable' : stateTag,
      dataUrl
    });
  }

  function stopPump() {
    if (tickTimer !== null) {
      clearInterval(tickTimer);
      tickTimer = null;
    }
    if (tickWorker) {
      try { tickWorker.terminate(); } catch (e) {}
      tickWorker = null;
    }
    if (workerBlobUrl) {
      try { URL.revokeObjectURL(workerBlobUrl); } catch (e) {}
      workerBlobUrl = null;
    }
  }

  function startPump() {
    stopPump();
    // Prefer an internal Blob Worker timer so hidden-tab 1s throttling does not drop FPS;
    // transparently falls back to setInterval when site CSP/TrustedTypes forbids blob workers.
    try {
      const src = `setInterval(() => postMessage(1), ${PLAY_INTERVAL_MS});`;
      const blob = new Blob([src], { type: 'application/javascript' });
      workerBlobUrl = URL.createObjectURL(blob);
      tickWorker = new Worker(workerBlobUrl);
      tickWorker.onmessage = () => captureTick();
      tickWorker.onerror = () => {
        stopPump();
        tickTimer = setInterval(captureTick, PLAY_INTERVAL_MS);
      };
      return;
    } catch (e) {
      stopPump();
    }
    tickTimer = setInterval(captureTick, PLAY_INTERVAL_MS);
  }

  function startSession(msg) {
    sessionId = Number(msg.sessionId) || 0;
    pendingStartSecs = typeof msg.startSecs === 'number' && Number.isFinite(msg.startSecs) && msg.startSecs >= 0
      ? msg.startSecs
      : null;
    appliedInitialSeek = false;
    userPaused = false;
    autoplayAttempts = 0;
    forceNextFrame = true;
    inFlight = false;
    lastSentTime = -1;
    lastSentMetaKey = '';
    lastMetaHeartbeatMs = 0;
    canvasTainted = false;
    active = sessionId > 0;

    const video = findPrimaryVideo();
    if (video) {
      bindVideo(video);
      if (msg.muted !== false) {
        try { video.muted = true; } catch (e) {}
      }
      if (!isYouTubeAdShowing() && pendingStartSecs !== null && video.readyState >= 1) {
        try { video.currentTime = pendingStartSecs; } catch (e) {}
        appliedInitialSeek = true;
      }
      try {
        const p = video.play();
        if (p && typeof p.catch === 'function') p.catch(() => {});
      } catch (e) {}
    }

    if (active) {
      startPump();
      captureTick();
    }
  }

  function stopSession(pauseAndMute) {
    active = false;
    sessionId = 0;
    inFlight = false;
    stopPump();
    if (pauseAndMute) {
      const video = boundVideo || findPrimaryVideo();
      if (video) {
        try { video.pause(); } catch (e) {}
        try { video.muted = true; } catch (e) {}
      }
    }
  }

  function handleControl(msg) {
    if (!msg || msg.type !== 'GH_GV_CTRL') return;
    const act = String(msg.action || '');
    if (act === 'start') {
      startSession(msg);
      return;
    }
    if (act === 'stop') {
      stopSession(true);
      return;
    }
    if (act === 'detach') {
      // User clicked Open External: stop streaming cleanly WITHOUT pausing or muting their video.
      stopSession(false);
      return;
    }
    if (!active || (msg.sessionId && Number(msg.sessionId) !== sessionId)) return;

    const video = boundVideo || findPrimaryVideo();
    if (!video) return;

    if (act === 'play_pause') {
      try {
        if (video.paused || video.ended) {
          userPaused = false;
          const p = video.play();
          if (p && typeof p.catch === 'function') p.catch(() => {});
        } else {
          userPaused = true;
          video.pause();
        }
      } catch (e) {}
      forceNextFrame = true;
      captureTick();
    } else if (act === 'toggle_mute') {
      try {
        video.muted = !video.muted;
        if (!video.muted && video.volume === 0) video.volume = 0.7;
      } catch (e) {}
      forceNextFrame = true;
      captureTick();
    } else if (act === 'seek_rel') {
      const delta = Number(msg.deltaSecs);
      if (Number.isFinite(delta)) {
        const cur = Number.isFinite(video.currentTime) ? video.currentTime : 0;
        const dur = Number.isFinite(video.duration) && video.duration > 0 ? video.duration : Infinity;
        try { video.currentTime = Math.max(0, Math.min(dur, cur + delta)); } catch (e) {}
        forceNextFrame = true;
        captureTick();
      }
    } else if (act === 'seek_abs') {
      const target = Number(msg.timeSecs);
      if (Number.isFinite(target) && target >= 0) {
        try { video.currentTime = target; } catch (e) {}
        forceNextFrame = true;
        captureTick();
      }
    }
  }

  function onRuntimeMessage(msg, _sender, sendResponse) {
    if (!msg || msg.type !== 'GH_GV_CTRL') return false;
    handleControl(msg);
    try { sendResponse({ ok: true }); } catch (e) {}
    return false;
  }

  chrome.runtime.onMessage.addListener(onRuntimeMessage);

  window.__GH_GUIDE_VIDEO__ = {
    destroy() {
      stopSession(true);
      unbindVideoListeners();
      try { chrome.runtime.onMessage.removeListener(onRuntimeMessage); } catch (e) {}
      canvas = null;
      ctx2d = null;
    }
  };
})();
