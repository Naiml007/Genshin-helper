// What a person does on a page: click, type, choose, pick a file, download. Clicks are real mouse
// events at the middle of the element, so a covered, hidden or disabled button fails as it would for
// the player.
import { mkdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { waitUntil } from './cdp.mjs';

const js = JSON.stringify;
/** JS expression for an element: a CSS selector, optionally narrowed to the one showing `text`. */
const find = (sel, text) => (text === undefined ? `document.querySelector(${js(sel)})`
  : `[...document.querySelectorAll(${js(sel)})].find((e) => e.textContent.includes(${js(text)}))`);

/** Polls an expression of the page until it is truthy and returns its value. */
export async function untilPage(tab, expression, timeoutMs, what) {
  const v = await waitUntil(() => tab.eval(expression), timeoutMs, 60);
  if (!v) throw new Error(`page: no sign of ${what} within ${timeoutMs} ms`);
  return v;
}

/** Middle of a visible, enabled element that nothing else covers; waits for it to become clickable. */
async function spot(tab, sel, text, timeoutMs) {
  let why = '';
  const at = await waitUntil(async () => {
    const r = await tab.eval(`(() => {
      const e = ${find(sel, text)};
      if (!e) return { why: 'not on the page' };
      if (e.disabled) return { why: 'disabled' };
      let r = e.getBoundingClientRect();
      if (r.top < 0 || r.bottom > innerHeight || r.left < 0 || r.right > innerWidth) {
        e.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
        r = e.getBoundingClientRect();
      }
      if (!r.width || !r.height) return { why: 'hidden' };
      const x = r.x + r.width / 2, y = r.y + r.height / 2;
      const top = document.elementFromPoint(x, y);
      if (!top || !(e.contains(top) || top.contains(e))) return { why: 'covered by ' + (top ? top.outerHTML.slice(0, 120) : 'nothing') };
      return { x, y };
    })()`);
    why = r.why;
    return r.why ? null : r;
  }, timeoutMs, 60);
  if (!at) throw new Error(`cannot click ${sel}${text === undefined ? '' : ` "${text}"`}: ${why}`);
  return at;
}

export async function clickAt(tab, x, y, { button = 'left', count = 1 } = {}) {
  await tab.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
  await tab.send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button, clickCount: count });
  await tab.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button, clickCount: count });
}

export async function click(tab, sel, { text, timeoutMs = 5000 } = {}) {
  const { x, y } = await spot(tab, sel, text, timeoutMs);
  await clickAt(tab, x, y);
}

/** Replaces what a text box holds, by clicking into it, selecting all and typing. */
export async function type(tab, sel, value) {
  await click(tab, sel);
  await tab.eval(`document.querySelector(${js(sel)}).select()`);
  if (value === '') {
    for (const t of ['keyDown', 'keyUp']) await tab.send('Input.dispatchKeyEvent', { type: t, key: 'Delete', code: 'Delete', windowsVirtualKeyCode: 46 });
  } else await tab.send('Input.insertText', { text: value });
}

/** Chooses an entry of a <select>. Its list is drawn by the system, so the choice itself is scripted. */
export async function choose(tab, sel, value) {
  await spot(tab, sel, undefined, 5000);
  const ok = await tab.eval(`(() => {
    const e = document.querySelector(${js(sel)});
    if (![...e.options].some((o) => o.value === ${js(value)} && !o.disabled)) return false;
    e.value = ${js(value)};
    e.dispatchEvent(new Event('input', { bubbles: true }));
    e.dispatchEvent(new Event('change', { bubbles: true }));
    return true;
  })()`);
  if (!ok) throw new Error(`${sel} offers no "${value}"`);
}

/** Puts files into a file input, as the system's file dialog does. */
export async function pickFiles(tab, sel, files) {
  const { result } = await tab.send('Runtime.evaluate', { expression: `document.querySelector(${js(sel)})` });
  if (!result.objectId) throw new Error(`no file input ${sel}`);
  await tab.send('DOM.setFileInputFiles', { files, objectId: result.objectId });
}

/**
 * Sends every download of this browser to a folder inside its throwaway profile, never to the user's
 * Downloads. Call it before the first click that can download. next(name) waits for the next file.
 */
export async function catchDownloads(world) {
  const { browser, profile } = world.chrome;
  const dir = join(profile, 'gh-downloads');
  mkdirSync(dir, { recursive: true });
  const files = new Map(); // guid -> { name, state }
  browser.on((method, p) => {
    if (method === 'Browser.downloadWillBegin') files.set(p.guid, { name: p.suggestedFilename, state: 'inProgress' });
    if (method === 'Browser.downloadProgress' && files.has(p.guid)) files.get(p.guid).state = p.state;
  });
  await browser.send('Browser.setDownloadBehavior', { behavior: 'allowAndName', downloadPath: dir, eventsEnabled: true });
  let seen = 0;
  return {
    /** { name, text, json } of the next finished download. */
    async next(timeoutMs = 10000) {
      const hit = await waitUntil(() => {
        const [guid, f] = [...files][seen] || [];
        return f && f.state === 'completed' ? { guid, ...f } : null;
      }, timeoutMs, 50);
      if (!hit) throw new Error(`no file was downloaded within ${timeoutMs} ms (${js([...files.values()])})`);
      seen += 1;
      const text = readFileSync(join(dir, hit.guid), 'utf8');
      let json = null;
      try { json = JSON.parse(text); } catch (e) {}
      return { name: hit.name, text, json };
    },
    count: () => files.size,
  };
}
