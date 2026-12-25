// Shared steps of the route journeys: walking a stretch of a recording, reading the Mini-HUD,
// bringing a route file in through the real Route page.
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { waitUntil } from './cdp.mjs';
import { click, pickFiles, type, untilPage } from './pages.mjs';
import { closePopup, openConnected, popupIsOpen } from '../journeys/popup_opens.mjs';

export const fixture = (name) => fileURLToPath(new URL(`../fixtures/${name}`, import.meta.url));

/** Where the character stands and the camera looks at a frame, from the blessed replay (tests/qa_baseline.json guards it). */
export function standsAt(app, frame) {
  app.blessed ||= readFileSync(join(app.session, 'blessed_poses.jsonl'), 'utf8').trim().split('\n').map((l) => JSON.parse(l));
  const p = app.blessed[frame - 1];
  return { lat: p.world_y, lng: p.world_x, camera_heading: p.camera_heading };
}

/** Plays frames from..to and returns once the character stands still on the last one. */
export async function walk(app, from, to, speed = 1) {
  const since = app.mark();
  await app.play(from, to, speed);
  await app.waitEvent((e) => e.ev === 'play_done', 60000, `the walk to frame ${to}`, since);
}

/** Reads an overlay until its text matches; the match is returned, a hidden overlay counts as no text. */
export async function untilRead(app, surface, pattern, timeoutMs, what) {
  let seen = '';
  const hit = await waitUntil(async () => {
    seen = (await app.read(surface).catch((e) => `(${e.message})`)).replace(/\b[Oo](?=\s?m\b)/g, '0');
    return seen.match(pattern);
  }, timeoutMs, 60);
  if (!hit) throw new Error(`${surface} does not show ${what} within ${timeoutMs} ms; it reads ${JSON.stringify(seen)}`);
  return hit;
}

/** The Mini-HUD leads to `name`; returns the distance it shows. */
export async function untilLeadsTo(app, name, timeoutMs = 5000) {
  const hit = await untilRead(app, 'nav_hud', new RegExp(`${name}\\W+(\\d+)\\s?m`, 'i'), timeoutMs, `"${name}" with a distance`);
  return Number(hit[1]);
}

/** Estimates `gh-sim`'s start epoch (ms) from the lowest-lag event received so far. */
export const appEpoch = (app) => Math.min(...app.events.filter((e) => e.t != null).map((e) => e.at - e.t));

/**
 * Waits for an app event with generous driver-clock headroom, then checks the delay on the app's
 * own clock (`e.t`) so CPU load on the driver never turns a timely event into a flake.
 */
export async function waitEventIn(app, match, maxAppMs, what, since = 0, startWall = Date.now()) {
  const ev = await app.waitEvent(match, Math.max(maxAppMs * 4, 12000), what, since);
  const dt = ev.t - (startWall - appEpoch(app));
  if (dt > maxAppMs) throw new Error(`${what} arrived late (${dt} ms > ${maxAppMs} ms on app clock)`);
  return ev;
}

/** Leaves the game and opens the Route page on one of its tabs: library, import, builder or community. */
export async function openRoutePage(w, tabName) {
  await w.app.desktop({ focus: 'browser' });
  const page = await w.openExtensionPage('routes.html');
  // With an empty library the page jumps to the community tab once it has asked the app, whatever
  // tab was clicked before that. Wait for that fetch too so its banner cannot shift layout or wipe
  // a later banner on another tab.
  await untilPage(page, `document.querySelector('#dot-engine.is-ok') && (document.querySelector('#lib-list .route-item-card, #lib-list .empty-state') || document.querySelector('.hub-tab.is-active').dataset.tab === 'community')`, 10000, 'the filled Route page');
  await page.eval('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
  if (await page.eval(`document.querySelector('.hub-tab.is-active').dataset.tab === 'community' && document.querySelector('#btn-comm-refresh').disabled`)) {
    await waitUntil(() => page.eval(`!document.querySelector('#btn-comm-refresh').disabled`), 12000, 60);
  }
  if (await page.eval(`document.querySelector('.hub-tab.is-active').dataset.tab !== ${JSON.stringify(tabName)}`)) {
    await click(page, `.hub-tab[data-tab="${tabName}"]`);
  }
  return page;
}

/** Closes a page and goes back to the game, with the web map (slowed down while behind a tab) on show. */
export async function backToGame(w, page) {
  await page.send('Page.close');
  await w.page.send('Page.bringToFront');
  await w.app.desktop({ focus: 'game' });
}

export const banner = (page, pattern, timeoutMs = 5000) => untilPage(page, `(() => {
  const b = document.querySelector('#global-banner');
  return !b.hidden && ${pattern}.test(b.textContent) && b.textContent;
})()`, timeoutMs, `a message like ${pattern}`);

/** Imports route files the way a player does: pick them, name the route, press the button. */
export async function importRoute(page, files, title) {
  await pickFiles(page, '#import-files', files);
  await untilPage(page, `!document.querySelector('#btn-import-merge').disabled`, 3000, 'the picked files');
  if (title) await type(page, '#import-title', title);
  await click(page, '#btn-import-merge');
  await banner(page, /Đã nạp/);
}

/** Waits for the route bar over the web map to read e.g. "Lake Loop S1/2 1/3" (spots of the section). */
export const untilBar = (w, text, timeoutMs = 8000) => untilPage(w.page, `(() => {
  const b = document.querySelector('#gh-route-bar');
  return b && b.innerText.replace(/[^\\w/]+/g, ' ').includes(${JSON.stringify(text)});
})()`, timeoutMs, `"${text}" on the route bar`);

export const untilNoRoute = (w, timeoutMs = 8000) => untilPage(w.page, `!document.querySelector('#gh-route-bar')
  && !document.querySelector('#gh-tsp-route-svg .gh-tsp-stop')`, timeoutMs, 'a web map without the route');

/** Opens the popup on its Tools tab, connected to the app. */
export async function openTools(w) {
  let popup;
  try {
    popup = await openConnected(w);
  } catch (e) {
    if (!/did not finish loading/i.test(String(e && e.message))) throw e;
    if (await popupIsOpen(w)) await closePopup(w).catch((err) => void err);
    popup = await openConnected(w);
  }
  await click(popup, '#tab-btn-tools');
  await untilPage(popup, 'document.querySelector("#tab-btn-tools").classList.contains("is-active") && document.querySelector("#tab-panel-tools").checkVisibility()', 3000, 'Tools tab visible');
  await popup.eval('new Promise((r) => requestAnimationFrame(r))');
  return popup;
}

/** Waits for the message strip of the popup to match; returns what it says. */
export const popupSays = (popup, pattern, timeoutMs = 5000) => untilPage(popup, `(() => {
  const b = document.querySelector('#popup-feedback');
  return !b.hidden && ${pattern}.test(b.textContent) && b.textContent;
})()`, timeoutMs, `a popup message like ${pattern}`);
