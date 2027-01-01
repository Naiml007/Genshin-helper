// The whole setup a player has: the app with the game on screen, plus a browser with the extension
// on the web map. One call starts it, one call takes it down.
import http from 'node:http';
import net from 'node:net';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { App, ROOT } from './app.mjs';
import { EXT_ID, launchChromium, waitUntil } from './cdp.mjs';
import { installFakeAccount } from './fake_hoyolab.mjs';

export const MAP_URL = (mapId = 2, lang = 'vi-vn') =>
  `https://act.hoyolab.com/ys/app/interactive-map/index.html?lang=${lang}#/map/${mapId}`;

// HoYoLAB mounts a 0x0 opacity:0 .reflow-hacker div with an infinite CSS animation that
// drives 165 Hz Blink Layerize (~1 full CPU core per world) without drawing anything.
const NO_REFLOW_SCRIPT = `(() => {
  if (location.host !== 'act.hoyolab.com') return;
  const stop = () => {
    if (!document.head) return false;
    if (!document.getElementById('__gh_player_no_reflow')) {
      const s = document.createElement('style');
      s.id = '__gh_player_no_reflow';
      s.textContent = '.reflow-hacker{animation:none!important}';
      document.head.appendChild(s);
    }
    return true;
  };
  if (!stop()) {
    const mo = new MutationObserver(() => { if (stop()) mo.disconnect(); });
    mo.observe(document, { childList: true, subtree: true });
    document.addEventListener('DOMContentLoaded', () => { if (stop()) mo.disconnect(); }, { once: true });
  }
})();`;

/**
 * The extension always talks to 127.0.0.1:8765, where the user's own app may be running. Chromium is
 * told to connect here instead; requests are passed on to the app under test and kept in `log`.
 * Pass `app = null` to start listening before `App.start()` finishes, then call `pointTo(app)`.
 */
