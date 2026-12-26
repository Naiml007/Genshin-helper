// Shared steps of the journeys about hotkeys: pins switched on by hand, the target as the web map and
// the game show it, and pictures of the overlays compared by pixels.
import { spawn } from 'node:child_process';
import { readFile } from 'node:fs/promises';
import { basename, resolve } from 'node:path';
import { promisify } from 'node:util';
import { inflate } from 'node:zlib';
import { App, PATHS, plain } from './app.mjs';
import { waitUntil } from './cdp.mjs';
import { click, untilPage } from './pages.mjs';
import { untilLeadsTo, walk } from './routes.mjs';

/** Common chests around the Snezhnaya walk (recording 011306, frames 97-450), from HoYoLAB's public pin list. */
export const CHESTS = {
  shipment: { id: '106870', lat: -7201.7, lng: -5118.8 }, // 16 m from frame 110; "Hidden behind the batch of shipments."
  containers: { id: '106902', lat: -7247, lng: -5110.8 }, // 13 m from frame 171; "Hiding behind containers"
};

/**
 * Marks the pin the HUD leads to. A pin more than 25 m away needs a second press, which the app only
 * takes once a person could have read the question (0.5 s).
 */
export async function pressMark(app, metres) {
  const at = Date.now();
  await app.press('alt+f');
  if (metres <= 25 || !await untilReads(app, 'nav_hud', 'lần nữa để vẫn ghim', 1500)) return;
  await waitUntil(() => Date.now() - at >= 550, 1000, 30);
  await app.press('alt+f');
}

export const metresTo = (at, pin) => Math.hypot(at.lat - pin.lat, at.lng - pin.lng);

/** Largest share (0..1) of `expected` found in one place of an OCR text: OCR swaps single letters of Vietnamese words. */
export function likeness(seen, expected) {
  const a = plain(expected).replaceAll(' ', ''), b = plain(seen).replaceAll(' ', '');
  let row = new Array(b.length + 1).fill(0); // a match may start anywhere in `seen`
  for (let i = 1; i <= a.length; i++) {
    const next = [i];
    for (let j = 1; j <= b.length; j++) next[j] = Math.min(row[j] + 1, next[j - 1] + 1, row[j - 1] + (a[i - 1] === b[j - 1] ? 0 : 1));
    row = next;
  }
  return 1 - Math.min(...row) / a.length;
}

/** Waits until an overlay reads like `expected`; false when it does not in time. */
export function untilReads(app, surface, expected, timeoutMs = 2500) {
  return waitUntil(async () => likeness(await app.read(surface), expected) >= 0.7, timeoutMs, 40);
}

/** Switches a pin type on in the filter panel of the web map, as the player does with the mouse. */
export async function showPins(w, name) {
  const findItem = `[...document.querySelectorAll('.filter-item')].find((e) => e.textContent.includes(${JSON.stringify(name)}))`;
  // HoYoLAB's mist overlay fades over ~1.5 s and async sections shift the filter sidebar by ~400 px
  // during boot; wait until the mist is gone and the target item sits still before clicking it.
  let prev = '';
  await waitUntil(async () => {
    const now = await w.page.eval(`(() => {
      const mist = document.querySelector('.map-loading');
      if (mist && getComputedStyle(mist).display !== 'none') return null;
      const e = ${findItem};
      if (!e) return null;
      const r0 = e.getBoundingClientRect();
      if (r0.top < 140 || r0.bottom > innerHeight - 100) e.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
      const r = e.getBoundingClientRect();
      const sc = document.querySelector('.filter-panel__body-right');
      return [sc ? sc.scrollHeight : 0, Math.round(r.x), Math.round(r.y)].join();
    })()`);
    const settled = Boolean(now && now === prev);
    prev = now || '';
    return settled;
  }, 15000, 80);
  await click(w.page, '.filter-item', { text: name, timeoutMs: 8000 });
  // Toggling 1,400+ chests blocks HoYoLAB's main thread (~0.4 s idle, several seconds under load).
  await untilPage(w.page, `[...document.querySelectorAll('.filter-item--selected')].some((e) => e.textContent.includes(${JSON.stringify(name)}))`, 8000, `the ${name} filter switched on`);
}

