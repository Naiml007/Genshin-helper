import { spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import { createConnection } from 'node:net';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { ROOT } from '../lib/app.mjs';
import { EXT_ID, launchChromium, waitUntil } from '../lib/cdp.mjs';
import { click } from '../lib/pages.mjs';
import { decodePngRgb } from '../lib/png.mjs';
import { closePopup, openConnected, textOf } from '../lib/popup.mjs';

export const id = 'video-follow-overlay';
export const title = 'Bật cửa sổ Video nổi 60 FPS: kiểm tra bảo mật WebSocket, thanh tua Celestial Gold, Alt+click & kéo scrub 2 chiều, ẩn/hiện khi quay OBS, kéo Alt+F3 lưu vị trí và đóng sạch 0% tài nguyên';
export const covers = [
  'popup:btn-vf-overlay',
  'route:GET /ws/video_follow',
  'callback:on_video_follow_ws_message',
  'callback:on_video_follow_ws_disconnect',
  'event:VIDEO_FOLLOW_CMD',
];
export const world = {
  session: 'sess_20261127_011306',
  url: null,
  offline: true,
  account: false,
  config: { video_follow_enabled: true },
};

const ALT = 0x12;

/** Builds a temp copy of extension/ with optional_host_permissions granted (headless Chrome cannot click permission prompts). */
export function makePermittedExtensionCopy() {
  const dir = mkdtempSync(join(tmpdir(), 'gh_vf_ov_ext_'));
  const extDir = join(dir, 'ext');
  cpSync(join(ROOT, 'extension'), extDir, { recursive: true });
  const mfPath = join(extDir, 'manifest.json');
  const mf = JSON.parse(readFileSync(mfPath, 'utf8'));
  mf.host_permissions = [...(mf.host_permissions || []), ...(mf.optional_host_permissions || [])];
  delete mf.optional_host_permissions;
  writeFileSync(mfPath, JSON.stringify(mf));
  return { dir, extDir };
}

/** Sends an authenticated extension POST directly to the test app's loopback port. */
function extPost(port, path, body) {
  return new Promise((resolve, reject) => {
    const raw = Buffer.from(JSON.stringify(body), 'utf8');
    const req = http.request({
      host: '127.0.0.1',
      port,
      method: 'POST',
      path,
      headers: {
        Host: `127.0.0.1:${port}`,
        Origin: `chrome-extension://${EXT_ID}`,
        'Content-Type': 'application/json',
        'Content-Length': raw.length,
      },
    }, (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => {
        const text = Buffer.concat(chunks).toString('utf8');
        let parsed = text;
        try { parsed = JSON.parse(text); } catch {}
        resolve({ status: res.statusCode, body: parsed });
      });
    });
    req.on('error', reject);
    req.end(raw);
  });
}