function startLink(app = null) {
  const log = [];
  const answers = new Map();
  const delays = [];
  const delayTimers = new Set();
  let target = app ? app.port : null;
  let aborted = false;
  let resolveTarget;
  const targetReady = new Promise((r) => { resolveTarget = r; });
  if (target !== null) resolveTarget(target);
  const server = http.createServer((req, res) => {
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      const body = Buffer.concat(chunks);
      const rawBody = body.toString('utf8');
      const entry = { t: Date.now(), method: req.method, path: req.url, body: rawBody.slice(0, 20000), status: 0 };
      log.push(entry);
      const urlPath = req.url.split('?')[0];
      const own = answers.get(urlPath);
      if (own !== undefined && req.method !== 'OPTIONS') {
        entry.status = 200;
        res.writeHead(200, { 'Content-Type': 'application/json', 'Access-Control-Allow-Origin': '*' });
        res.end(JSON.stringify(own));
        return;
      }
      let parsedBody = null;
      if (rawBody) {
        try { parsedBody = JSON.parse(rawBody); } catch (err) { void err; }
      }
      let waitMs = 0;
      let delayPhase = 'request';
      if (req.method !== 'OPTIONS' && delays.length > 0) {
        const idx = delays.findIndex((d) =>
          d.remaining > 0
          && req.url.startsWith(d.prefix)
          && (!d.method || d.method === req.method)
          && (!d.match || Boolean(d.match(parsedBody, req))));
        if (idx >= 0) {
          waitMs = delays[idx].delayMs;
          delayPhase = delays[idx].phase || 'request';
          delays[idx].remaining -= 1;
          if (delays[idx].remaining <= 0) delays.splice(idx, 1);
        }
      }
      let out = null;
      let closed = false;
      let timer = null;
      const forward = () => {
        if (closed || aborted || target === null) {
          if (!res.writableEnded) { entry.status = -1; res.destroy(); }
          return;
        }
        out = http.request({
          host: '127.0.0.1', port: target, method: req.method, path: req.url,
          headers: { ...req.headers, host: `127.0.0.1:${target}` },
        }, (r) => {
          entry.status = r.statusCode;
          if (waitMs > 0 && delayPhase === 'response') {
            const respChunks = [];
            r.on('data', (c) => respChunks.push(c));
            r.on('end', () => {
              if (closed) return;
              const respBuf = Buffer.concat(respChunks);
              if (req.url.startsWith('/poll')) {
                entry.reply = respBuf.toString('utf8').slice(0, 20000);
                entry.done = Date.now();
              }
              timer = setTimeout(() => {
                delayTimers.delete(timer);
                timer = null;
                if (closed) return;
                res.writeHead(r.statusCode, r.headers);
                res.end(respBuf);
              }, waitMs);
              delayTimers.add(timer);
            });
            return;
          }
          res.writeHead(r.statusCode, r.headers);
          // What the app told the page and when, to tell a slow app from a slow page.
          if (req.url.startsWith('/poll') || req.url.startsWith('/video_follow_frame')) {
            entry.reply = '';
            r.on('data', (c) => { if (entry.reply.length < 20000) entry.reply += c.toString('utf8'); });
            r.on('end', () => { entry.done = Date.now(); });
          }
          r.pipe(res);
        });
        out.on('error', () => { entry.status = -1; res.destroy(); }); // app closed: same as a refused connection
        out.end(body);
      };
      const startForward = () => {
        if (closed || aborted) {
          if (!res.writableEnded) { entry.status = -1; res.destroy(); }
          return;
        }
        if (target === null) {
          targetReady.then(() => forward());
          return;
        }
        forward();
      };
      res.on('close', () => {
        closed = true;
        if (timer) { clearTimeout(timer); delayTimers.delete(timer); timer = null; }
        if (out) out.destroy();
      });
      if (waitMs > 0 && delayPhase !== 'response') {
        timer = setTimeout(() => { delayTimers.delete(timer); timer = null; startForward(); }, waitMs);
        delayTimers.add(timer);
      } else {
        startForward();
      }
    });
  });
  // The extension's WebSocket (/ws/video_follow) is passed on too; it drops when the app quits.
  const tunnels = new Set();
  server.on('upgrade', (req, sock, head) => {
    sock.on('error', () => {});
    if (aborted || target === null) { sock.destroy(); return; }
    log.push({ t: Date.now(), method: 'WS', path: req.url, body: '', status: 101 });
    const out = net.connect(target, '127.0.0.1', () => {
      const headers = Object.entries({ ...req.headers, host: `127.0.0.1:${target}` }).map(([k, v]) => `${k}: ${v}\r\n`).join('');
      out.write(`GET ${req.url} HTTP/1.1\r\n${headers}\r\n`);
      out.write(head);
      out.pipe(sock).pipe(out);
    });
    out.on('error', () => {});
    out.on('close', () => { tunnels.delete(sock); sock.destroy(); });
    sock.on('close', () => out.destroy());
    tunnels.add(sock);
  });
  return new Promise((resolve) => server.listen(0, '127.0.0.1', () => resolve({
    log,
    port: server.address().port,
    pointTo: (newApp) => {
      target = newApp ? newApp.port : null;
      if (target !== null) resolveTarget(target);
    },
    /** Answers `path` here instead of passing it on, for requests that would act on the real desktop. */
    answer: (path, body) => { answers.set(path, body); },
    /** Holds the next `count` non-OPTIONS requests matching `pathPrefix` for `delayMs` before forwarding (or before replying when `phase === 'response'`). */
    delay: (pathPrefix, delayMs, { count = 1, method = null, match = null, phase = 'request' } = {}) => {
      delays.push({ prefix: pathPrefix, delayMs, remaining: count, method, match, phase });
    },
    clearDelays: () => { delays.length = 0; },
    /** Requests from the extension to `path`, parsed, from index `since` on. */
    requests: (path, since = 0) => log.slice(since).filter((e) => e.path.split('?')[0] === path)
      .map((e) => { try { return { ...e, body: JSON.parse(e.body) }; } catch { return e; } }),
    close: () => {
      aborted = true;
      resolveTarget(null);
      for (const t of delayTimers) clearTimeout(t);
      delayTimers.clear();
      for (const s of tunnels) s.destroy();
      server.closeAllConnections();
      server.close();
    },
  })));
}