/** Zooms the web map with the wheel over a free spot of the map until one metre is at least 2 px. */
export async function zoomIn(w) {
  const zoom = () => w.page.eval('window.__GH_BRIDGE__.getContext().map.getZoom()');
  for (let i = 0; i < 12 && await zoom() < 1; i++) {
    const before = await zoom();
    const { marker } = await w.web();
    await w.page.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: marker.x, y: marker.y, deltaX: 0, deltaY: -240 });
    await waitUntil(async () => await zoom() > before, 1500, 50);
  }
  if (await zoom() < 1) throw new Error('the web map does not zoom in with the wheel');
}

/** The target marker on the web map: which pin, locked or not, and how far it is drawn from that pin. */
export function reticle(w, pin) {
  return w.page.eval(`(() => {
    const e = document.querySelector('.gh-target-reticle-wrap');
    if (!e) return null;
    const pill = document.querySelector('.gh-lock-pill-name');
    const r = e.getBoundingClientRect(), map = window.__GH_BRIDGE__.getContext().map;
    const box = map.getContainer().getBoundingClientRect(), p = map.latLngToContainerPoint([${pin.lat}, ${pin.lng}]);
    return { id: e.dataset.targetId, locked: e.classList.contains('is-locked'), pill: pill && pill.textContent,
      off: Math.hypot(r.x + r.width / 2 - box.x - p.x, r.y + r.height / 2 - box.y - p.y) };
  })()`);
}

/** Waits until the web map marks `pin` as the target. The marker sits on the pin's picture, above its point. */
export async function untilTargeted(w, pin, locked, timeoutMs = 5000) {
  let last = null;
  const ok = await waitUntil(async () => {
    last = await reticle(w, pin);
    return last && last.id === pin.id && last.locked === locked && last.off < 40;
  }, timeoutMs, 60);
  if (!ok) throw new Error(`the web map does not show pin ${pin.id} as the ${locked ? 'locked ' : ''}target within ${timeoutMs} ms; it shows ${JSON.stringify(last)}`);
  return last;
}

/** Picture of one overlay (or of the whole game screen) as RGB bytes. */
export async function picture(w, dir, surface) {
  const path = resolve(dir, `${surface || 'game'}_pixels.png`);
  await w.app.screenshot(path, surface);
  return decode(path);
}

/** Picture of a part of the web page, centred on a page position. */
export async function webPicture(w, x, y, size) {
  const { data } = await w.page.send('Page.captureScreenshot', { format: 'png', clip: { x: x - size / 2, y: y - size / 2, width: size, height: size, scale: 1 } });
  return decode('pipe:0', Buffer.from(data, 'base64'));
}

const inflateAsync = promisify(inflate);

function decodeFfmpeg(source, input) {
  return new Promise((res, rej) => {
    const child = spawn(PATHS.ffmpeg, ['-v', 'error', '-i', source, '-f', 'rawvideo', '-pix_fmt', 'rgb24', 'pipe:1'], { windowsHide: true });
    const out = [];
    const err = [];
    child.stdout.on('data', (c) => out.push(c));
    child.stderr.on('data', (c) => err.push(c));
    child.on('error', rej);
    child.on('close', (code) => {
      if (code !== 0) return rej(new Error(`cannot read the picture ${source}: ${Buffer.concat(err).toString('utf8').trim() || `exit ${code}`}`));
      res(Buffer.concat(out));
    });
    child.stdin.on('error', (e) => { if (e.code !== 'EPIPE') rej(e); });
    child.stdin.end(input);
  });
}