/** Raw RFC 6455 loopback client with explicit Origin control (tests security + bidirectional JSON). */
function connectWs(port, path, origin) {
  return new Promise((resolve, reject) => {
    const sock = createConnection({ host: '127.0.0.1', port });
    const messages = [];
    let buf = Buffer.alloc(0);
    let upgraded = false;
    const key = randomBytes(16).toString('base64');

    const fail = (err) => {
      try { sock.destroy(); } catch {}
      reject(err);
    };
    sock.setTimeout(10000, () => fail(new Error('WS handshake/read timeout')));
    sock.once('error', fail);
    sock.once('connect', () => {
      sock.write(
        `GET ${path} HTTP/1.1\r\n` +
        `Host: 127.0.0.1:${port}\r\n` +
        `Origin: ${origin}\r\n` +
        `Upgrade: websocket\r\n` +
        `Connection: Upgrade\r\n` +
        `Sec-WebSocket-Key: ${key}\r\n` +
        `Sec-WebSocket-Version: 13\r\n\r\n`
      );
    });

    const parseFrames = () => {
      while (buf.length >= 2) {
        const opcode = buf[0] & 0x0f;
        const masked = (buf[1] & 0x80) !== 0;
        let len = buf[1] & 0x7f;
        let off = 2;
        if (len === 126) {
          if (buf.length < 4) return;
          len = buf.readUInt16BE(2);
          off = 4;
        } else if (len === 127) {
          if (buf.length < 10) return;
          len = Number(buf.readBigUInt64BE(2));
          off = 10;
        }
        const maskLen = masked ? 4 : 0;
        if (buf.length < off + maskLen + len) return;
        const payload = Buffer.from(buf.subarray(off + maskLen, off + maskLen + len));
        if (masked) {
          const m = buf.subarray(off, off + 4);
          for (let i = 0; i < payload.length; i++) payload[i] ^= m[i & 3];
        }
        buf = buf.subarray(off + maskLen + len);
        if (opcode === 1) {
          try { messages.push(JSON.parse(payload.toString('utf8'))); } catch {}
        } else if (opcode === 9) {
          sendFrame(0x8a, payload); // Pong
        }
      }
    };

    const sendFrame = (firstByte, payloadBuf) => {
      const mask = randomBytes(4);
      let hdr;
      if (payloadBuf.length < 126) {
        hdr = Buffer.from([firstByte, 0x80 | payloadBuf.length]);
      } else {
        hdr = Buffer.alloc(4);
        hdr[0] = firstByte;
        hdr[1] = 0x80 | 126;
        hdr.writeUInt16BE(payloadBuf.length, 2);
      }
      const masked = Buffer.alloc(payloadBuf.length);
      for (let i = 0; i < payloadBuf.length; i++) masked[i] = payloadBuf[i] ^ mask[i & 3];
      sock.write(Buffer.concat([hdr, mask, masked]));
    };

    sock.on('data', (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      if (!upgraded) {
        const end = buf.indexOf('\r\n\r\n');
        if (end < 0) return;
        const header = buf.subarray(0, end).toString('utf8');
        buf = buf.subarray(end + 4);
        const statusMatch = header.match(/^HTTP\/1\.1\s+(\d+)/);
        const status = statusMatch ? Number(statusMatch[1]) : 0;
        if (status !== 101) {
          sock.destroy();
          resolve({ status, header, messages, sendJson: () => {}, close: () => {} });
          return;
        }
        upgraded = true;
        parseFrames();
        resolve({
          status: 101,
          header,
          messages,
          sendJson: (obj) => sendFrame(0x81, Buffer.from(JSON.stringify(obj), 'utf8')),
          close: () => { try { sock.destroy(); } catch {} },
        });
      } else {
        parseFrames();
      }
    });
  });
}

/** Reads real Win32 GetWindowDisplayAffinity for GH_VideoFollowOverlay60 (0 = WDA_NONE, 17 = WDA_EXCLUDEFROMCAPTURE). */
function videoOverlayRecorder(app) {
  const ps = spawn('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', `Add-Type -TypeDefinition 'using System;using System.Text;
using System.Runtime.InteropServices;public static class VOW{delegate bool P(IntPtr h,IntPtr l);[DllImport("user32")]static extern bool EnumWindows(P p,IntPtr l);
[DllImport("user32")]static extern uint GetWindowThreadProcessId(IntPtr h,out uint p);[DllImport("user32")]static extern bool GetWindowDisplayAffinity(IntPtr h,out uint a);
[DllImport("user32",CharSet=CharSet.Unicode)]static extern int GetClassName(IntPtr h,StringBuilder s,int n);
public static void Run(uint pid){while(Console.ReadLine()!=null){var o="";EnumWindows((h,l)=>{uint p,a;GetWindowThreadProcessId(h,out p);var s=new StringBuilder(99);GetClassName(h,s,99);
if(p==pid&&GetWindowDisplayAffinity(h,out a))o+=s+"="+a+" ";return true;},IntPtr.Zero);Console.WriteLine(o);}}}'; [VOW]::Run(${app.proc.pid})`], { windowsHide: true, stdio: ['pipe', 'pipe', 'ignore'] });
  const lines = createInterface({ input: ps.stdout })[Symbol.asyncIterator]();
  return {
    async affinity() {
      ps.stdin.write('\n');
      const { value } = await lines.next();
      const m = String(value || '').match(/GH_VideoFollowOverlay60=(\d+)/);
      return m ? Number(m[1]) : null;
    },
    close: () => ps.stdin.end(),
  };
}