export class World {
  /**
   * @param {object} o
   * @param {string} o.session       recorded game session
   * @param {object} [o.config]      app config.json values
   * @param {number} [o.mapId]       map the web page opens on
   * @param {string|null} [o.url]    page to open instead of the HoYoLAB map (null: none)
   * @param {object|false} [o.account] fake HoYoLAB account options, or false for a guest
   * @param {boolean} [o.offline]    no web site loads, only the app and the extension's own pages
   * @param {'auto'|'full'} [o.frames] 'full' decodes full game frames via ffmpeg from the start
   * @param {boolean} [o.reducedMotion] false lets the page play normal CSS animations (default true)
   * @param {boolean} [o.fresh]      true runs with no cached indices/tiles/overlays and default config
   * @param {boolean} [o.browser]    false skips launching Chromium & the extension link (No-Browser mode)
   */
  static async start({ session, config, mapId = 2, url, account = {}, lang = 'vi', env, offline = false, frames = 'auto', reducedMotion = true, fresh = false, browser = true, extDir = join(ROOT, 'extension') }) {
    const w = new World();
    w.offline = Boolean(offline);
    try {
      if (!browser) {
        w.app = await App.start({ session, config, env, frames, fresh });
        w.link = null;
        w.chrome = null;
        w.page = null;
        return w;
      }
      w.link = await startLink(null);
      const appPromise = App.start({ session, config, env, frames, fresh }).then((app) => {
        w.app = app;
        w.link.pointTo(app);
        return app;
      });
      const chromePromise = (async () => {
        const chrome = await launchChromium({
          extDir, lang, reducedMotion,
          extraArgs: [`--host-resolver-rules=MAP 127.0.0.1:8765 127.0.0.1:${w.link.port}${offline ? ',MAP * ~NOTFOUND' : ''}`],
        });
        w.chrome = chrome;
        w.page = chrome.page;
        if (url !== null) {
          if (!url) {
            await w.page.send('Page.addScriptToEvaluateOnNewDocument', { source: NO_REFLOW_SCRIPT });
          }
          if (account && !url) w.account = await installFakeAccount(w.page, account);
          await w.page.send('Page.navigate', { url: url || MAP_URL(mapId, lang === 'vi' ? 'vi-vn' : 'en-us') });
        }
        return chrome;
      })();
      const [appRes, chromeRes] = await Promise.allSettled([appPromise, chromePromise]);
      if (appRes.status === 'rejected') throw appRes.reason;
      if (chromeRes.status === 'rejected') throw chromeRes.reason;
      if (url !== null) {
        if (!url) await w.mapReady();
        else await w.chrome.boostPriority();
      }
      return w;
    } catch (e) {
      await w.close();
      throw e;
    }
  }

  /** The HoYoLAB page has booted the extension, shows its map, and is polling the app. */
  async mapReady(timeoutMs = 45000) {
    const ok = await waitUntil(async () => {
      const hasMap = await this.page.eval('!!(window.__GH_BRIDGE__ && window.__GH_BRIDGE__.getContext() && window.__GH_BRIDGE__.getContext().map)');
      if (!hasMap) return false;
      return this.offline || !this.link || this.link.log.some((e) => e.path.startsWith('/poll'));
    }, timeoutMs);
    if (!ok) throw new Error(`the HoYoLAB map did not load within ${timeoutMs} ms`);
    if (this.chrome && this.chrome.boostPriority) await this.chrome.boostPriority();
  }

