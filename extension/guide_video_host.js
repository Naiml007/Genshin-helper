/*
 * Genshin Helper — Unified Chromium offscreen host (and Firefox background-page iframe host):
 *   1. Pin Video Guide (`Alt+H`): embeds one allowlisted YouTube/Bilibili player iframe and posts
 *      frames to the desktop app.
 *   2. Video Follow-Play 60 FPS keep-alive: consumes a tiny `64x36 @ 1 FPS` `chrome.tabCapture`
 *      sink so Chromium exempts the mirrored YouTube/Bilibili popup window from occlusion
 *      throttling behind Borderless Fullscreen Genshin (`~0%` extra CPU).
 */
'use strict';

const API_BASE = 'http://127.0.0.1:8765';
const MAX_JPEG_BYTES = 262144;
const PLAYER_URL_RE = /^https:\/\/(player\.bilibili\.com\/player\.html|www\.youtube\.com\/embed\/[A-Za-z0-9_-]{11})\?[A-Za-z0-9_=&]+$/;

let frame = null;
let expectedOrigin = null;
let vfKeepAliveStream = null;
let vfKeepAliveVideo = null;

function clearGuideIframe() {
  if (frame) {
    try { frame.remove(); } catch (e) {}
    frame = null;
  }
  expectedOrigin = null;
}

function mountGuideIframe(url) {
  clearGuideIframe();
  if (!PLAYER_URL_RE.test(url)) return false;
  try {
    expectedOrigin = new URL(url).origin;
  } catch (e) {
    expectedOrigin = null;
    return false;
  }
  frame = document.createElement('iframe');
  frame.allow = 'autoplay; encrypted-media';
  frame.width = '640';
  frame.height = '360';
  frame.src = url;
  document.body.appendChild(frame);
  return true;
}

function stopVfKeepAliveStream() {
  if (vfKeepAliveStream) {
    try {
      for (const track of vfKeepAliveStream.getTracks()) track.stop();
    } catch (e) {}
    vfKeepAliveStream = null;
  }
  if (vfKeepAliveVideo) {
    try {
      vfKeepAliveVideo.pause();
      vfKeepAliveVideo.srcObject = null;
      vfKeepAliveVideo.remove();
    } catch (e) {}
    vfKeepAliveVideo = null;
  }
}

async function startVfKeepAliveStream(streamId) {
  stopVfKeepAliveStream();
  if (!streamId || !navigator.mediaDevices || typeof navigator.mediaDevices.getUserMedia !== 'function') {
    return { ok: false, error: 'unavailable' };
  }
  const stream = await navigator.mediaDevices.getUserMedia({
    audio: false,
    video: {
      mandatory: {
        chromeMediaSource: 'tab',
        chromeMediaSourceId: String(streamId),
        maxWidth: 64,
        maxHeight: 36,
        maxFrameRate: 1
      }
    }
  });
  vfKeepAliveStream = stream;
  const v = document.createElement('video');
  v.muted = true;
  v.playsInline = true;
  v.autoplay = true;
  v.style.width = '64px';
  v.style.height = '36px';
  v.srcObject = stream;
  document.body.appendChild(v);
  vfKeepAliveVideo = v;
  try { await v.play(); } catch (e) {}
  return { ok: true };
}

// Wait for load: chrome.offscreen.createDocument() resolves on it, and must not wait for the player.
window.addEventListener('load', () => {
  const hash = location.hash.slice(1);
  if (!hash || hash === 'vf_keepalive') return;
  const url = decodeURIComponent(hash);
  mountGuideIframe(url);
});

if (typeof chrome !== 'undefined' && chrome.runtime && chrome.runtime.onMessage) {
  chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
    if (!sender || sender.id !== chrome.runtime.id || sender.tab) return false;
    if (!msg || msg.target !== 'gh-offscreen') return false;
    if (msg.kind === 'GH_VF_KEEPALIVE_START') {
      startVfKeepAliveStream(msg.streamId)
        .then((res) => sendResponse(res))
        .catch((e) => sendResponse({ ok: false, error: String(e && e.message ? e.message : e) }));
      return true;
    }
    if (msg.kind === 'GH_VF_KEEPALIVE_STOP') {
      stopVfKeepAliveStream();
      sendResponse({ ok: true });
      return false;
    }
    if (msg.kind === 'GH_GV_LOAD_IFRAME') {
      const ok = mountGuideIframe(String(msg.url || ''));
      sendResponse({ ok });
      return false;
    }
    if (msg.kind === 'GH_GV_CLEAR_IFRAME') {
      clearGuideIframe();
      sendResponse({ ok: true });
      return false;
    }
    return false;
  });
}

async function postPicture(query, jpeg) {
  try {
    await fetch(`${API_BASE}/guide_video_frame?${new URLSearchParams(query)}`, {
      method: 'POST',
      headers: { 'Content-Type': 'image/jpeg' },
      body: jpeg,
      cache: 'no-store',
      credentials: 'omit', // own connection, never handed to another request of the extension
      signal: AbortSignal.timeout(3000)
    });
  } catch (e) {}
}

window.addEventListener('message', (ev) => {
  if (!frame || !expectedOrigin || ev.origin !== expectedOrigin || ev.source !== frame.contentWindow || ev.data !== 'gh-guide-video' || !ev.ports[0]) return;
  const port = ev.ports[0];
  const post = window.parent === window ? postPicture : window.parent.postGuideVideoFrame;
  port.onmessage = async ({ data }) => {
    if (!data || typeof data !== 'object') return;
    const jpeg = data.jpeg instanceof ArrayBuffer && data.jpeg.byteLength <= MAX_JPEG_BYTES ? data.jpeg : new ArrayBuffer(0);
    await post(String(data.query), jpeg);
    port.postMessage('ack');
  };
});