async function decode(source, input) {
  const png = input || await readFile(source);
  const isPng = png.length >= 33 && png.readUInt32BE(0) === 0x89504e47 && png.readUInt32BE(4) === 0x0d0a1a0a;
  const width = isPng ? png.readUInt32BE(16) : 0;
  const height = isPng ? png.readUInt32BE(20) : 0;
  const bitDepth = isPng ? png[24] : 0;
  const colorType = isPng ? png[25] : 0;
  const simpleRgb = isPng && bitDepth === 8 && (colorType === 2 || colorType === 6) && png[26] === 0 && png[27] === 0 && png[28] === 0;
  if (simpleRgb) {
    const idats = [];
    let off = 8;
    while (off + 8 <= png.length) {
      const len = png.readUInt32BE(off);
      const type = png.toString('ascii', off + 4, off + 8);
      if (type === 'IDAT') idats.push(png.subarray(off + 8, off + 8 + len));
      if (type === 'IEND') break;
      off += 12 + len;
    }
    const raw = await inflateAsync(idats.length === 1 ? idats[0] : Buffer.concat(idats));
    const bpp = colorType === 6 ? 4 : 3;
    const stride = width * bpp;
    if (raw.length !== height * (stride + 1)) throw new Error(`cannot read the picture ${source}: unexpected PNG data length`);
    const work = Buffer.allocUnsafe(height * stride);
    for (let y = 0; y < height; y++) {
      const filter = raw[y * (stride + 1)];
      const src = y * (stride + 1) + 1;
      const dst = y * stride;
      if (filter === 0) {
        raw.copy(work, dst, src, src + stride);
      } else if (filter === 1) {
        for (let x = 0; x < stride; x++) work[dst + x] = (raw[src + x] + (x >= bpp ? work[dst + x - bpp] : 0)) & 0xff;
      } else if (filter === 2) {
        for (let x = 0; x < stride; x++) work[dst + x] = (raw[src + x] + (y > 0 ? work[dst - stride + x] : 0)) & 0xff;
      } else if (filter === 3) {
        for (let x = 0; x < stride; x++) {
          const a = x >= bpp ? work[dst + x - bpp] : 0;
          const b = y > 0 ? work[dst - stride + x] : 0;
          work[dst + x] = (raw[src + x] + ((a + b) >> 1)) & 0xff;
        }
      } else if (filter === 4) {
        for (let x = 0; x < stride; x++) {
          const a = x >= bpp ? work[dst + x - bpp] : 0;
          const b = y > 0 ? work[dst - stride + x] : 0;
          const c = (x >= bpp && y > 0) ? work[dst - stride + x - bpp] : 0;
          const p = a + b - c;
          const pa = Math.abs(p - a), pb = Math.abs(p - b), pc = Math.abs(p - c);
          const pr = (pa <= pb && pa <= pc) ? a : (pb <= pc ? b : c);
          work[dst + x] = (raw[src + x] + pr) & 0xff;
        }
      } else {
        throw new Error(`cannot read the picture ${source}: unsupported PNG filter ${filter}`);
      }
    }
    if (bpp === 3) return { width, height, data: work };
    const data = Buffer.allocUnsafe(width * height * 3);
    for (let s = 0, d = 0; s < work.length; s += 4, d += 3) {
      data[d] = work[s];
      data[d + 1] = work[s + 1];
      data[d + 2] = work[s + 2];
    }
    return { width, height, data };
  }
  const data = await decodeFfmpeg(source, input);
  if (!isPng || data.length !== width * height * 3) throw new Error(`cannot read the picture ${source}`);
  return { width, height, data };
}

/** Share (0..1) of pixels that clearly differ between two pictures of the same size. */
export function difference(a, b) {
  if (a.width !== b.width || a.height !== b.height) return 1;
  let n = 0;
  for (let i = 0; i < a.data.length; i += 3) {
    if (Math.abs(a.data[i] - b.data[i]) + Math.abs(a.data[i + 1] - b.data[i + 1]) + Math.abs(a.data[i + 2] - b.data[i + 2]) > 60) n++;
  }
  return n / (a.width * a.height);
}

// Horizontal centre and radius of the compass at the left of the Mini-HUD, at size 100 % on 1440p.
// Its vertical centre moves down when a second header line (hint or flash) makes the pill taller.
const COMPASS = { x: 37, r: 22 };

/**
 * Where the compass of the Mini-HUD points, in degrees clockwise from straight ahead, read from its
 * pixels: near a pin it is a white-rimmed dot around the player, farther away a dart.
 */