  /** What the web map shows: current map, view centre, and the player marker if there is one. */
  web() {
    return this.page.eval(`(() => {
      const b = window.__GH_BRIDGE__, c = b && b.getContext();
      if (!c || !c.map) return null;
      const m = document.querySelector('.gh-player-marker-wrap');
      const r = m && m.getBoundingClientRect();
      const ll = c.map.getCenter();
      return { mapId: b.getCurrentMapId(), center: { lat: ll.lat, lng: ll.lng }, zoom: c.map.getZoom(),
        player: b.getPlayerState(), marker: r && r.width ? { x: r.x + r.width / 2, y: r.y + r.height / 2 } : null,
        size: { w: innerWidth, h: innerHeight } };
    })()`);
  }

  /** `onRead(ms)`, when given, hears how long each read of the page took. */
  async untilWeb(pred, timeoutMs, what, onRead = null) {
    const deadline = Date.now() + timeoutMs;
    let last = null;
    for (;;) {
      if (this.closed) throw new Error(`web map closed while waiting for ${what}`);
      const t0 = Date.now();
      last = await this.web().catch(() => null);
      if (onRead) onRead(Date.now() - t0);
      if (last && pred(last)) return last;
      if (Date.now() >= deadline) throw new Error(`web map: no sign of ${what} within ${timeoutMs} ms; last ${JSON.stringify(last)}`);
      await new Promise((r) => setTimeout(r, 60));
    }
  }

  /** Opens the extension's popup page (or another extension page) in its own tab. */
  async openExtensionPage(name = 'popup.html') {
    const tab = await this.chrome.newPage();
    await tab.send('Page.navigate', { url: `chrome-extension://${EXT_ID}/${name}` });
    if (!await waitUntil(() => tab.eval('document.readyState === "complete"'), 10000)) throw new Error(`${name} did not load`);
    if (this.chrome && this.chrome.boostPriority) await this.chrome.boostPriority();
    return tab;
  }

  /** Saves what is on the game screen and in the browser, for a person (or agent) to look at. */
  async photograph(dir, name) {
    await this.app.screenshot(join(dir, `${name}_game.png`)).catch(() => {});
    if (this.page) {
      const shot = await this.page.send('Page.captureScreenshot', { format: 'png' }).catch(() => null);
      if (shot) await writeFile(join(dir, `${name}_web.png`), Buffer.from(shot.data, 'base64'));
    }
  }

  /** Closes only the browser while keeping `this.app` and `this.link` alive. */
  async closeBrowser() {
    if (this.page && this.link) {
      const before = this.link.log.length;
      await this.page.send('Page.close').catch(() => {});
      await waitUntil(
        () => this.link && this.link.requests('/tab_visibility', before).length > 0,
        500,
        25,
      );
    }
    if (this.chrome) {
      await this.chrome.close();
      this.chrome = null;
    }
    this.page = null;
    this.account = null;
  }

  /** Opens (or reopens) Chromium wired to `this.link` and navigates to the map page. */
  async openBrowser({ mapId = 2, url, account = {}, lang = 'vi', reducedMotion = true, extDir = join(ROOT, 'extension') } = {}) {
    if (this.chrome) await this.closeBrowser();
    if (!this.link) this.link = await startLink(this.app);
    this.chrome = await launchChromium({
      extDir, lang, reducedMotion,
      extraArgs: [`--host-resolver-rules=MAP 127.0.0.1:8765 127.0.0.1:${this.link.port}${this.offline ? ',MAP * ~NOTFOUND' : ''}`],
    });
    this.page = this.chrome.page;
    if (url !== null) {
      if (!url) {
        await this.page.send('Page.addScriptToEvaluateOnNewDocument', { source: NO_REFLOW_SCRIPT });
      }
      if (account && !url) this.account = await installFakeAccount(this.page, account);
      await this.page.send('Page.navigate', { url: url || MAP_URL(mapId, lang === 'vi' ? 'vi-vn' : 'en-us') });
      if (!url) await this.mapReady();
      else await this.chrome.boostPriority();
    }
    return this.page;
  }

  async close(opts) {
    this.closed = true;
    if (this.chrome) await this.chrome.close();
    if (this.link) this.link.close();
    if (this.app) await this.app.close(opts);
  }
}
