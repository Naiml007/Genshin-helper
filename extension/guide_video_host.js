/*
 * Genshin Helper — Pin Video Guide host: Chromium's offscreen document, or on Firefox a frame in
 * the background page.
 * Embeds exactly one allowlisted player URL, passed by background.js in the location hash, and
 * hands the pictures from guide_video_player.js to the local desktop app.
 */
'use strict';

const API_BASE = 'http://127.0.0.1:8765';
const MAX_JPEG_BYTES = 262144;
const PLAYER_URL_RE = /^https:\/\/(player\.bilibili\.com\/player\.html|www\.youtube\.com\/embed\/[A-Za-z0-9_-]{11})\?[A-Za-z0-9_=&]+$/;

let frame = null;
let expectedOrigin = null;

// Wait for load: chrome.offscreen.createDocument() resolves on it, and must not wait for the player.
window.addEventListener('load', () => {
  const url = decodeURIComponent(location.hash.slice(1));
  if (!PLAYER_URL_RE.test(url)) return;
  try {
    expectedOrigin = new URL(url).origin;
  } catch (e) {
    expectedOrigin = null;
    return;
  }
  frame = document.createElement('iframe');
  frame.allow = 'autoplay; encrypted-media';
  frame.width = '640';
  frame.height = '360';
  frame.src = url;
  document.body.appendChild(frame);
});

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