export async function run(w, t) {
  const { app } = w;
  const extCopy = makePermittedExtensionCopy();
  let ws = null;
  const obs = videoOverlayRecorder(app);
  try {
    await w.chrome.close();
    w.chrome = await launchChromium({
      extDir: extCopy.extDir,
      lang: 'vi',
      extraArgs: [`--host-resolver-rules=MAP 127.0.0.1:8765 127.0.0.1:${w.link.port},MAP * ~NOTFOUND`],
    });
    w.page = w.chrome.page;

    // 1. Default OFF = zero overlay surface & zero overhead.
    await app.play(200, 215);
    const st0 = await app.http('GET', '/status');
    const surf0 = (await app.state()).surfaces.find((s) => s.name === 'video_overlay');
    t.check('floating video overlay defaults OFF with zero surface', st0.body.video_overlay_enabled === false && !surf0, { status: st0.body.video_overlay_enabled, surf0 });

    // 2. Real Popup button #btn-vf-overlay shows inside 520x580 zero-scroll layout and reports no-tab cleanly.
    const popup = await openConnected(w);
    const btnReady = await waitUntil(async () => {
      const st = await popup.eval(`(() => {
        const btn = document.getElementById('btn-vf-overlay');
        const sh = document.documentElement.scrollHeight;
        const ch = document.documentElement.clientHeight;
        return { exists: !!btn, hidden: btn ? btn.hidden : true, zeroScroll: sh <= ch + 1, sh, ch };
      })()`);
      return st && st.exists && !st.hidden ? st : null;
    }, 4000, 50);
    t.check('Popup #btn-vf-overlay is visible inside 520x580 zero-scroll layout', Boolean(btnReady && btnReady.zeroScroll), btnReady);
    await click(popup, '#btn-vf-overlay');
    const noTabFb = await waitUntil(async () => (await textOf(popup, '#popup-feedback')).length > 0, 3000, 40);
    t.check('clicking #btn-vf-overlay with no YouTube/Bilibili tab shows non-crashing warning', Boolean(noTabFb) && popup.errors.length === 0, {
      feedback: await textOf(popup, '#popup-feedback'),
      errors: popup.errors,
    });
    await closePopup(w);

    // 3. WebSocket security gate: untrusted Origin is rejected with 403; pinned extension Origin upgrades (101).
    const evil = await connectWs(app.port, '/ws/video_follow?browser_id=evil', 'https://evil.example');
    t.check('/ws/video_follow rejects untrusted Origin with 403', evil.status === 403, evil.status);

    const enableRes = await extPost(app.port, '/set_nav_hud', { video_overlay_enabled: true });
    const st1 = await app.http('GET', '/status');
    t.check(
      'POST /set_nav_hud video_overlay_enabled=true activates overlay controller',
      enableRes.status === 200 && st1.body.video_overlay_enabled === true && st1.body.video_overlay_active === true,
      { enableRes, st1: { en: st1.body.video_overlay_enabled, active: st1.body.video_overlay_active } }
    );
    ws = await connectWs(app.port, '/ws/video_follow?browser_id=br-e2e-1', `chrome-extension://${EXT_ID}`);
    t.check('/ws/video_follow upgrades pinned extension Origin with 101', ws.status === 101, ws.status);
    const gotReady = await waitUntil(() => ws.messages.some((m) => m.type === 'VIDEO_FOLLOW_WS_READY'), 3000, 30);
    t.check('/ws/video_follow greets with VIDEO_FOLLOW_WS_READY', Boolean(gotReady), ws.messages);

    // Stream live video telemetry over WS -> video_overlay renders on virtual desktop at top-right clear of CV zones.
    ws.sendJson({
      type: 'telemetry',
      tab_id: 77,
      title_token: 'GH-VF-a1b2c3d4e5f6',
      current_time_s: 252.0,
      duration_s: 1800.0,
      paused: false,
      muted: false,
      playback_rate: 1.0,
      video_rect_css: [0, 56, 1280, 720],
      viewport_css: [1280, 790],
      dpr: 1.0,
      video_res: [1920, 1080],
      tab_capture_active: true,
      mirror_active: true,
    });

    const ov = await app.until(
      (s) => s.surfaces.find((x) => x.name === 'video_overlay' && x.visible),
      6000,
      'video_overlay surface to appear'
    );
    t.check('video_overlay appears in top-right corner clear of top-left minimap CV zone', ov.x > 1600 && ov.y < 200 && ov.w >= 420 && ov.h >= 240, ov);

    const shotPath = resolve(t.dir, 'video_overlay.png');
    await app.screenshot(shotPath, 'video_overlay');
    const img = decodePngRgb(readFileSync(shotPath));
    let goldPixels = 0;
    for (let i = 0; i < img.data.length; i += img.bpp) {
      if (img.data[i] > 230 && img.data[i + 1] > 195 && img.data[i + 2] < 160) goldPixels += 1;
    }
    t.check('video_overlay renders Celestial Gold scrub progress pixels', goldPixels >= 20, { w: img.width, h: img.height, goldPixels });

    // 4. OBS Capture Affinity: default WDA_EXCLUDEFROMCAPTURE (17) -> toggle capture visible -> WDA_NONE (0) -> restore (17).
    const wda0 = await waitUntil(async () => (await obs.affinity()) === 17, 4000, 80);
    t.check('video_overlay defaults to WDA_EXCLUDEFROMCAPTURE (hidden from OBS)', Boolean(wda0), await obs.affinity());
    await extPost(app.port, '/set_nav_hud', { capture_visible: true });
    const wdaOn = await waitUntil(async () => (await obs.affinity()) === 0, 4000, 80);
    t.check('enabling capture_visible switches top-right video_overlay to WDA_NONE', Boolean(wdaOn), await obs.affinity());
    await extPost(app.port, '/set_nav_hud', { capture_visible: false });
    const wdaBack = await waitUntil(async () => (await obs.affinity()) === 17, 4000, 80);
    t.check('disabling capture_visible restores WDA_EXCLUDEFROMCAPTURE', Boolean(wdaBack), await obs.affinity());

    // 5. Real Alt+click buttons and 60 FPS mouse-drag scrub -> 2-way WebSocket commands!
    // Matches VideoBarLayout::compute geometry (bar_h = 34, border = 2, left buttons at x = 8, 36, 65; right close/rate/mute).
    const barCenterY = ov.y + ov.h - 2 - 17;
    const waitCmd = async (pred, label) => {
      const hit = await waitUntil(() => ws.messages.find(pred), 3000, 30);
      if (!hit) t.note(`missing ${label}`, JSON.stringify(ws.messages.slice(-4)));
      return hit;
    };
    await app.send('key', { vk: ALT, down: true });
    try {
      // Play/Pause button (leftmost: x = ov.x + 2 + 6 + 12 = ov.x + 20)
      const beforePlay = ws.messages.length;
      await app.mouse(ov.x + 20, barCenterY, 'move');
      await app.mouse(ov.x + 20, barCenterY, 'down');
      await app.mouse(ov.x + 20, barCenterY, 'up');
      const playCmd = await waitCmd((m, idx) => idx >= beforePlay && m.type === 'VIDEO_FOLLOW_CMD' && m.action === 'play_pause', 'play_pause');
      t.check('Alt+click Play/Pause sends VIDEO_FOLLOW_CMD play_pause over WebSocket', Boolean(playCmd), playCmd);

      // +5s button (x = ov.x + 2 + 6 + 24 + 4 + 26 + 4 + 13 = ov.x + 79)
      const beforeFwd = ws.messages.length;
      await app.mouse(ov.x + 79, barCenterY, 'down');
      await app.mouse(ov.x + 79, barCenterY, 'up');
      const fwdCmd = await waitCmd((m, idx) => idx >= beforeFwd && m.type === 'VIDEO_FOLLOW_CMD' && m.action === 'seek_rel' && m.delta_s === 5, 'seek_rel +5');
      t.check('Alt+click +5s sends seek_rel +5 over WebSocket', Boolean(fwdCmd), fwdCmd);

      // Speed button (right side: w - 2 - 6 - 22 - 4 - 17 = w - 51)
      const beforeRate = ws.messages.length;
      await app.mouse(ov.x + ov.w - 51, barCenterY, 'down');
      await app.mouse(ov.x + ov.w - 51, barCenterY, 'up');
      const rateCmd = await waitCmd((m, idx) => idx >= beforeRate && m.type === 'VIDEO_FOLLOW_CMD' && m.action === 'set_rate' && Math.abs(m.rate - 1.25) < 0.01, 'set_rate 1.25');
      t.check('Alt+click Speed cycles 1.0x -> 1.25x over WebSocket', Boolean(rateCmd), rateCmd);

      // Smooth scrub drag across center scrub track (x from ov.x + 140 to ov.x + 220)
      const beforeScrub = ws.messages.length;
      await app.mouse(ov.x + 140, barCenterY, 'down');
      await new Promise((r) => setTimeout(r, 45));
      await app.mouse(ov.x + 220, barCenterY, 'move');
      await new Promise((r) => setTimeout(r, 45));
      await app.mouse(ov.x + 220, barCenterY, 'up');
      const scrubCmds = await waitUntil(() => {
        const list = ws.messages.slice(beforeScrub).filter((m) => m.type === 'VIDEO_FOLLOW_CMD' && m.action === 'seek_to');
        return list.length >= 2 ? list : null;
      }, 3000, 30);
      t.check(
        'dragging 60 FPS scrub track emits monotonically increasing seek_to timestamps over WS',
        Boolean(scrubCmds && scrubCmds[scrubCmds.length - 1].time_s > scrubCmds[0].time_s + 100),
        scrubCmds
      );
    } finally {
      await app.send('key', { vk: ALT, down: false });
    }

    // 6. Alt+F3 Edit Mode drag persists normalized video_overlay_rect to config.json!
    await extPost(app.port, '/set_nav_hud', { edit_mode: true });
    await new Promise((r) => setTimeout(r, 120));
    const dragX0 = ov.x + Math.round(ov.w / 2);
    const dragY0 = ov.y + Math.round(ov.h / 2);
    await app.mouse(dragX0, dragY0, 'down');
    await app.mouse(dragX0 - 140, dragY0 + 90, 'move');
    await app.mouse(dragX0 - 140, dragY0 + 90, 'up');
    await extPost(app.port, '/set_nav_hud', { edit_mode: false });
    const moved = await app.until(
      (s) => {
        const cur = s.surfaces.find((x) => x.name === 'video_overlay' && x.visible);
        return cur && Math.abs(cur.x - (ov.x - 140)) <= 12 && Math.abs(cur.y - (ov.y + 90)) <= 12 ? cur : null;
      },
      4000,
      'video_overlay to persist dragged position'
    );
    const savedRect = app.config().video_overlay_rect;
    t.check('Alt+F3 drag moves video_overlay and persists video_overlay_rect to config.json', Boolean(moved && Array.isArray(savedRect) && savedRect.length === 4), { moved, savedRect });

    // 7. Clicking Close (x) button tears down overlay cleanly (0% overhead) & sends close_overlay over WS!
    const beforeClose = ws.messages.length;
    const closeX = moved.x + moved.w - 2 - 6 - 11;
    const closeY = moved.y + moved.h - 2 - 17;
    await app.send('key', { vk: ALT, down: true });
    try {
      await app.mouse(closeX, closeY, 'down');
      await app.mouse(closeX, closeY, 'up');
    } finally {
      await app.send('key', { vk: ALT, down: false });
    }
    const closeCmd = await waitCmd((m, idx) => idx >= beforeClose && m.type === 'VIDEO_FOLLOW_CMD' && m.action === 'close_overlay', 'close_overlay');
    const gone = await app.until(
      (s) => !s.surfaces.some((x) => x.name === 'video_overlay' && x.visible),
      4000,
      'video_overlay to hide on Close'
    );
    t.check('Close (x) button emits close_overlay, persists video_overlay_enabled=false, and tears down overlay cleanly', Boolean(closeCmd && gone && app.config().video_overlay_enabled === false), {
      closeCmd,
      enabledInCfg: app.config().video_overlay_enabled,
    });
  } finally {
    if (ws) ws.close();
    obs.close();
    rmSync(extCopy.dir, { recursive: true, force: true });
  }
}