export async function compass(w, dir) {
  const { width, height, data } = await picture(w, dir, 'nav_hud');
  // Find the header pill height: the first all-black transparent gap row below the pill, else full height.
  let pillH = height;
  for (let y = 48; y < Math.min(height, 140); y++) {
    let dark = true;
    for (let x = 20; x < width - 20; x += 4) {
      const i = (y * width + x) * 3;
      if (data[i] > 10 || data[i + 1] > 10 || data[i + 2] > 10) { dark = false; break; }
    }
    if (dark) { pillH = y; break; }
  }
  const cy = Math.round(pillH / 2);
  const bright = [];
  const white = [];
  for (let y = -COMPASS.r; y <= COMPASS.r; y++) {
    for (let x = -COMPASS.r; x <= COMPASS.r; x++) {
      if (Math.hypot(x, y) > COMPASS.r) continue;
      const i = ((cy + y) * width + COMPASS.x + x) * 3;
      const [r, g, b] = [data[i], data[i + 1], data[i + 2]];
      if (r > 160 && g > 130 && Math.hypot(x, y) < 18) bright.push([x, y]);
      if (r > 245 && g > 245 && b > 245) white.push([x, y]);
    }
  }
  const mean = (pts) => pts.reduce(([a, b], [x, y]) => [a + x / pts.length, b + y / pts.length], [0, 0]);
  const angle = ([x, y]) => (Math.atan2(x, -y) * 180 / Math.PI + 360) % 360;
  const dist = (p, q) => Math.hypot(p[0] - q[0], p[1] - q[1]);
  const farthest = (from) => bright.reduce((best, p) => (from(p) > from(best) ? p : best));
  const dot = mean(white);
  // The dot is a ring of white well away from the middle; the dart covers the middle.
  if (Math.hypot(...dot) > 8) return { shape: 'dot', degrees: angle(dot) };
  if (!bright.length) throw new Error('the compass of the Mini-HUD is empty');
  const a = farthest((p) => dist(p, mean(bright)));
  const b = farthest((p) => dist(p, a));
  const c = farthest((p) => Math.abs((b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])));
  // The dart is long and narrow: its tip is the corner opposite the shortest side.
  const [tip, left, right] = [[a, b, c], [b, a, c], [c, a, b]].sort((s, t) => dist(s[1], s[2]) - dist(t[1], t[2]))[0];
  const back = mean([left, right]);
  return { shape: 'dart', degrees: angle([tip[0] - back[0], tip[1] - back[1]]) };
}

/** Same angle computed from the web map: where the pin lies as seen from the player, relative to the camera. */
export const bearing = (player, pin) => (Math.atan2(pin.lng - player.lng, player.lat - pin.lat) * 180 / Math.PI - player.camera_heading + 720) % 360;

export const turn = (a, b) => Math.abs(((a - b + 540) % 360) - 180);

/**
 * Walks the stretch until the web map shows the player. A walk that ends before the page listens
 * leaves the map without an arrow (reported fault: it only comes with the next move), so walk again.
 */
export async function walkIntoView(w, from, to) {
  await waitUntil(() => w.link.requests('/poll').some((e) => e.status === 200), 15000, 50);
  for (let i = 0; i < 6; i++) {
    await walk(w.app, from, to);
    if (await waitUntil(async () => (await w.web()).player, 2500, 60)) return;
  }
  throw new Error(`the web map shows no player after walking frames ${from}-${to} six times`);
}

/**
 * The player stands 16 m from the shipment chest (frame 110) with common chests switched on, and the
 * HUD leads to it. Returns false when the HUD needed another step to notice the filter (reported
 * fault: pins that appear on the page more than 0.2 s after the click are only sent with the next move).
 */
export async function startAtChests(w) {
  await walkIntoView(w, 97, 110);
  await showPins(w, 'Rương Thường');
  const leads = (ms = 3000) => untilLeadsTo(w.app, '', ms).then(() => true, () => false);
  if (await leads(3000)) return true;
  await walk(w.app, 97, 110);
  if (!await leads(6000)) throw new Error('the HUD shows no chest though the filter is on');
  return false;
}

/** Part of a picture. */
export function crop(pic, x, y, width, height) {
  const data = Buffer.alloc(width * height * 3);
  for (let row = 0; row < height; row++) pic.data.copy(data, row * width * 3, ((y + row) * pic.width + x) * 3, ((y + row) * pic.width + x + width) * 3);
  return { width, height, data };
}

/** The photo on the open guide card (Mini-HUD at 100 %), or null when that place shows no photo. */
export async function guidePhoto(w, dir) {
  const hud = await picture(w, dir, 'nav_hud');
  if (hud.height < 300) return null;
  const photo = crop(hud, 14, 84, 380, 200);
  const shades = new Set();
  for (let i = 0; i < photo.data.length; i += 3) shades.add((photo.data[i] >> 4) << 8 | (photo.data[i + 1] >> 4) << 4 | photo.data[i + 2] >> 4);
  return shades.size > 60 ? photo : null; // the empty card has a few shades: its fill and grey text
}

/** One overlay as the game screen shows it, or null while it is hidden. */
export async function overlay(app, name) {
  const s = (await app.state()).surfaces.find((x) => x.name === name);
  return s && s.visible ? s : null;
}

const ALT = 0x12;

/** Drags with Alt held (the game shows its cursor only then) from one screen position to another. */
export async function altDrag(app, from, to) {
  await app.send('key', { vk: ALT, down: true });
  await app.mouse(from.x, from.y, 'move');
  await app.mouse(from.x, from.y, 'down');
  for (let i = 1; i <= 12; i++) await app.mouse(Math.round(from.x + (to.x - from.x) * i / 12), Math.round(from.y + (to.y - from.y) * i / 12), 'move');
  await app.mouse(to.x, to.y, 'up');
  await app.send('key', { vk: ALT, down: false });
}

/**
 * Alt-drags a resizable overlay (`radar`) by its interior from `from` to `to`, keeping every move
 * inside the live overlay rect so `play-host` routes mouse messages to it rather than `nav_hud`.
 */
export async function altDragSurface(app, name, from, to, maxStepPx = 45) {
  const dist = Math.hypot(to.x - from.x, to.y - from.y);
  const steps = Math.max(1, Math.ceil(dist / maxStepPx));
  await app.send('key', { vk: ALT, down: true });
  await app.mouse(from.x, from.y, 'move');
  await app.mouse(from.x, from.y, 'down');
  for (let i = 1; i <= steps; i++) {
    const x = Math.round(from.x + (to.x - from.x) * i / steps);
    const y = Math.round(from.y + (to.y - from.y) * i / steps);
    const before = await overlay(app, name);
    await app.mouse(x, y, 'move');
    await waitUntil(async () => {
      const now = await overlay(app, name);
      return now && before && (now.x !== before.x || now.y !== before.y);
    }, 300, 15);
  }
  await app.mouse(to.x, to.y, 'up');
  await app.send('key', { vk: ALT, down: false });
}

/**
 * Alt-drags the bottom-right resize border of a resizable overlay outward by `(dw, dh)`.
 * Always moves to `now.right - 3, now.bottom - 3` so every step stays strictly inside the live
 * overlay rect for `play-host` hit-routing even if `WM_LBUTTONDOWN` processes slightly late.
 */
export async function altGrowSurface(app, name, dw, dh) {
  const start = await overlay(app, name);
  if (!start) throw new Error(`${name} is hidden before resize`);
  const targetW = start.w + dw;
  const targetH = start.h + dh;
  const grab = { x: start.x + start.w - 9, y: start.y + start.h - 9 };
  await app.send('key', { vk: ALT, down: true });
  await app.mouse(grab.x, grab.y, 'move');
  await app.mouse(grab.x, grab.y, 'down');
  // Small initial nudges ensure WM_LBUTTONDOWN locks start_cursor well inside the 10 px border.
  for (let n = 1; n <= 3; n++) {
    const now = await overlay(app, name);
    if (now && (now.w > start.w || now.h > start.h)) break;
    await app.mouse(grab.x + n * 2, grab.y + n * 2, 'move');
    await waitUntil(async () => {
      const r = await overlay(app, name);
      return r && (r.w > start.w || r.h > start.h);
    }, 150, 15);
  }
  for (let i = 0; i < 60; i++) {
    const now = await overlay(app, name);
    if (!now || (now.w >= targetW && now.h >= targetH)) break;
    const x = now.w < targetW ? Math.min(now.x + targetW - 3, now.x + now.w - 3) : now.x + now.w - 6;
    const y = now.h < targetH ? Math.min(now.y + targetH - 3, now.y + now.h - 3) : now.y + now.h - 6;
    await app.mouse(x, y, 'move');
    const grew = await waitUntil(async () => {
      const r = await overlay(app, name);
      return r && (r.w > now.w || r.h > now.h);
    }, 250, 15);
    if (!grew) break;
  }
  const end = await overlay(app, name);
  if (end) await app.mouse(end.x + end.w - 4, end.y + end.h - 4, 'up');
  await app.send('key', { vk: ALT, down: false });
}

/** Closes the app and starts it again with the same settings, while the browser stays open. */
export async function restartApp(w) {
  const { home, session } = w.app;
  await w.app.close({ keepHome: true });
  w.app = await App.start({ session: basename(session), home });
  w.link.pointTo(w.app);
}
