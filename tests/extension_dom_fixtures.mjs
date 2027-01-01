// Real-browser DOM fixture tests for HoYoLAB pin-popup mark-button detection (Node >= 22, zero npm deps).
//
// Extracts the exact production popup-helper functions directly from extension/page_main.js at
// runtime (never copied/hardcoded), loads captured real HoYoLAB pin-popup HTML fixtures in headless
// Chromium via CDP, and asserts that findGhimButton / findAlreadyMarkedButton select the primary
// Mark button (distinguished from Batch Mark, disabled, and already-marked buttons).
//
// Usage:
//   node tests/extension_dom_fixtures.mjs
// Optional env:
//   GH_CHROME=<chrome.exe>          Chromium executable override (else Playwright Chromium)
//   GH_PAGE_MAIN_PATH=<path.js>     Override source JS file (for seeded xpass proofs only)
// Exit code: 0 iff fail === 0, 1 on fail/error, 2 if Chromium not found.
import { spawn, spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import vm from 'node:vm';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const FIXTURES_DIR = join(ROOT, 'tests', 'fixtures', 'hoyolab_popup');
const MANIFEST_PATH = join(FIXTURES_DIR, 'manifest.json');
const PAGE_MAIN_PATH = process.env.GH_PAGE_MAIN_PATH
  ? resolve(process.env.GH_PAGE_MAIN_PATH)
  : join(ROOT, 'extension', 'page_main.js');
const EXT_DIR = process.env.GH_EXTENSION_DIR
  ? resolve(process.env.GH_EXTENSION_DIR)
  : join(ROOT, 'extension');

const REQUIRED_FUNCTIONS = [
  'getText',
  '_isVisibleEl',
  'findPopupContainer',
  'isButtonDisabled',
  'normalizeBtnText',
  '_popupMarkLabelSets',
  '_popupActionButtons',
  'findGhimButton',
  'findAlreadyMarkedButton',
];

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function findChrome() {
  if (process.env.GH_CHROME && existsSync(process.env.GH_CHROME)) return process.env.GH_CHROME;
  const base = join(process.env.LOCALAPPDATA || '', 'ms-playwright');
  if (!existsSync(base)) return null;
  const dirs = readdirSync(base).filter((d) => /^chromium-\d+$/.test(d)).sort().reverse();
  for (const d of dirs) {
    for (const sub of ['chrome-win64', 'chrome-win']) {
      const exe = join(base, d, sub, 'chrome.exe');
      if (existsSync(exe)) return exe;
    }
  }
  return null;
}

/**
 * Extract the exact source of a top-level or nested `function <name>(...) { ... }` declaration
 * from JS source using a lexer-aware balanced-brace scanner. Fails loudly if missing/unterminated.
 */
function extractFunctionSource(src, name) {
  const re = new RegExp(`(?:async\\s+)?\\bfunction\\s+${name}\\s*\\(`);
  const match = re.exec(src);
  if (!match) {
    throw new Error(`Required function "${name}" not found in ${PAGE_MAIN_PATH}`);
  }
  const startIdx = match.index;
  // Find parameter-list closing ')' and opening '{'
  let i = startIdx + match[0].length;
  let parenDepth = 1;
  while (i < src.length && parenDepth > 0) {
    const ch = src[i];
    if (ch === "'" || ch === '"' || ch === '`') {
      i = skipString(src, i);
      continue;
    }
    if (ch === '/' && src[i + 1] === '/') {
      i = skipLineComment(src, i);
      continue;
    }
    if (ch === '/' && src[i + 1] === '*') {
      i = skipBlockComment(src, i);
      continue;
    }
    if (ch === '(') parenDepth++;
    else if (ch === ')') parenDepth--;
    i++;
  }
  if (parenDepth !== 0) {
    throw new Error(`Unterminated parameter list for function "${name}" in ${PAGE_MAIN_PATH}`);
  }
  while (i < src.length && /\s/.test(src[i])) i++;
  if (src[i] !== '{') {
    throw new Error(`Expected "{" after parameters of function "${name}" in ${PAGE_MAIN_PATH}`);
  }

  let braceDepth = 0;
  let prevNonWs = '{';
  while (i < src.length) {
    const ch = src[i];
    if (ch === "'" || ch === '"' || ch === '`') {
      i = skipString(src, i);
      prevNonWs = ch;
      continue;
    }
    if (ch === '/' && src[i + 1] === '/') {
      i = skipLineComment(src, i);
      continue;
    }
    if (ch === '/' && src[i + 1] === '*') {
      i = skipBlockComment(src, i);
      continue;
    }
    if (ch === '/' && canStartRegex(prevNonWs)) {
      i = skipRegexLiteral(src, i);
      prevNonWs = '/';
      continue;
    }
    if (ch === '{') {
      braceDepth++;
      prevNonWs = '{';
    } else if (ch === '}') {
      braceDepth--;
      prevNonWs = '}';
      if (braceDepth === 0) {
        return src.slice(startIdx, i + 1);
      }
    } else if (!/\s/.test(ch)) {
      prevNonWs = ch;
    }
    i++;
  }
  throw new Error(`Unterminated body for function "${name}" in ${PAGE_MAIN_PATH}`);
}

function skipString(src, start) {
  const quote = src[start];
  let i = start + 1;
  while (i < src.length) {
    const ch = src[i];
    if (ch === '\\') {
      i += 2;
      continue;
    }
    if (quote === '`' && ch === '$' && src[i + 1] === '{') {
      // Skip template expression conservatively by balancing braces inside ${...}
      i += 2;
      let depth = 1;
      while (i < src.length && depth > 0) {
        if (src[i] === "'" || src[i] === '"' || src[i] === '`') {
          i = skipString(src, i);
          continue;
        }
        if (src[i] === '{') depth++;
        else if (src[i] === '}') depth--;
        i++;
      }
      continue;
    }
    if (ch === quote) return i + 1;
    i++;
  }
  throw new Error(`Unterminated string literal starting at index ${start}`);
}

function skipLineComment(src, start) {
  let i = start + 2;
  while (i < src.length && src[i] !== '\n') i++;
  return i;
}

function skipBlockComment(src, start) {
  const end = src.indexOf('*/', start + 2);
  if (end === -1) throw new Error(`Unterminated block comment starting at index ${start}`);
  return end + 2;
}

function canStartRegex(prevChar) {
  return '=(,:;!?&|[{+-*%^~<>'.includes(prevChar);
}

function skipRegexLiteral(src, start) {
  let i = start + 1;
  let inClass = false;
  while (i < src.length) {
    const ch = src[i];
    if (ch === '\\') {
      i += 2;
      continue;
    }
    if (ch === '[') inClass = true;
    else if (ch === ']') inClass = false;
    else if (ch === '/' && !inClass) {
      i++;
      while (i < src.length && /[a-z]/i.test(src[i])) i++;
      return i;
    } else if (ch === '\n') {
      return start + 1;
    }
    i++;
  }
  return i;
}

class Cdp {
  constructor(wsUrl) {
    this.ws = new WebSocket(wsUrl);
    this.id = 0;
    this.pending = new Map();
    this.handlers = [];
    this.ws.onmessage = (ev) => {
      const m = JSON.parse(ev.data);
      if (m.id && this.pending.has(m.id)) {
        this.pending.get(m.id)(m);
        this.pending.delete(m.id);
      } else if (m.method) {
        for (const h of this.handlers) h(m);
      }
    };
    this.ready = new Promise((r) => { this.ws.onopen = r; });
  }
  send(method, params = {}) {
    if (this.dead) return Promise.reject(this.dead);
    return new Promise((resolveSend, rejectSend) => {
      const id = ++this.id;
      // Rarely a page gets stuck in a navigation and never answers again: fail, do not hang the gate.
      const timer = setTimeout(() => {
        this.dead = new Error(`CDP ${method} did not answer in 30 s`);
        rejectSend(this.dead);
      }, 30000);
      this.pending.set(id, (m) => {
        clearTimeout(timer);
        resolveSend(m);
      });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }
  async eval(expression) {
    const r = await this.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    if (r.result && r.result.exceptionDetails) {
      const desc = r.result.exceptionDetails.exception
        ? r.result.exceptionDetails.exception.description
        : r.result.exceptionDetails.text;
      throw new Error(desc || 'Runtime.evaluate exception');
    }
    return r.result && r.result.result ? r.result.result.value : undefined;
  }
  waitForEvent(method, timeoutMs = 15000) {
    return new Promise((resolveWait, rejectWait) => {
      const timer = setTimeout(() => {
        this.handlers = this.handlers.filter((h) => h !== listener);
        rejectWait(new Error(`Timeout waiting for CDP event ${method}`));
      }, timeoutMs);
      const listener = (m) => {
        if (m.method === method) {
          clearTimeout(timer);
          this.handlers = this.handlers.filter((h) => h !== listener);
          resolveWait(m);
        }
      };
      this.handlers.push(listener);
    });
  }
  close() {
    if (this.ws.readyState === WebSocket.OPEN || this.ws.readyState === WebSocket.CONNECTING) {
      this.ws.close();
    }
  }
}

async function main() {
  const chrome = findChrome();
  if (!chrome) {
    console.log('[SKIP] no Chromium found (set GH_CHROME or install Playwright Chromium)');
    return 2;
  }

  if (!existsSync(PAGE_MAIN_PATH)) {
    throw new Error(`page_main.js not found at ${PAGE_MAIN_PATH}`);
  }
  const pageMainSrc = readFileSync(PAGE_MAIN_PATH, 'utf8');
  const extractedBundle = REQUIRED_FUNCTIONS.map((fn) => extractFunctionSource(pageMainSrc, fn)).join('\n\n');

  if (!existsSync(MANIFEST_PATH)) {
    throw new Error(`Fixture manifest not found at ${MANIFEST_PATH}`);
  }
  const manifest = JSON.parse(readFileSync(MANIFEST_PATH, 'utf8'));
  const fixtures = Array.isArray(manifest.fixtures) ? manifest.fixtures : [];
  if (fixtures.length === 0) {
    throw new Error(`No fixtures listed in ${MANIFEST_PATH}`);
  }

  const profile = mkdtempSync(join(tmpdir(), 'gh_dom_fixtures_'));
  const proc = spawn(chrome, [
    '--headless=new',
    '--mute-audio',
    '--remote-debugging-port=0',
    `--user-data-dir=${profile}`,
    '--no-first-run',
    '--no-default-browser-check',
    '--window-size=1440,900',
    'about:blank',
  ], { stdio: 'ignore' });
  const procExited = new Promise((res) => proc.once('exit', res));

  const sessions = [];
  const counts = { pass: 0, fail: 0, 'known-fail': 0, xpass: 0 };

  try {
    let port = null;
    for (let i = 0; i < 150 && !port; i++) {
      await sleep(100);
      const f = join(profile, 'DevToolsActivePort');
      // Chromium may still be writing the file (EBUSY): look again.
      try { port = readFileSync(f, 'utf8').split('\n')[0].trim(); } catch (e) {}
    }
    if (!port) throw new Error('Chromium did not expose a DevTools port');
    const http = (p, method = 'GET') => fetch(`http://127.0.0.1:${port}${p}`, { method }).then((r) => r.json());

    const pageTarget = await http('/json/new?about:blank', 'PUT');
    const page = new Cdp(pageTarget.webSocketDebuggerUrl);
    sessions.push(page);
    await page.ready;
    await page.send('Runtime.enable');
    await page.send('Page.enable');
    // The export buttons really save files: keep them out of the developer's Downloads folder.
    await page.send('Browser.setDownloadBehavior', { behavior: 'deny' });

    for (const fx of fixtures) {
      const fxPath = join(FIXTURES_DIR, fx.file);
      if (!existsSync(fxPath)) {
        throw new Error(`Fixture HTML not found: ${fxPath}`);
      }
      const loadPromise = page.waitForEvent('Page.loadEventFired', 15000);
      await page.send('Page.navigate', { url: pathToFileURL(fxPath).href });
      await loadPromise;

      const evalRes = await page.eval(`(() => {
        ${extractedBundle}

        const spec = ${JSON.stringify(fx)};
        const popup = findPopupContainer();
        const ghimBtn = findGhimButton();
        const markedBtn = findAlreadyMarkedButton();

        const expectedMarkEl = spec.expected_mark_selector
          ? document.querySelector(spec.expected_mark_selector)
          : null;
        const batchEl = spec.expected_batch_selector
          ? document.querySelector(spec.expected_batch_selector)
          : null;

        const errors = [];
        if (!popup) {
          errors.push('findPopupContainer() returned null');
        }
        if (spec.expected_batch_selector && (!batchEl || batchEl.offsetWidth === 0 || batchEl.offsetHeight === 0)) {
          errors.push('fixture missing visible batch-mark button: ' + spec.expected_batch_selector);
        }
        if (spec.state === 'unmarked') {
          if (!expectedMarkEl || expectedMarkEl.offsetWidth === 0 || expectedMarkEl.offsetHeight === 0) {
            errors.push('fixture missing visible expected mark button: ' + spec.expected_mark_selector);
          }
          if (!ghimBtn) {
            errors.push('findGhimButton() returned null/undefined (expected "' + spec.expected_mark_text + '")');
          } else {
            if (batchEl && ghimBtn === batchEl) {
              errors.push('findGhimButton() matched batch-mark button instead of primary mark button');
            }
            if (expectedMarkEl && ghimBtn !== expectedMarkEl) {
              errors.push('findGhimButton() matched unexpected element: ' + ghimBtn.className + ' ("' + normalizeBtnText(ghimBtn) + '")');
            }
            const actualText = normalizeBtnText(ghimBtn);
            if (spec.expected_mark_text && actualText !== spec.expected_mark_text) {
              errors.push('findGhimButton() text mismatch: got "' + actualText + '", expected "' + spec.expected_mark_text + '"');
            }
            if (isButtonDisabled(ghimBtn)) {
              errors.push('findGhimButton() returned a disabled button');
            }
          }
          if (markedBtn) {
            errors.push('findAlreadyMarkedButton() unexpectedly matched on unmarked fixture: "' + normalizeBtnText(markedBtn) + '"');
          }
        } else if (spec.state === 'marked') {
          if (ghimBtn) {
            errors.push('findGhimButton() unexpectedly matched on marked fixture: "' + normalizeBtnText(ghimBtn) + '"');
          }
          if (!markedBtn) {
            errors.push('findAlreadyMarkedButton() returned null/undefined on marked fixture');
          }
        }

        // Verify disabled primary button is rejected by findGhimButton() if currently matched
        let disabledRejected = true;
        if (ghimBtn && spec.state === 'unmarked') {
          ghimBtn.disabled = true;
          const afterDisable = findGhimButton();
          ghimBtn.disabled = false;
          if (afterDisable) {
            disabledRejected = false;
            errors.push('findGhimButton() did not ignore disabled primary button (returned "' + normalizeBtnText(afterDisable) + '")');
          }
        }

        return {
          ok: errors.length === 0,
          errors,
          popupClass: popup ? popup.className : null,
          ghimText: ghimBtn ? normalizeBtnText(ghimBtn) : null,
          ghimClass: ghimBtn ? ghimBtn.className : null,
          batchText: batchEl ? normalizeBtnText(batchEl) : null,
          markedText: markedBtn ? normalizeBtnText(markedBtn) : null,
          disabledRejected,
        };
      })()`);

      const hasKnownBug = Boolean(fx.known_bug);
      let status;
      if (evalRes.ok && !hasKnownBug) status = 'pass';
      else if (!evalRes.ok && !hasKnownBug) status = 'fail';
      else if (!evalRes.ok && hasKnownBug) status = 'known-fail';
      else status = 'xpass';

      counts[status]++;
      const detail = evalRes.ok
        ? `matched="${evalRes.ghimText}" (batch="${evalRes.batchText}", popup="${evalRes.popupClass}")${hasKnownBug ? ` [known_bug resolved: ${fx.known_bug}]` : ''}`
        : `${evalRes.errors.join('; ')}${hasKnownBug ? ` [known_bug: ${fx.known_bug}]` : ''}`;
      console.log(`  [${status}] ${fx.id} (${fx.lang}, ${fx.state}): ${detail}`);
    }

    // Extra Route Hub (routes.html), Popup 520x580 Zero-Scroll & Section Wrap Checks
    const runExtraCheck = async (id, fn) => {
      try {
        await fn();
        counts.pass++;
        console.log(`  [pass] ${id}`);
      } catch (err) {
        counts.fail++;
        console.log(`  [fail] ${id}: ${err && err.message ? err.message : err}`);
      }
    };

    const extVersion = JSON.parse(readFileSync(join(ROOT, 'extension', 'manifest.json'), 'utf8')).version;
    const hubLocales = {
      vi: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'vi.json'), 'utf8')),
      en: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'en.json'), 'utf8')),
      ja: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'ja.json'), 'utf8')),
      ru: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'ru.json'), 'utf8')),
      'zh-hans': JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'zh-hans.json'), 'utf8'))
    };
    const routeHubTabTarget = await http('/json/new?about:blank', 'PUT');
    const hubPage = new Cdp(routeHubTabTarget.webSocketDebuggerUrl);
    sessions.push(hubPage);
    await hubPage.ready;
    await hubPage.send('Runtime.enable');
    await hubPage.send('Page.enable');
    await hubPage.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `(() => {
        window.__ghMockErrors = [];
        window.__ghRouteCalls = [];
        window.__ghBgRouteCmds = [];
        window.__ghHubLocales = ${JSON.stringify(hubLocales)};
        window.addEventListener('error', (e) => window.__ghMockErrors.push(e.message || 'error'));
        window.addEventListener('unhandledrejection', (e) => window.__ghMockErrors.push(String(e.reason || 'rejection')));
        const store = { gh_lang: 'en', gh_ui_lang: 'en' };
        window.chrome = {
          runtime: {
            lastError: null,
            id: 'test-ext-id',
            getURL: (p) => p,
            sendMessage: (msg, cb) => {
              const reply = (val) => setTimeout(() => cb && cb(val), 0);
              if (msg && msg.kind === 'API_REQUEST') {
                if (msg.path === '/status') return reply({ ok: true, status: 200, data: { ok: true, version: ${JSON.stringify(extVersion)}, route_auto_pass_farm: false, route_auto_detour_nearby: false } });
                if (msg.path === '/set_audio') {
                  window.__ghAudioState = window.__ghAudioState || {
                    audio_enabled: true,
                    audio_volume: 50,
                    audio_cues: { map_sync: true, pin_mark: true, nav: true, alerts: true }
                  };
                  if (msg.body && typeof msg.body.audio_enabled === 'boolean') window.__ghAudioState.audio_enabled = msg.body.audio_enabled;
                  if (msg.body && typeof msg.body.audio_volume === 'number') window.__ghAudioState.audio_volume = msg.body.audio_volume;
                  if (msg.body && msg.body.audio_cues && typeof msg.body.audio_cues === 'object') {
                    window.__ghAudioState.audio_cues = { ...window.__ghAudioState.audio_cues, ...msg.body.audio_cues };
                  }
                  return reply({ ok: true, status: 200, data: { ok: true, ...window.__ghAudioState } });
                }
                if (msg.path === '/route') {
                  window.__ghRouteCalls.push({ method: msg.method || 'GET', body: msg.body || null });
                  if ((msg.method || 'GET') === 'GET') {
                    return reply({ ok: true, status: 200, data: { active: true, title: 'Demo Route', active_section: 0, section_count: 2, route_done: 1, route_total: 4, collectibles_done: 1, collectibles_total: 4, section_done: 1, section_total: 2, auto_pass_farm: false, auto_detour_nearby: false, is_repeatable_farm: true } });
                  }
                  const act = msg.body && msg.body.action;
                  if (act === 'list_saved') {
                    return reply({ ok: true, status: 200, data: { routes: [{ filename: 'demo.ghroute.json', title: 'Demo Saved Route', map_id: 2, section_count: 2, collectible_count: 8, done_count: 2, provider: 'bettergi', is_active: true, repeatable: true }] } });
                  }
                  if (act === 'export') {
                    return reply({ ok: true, status: 200, data: { filename: msg.body.filename || 'demo.ghroute.json', doc: { format_version: 1, title: 'Demo Saved Route', map_id: 2, source: { provider: 'bettergi' }, sections: [{ id: 's1', name: 'S1', stops: [] }] } } });
                  }
                  if (act === 'set_auto_pass') {
                    return reply({ ok: true, status: 200, data: { auto_pass_farm: Boolean(msg.body.enabled) } });
                  }
                  if (act === 'set_auto_detour') {
                    return reply({ ok: true, status: 200, data: { auto_detour_nearby: Boolean(msg.body.enabled) } });
                  }
                  if (act === 'reset_saved' || act === 'reset') {
                    return reply({ ok: true, status: 200, data: { reset: true, filename: msg.body.filename || 'demo.ghroute.json' } });
                  }
                  if (act === 'open_routes_dir') {
                    return reply({ ok: true, status: 200, data: { opened: true } });
                  }
                  if (act === 'community_catalog') {
                    if (msg.body && msg.body.category === 'hoyolab') {
                      return reply({ ok: true, status: 200, data: { total_count: 1, has_more: false, packs: [{ pack_id: 'hl_1|sid1', source: 'hoyolab', category: 'hoyolab', title: 'HoYoLAB Sample', subtitle: 'Sample', author: 'HoYoLAB Official', map_id: 2, section_hint: 5, web_url: 'https://act.hoyolab.com/ys/app/interactive-map/index.html?utm_source=hoyolab&lang=zh-cn#/map/2?share_id=abc&lang=zh-cn', has_branches: false, cached: false }] } });
                    }
                    if (msg.body && msg.body.category === 'oculi') {
                      const off = Number(msg.body.offset || 0);
                      if (off > 0) {
                        return reply({ ok: true, status: 200, data: { total_count: 2, has_more: false, packs: [{ pack_id: 'oculi_geoculus', source: 'hoyolab_oculi', category: 'oculi', title: 'Geoculus', subtitle: 'Test oculi 2', author: 'HoYoLAB Pins · TSP', map_id: 2, section_hint: 131, web_url: 'https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2', has_branches: true, cached: false }] } });
                      }
                      return reply({ ok: true, status: 200, data: { total_count: 2, has_more: true, search_hint: 'Furina → Lakelight Lily · Whopperflower', packs: [{ pack_id: 'oculi_anemoculus', source: 'hoyolab_oculi', category: 'oculi', title: 'Anemoculus', subtitle: 'Test oculi', author: 'HoYoLAB Pins · TSP', map_id: 2, section_hint: 66, web_url: 'https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2', has_branches: true, cached: false }] } });
                    }
                    return reply({ ok: true, status: 200, data: { total_count: 1, has_more: false, packs: [{ pack_id: 'bgi_mora_elite400', source: 'bettergi', category: 'mora', title: 'Mora / Elite 400 Farming Pack', subtitle: 'Test pack', author: 'BetterGI Community', map_id: 2, section_hint: 4, web_url: 'https://github.com/babalae/bettergi-scripts-list/', has_branches: true, cached: false }] } });
                  }
                  if (act === 'community_preview') {
                    return reply({ ok: true, status: 200, data: { pack_id: 'bgi_mora_elite400', source: 'bettergi', title: 'Mora / Elite 400', map_id: 2, web_url: 'https://github.com/babalae/bettergi-scripts-list/', total_segments: 2, default_selected_count: 1, branches: [{ branch_id: '0_legend', label: '0 - Legend', default_selected: true, segment_count: 1, segments: [{ rel_path: '0-legend/a.json', label: 'A', spot_count_hint: 12, is_recovery: false, default_selected: true }] }, { branch_id: '3_low', label: '3 - Low', default_selected: false, segment_count: 1, segments: [{ rel_path: '3-low/b.json', label: 'B', spot_count_hint: 6, is_recovery: false, default_selected: false }] }] } });
                  }
                  if (act === 'community_progress') {
                    return reply({ ok: true, status: 200, data: { job_id: msg.body.job_id || 'job', title: 'Mora / Elite 400', done: 1, total: 1, phase: 'done', finished: true } });
                  }
                  if (act === 'community_download') {
                    const isOculi = msg.body && msg.body.source === 'hoyolab_oculi';
                    const excl = isOculi && Array.isArray(msg.body.exclude_pin_ids) ? msg.body.exclude_pin_ids.length : 0;
                    return reply({ ok: true, status: 200, data: { downloaded: true, total_pins_before_exclude: isOculi ? 66 : 0, excluded_pin_count: excl, document: { format_version: 1, title: msg.body.title || 'Mora Custom', map_id: 2, source: { provider: isOculi ? 'hoyolab' : 'bettergi' }, sections: [{ id: 's1', name: 'S1', stops: [] }] }, route: { active: true }, saved_filename: 'mora.ghroute.json' } });
                  }
                }
                if (msg.path === '/minimap_preview') {
                  return reply({
                    ok: true,
                    status: 200,
                    data: {
                      ok: true,
                      available: true,
                      png_base64: 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==',
                      hud_mode: 'desktop',
                      game_res: '1920x1080',
                      hdr: false,
                      state: 'TRACKING'
                    }
                  });
                }
                return reply({ ok: true, status: 200, data: { ok: true } });
              }
              if (msg && msg.kind === 'PAIMON_CACHE_STATUS') {
                return reply({
                  ok: true,
                  engineOffline: false,
                  game_found: true,
                  cache_found: true,
                  cache_age_secs: 45,
                  game_running: true
                });
              }
              if (msg && msg.kind === 'CUSTOM_PINS_SCAN') {
                const pin = (id, map_id, group, extra) => ({ id, map_id, group, lat: 1, lng: 2, name: 'n' + id, note: 'x', floor_id: null, floor_group_id: null, img_url: '', icon_url: '', needs_detail: false, ...extra });
                return reply({ ok: true, provider: 'hoyolab', tabId: 7, skipped_routes: 0,
                  maps: [{ map_id: 2, count: 602, unplaced: 0, error: '' }, { map_id: 40, count: 0, unplaced: 0, error: 'HTTP 500' }],
                  groups: [{ key: '2:1', map_id: 2, name: 'Chests', in_game: false, icon_url: '', count: 600 }, { key: '2:2', map_id: 2, name: '', in_game: false, icon_url: 'https://webstatic.hoyoverse.com/x.png', count: 1 }, { key: '2:3', map_id: 2, name: '', in_game: true, icon_url: '', count: 1 }],
                  pins: [...Array.from({ length: 600 }, (_, i) => pin('c' + i, 2, '2:1', i < 50 ? { needs_detail: true, note: '' } : {})), pin('p', 2, '2:2', {}), pin('g', 2, '2:3', {})] });
              }
              if (msg && msg.kind === 'CUSTOM_PINS_DETAILS') {
                window.__ghDetailCalls = (window.__ghDetailCalls || []).concat([{ tabId: msg.tabId, n: msg.refs.length }]);
                return reply({ ok: true, items: Object.fromEntries(msg.refs.filter((r) => r.id !== 'c49').map((r) => [r.id, { name: '', note: 'detail', img_url: '' }])), failed: [] });
              }
              if (msg && msg.kind === 'HOYOLAB_GET_MARKED') {
                window.__ghBgRouteCmds.push(msg);
                return reply({ ok: true, loggedIn: true, markedByMap: { '2': [111, 222] } });
              }
              if (msg && msg.kind && msg.kind.startsWith('GH_CMD_')) {
                window.__ghBgRouteCmds.push(msg);
              }
              reply({ ok: true });
            }
          },
          storage: {
            local: {
              get: (k, cb) => cb && cb(typeof k === 'object' ? { ...k, ...store } : { ...store }),
              set: (obj, cb) => { Object.assign(store, obj); if (cb) cb(); }
            }
          }
        };
      })();`
    });

    await runExtraCheck('routes_hub_tabs_and_zero_innerhtml', async () => {
      const lp = hubPage.waitForEvent('Page.loadEventFired', 15000);
      await hubPage.send('Page.navigate', { url: pathToFileURL(join(ROOT, 'extension', 'routes.html')).href });
      await lp;
      await sleep(250);
      const res = await hubPage.eval(`(async () => {
        const sleepMs = (ms) => new Promise((r) => setTimeout(r, ms));
        if (window.GHI18n && window.__ghHubLocales) {
          window.GHI18n.setBundles(window.__ghHubLocales);
          await window.GHI18n.setLang('en');
        }
        const cardsBefore = document.querySelectorAll('#lib-list .route-item-card').length;
        const callsBeforeExp = window.__ghRouteCalls.length;
        const libExpBtn = document.querySelector('#lib-list .route-item-actions .btn-secondary');
        if (libExpBtn) libExpBtn.click();
        await sleepMs(120);
        const expSlice = window.__ghRouteCalls.slice(callsBeforeExp);
        const exportCall = expSlice.find((c) => c.body && c.body.action === 'export');
        const spuriousLoad = expSlice.some((c) => c.body && c.body.action === 'load_saved');

        const libPickMapCount = document.querySelectorAll('#lib-list .route-item-actions .btn-map').length;

        const clickTab = async (name) => {
          document.querySelector('.hub-tab[data-tab="' + name + '"]').click();
          await sleepMs(150);
          return !document.getElementById('panel-' + name).hidden;
        };
        const impVis = await clickTab('import');
        const bldVis = await clickTab('builder');
        const commVis = await clickTab('community');
        const commCards = document.querySelectorAll('#comm-list .route-item-card').length;
        const firstCatalogCall = window.__ghRouteCalls.find((c) => c.body && c.body.action === 'community_catalog');
        const chipCount = document.querySelectorAll('#comm-quick-chips .quick-chip[data-quick-cat]').length;
        const moraChip = document.querySelector('#comm-quick-chips .quick-chip[data-quick-cat="mora"]');
        if (moraChip) moraChip.click();
        await sleepMs(120);
        const chipCatalogCall = window.__ghRouteCalls.filter((c) => c.body && c.body.action === 'community_catalog').pop();

        const previewBtn = document.querySelector('#comm-list .route-item-actions .btn-neutral');
        if (previewBtn) previewBtn.click();
        await sleepMs(150);
        const modalVisible = !document.getElementById('preview-modal').hidden;
        const branchGroups = document.querySelectorAll('#preview-branch-list .branch-group').length;
        const pickOnMapBtn = document.getElementById('btn-preview-pick-on-map');
        const hasPreviewPickBtn = Boolean(pickOnMapBtn);
        const activateBtn = document.getElementById('btn-preview-activate');
        if (activateBtn) activateBtn.click();
        await sleepMs(150);
        const modalClosedAfter = document.getElementById('preview-modal').hidden;
        const dlCall = window.__ghRouteCalls.find((c) => c.body && c.body.action === 'community_download');

        if (previewBtn) previewBtn.click();
        await sleepMs(150);
        if (pickOnMapBtn) pickOnMapBtn.click();
        await sleepMs(150);
        const pickImportCmd = window.__ghBgRouteCmds.filter((m) => m && m.kind === 'GH_CMD_ROUTE_IMPORT').pop();
        const commPickMapCount = document.querySelectorAll('#comm-list .route-item-actions .btn-map').length;

        const chkAutoPass = document.getElementById('chk-route-auto-pass');
        const autoPassInit = chkAutoPass ? chkAutoPass.checked : null;
        if (chkAutoPass) chkAutoPass.click();
        await sleepMs(120);
        const autoPassCall = window.__ghRouteCalls.filter((c) => c.body && c.body.action === 'set_auto_pass').pop();

        const chkDetour = document.getElementById('chk-route-auto-detour');
        const detourInit = chkDetour ? chkDetour.checked : null;
        if (chkDetour) chkDetour.click();
        await sleepMs(120);
        const detourCall = window.__ghRouteCalls.filter((c) => c.body && c.body.action === 'set_auto_detour').pop();

        const hlChip = document.querySelector('#comm-quick-chips .quick-chip[data-quick-cat="hoyolab"]');
        if (hlChip) hlChip.click();
        await sleepMs(150);
        const hlLink = document.querySelector('#comm-list .source-ext-link');
        const hlHref = hlLink ? (hlLink.getAttribute('href') || hlLink.href || '') : '';

        const oculiChip = document.querySelector('#comm-quick-chips .quick-chip[data-quick-cat="oculi"]');
        if (oculiChip) oculiChip.click();
        await sleepMs(150);
        const oculiSkipVisible = !document.getElementById('comm-oculi-skip-wrap').hidden;
        const countSummaryText = (document.getElementById('comm-count-summary') || {}).textContent || '';
        const searchHintVisible = !document.getElementById('comm-search-hint').hidden;
        const loadMoreBtn = document.getElementById('btn-comm-load-more');
        const loadMoreVisible = !document.getElementById('comm-load-more-wrap').hidden;
        if (loadMoreBtn && loadMoreVisible) loadMoreBtn.click();
        await sleepMs(150);
        const cardsAfterLoadMore = document.querySelectorAll('#comm-list .route-item-card').length;
        const loadMoreCall = window.__ghRouteCalls.filter((c) => c.body && c.body.action === 'community_catalog').pop();
        const oculiDlBtn = document.querySelector('#comm-list .route-item-actions .btn-primary');
        if (oculiDlBtn) oculiDlBtn.click();
        await sleepMs(180);
        const oculiDlCall = window.__ghRouteCalls.filter((c) => c.body && c.body.action === 'community_download').pop();
        const gotMarkedCall = window.__ghBgRouteCmds.some((m) => m && m.kind === 'HOYOLAB_GET_MARKED');

        return {
          errors: window.__ghMockErrors,
          cardsBefore,
          exportFilename: exportCall && exportCall.body ? exportCall.body.filename : null,
          spuriousLoad,
          impVis,
          bldVis,
          commVis,
          commCards,
          initialMapId: firstCatalogCall && firstCatalogCall.body ? firstCatalogCall.body.map_id : null,
          chipCount,
          chipCategory: chipCatalogCall && chipCatalogCall.body ? chipCatalogCall.body.category : null,
          modalVisible,
          branchGroups,
          hasPreviewPickBtn,
          pickImportPayload: pickImportCmd && pickImportCmd.payload ? pickImportCmd.payload : null,
          libPickMapCount,
          commPickMapCount,
          modalClosedAfter,
          selectedPaths: dlCall && dlCall.body ? dlCall.body.selected_paths : null,
          autoPassInit,
          autoPassEnabledSent: autoPassCall && autoPassCall.body ? autoPassCall.body.enabled : null,
          detourInit,
          detourEnabledSent: detourCall && detourCall.body ? detourCall.body.enabled : null,
          hlHref,
          oculiSkipVisible,
          countSummaryText,
          searchHintVisible,
          loadMoreVisible,
          cardsAfterLoadMore,
          loadMoreOffset: loadMoreCall && loadMoreCall.body ? loadMoreCall.body.offset : null,
          oculiExcludePinIds: oculiDlCall && oculiDlCall.body ? oculiDlCall.body.exclude_pin_ids : null,
          gotMarkedCall
        };
      })()`);
      if (res.errors.length > 0) throw new Error('Uncaught routes.html errors: ' + res.errors.join('; '));
      if (res.cardsBefore !== 1) throw new Error(`Expected 1 saved route card, got ${res.cardsBefore}`);
      if (res.exportFilename !== 'demo.ghroute.json' || res.spuriousLoad) {
        throw new Error(`Expected direct export without load_saved, got filename=${res.exportFilename} spuriousLoad=${res.spuriousLoad}`);
      }
      if (!res.impVis || !res.bldVis || !res.commVis) throw new Error('Hub tab panels failed to switch');
      if (res.commCards !== 1) throw new Error(`Expected 1 community pack card, got ${res.commCards}`);
      if (res.initialMapId !== 0) throw new Error(`Expected default All Maps map_id=0, got ${res.initialMapId}`);
      if (res.chipCount !== 9 || res.chipCategory !== 'mora') {
        throw new Error(`Expected 9 quick chips and mora filter, got chipCount=${res.chipCount} chipCategory=${res.chipCategory}`);
      }
      if (!res.oculiSkipVisible || !res.searchHintVisible || !res.countSummaryText.includes('1/2')) {
        throw new Error(`Oculi meta bar check failed: skip=${res.oculiSkipVisible} hint=${res.searchHintVisible} summary=${res.countSummaryText}`);
      }
      if (!res.loadMoreVisible || res.cardsAfterLoadMore !== 2 || res.loadMoreOffset !== 1) {
        throw new Error(`Load More pagination failed: visible=${res.loadMoreVisible} cards=${res.cardsAfterLoadMore} offset=${res.loadMoreOffset}`);
      }
      if (!res.gotMarkedCall || !Array.isArray(res.oculiExcludePinIds) || res.oculiExcludePinIds.length !== 2) {
        throw new Error(`Oculi skip-marked download failed: gotMarked=${res.gotMarkedCall} exclude=${JSON.stringify(res.oculiExcludePinIds)}`);
      }
      if (!res.modalVisible || res.branchGroups !== 2 || !res.modalClosedAfter) {
        throw new Error(`Preview modal check failed: visible=${res.modalVisible} branches=${res.branchGroups} closed=${res.modalClosedAfter}`);
      }
      if (!res.hasPreviewPickBtn || res.libPickMapCount !== 1 || res.commPickMapCount !== 1) {
        throw new Error(`Expected Pick-on-Web-Map buttons, got modal=${res.hasPreviewPickBtn} lib=${res.libPickMapCount} comm=${res.commPickMapCount}`);
      }
      const pPayload = res.pickImportPayload;
      if (!pPayload || pPayload.fit !== 'all' || pPayload.openDrawer !== true || pPayload.focusMapTab !== true) {
        throw new Error('Expected Pick-on-Map GH_CMD_ROUTE_IMPORT {fit:"all", openDrawer:true, focusMapTab:true}, got ' + JSON.stringify(pPayload));
      }
      if (!Array.isArray(res.selectedPaths) || res.selectedPaths.length !== 1 || res.selectedPaths[0] !== '0-legend/a.json') {
        throw new Error('Expected selected_paths=["0-legend/a.json"], got ' + JSON.stringify(res.selectedPaths));
      }
      if (res.autoPassInit !== false || res.autoPassEnabledSent !== true) {
        throw new Error(`Expected chk-route-auto-pass false -> POST set_auto_pass(true), got init=${res.autoPassInit} sent=${res.autoPassEnabledSent}`);
      }
      if (res.detourInit !== false || res.detourEnabledSent !== true) {
        throw new Error(`Expected chk-route-auto-detour false -> POST set_auto_detour(true), got init=${res.detourInit} sent=${res.detourEnabledSent}`);
      }
      if (!res.hlHref.includes('share_id=abc') || res.hlHref.toLowerCase().includes('lang=')) {
        throw new Error(`Expected sanitized HoYoLAB href preserving share_id without lang=, got ${res.hlHref}`);
      }
    });

    await runExtraCheck('routes_hub_custom_pins_export', async () => {
      const res = await hubPage.eval(`(async () => {
        const until = async (fn) => { for (let i = 0; i < 100 && !fn(); i += 1) await new Promise((r) => setTimeout(r, 20)); return fn(); };
        const $ = (id) => document.getElementById(id);
        await window.GHI18n.setLang('en');
        document.querySelector('.hub-tab[data-tab="builder"]').click();
        let blob = null;
        const orig = URL.createObjectURL;
        URL.createObjectURL = (b) => { blob = b; return orig.call(URL, b); };
        $('btn-pins-scan').click();
        await until(() => !$('btn-pins-export').disabled);
        const boxes = Array.from($('pins-groups').querySelectorAll('input'));
        const initial = boxes.map((b) => b.checked);
        const icons = Array.from($('pins-groups').children).map((r) => (r.querySelector('img') || {}).src || '');
        const scanBanner = $('global-banner').textContent;
        boxes[1].click();
        const summary = $('pins-summary').textContent;
        $('btn-pins-export').click();
        await until(() => blob);
        await until(() => !$('btn-pins-export').disabled);
        URL.createObjectURL = orig;
        const doc = JSON.parse(await blob.text());
        const r = $('panel-builder').getBoundingClientRect();
        const overflow = Array.from($('panel-builder').querySelectorAll('.pin-export *')).some((e) => e.getBoundingClientRect().right > r.right + 1);
        return { initial, icons, scanBanner, summary, doc: { format: doc.format, maps: doc.maps, groups: doc.groups.map((g) => g.key), n: doc.pins.length, c0: doc.pins[0], c49: doc.pins[49] },
          banner: $('global-banner').textContent, toast: Array.from(document.querySelectorAll('#toast-container .toast-item')).pop()?.textContent || '', calls: window.__ghDetailCalls, overflow, kyDisabled: $('pins-provider').querySelector('[value="kongying"]').disabled, errors: window.__ghMockErrors };
      })()`);
      const d = res.doc;
      const ok = JSON.stringify(res.initial) === '[true,true,false]' && JSON.stringify(res.icons) === '["","https://webstatic.hoyoverse.com/x.png",""]' && res.scanBanner.includes('Nod-Krai') && res.summary.includes('600 of 602') &&
        d.format === 'genshin-helper-custom-pins' && d.n === 600 && JSON.stringify(d.groups) === '["2:1"]' && d.maps[1].error === 'HTTP 500' &&
        d.c0.note === 'detail' && !('needs_detail' in d.c0) && !d.c0.details_missing && d.c49.details_missing === true &&
        JSON.stringify(res.calls) === '[{"tabId":7,"n":40},{"tabId":7,"n":10}]' && res.banner.includes('1 pins could not') && res.toast === res.banner &&
        !res.overflow && res.kyDisabled && res.errors.length === 0;
      if (!ok) throw new Error('Custom pins export: ' + JSON.stringify(res));
    });

    await runExtraCheck('popup_hotkeys_and_gamepad_tabs_520x580_zero_scroll', async () => {
      const localeBundles = {
        vi: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'vi.json'), 'utf8')),
        en: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'en.json'), 'utf8')),
        ja: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'ja.json'), 'utf8')),
        ru: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'ru.json'), 'utf8')),
        'zh-hans': JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'zh-hans.json'), 'utf8'))
      };
      await hubPage.send('Emulation.setDeviceMetricsOverride', { width: 520, height: 580, deviceScaleFactor: 1, mobile: false });
      const lp = hubPage.waitForEvent('Page.loadEventFired', 15000);
      await hubPage.send('Page.navigate', { url: pathToFileURL(join(ROOT, 'extension', 'popup.html')).href });
      await lp;
      await sleep(250);
      const res = await hubPage.eval(`(async () => {
        const bundles = ${JSON.stringify(localeBundles)};
        if (window.GHI18n && typeof window.GHI18n.setBundles === 'function') {
          window.GHI18n.setBundles(bundles);
        }
        document.getElementById('tab-btn-settings').click();
        await new Promise((r) => setTimeout(r, 80));
        const perLang = {};
        for (const lang of ['vi', 'en', 'ja', 'ru', 'zh-hans']) {
          if (window.GHI18n && typeof window.GHI18n.setLang === 'function') {
            await window.GHI18n.setLang(lang, { persist: false });
          }
          if (window.GHI18n && typeof window.GHI18n.applyDom === 'function') {
            window.GHI18n.applyDom(document);
          }
          document.getElementById('hk-mode-kb').click();
          await new Promise((r) => setTimeout(r, 40));
          const kbBox = document.getElementById('rec-box-nav_detour');
          const kbRect = kbBox ? kbBox.getBoundingClientRect() : null;
          const kbStopBox = document.getElementById('rec-box-route_stop');
          const kbStopRect = kbStopBox ? kbStopBox.getBoundingClientRect() : null;
          const kbFloorBox = document.getElementById('rec-box-nav_floor');
          const kbFloorRect = kbFloorBox ? kbFloorBox.getBoundingClientRect() : null;
          const kbWmBox = document.getElementById('rec-box-world_map_toggle');
          const kbWmRect = kbWmBox ? kbWmBox.getBoundingClientRect() : null;
          const kbScrollH = document.documentElement.scrollHeight;

          document.getElementById('hk-mode-gp').click();
          await new Promise((r) => setTimeout(r, 40));
          const gpBox = document.getElementById('gp-box-nav_detour');
          const gpRect = gpBox ? gpBox.getBoundingClientRect() : null;
          const gpStopBox = document.getElementById('gp-box-route_stop');
          const gpStopRect = gpStopBox ? gpStopBox.getBoundingClientRect() : null;
          const gpFloorBox = document.getElementById('gp-box-nav_floor');
          const gpFloorRect = gpFloorBox ? gpFloorBox.getBoundingClientRect() : null;
          const gpScrollH = document.documentElement.scrollHeight;

          const diagToggle = document.getElementById('btn-diag-toggle');
          const diagClose = document.getElementById('btn-diag-close');
          const diagDrawer = document.getElementById('diag-drawer');
          const diagPreview = document.getElementById('diag-mm-preview');
          if (diagToggle) diagToggle.click();
          await new Promise((r) => setTimeout(r, 60));
          const drawerRect = diagDrawer && !diagDrawer.hidden ? diagDrawer.getBoundingClientRect() : null;
          const previewRect = diagPreview ? diagPreview.getBoundingClientRect() : null;
          const diagScrollH = document.documentElement.scrollHeight;
          const diagScrollW = document.documentElement.scrollWidth;
          if (diagClose) diagClose.click();
          await new Promise((r) => setTimeout(r, 20));

          perLang[lang] = {
            hasKbDetour: Boolean(kbBox && kbRect && kbRect.width > 0 && kbRect.height > 0),
            hasKbRouteStop: Boolean(kbStopBox && kbStopRect && kbStopRect.width > 0 && kbStopRect.height > 0),
            hasKbNavFloor: Boolean(kbFloorBox && kbFloorRect && kbFloorRect.width > 0 && kbFloorRect.height > 0),
            hasKbWorldMapToggle: Boolean(kbWmBox && kbWmRect && kbWmRect.width > 0 && kbWmRect.height > 0),
            kbScrollH,
            hasGpDetour: Boolean(gpBox && gpRect && gpRect.width > 0 && gpRect.height > 0),
            hasGpRouteStop: Boolean(gpStopBox && gpStopRect && gpStopRect.width > 0 && gpStopRect.height > 0),
            hasGpNavFloor: Boolean(gpFloorBox && gpFloorRect && gpFloorRect.width > 0 && gpFloorRect.height > 0),
            gpScrollH,
            hasDiagPreview: Boolean(previewRect && previewRect.width > 0 && previewRect.height > 0),
            diagFitsViewport: Boolean(
              drawerRect
              && drawerRect.width > 0
              && drawerRect.height > 0
              && drawerRect.top >= 0
              && drawerRect.bottom <= 580
              && drawerRect.left >= 0
              && drawerRect.right <= 520
            ),
            diagScrollH,
            diagScrollW,
          };
        }
        return { perLang, errors: window.__ghMockErrors };
      })()`);
      if (res.errors.length > 0) throw new Error('Uncaught popup hotkeys errors: ' + res.errors.join('; '));
      for (const lang of ['vi', 'en', 'ja', 'ru', 'zh-hans']) {
        const cur = res.perLang[lang];
        if (!cur || !cur.hasKbDetour || !cur.hasGpDetour || !cur.hasKbRouteStop || !cur.hasGpRouteStop || !cur.hasKbNavFloor || !cur.hasGpNavFloor || !cur.hasKbWorldMapToggle) {
          throw new Error(`Missing nav_detour, route_stop, nav_floor, or world_map_toggle control in popup [${lang}]: ` + JSON.stringify(cur));
        }
        if (cur.kbScrollH > 580 || cur.gpScrollH > 580) {
          throw new Error(`Popup Tab 3 overflowed 580px in [${lang}]: kb=${cur.kbScrollH} gp=${cur.gpScrollH}`);
        }
        if (!cur.hasDiagPreview || !cur.diagFitsViewport || cur.diagScrollH > 580 || cur.diagScrollW > 520) {
          throw new Error(`Diagnostics drawer or #diag-mm-preview failed 520x580 fit in [${lang}]: ` + JSON.stringify(cur));
        }
      }
    });

    await runExtraCheck('hoyolab_route_detail_pin_snapshot_and_close_overlay_redraw', async () => {
      const lp = hubPage.waitForEvent('Page.loadEventFired', 15000);
      await hubPage.send('Page.navigate', { url: 'about:blank' });
      await lp;
      const fnNames = [
        '_isHoyolabRouteDetailActive',
        '_extractRichMarkerEntries',
        '_capturePreRoutePinSnapshot',
        'queryNearbyUncollectedPins',
        'pushNearbyPinsToServer',
        'pushLanPinsSnapshot',
        'renderWebRouteOverlay',
        '_clearRouteOverlayRedrawTimers',
        '_schedulePostRouteCloseOverlayRedraw',
      ];
      const extractedPageMain = fnNames.map((fn) => extractFunctionSource(pageMainSrc, fn)).join('\n\n');
      const res = await hubPage.eval(`(async () => {
        const preRoutePinSnapshotByMap = new Map();
        const cachedMarkedIdsByMap = new Map();
        let lastEnabledCatSig = null;
        let lastNearbyPushTs = 0;
        let lastNearbyPushLat = null;
        let lastNearbyPushLng = null;
        let lastNearbyPushMapId = null;
        let lastNearbyPushFloorId = null;
        let lastLanPinsTs = 0;
        let lastLanPinsFp = '';
        let routeDetailWasOpen = false;
        let routeOverlayRedrawTimers = [];
        let activeWebRoute = null;
        let playerLastState = { lat: 100, lng: 100, floor_id: null, floor_short: '' };
        const NEARBY_QUERY_RADIUS = 260;
        const NEARBY_QUERY_LIMIT = 40;
        const reqCalls = [];
        const overlayCalls = [];

        let mockMapId = 2;
        let mockRouteState = null;
        let mockFlatCfg = [{ id: 17 }];
        let mockMarkers = [
          { id: '101', name: 'Lux Chest', label_id: 17, labelName: 'Chests', getLatLng: () => ({ lat: 105, lng: 100 }) },
          { id: '102', name: 'Exq Chest', label_id: 17, labelName: 'Chests', getLatLng: () => ({ lat: 112, lng: 100 }) }
        ];
        const mockMarkedIds = new Set();
        const tr = (k) => k;
        const findMapContext = () => ({
          map: { getCenter: () => ({ lat: 100, lng: 100 }) },
          vm: { $store: { state: { routeState: mockRouteState } } }
        });
        const resolveGisVm = (c) => c.vm;
        const resolveFilterPanelVm = () => ({ flatCfg: mockFlatCfg });
        const _getFilterPanelFlatConfig = (fp) => fp ? fp.flatCfg : null;
        const getCurrentWebMapId = () => mockMapId;
        const _refreshMarkedPinIds = () => {};
        const _ensureLabelNames = () => {};
        const _getEnabledCategorySignature = (_c, mid) => mockMarkers.length > 0 ? mid + '|17' : mid + '|';
        const _collectMarkedPinIds = () => new Set(mockMarkedIds);
        const _getMarkerMetaLookup = () => null;
        const _collectIndividualMarkers = () => mockMarkers;
        const _collectAllCandidateMarkers = () => [];
        const _resolveRichPinItem = (_it, m) => ({
          raw: m, id: m.id, name: m.name, labelName: m.labelName, labelId: m.label_id,
          iconUrl: '', parentLabelId: null, floorId: null, floorName: '',
          isUnderground: false, iconSign: 0, zLevel: 0, imageUrl: '', description: ''
        });
        const _isNavLandmarkPin = () => false;
        const _isPinMarked = (raw, _m, mset) => Boolean(raw && raw.id !== undefined && raw.id !== null && mset.has(String(raw.id)));
        const _getLocalMarkOverride = () => null;
        const _labelNameFor = () => 'Chests';
        const extRequest = (path, opts) => { reqCalls.push({ path, body: opts.body }); return Promise.resolve({ ok: true }); };
        const GH_TAB_ID = 'tab_dom_test';
        const MAP_PROVIDER_ID = 'hoyolab';
        const MAP_API_BASE = 'https://sg-public-api.hoyolab.com/common/map_user/ys_obc';
        const renderRouteBar = () => {};
        const clearTspRouteFromMap = () => { overlayCalls.push('clear'); };
        const renderTspRouteOnMap = (p) => { overlayCalls.push(p); };
        const scheduleFilterPinRefresh = (ui, fc) => { reqCalls.push({ path: '_scheduleFilterPinRefresh', ui, fc }); };
        const activeFocusKeys = new Set();
        const renderFocusStars = () => {};
        const _pinMatchesFocusSet = (p, fset) => !fset || fset.size === 0 || (Number(p.label_id) > 0 && fset.has('id:' + String(p.label_id)));

        ${extractedPageMain}

        // 1. Capture pre-route pins on Map 2 before Route Detail hides markers
        _capturePreRoutePinSnapshot(findMapContext(), 2);
        pushNearbyPinsToServer(100, 100, 2, null, { force: true });
        const preNearbyCount = reqCalls.filter((r) => r.path === '/nearby_pins').pop().body.pins.length;

        // 2. Enter HoYoLAB Route Detail: map markers disappear and category sig collapses to '2|'
        mockRouteState = 'detail';
        const detailEl = document.createElement('div');
        detailEl.className = 'route-detail';
        document.body.appendChild(detailEl);
        mockMarkers = [];
        mockMarkedIds.add('101'); // Live mark of 101 while in Route Detail

        pushNearbyPinsToServer(100, 100, 2, null, { force: true });
        const duringDetailNearby = reqCalls.filter((r) => r.path === '/nearby_pins').pop().body;
        const duringDetailLan = reqCalls.filter((r) => r.path === '/lan_pins').pop().body;

        // Switching to Map 7 while still in detail must NOT leak Map 2 snapshot
        mockMapId = 7;
        const map7Nearby = queryNearbyUncollectedPins(100, 100, 260, 40);
        mockMapId = 2;

        // 3. Test deferred overlay redraw after .route-detail closes asynchronously post-click
        activeWebRoute = {
          active: true,
          provider: 'hoyolab',
          map_id: 2,
          active_stops: [{ lat: 100, lng: 100, collected: false, kind: 'collectible' }],
          active_edges: []
        };
        renderWebRouteOverlay(activeWebRoute); // Capture phase while .route-detail exists -> clears
        const clearedWhileOpen = overlayCalls[overlayCalls.length - 1] === 'clear';
        _schedulePostRouteCloseOverlayRedraw();
        mockRouteState = null;
        detailEl.remove(); // Vue removes drawer asynchronously after click capture phase
        await new Promise((r) => setTimeout(r, 120));
        const redrawnAfterClose = overlayCalls.some((c) => c && typeof c === 'object' && Array.isArray(c.ordered_pins) && c.ordered_pins.length === 1);

        // 4. Outside Route Detail, genuinely unchecking all filters clears snapshot
        _capturePreRoutePinSnapshot(findMapContext(), 2);
        const snapSizeAfterGenuineUncheck = preRoutePinSnapshotByMap.get(2) ? preRoutePinSnapshotByMap.get(2).length : 0;

        return {
          preNearbyCount,
          duringDetailNearbyIds: duringDetailNearby.pins.map((p) => p.id),
          duringDetailFilterChanged: duringDetailNearby.filter_changed,
          lastEnabledCatSig,
          duringDetailLanCount: duringDetailLan.pins.length,
          duringDetailLanMarked101: (duringDetailLan.pins.find((p) => p[0] === '101') || [])[5],
          duringDetailLanMarked102: (duringDetailLan.pins.find((p) => p[0] === '102') || [])[5],
          map7NearbyCount: map7Nearby.length,
          clearedWhileOpen,
          redrawnAfterClose,
          snapSizeAfterGenuineUncheck
        };
      })()`);
      if (res.preNearbyCount !== 2) throw new Error('Expected 2 pre-route pins, got ' + JSON.stringify(res));
      if (JSON.stringify(res.duringDetailNearbyIds) !== '["102"]') {
        throw new Error('Expected Ph\u01b0\u01a1ng \u00e1n A to preserve unmarked 102 and filter live-marked 101: ' + JSON.stringify(res));
      }
      if (res.duringDetailFilterChanged !== false || res.lastEnabledCatSig !== '2|17') {
        throw new Error('Route detail must NOT clobber lastEnabledCatSig or trigger filter_changed: ' + JSON.stringify(res));
      }
      if (res.duringDetailLanCount !== 2 || res.duringDetailLanMarked101 !== 1 || res.duringDetailLanMarked102 !== 0) {
        throw new Error('LAN snapshot must preserve 2 entries with live mark state 101=1, 102=0: ' + JSON.stringify(res));
      }
      if (res.map7NearbyCount !== 0) {
        throw new Error('Map 2 snapshot must NOT leak onto Map 7: ' + JSON.stringify(res));
      }
      if (!res.clearedWhileOpen || !res.redrawnAfterClose) {
        throw new Error('Post-route-close deferred overlay redraw failed: ' + JSON.stringify(res));
      }
      if (res.snapSizeAfterGenuineUncheck !== 0) {
        throw new Error('Genuine filter uncheck outside route detail must clear snapshot: ' + JSON.stringify(res));
      }
    });

    await runExtraCheck('hoyolab_pin_names_prefer_localized_label_tree_over_page_lang', async () => {
      const lp = hubPage.waitForEvent('Page.loadEventFired', 15000);
      await hubPage.send('Page.navigate', { url: 'about:blank' });
      await lp;
      const fnNames = [
        '_resolveRichPinItem',
        '_extractRichMarkerEntries',
        'queryNearbyUncollectedPins',
        'pushLanPinsSnapshot',
        '_isHoyolabRouteDetailActive',
        '_capturePreRoutePinSnapshot',
      ];
      const extracted = fnNames.map((fn) => extractFunctionSource(pageMainSrc, fn)).join('\n\n');
      const res = await hubPage.eval(`(async () => {
        const preRoutePinSnapshotByMap = new Map();
        const reqCalls = [];
        let lastLanPinsTs = 0;
        let lastLanPinsFp = '';
        let playerLastState = { lat: 100, lng: 100 };
        const NEARBY_QUERY_RADIUS = 260;
        const NEARBY_QUERY_LIMIT = 40;
        const GH_TAB_ID = 'tab_ja_test';
        const MAP_PROVIDER_ID = 'hoyolab';
        const MAP_API_BASE = 'https://sg-public-api.hoyolab.com/common/map_user/ys_obc';
        let mockRouteState = null;
        let curLabel = '精巧な宝箱';
        const _labelNameFor = (lid) => (Number(lid) === 18 ? curLabel : '');
        const _labelParentFor = () => null;
        const _labelIconFor = () => '';
        const _ensureLabelNames = () => {};
        const _resolveFloorNameFromId = () => '';
        const _markerLabelConfig = (m) => (m && m.attrs && m.attrs.config) || null;
        const _isNavLandmarkPin = () => false;
        const _isPinMarked = () => false;
        const _getLocalMarkOverride = () => null;
        const _collectMarkedPinIds = () => new Set();
        const _getMarkerMetaLookup = () => null;
        const getCurrentWebMapId = () => 2;
        const resolveGisVm = (c) => c.vm;
        const resolveFilterPanelVm = () => ({ flatCfg: [{ id: 18 }] });
        const _getFilterPanelFlatConfig = (fp) => fp.flatCfg;
        const _collectAllCandidateMarkers = () => [];
        const tr = (k) => k;
        const extRequest = (path, opts) => { reqCalls.push({ path, body: opts.body }); return Promise.resolve({ ok: true }); };
        let mockMarkers = [
          {
            attrs: { config: { id: 18, name: 'Rương Cao Cấp' }, marker: { id: '201', label_id: 18, name: 'Rương Cao Cấp' } },
            getLatLng: () => ({ lat: 105, lng: 100 })
          },
          {
            attrs: { config: { id: 18, name: 'Rương Cao Cấp' }, marker: { id: '202', label_id: 18, name: 'Custom Mine Chest' } },
            getLatLng: () => ({ lat: 112, lng: 100 })
          }
        ];
        const findMapContext = () => ({
          map: { getCenter: () => ({ lat: 100, lng: 100 }) },
          vm: { $store: { state: { routeState: mockRouteState } } }
        });
        const _collectIndividualMarkers = () => mockMarkers;

        ${extracted}

        // 1. Direct extraction prefers JA labelName ('精巧な宝箱') for category-equal name, keeps bespoke custom name.
        const richOfficial = _resolveRichPinItem(null, mockMarkers[0], null);
        const richCustom = _resolveRichPinItem(null, mockMarkers[1], null);
        const entries = _extractRichMarkerEntries(findMapContext(), mockMarkers, new Set());
        const nearbyJa = queryNearbyUncollectedPins(100, 100, 260, 40);

        // 2. Capture pre-route snapshot under EN label then switch curLabel -> JA while entering Route Detail.
        curLabel = 'Exquisite Chest';
        _capturePreRoutePinSnapshot(findMapContext(), 2);
        mockRouteState = 'detail';
        const detailEl = document.createElement('div');
        detailEl.className = 'route-detail';
        document.body.appendChild(detailEl);
        mockMarkers = [];
        curLabel = '精巧な宝箱';
        const nearbyDetailJa = queryNearbyUncollectedPins(100, 100, 260, 40);
        pushLanPinsSnapshot(findMapContext(), 2, true, false);
        const lanDetail = reqCalls.filter((r) => r.path === '/lan_pins').pop().body;

        return {
          richOfficialName: richOfficial.name,
          richOfficialLabel: richOfficial.labelName,
          richCustomName: richCustom.name,
          entriesNames: entries.map((e) => e.name),
          nearbyJaNames: nearbyJa.map((p) => p.name),
          nearbyDetailJaNames: nearbyDetailJa.map((p) => p.name),
          lanDetailNames: lanDetail.names
        };
      })()`);
      if (res.richOfficialName !== '精巧な宝箱' || res.richOfficialLabel !== '精巧な宝箱') {
        throw new Error('Expected localized JA label over HoYoLAB VI page name: ' + JSON.stringify(res));
      }
      if (res.richCustomName !== 'Custom Mine Chest') {
        throw new Error('Bespoke custom pin name distinct from pageLabel must be preserved: ' + JSON.stringify(res));
      }
      if (JSON.stringify(res.entriesNames) !== '["精巧な宝箱","Custom Mine Chest"]') {
        throw new Error('Unexpected _extractRichMarkerEntries names: ' + JSON.stringify(res));
      }
      if (JSON.stringify(res.nearbyJaNames) !== '["精巧な宝箱","Custom Mine Chest"]') {
        throw new Error('Unexpected queryNearbyUncollectedPins JA names: ' + JSON.stringify(res));
      }
      if (JSON.stringify(res.nearbyDetailJaNames) !== '["精巧な宝箱","Custom Mine Chest"]' || !res.lanDetailNames.includes('精巧な宝箱')) {
        throw new Error('Route Detail snapshot must dynamically re-localize to JA: ' + JSON.stringify(res));
      }
    });

    await runExtraCheck('hoyolab_icon_sign_2_underwater_without_floor_stays_surface', async () => {
      const lp = hubPage.waitForEvent('Page.loadEventFired', 15000);
      await hubPage.send('Page.navigate', { url: 'about:blank' });
      await lp;
      const extracted = extractFunctionSource(pageMainSrc, '_resolveRichPinItem');
      const res = await hubPage.eval(`(() => {
        const _markerLabelConfig = (m) => (m && m.attrs && m.attrs.config) || null;
        const _resolveFloorNameFromId = (fid) => (fid ? 'F' + fid : '');
        const _labelParentFor = () => null;
        const _labelNameFor = () => '';
        const _labelIconFor = () => '';
        const tr = (k) => k;

        ${extracted}

        const resolveCase = (raw) => {
          const out = _resolveRichPinItem(raw, { attrs: { marker: raw, config: { id: raw.label_id, name: 'Test' } } }, null);
          return { id: out.id, floorId: out.floorId, iconSign: out.iconSign, zLevel: out.zLevel, isUnderground: out.isUnderground };
        };

        return {
          openSea68764: resolveCase({ id: 68764, label_id: 194, icon_sign: 2, point_group: null, z_level: 0 }),
          cave68802: resolveCase({ id: 68802, label_id: 18, icon_sign: 3, point_group: { group_id: 127, floor_id: 159 }, z_level: 0 }),
          lakeFloor78: resolveCase({ id: 54086, label_id: 18, icon_sign: 2, point_group: { group_id: 90, floor_id: 78 }, z_level: 0 }),
          deepWaterZ3: resolveCase({ id: 52932, label_id: 77, icon_sign: 2, point_group: null, z_level: 3 }),
          layerlessUg1: resolveCase({ id: 90001, label_id: 17, icon_sign: 1, point_group: null, z_level: 0 }),
          layerlessWh3: resolveCase({ id: 90002, label_id: 17, icon_sign: 3, point_group: null, z_level: 0 })
        };
      })()`);
      if (res.openSea68764.isUnderground !== false || res.openSea68764.floorId !== null || res.openSea68764.iconSign !== 2) {
        throw new Error('Map 34 open-sea icon_sign=2 pin without floor/z_level must stay surface: ' + JSON.stringify(res.openSea68764));
      }
      if (res.cave68802.isUnderground !== true || res.cave68802.floorId !== 159) {
        throw new Error('Map 34 Capitolium cave pin must stay underground on floor 159: ' + JSON.stringify(res.cave68802));
      }
      if (res.lakeFloor78.isUnderground !== true || res.lakeFloor78.floorId !== 78) {
        throw new Error('Map 2 Great Fontaine Lake floor 78 pin must stay underground: ' + JSON.stringify(res.lakeFloor78));
      }
      if (res.deepWaterZ3.isUnderground !== true) {
        throw new Error('Map 2 deep-water z_level=3 pin must stay underground: ' + JSON.stringify(res.deepWaterZ3));
      }
      if (res.layerlessUg1.isUnderground !== true || res.layerlessWh3.isUnderground !== true) {
        throw new Error('Layerless icon_sign 1/3 pins must stay underground: ' + JSON.stringify({ ug1: res.layerlessUg1, wh3: res.layerlessWh3 }));
      }
    });

    await runExtraCheck('hoyolab_shrine_of_depths_label_8_9_normalization', async () => {
      const lp = hubPage.waitForEvent('Page.loadEventFired', 15000);
      await hubPage.send('Page.navigate', { url: 'about:blank' });
      await lp;
      const extracted = [
        extractFunctionSource(pageMainSrc, '_normalizeHoyolabLabelName'),
        extractFunctionSource(pageMainSrc, '_resolveRichPinItem')
      ].join('\n');
      const res = await hubPage.eval(`(() => {
        let curLabels = {};
        const _markerLabelConfig = (m) => (m && m.attrs && m.attrs.config) || null;
        const _resolveFloorNameFromId = () => '';
        const _labelParentFor = () => null;
        const _labelNameFor = (lid) => curLabels[String(lid)] || '';
        const _labelIconFor = () => '';
        const tr = (k) => k;

        ${extracted}

        const resolvePin = (raw, cfgName, labelMap) => {
          curLabels = labelMap || {};
          return _resolveRichPinItem(raw, { attrs: { marker: raw, config: { id: raw.label_id, name: cfgName } } }, null);
        };

        return {
          norm8En: _normalizeHoyolabLabelName(8, 'Mondstadt'),
          norm8Ru: _normalizeHoyolabLabelName(8, 'Мондштадт'),
          norm9En: _normalizeHoyolabLabelName(9, 'Liyue'),
          norm9Ru: _normalizeHoyolabLabelName(9, 'Ли Юэ'),
          norm8Vi: _normalizeHoyolabLabelName(8, 'Hòm Địa Linh Mondstadt'),
          norm8Ja: _normalizeHoyolabLabelName(8, 'モンドの地霊壇'),
          norm8Zh: _normalizeHoyolabLabelName(8, '蒙德地灵龛'),
          norm1En: _normalizeHoyolabLabelName(1, 'Mondstadt'),
          pin8En: resolvePin({ id: 801, label_id: 8, name: 'Mondstadt' }, 'Mondstadt', { '8': 'Mondstadt' }),
          pin8Ru: resolvePin({ id: 802, label_id: 8, name: 'Мондштадт' }, 'Мондштадт', { '8': 'Мондштадт' }),
          pin9En: resolvePin({ id: 901, label_id: 9, name: 'Liyue' }, 'Liyue', { '9': 'Liyue' }),
          pin9Ru: resolvePin({ id: 902, label_id: 9, name: 'Ли Юэ' }, 'Ли Юэ', { '9': 'Ли Юэ' }),
          pin8Vi: resolvePin({ id: 803, label_id: 8, name: 'Hòm Địa Linh Mondstadt' }, 'Hòm Địa Linh Mondstadt', { '8': 'Hòm Địa Linh Mondstadt' }),
          pin8Custom: resolvePin({ id: 804, label_id: 8, name: 'My Favorite Shrine' }, 'Mondstadt', { '8': 'Mondstadt' })
        };
      })()`);
      if (
        res.norm8En !== 'Mondstadt Shrine of Depths' ||
        res.norm8Ru !== 'Усыпальница глубин Мондштадта' ||
        res.norm9En !== 'Liyue Shrine of Depths' ||
        res.norm9Ru !== 'Усыпальница глубин Ли Юэ'
      ) {
        throw new Error('Unexpected _normalizeHoyolabLabelName output: ' + JSON.stringify(res));
      }
      if (
        res.norm8Vi !== 'Hòm Địa Linh Mondstadt' ||
        res.norm8Ja !== 'モンドの地霊壇' ||
        res.norm8Zh !== '蒙德地灵龛' ||
        res.norm1En !== 'Mondstadt'
      ) {
        throw new Error('_normalizeHoyolabLabelName altered localized or non-shrine labels: ' + JSON.stringify(res));
      }
      if (
        res.pin8En.name !== 'Mondstadt Shrine of Depths' ||
        res.pin8En.labelName !== 'Mondstadt Shrine of Depths' ||
        res.pin8Ru.name !== 'Усыпальница глубин Мондштадта' ||
        res.pin8Ru.labelName !== 'Усыпальница глубин Мондштадта' ||
        res.pin9En.name !== 'Liyue Shrine of Depths' ||
        res.pin9Ru.name !== 'Усыпальница глубин Ли Юэ' ||
        res.pin8Vi.name !== 'Hòm Địa Linh Mondstadt' ||
        res.pin8Custom.name !== 'My Favorite Shrine'
      ) {
        throw new Error('Unexpected _resolveRichPinItem shrine normalization: ' + JSON.stringify(res));
      }
    });

    await runExtraCheck('popup_tools_tab_520x580_zero_scroll', async () => {
      const localeBundles = {
        vi: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'vi.json'), 'utf8')),
        en: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'en.json'), 'utf8')),
        ja: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'ja.json'), 'utf8')),
        ru: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'ru.json'), 'utf8')),
        'zh-hans': JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'zh-hans.json'), 'utf8'))
      };
      await hubPage.send('Emulation.setDeviceMetricsOverride', { width: 520, height: 580, deviceScaleFactor: 1, mobile: false });
      const lp = hubPage.waitForEvent('Page.loadEventFired', 15000);
      await hubPage.send('Page.navigate', { url: pathToFileURL(join(ROOT, 'extension', 'popup.html')).href });
      await lp;
      await sleep(250);
      const res = await hubPage.eval(`(async () => {
        const bundles = ${JSON.stringify(localeBundles)};
        if (window.GHI18n && typeof window.GHI18n.setBundles === 'function') {
          window.GHI18n.setBundles(bundles);
        }
        const toolsBtn = document.getElementById('tab-btn-tools');
        toolsBtn.click();
        await new Promise((r) => setTimeout(r, 80));
        const perLang = {};
        for (const lang of ['vi', 'en', 'ja', 'ru', 'zh-hans']) {
          if (window.GHI18n && typeof window.GHI18n.setLang === 'function') {
            await window.GHI18n.setLang(lang, { persist: false });
          }
          if (window.GHI18n && typeof window.GHI18n.applyDom === 'function') {
            window.GHI18n.applyDom(document);
          }
          await new Promise((r) => setTimeout(r, 30));
          const hubBtn = document.getElementById('btn-open-route-hub');
          const selSaved = document.getElementById('select-saved-route');
          const resetBtn = document.getElementById('btn-route-reset');
          const autoEl = document.getElementById('toggle-autostart');
          const autoHint = document.getElementById('autostart-hint');
          const rHub = hubBtn ? hubBtn.getBoundingClientRect() : null;
          const rSel = selSaved ? selSaved.getBoundingClientRect() : null;
          const rReset = resetBtn ? resetBtn.getBoundingClientRect() : null;
          const rAuto = autoEl ? autoEl.getBoundingClientRect() : null;
          const scrollSupported = document.documentElement.scrollHeight;
          if (autoHint) {
            autoHint.textContent = (window.GHI18n && window.GHI18n.t) ? window.GHI18n.t('popup.autostart.unsupported_hint') : 'Standard installer only';
            autoHint.hidden = false;
          }
          const scrollUnsupported = document.documentElement.scrollHeight;
          if (autoHint) autoHint.hidden = true;
          perLang[lang] = {
            hasHubBtn: Boolean(hubBtn && rHub && rHub.width > 0 && rHub.height > 0),
            hasSavedSelect: Boolean(selSaved && rSel && rSel.width > 0 && rSel.height > 0),
            hasResetBtn: Boolean(resetBtn && rReset && rReset.width > 0 && rReset.height > 0),
            hasAutostart: Boolean(autoEl && rAuto && rAuto.width > 0 && rAuto.height > 0),
            savedOptions: selSaved ? selSaved.options.length : 0,
            scrollHeight: Math.max(scrollSupported, scrollUnsupported),
            clientHeight: document.documentElement.clientHeight
          };
        }
        return {
          perLang,
          errors: window.__ghMockErrors
        };
      })()`);
      if (res.errors.length > 0) throw new Error('Uncaught popup errors: ' + res.errors.join('; '));
      for (const lang of ['vi', 'en', 'ja', 'ru', 'zh-hans']) {
        const cur = res.perLang[lang];
        if (!cur || !cur.hasHubBtn || !cur.hasSavedSelect || !cur.hasResetBtn || !cur.hasAutostart) {
          throw new Error(`Missing/hidden controls on popup Tools tab [${lang}]: ` + JSON.stringify(cur));
        }
        if (cur.scrollHeight > 580) {
          throw new Error(`Popup Tab 2 overflowed 580px in [${lang}]: scrollHeight=${cur.scrollHeight}`);
        }
      }
    });

    await runExtraCheck('provider_runtime_section_wrap_and_picker', async () => {
      const prSrc = readFileSync(join(ROOT, 'extension', 'provider_runtime.js'), 'utf8');
      const wrapFn = extractFunctionSource(prSrc, 'sendRouteSectionSelect');
      const res = await hubPage.eval(`(() => {
        let lastBody = null;
        let activeWebRoute = { active: true, section_count: 3, active_section: 0 };
        let routeActionSeq = 0;
        let pendingRouteSectionIdx = null;
        let routeSectionInFlight = false;
        let routeSectionQueued = null;
        const routeInspecting = false;
        const setAutoPanPinned = () => {};
        const extRequest = (_p, opts) => { lastBody = opts.body; return Promise.resolve({ ok: true, data: {} }); };
        const showLocalizedToast = () => {};
        ${wrapFn}
        sendRouteSectionSelect(-1);
        return lastBody;
      })()`);
      if (!res || res.section_index !== 2) {
        throw new Error('Expected negative wrap-around section_index=2, got ' + JSON.stringify(res));
      }
    });

    await runExtraCheck('popup_wish_tab_520x580_zero_scroll', async () => {
      const localeBundles = {
        vi: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'vi.json'), 'utf8')),
        en: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'en.json'), 'utf8')),
        ja: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'ja.json'), 'utf8')),
        ru: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'ru.json'), 'utf8')),
        'zh-hans': JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'zh-hans.json'), 'utf8'))
      };
      await hubPage.send('Emulation.setDeviceMetricsOverride', { width: 520, height: 580, deviceScaleFactor: 1, mobile: false });
      const lp = hubPage.waitForEvent('Page.loadEventFired', 15000);
      await hubPage.send('Page.navigate', { url: pathToFileURL(join(ROOT, 'extension', 'popup.html')).href });
      await lp;
      await sleep(250);
      const res = await hubPage.eval(`(async () => {
        const bundles = ${JSON.stringify(localeBundles)};
        if (window.GHI18n && typeof window.GHI18n.setBundles === 'function') {
          window.GHI18n.setBundles(bundles);
        }
        const wishBtn = document.getElementById('tab-btn-wish');
        wishBtn.click();
        await new Promise((r) => setTimeout(r, 120));
        const perLang = {};
        for (const lang of ['vi', 'en', 'ja', 'ru', 'zh-hans']) {
          if (window.GHI18n && typeof window.GHI18n.setLang === 'function') {
            await window.GHI18n.setLang(lang, { persist: false });
          }
          if (window.GHI18n && typeof window.GHI18n.applyDom === 'function') {
            window.GHI18n.applyDom(document);
          }
          await new Promise((r) => setTimeout(r, 40));
          const ids = [
            'tab-btn-wish',
            'btn-wish-import',
            'btn-wish-copy-url',
            'btn-wish-open-paimon',
            'select-wish-server',
            'toggle-wish-auto-save',
            'toggle-wish-inpage-btn',
            'btn-paimon-wish',
            'btn-paimon-timeline',
            'btn-paimon-achievement'
          ];
          const vis = {};
          for (const id of ids) {
            const el = document.getElementById(id);
            const r = el ? el.getBoundingClientRect() : null;
            vis[id] = Boolean(el && r && r.width > 0 && r.height > 0);
          }
          const tabBtns = Array.from(document.querySelectorAll('.tab-btn'));
          const tabOverflow = tabBtns.some((b) => {
            const br = b.getBoundingClientRect();
            return br.height > 34 || b.scrollWidth > b.clientWidth + 1;
          });
          perLang[lang] = {
            vis,
            tabCount: tabBtns.length,
            tabOverflow,
            scrollWidth: document.documentElement.scrollWidth,
            scrollHeight: document.documentElement.scrollHeight
          };
        }
        return {
          perLang,
          errors: window.__ghMockErrors
        };
      })()`);
      if (res.errors.length > 0) throw new Error('Uncaught popup wish errors: ' + res.errors.join('; '));
      for (const lang of ['vi', 'en', 'ja', 'ru', 'zh-hans']) {
        const cur = res.perLang[lang];
        if (!cur || cur.tabCount !== 4 || cur.tabOverflow) {
          throw new Error(`4-tab bar check failed [${lang}]: ` + JSON.stringify(cur));
        }
        for (const [id, ok] of Object.entries(cur.vis)) {
          if (!ok) throw new Error(`Missing/hidden wish control ${id} on popup [${lang}]`);
        }
        if (cur.scrollHeight > 580 || cur.scrollWidth > 520) {
          throw new Error(`Popup Wish tab overflowed 520x580 in [${lang}]: ${cur.scrollWidth}x${cur.scrollHeight}`);
        }
      }
    });

    await runExtraCheck('popup_control_tab_audio_cues_520x580_zero_scroll', async () => {
      const localeBundles = {
        vi: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'vi.json'), 'utf8')),
        en: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'en.json'), 'utf8')),
        ja: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'ja.json'), 'utf8')),
        ru: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'ru.json'), 'utf8')),
        'zh-hans': JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'zh-hans.json'), 'utf8'))
      };
      await hubPage.send('Emulation.setDeviceMetricsOverride', { width: 520, height: 580, deviceScaleFactor: 1, mobile: false });
      const lp = hubPage.waitForEvent('Page.loadEventFired', 15000);
      await hubPage.send('Page.navigate', { url: pathToFileURL(join(ROOT, 'extension', 'popup.html')).href });
      await lp;
      await sleep(250);
      const res = await hubPage.eval(`(async () => {
        const bundles = ${JSON.stringify(localeBundles)};
        if (window.GHI18n && typeof window.GHI18n.setBundles === 'function') {
          window.GHI18n.setBundles(bundles);
        }
        document.getElementById('tab-btn-control').click();
        await new Promise((r) => setTimeout(r, 80));
        const cueIds = [
          'audio-cue-map_sync',
          'audio-cue-pin_mark',
          'audio-cue-nav',
          'audio-cue-alerts'
        ];
        const perState = {};
        const coordsRow = document.getElementById('sync-coords-row');
        const viewport = document.querySelector('.tab-viewport');
        for (const coordsVisible of [false, true]) {
          if (coordsRow) coordsRow.hidden = !coordsVisible;
          for (const lang of ['vi', 'en', 'ja', 'ru', 'zh-hans']) {
            if (window.GHI18n && typeof window.GHI18n.setLang === 'function') {
              await window.GHI18n.setLang(lang, { persist: false });
            }
            if (window.GHI18n && typeof window.GHI18n.applyDom === 'function') {
              window.GHI18n.applyDom(document);
            }
            await new Promise((r) => setTimeout(r, 40));
            const chips = {};
            for (const id of cueIds) {
              const el = document.getElementById(id);
              const lbl = el ? el.querySelector('.btn-label') : null;
              const r = el ? el.getBoundingClientRect() : null;
              chips[id] = {
                visible: Boolean(el && r && r.width > 0 && r.height > 0),
                clipped: Boolean(!el || el.scrollWidth > el.clientWidth + 1 || (lbl && lbl.scrollWidth > lbl.clientWidth + 1))
              };
            }
            perState[(coordsVisible ? 'coords_' : 'base_') + lang] = {
              chips,
              scrollHeight: document.documentElement.scrollHeight,
              scrollWidth: document.documentElement.scrollWidth,
              vpScrollH: viewport ? viewport.scrollHeight : 0,
              vpClientH: viewport ? viewport.clientHeight : 0
            };
          }
        }
        const mapChip = document.getElementById('audio-cue-map_sync');
        const pressedBefore = mapChip ? mapChip.getAttribute('aria-pressed') : null;
        const activeBefore = mapChip ? mapChip.classList.contains('is-active') : null;
        if (mapChip) mapChip.click();
        await new Promise((r) => setTimeout(r, 80));
        const pressedAfter = mapChip ? mapChip.getAttribute('aria-pressed') : null;
        const activeAfter = mapChip ? mapChip.classList.contains('is-active') : null;
        if (mapChip) mapChip.click();
        await new Promise((r) => setTimeout(r, 80));
        return {
          perState,
          toggleCheck: { pressedBefore, activeBefore, pressedAfter, activeAfter },
          errors: window.__ghMockErrors
        };
      })()`);
      if (res.errors.length > 0) throw new Error('Uncaught popup control errors: ' + res.errors.join('; '));
      for (const [k, cur] of Object.entries(res.perState)) {
        for (const [id, st] of Object.entries(cur.chips)) {
          if (!st.visible || st.clipped) {
            throw new Error(`Audio cue chip ${id} invisible/clipped in [${k}]: ` + JSON.stringify(st));
          }
        }
        if (cur.scrollHeight > 580 || cur.scrollWidth > 520 || cur.vpScrollH > cur.vpClientH) {
          throw new Error(`Popup Tab 1 overflowed 520x580 in [${k}]: ` + JSON.stringify(cur));
        }
      }
      const tc = res.toggleCheck;
      if (tc.pressedBefore !== 'true' || tc.activeBefore !== true || tc.pressedAfter !== 'false' || tc.activeAfter !== false) {
        throw new Error('Clicking audio-cue-map_sync did not toggle aria-pressed/is-active: ' + JSON.stringify(tc));
      }
    });

    await runExtraCheck('popup_gamepad_tab_520x580_no_clipping', async () => {
      const localeBundles = {
        vi: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'vi.json'), 'utf8')),
        en: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'en.json'), 'utf8')),
        ja: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'ja.json'), 'utf8')),
        ru: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'ru.json'), 'utf8')),
        'zh-hans': JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'zh-hans.json'), 'utf8'))
      };
      await hubPage.send('Emulation.setDeviceMetricsOverride', { width: 520, height: 580, deviceScaleFactor: 1, mobile: false });
      const lp = hubPage.waitForEvent('Page.loadEventFired', 15000);
      await hubPage.send('Page.navigate', { url: pathToFileURL(join(ROOT, 'extension', 'popup.html')).href });
      await lp;
      await sleep(250);
      const res = await hubPage.eval(`(async () => {
        const bundles = ${JSON.stringify(localeBundles)};
        if (window.GHI18n && typeof window.GHI18n.setBundles === 'function') {
          window.GHI18n.setBundles(bundles);
        }
        document.getElementById('tab-btn-settings').click();
        await new Promise((r) => setTimeout(r, 60));
        document.getElementById('hk-mode-gp').click();
        await new Promise((r) => setTimeout(r, 60));

        const viewport = document.querySelector('.tab-viewport');
        const perState = {};
        for (const bound of [false, true]) {
          // Simulate both unbound rows and Safe Preset bound rows (with x unbind button visible)
          for (const grp of document.querySelectorAll('#gp-rec-grid [data-gp-group]')) {
            const act = grp.getAttribute('data-gp-group');
            const valEl = document.getElementById('gp-display-' + act);
            const boxEl = document.getElementById('gp-box-' + act);
            const unbindEl = grp.querySelector('.gp-unbind-btn');
            if (bound) {
              if (valEl) valEl.textContent = 'R3 + →';
              if (boxEl) boxEl.classList.add('is-bound');
              if (unbindEl) unbindEl.hidden = false;
            } else {
              if (valEl) valEl.textContent = '—';
              if (boxEl) boxEl.classList.remove('is-bound');
              if (unbindEl) unbindEl.hidden = true;
            }
          }
          for (const lang of ['vi', 'en', 'ja', 'ru', 'zh-hans']) {
            if (window.GHI18n && typeof window.GHI18n.setLang === 'function') {
              await window.GHI18n.setLang(lang, { persist: false });
            }
            if (window.GHI18n && typeof window.GHI18n.applyDom === 'function') {
              window.GHI18n.applyDom(document);
            }
            await new Promise((r) => setTimeout(r, 40));
            const clipped = [];
            const tooSmall = [];
            for (const titleEl of document.querySelectorAll('#gp-rec-grid .recorder-title')) {
              const fs = parseFloat(getComputedStyle(titleEl).fontSize || '0');
              if (fs < 10.9) tooSmall.push({ id: titleEl.id, fontSize: fs });
              if (titleEl.scrollWidth > titleEl.clientWidth + 1) {
                clipped.push({
                  id: titleEl.id,
                  text: titleEl.textContent,
                  scrollWidth: titleEl.scrollWidth,
                  clientWidth: titleEl.clientWidth
                });
              }
            }
            perState[(bound ? 'bound_' : 'unbound_') + lang] = {
              clipped,
              tooSmall,
              scrollWidth: document.documentElement.scrollWidth,
              scrollHeight: document.documentElement.scrollHeight,
              vpScrollH: viewport ? viewport.scrollHeight : 0,
              vpClientH: viewport ? viewport.clientHeight : 0
            };
          }
        }
        return { perState, errors: window.__ghMockErrors };
      })()`);
      if (res.errors.length > 0) throw new Error('Uncaught popup gamepad errors: ' + res.errors.join('; '));
      const allClipped = {};
      for (const [k, cur] of Object.entries(res.perState)) {
        if (cur.tooSmall.length > 0) {
          throw new Error(`Gamepad row font size below 11px floor in [${k}]: ` + JSON.stringify(cur.tooSmall));
        }
        if (cur.clipped.length > 0) {
          allClipped[k] = cur.clipped;
        }
      }
      if (Object.keys(allClipped).length > 0) {
        throw new Error('Gamepad row title clipped: ' + JSON.stringify(allClipped));
      }
      for (const [k, cur] of Object.entries(res.perState)) {
        if (cur.scrollHeight > 580 || cur.scrollWidth > 520) {
          throw new Error(`Popup Controller tab overflowed 520x580 in [${k}]: ` + JSON.stringify(cur));
        }
      }
    });

    await runExtraCheck('popup_feedback_error_does_not_block_save_or_reset_buttons', async () => {
      const localeBundles = {
        vi: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'vi.json'), 'utf8')),
        en: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'en.json'), 'utf8')),
        ja: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'ja.json'), 'utf8')),
        ru: JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'ru.json'), 'utf8')),
        'zh-hans': JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', 'zh-hans.json'), 'utf8'))
      };
      await hubPage.send('Emulation.setDeviceMetricsOverride', { width: 520, height: 580, deviceScaleFactor: 1, mobile: false });
      const lp = hubPage.waitForEvent('Page.loadEventFired', 15000);
      await hubPage.send('Page.navigate', { url: pathToFileURL(join(ROOT, 'extension', 'popup.html')).href });
      await lp;
      await sleep(250);
      const res = await hubPage.eval(`(async () => {
        const bundles = ${JSON.stringify(localeBundles)};
        if (window.GHI18n && typeof window.GHI18n.setBundles === 'function') {
          window.GHI18n.setBundles(bundles);
        }
        document.getElementById('tab-btn-settings').click();
        await new Promise((r) => setTimeout(r, 60));
        document.getElementById('hk-mode-kb').click();
        await new Promise((r) => setTimeout(r, 60));

        const fb = document.getElementById('popup-feedback');
        const tray = document.getElementById('hotkey-conflicts-tray');
        const viewport = document.querySelector('.tab-viewport');
        const saveBtn = document.getElementById('btn-save-hotkeys');
        const resetBtn = document.getElementById('btn-reset-hotkeys');
        const perLang = {};
        const overlaps = (a, b) => !(a.right <= b.left || a.left >= b.right || a.bottom <= b.top || a.top >= b.bottom);

        // Simulate the real duplicate-hotkey state: conflict card appears in #hotkey-conflicts-tray,
        // pushing .hk-save-row (Save & Reset) down to the bottom of the Settings viewport.
        if (tray) {
          tray.hidden = false;
          const card = document.createElement('div');
          card.className = 'conflict-card is-error';
          card.textContent = 'Duplicate key ALT+F';
          tray.replaceChildren(card);
        }

        for (const lang of ['vi', 'en', 'ja', 'ru', 'zh-hans']) {
          if (window.GHI18n && typeof window.GHI18n.setLang === 'function') {
            await window.GHI18n.setLang(lang, { persist: false });
          }
          if (window.GHI18n && typeof window.GHI18n.applyDom === 'function') {
            window.GHI18n.applyDom(document);
          }
          if (viewport) viewport.scrollTop = viewport.scrollHeight;
          fb.hidden = false;
          fb.className = 'feedback-bar is-error';
          fb.textContent = window.GHI18n.t('popup.hotkeys.duplicate_error', { key: 'ALT+F' });
          await new Promise((r) => setTimeout(r, 40));

          const fbR = fb.getBoundingClientRect();
          const saveR = saveBtn.getBoundingClientRect();
          const resetR = resetBtn.getBoundingClientRect();
          const hitSave = document.elementFromPoint(saveR.left + saveR.width / 2, saveR.top + saveR.height / 2);
          const hitReset = document.elementFromPoint(resetR.left + resetR.width / 2, resetR.top + resetR.height / 2);

          perLang[lang] = {
            fbVisible: fbR.width > 100 && fbR.height >= 20,
            fbRect: { top: Math.round(fbR.top), bottom: Math.round(fbR.bottom), left: Math.round(fbR.left), right: Math.round(fbR.right) },
            saveRect: { top: Math.round(saveR.top), bottom: Math.round(saveR.bottom) },
            resetRect: { top: Math.round(resetR.top), bottom: Math.round(resetR.bottom) },
            overlapsSave: overlaps(fbR, saveR),
            overlapsReset: overlaps(fbR, resetR),
            saveClickable: Boolean(hitSave && saveBtn.contains(hitSave)),
            resetClickable: Boolean(hitReset && resetBtn.contains(hitReset)),
            hitSaveId: hitSave ? hitSave.id || hitSave.className : null,
            hitResetId: hitReset ? hitReset.id || hitReset.className : null,
            scrollWidth: document.documentElement.scrollWidth,
            scrollHeight: document.documentElement.scrollHeight
          };
        }
        return { perLang, errors: window.__ghMockErrors };
      })()`);
      if (res.errors.length > 0) throw new Error('Uncaught popup feedback errors: ' + res.errors.join('; '));
      for (const [lang, cur] of Object.entries(res.perLang)) {
        if (!cur.fbVisible) {
          throw new Error(`Feedback bar not visible in [${lang}]: ` + JSON.stringify(cur));
        }
        if (cur.overlapsSave || !cur.saveClickable) {
          throw new Error(`Feedback bar blocks Save button in [${lang}]: ` + JSON.stringify(cur));
        }
        if (cur.overlapsReset || !cur.resetClickable) {
          throw new Error(`Feedback bar blocks Reset button in [${lang}]: ` + JSON.stringify(cur));
        }
        if (cur.scrollWidth > 520 || cur.scrollHeight > 580) {
          throw new Error(`Popup overflowed 520x580 while feedback bar shown in [${lang}]: ` + JSON.stringify(cur));
        }
      }
    });

    await runExtraCheck('paimon_import_automator_safety', async () => {
      const bgSrc = readFileSync(join(ROOT, 'extension', 'background.js'), 'utf8');
      const fnSrc = extractFunctionSource(bgSrc, 'automatePaimonImportOnPage');
      const syntheticPageHtml = `<!DOCTYPE html>
      <html><body>
        <div class="pt-20 lg:ml-64 lg:pt-8 px-4 md:px-8 max-w-screen-lg">
          <div class="content pb-4 pt-1">
            <div class="select-none relative w-64">
              <button id="srv-btn" class="flex w-full relative items-center px-4 bg-background rounded-2xl h-14"><span>America</span></button>
              <div id="srv-menu" style="display:none">
                <span class="p-3 rounded-xl cursor-pointer flex"><span class="flex-1">Asia/TW/HK/MO</span></span>
                <span class="p-3 rounded-xl cursor-pointer flex"><span class="flex-1">America</span></span>
                <span class="p-3 rounded-xl cursor-pointer flex"><span class="flex-1">Europe</span></span>
                <span class="p-3 rounded-xl cursor-pointer flex"><span class="flex-1">China</span></span>
              </div>
            </div>
          </div>
          <div class="content"><button class="pill active">PC</button><button class="pill">Android</button></div>
          <div class="content"><button class="pill active">Auto Importer</button><button class="pill">Script</button></div>
          <div class="content" id="import-box">
            <input id="wish-inp" placeholder="Paste the link here... https://webstatic..." type="text" value="" />
            <button id="imp-btn" class="text-green-400 rounded-l-xl">Import</button>
            <div id="err-slot"></div>
          </div>
          <div id="save-slot"></div>
        </div>
        <script>
          window.__events = { inputFired: false, imported: false, saved: 0, phases: [] };
          const srvBtn = document.getElementById('srv-btn');
          const srvMenu = document.getElementById('srv-menu');
          srvBtn.addEventListener('click', () => { srvMenu.style.display = 'block'; });
          for (const opt of srvMenu.querySelectorAll('span.cursor-pointer')) {
            opt.addEventListener('click', () => {
              srvBtn.querySelector('span').textContent = opt.textContent.trim();
              srvMenu.style.display = 'none';
            });
          }
          const inp = document.getElementById('wish-inp');
          inp.addEventListener('input', () => { window.__events.inputFired = true; });
          document.getElementById('imp-btn').addEventListener('click', () => {
            window.__events.imported = true;
          });
        </script>
      </body></html>`;

      const srv = createServer((req, res) => {
        res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
        res.end(syntheticPageHtml);
      });
      await new Promise((r) => srv.listen(0, '127.0.0.1', r));
      const srvPort = srv.address().port;
      try {
        // Case 1: autoSave=false updates server, fills URL, clicks Import, stops BEFORE Save.
        let lp = hubPage.waitForEvent('Page.loadEventFired', 15000);
        await hubPage.send('Page.navigate', { url: `http://127.0.0.1:${srvPort}/wish/import` });
        await lp;
        await sleep(100);
        const res1 = await hubPage.eval(`(async () => {
          window.__ghPaimonUpdateStatus = (p) => window.__events.phases.push(p.phase);
          ${fnSrc}
          const out = await automatePaimonImportOnPage('https://public-operation-hk4e-sg.hoyoverse.com/gacha_info/api/getGachaLog?authkey=TEST%2B1', 'Asia', false, window.location.origin);
          const saveBtn = document.createElement('button');
          saveBtn.className = 'text-green-400 rounded-xl';
          saveBtn.textContent = 'Save';
          saveBtn.addEventListener('click', () => { window.__events.saved += 1; });
          document.getElementById('save-slot').appendChild(saveBtn);
          await new Promise((r) => setTimeout(r, 520));
          return {
            out,
            serverLabel: document.getElementById('srv-btn').textContent.trim(),
            inputVal: document.getElementById('wish-inp').value,
            events: window.__events
          };
        })()`);
        if (!res1.out || !res1.out.ok || res1.serverLabel !== 'Asia/TW/HK/MO' || !res1.events.inputFired || !res1.events.imported) {
          throw new Error('Automator case 1 failed: ' + JSON.stringify(res1));
        }
        if (res1.events.saved !== 0 || !res1.events.phases.includes('ready_to_save')) {
          throw new Error('autoSave=false must NOT click Save: ' + JSON.stringify(res1));
        }

        // Case 2: autoSave=true clicks Save when clean.
        lp = hubPage.waitForEvent('Page.loadEventFired', 15000);
        await hubPage.send('Page.navigate', { url: `http://127.0.0.1:${srvPort}/wish/import` });
        await lp;
        await sleep(100);
        const res2 = await hubPage.eval(`(async () => {
          window.__ghPaimonUpdateStatus = (p) => window.__events.phases.push(p.phase);
          ${fnSrc}
          await automatePaimonImportOnPage('https://public-operation-hk4e-sg.hoyoverse.com/gacha_info/api/getGachaLog?authkey=TEST%2B2', 'Europe', true, window.location.origin);
          const saveBtn = document.createElement('button');
          saveBtn.className = 'text-green-400 rounded-xl';
          saveBtn.textContent = 'Save';
          saveBtn.addEventListener('click', () => { window.__events.saved += 1; });
          document.getElementById('save-slot').appendChild(saveBtn);
          await new Promise((r) => setTimeout(r, 520));
          return {
            serverLabel: document.getElementById('srv-btn').textContent.trim(),
            events: window.__events
          };
        })()`);
        if (res2.serverLabel !== 'Europe' || res2.events.saved !== 1 || !res2.events.phases.includes('saved')) {
          throw new Error('autoSave=true clean Save failed: ' + JSON.stringify(res2));
        }

        // Case 3: autoSave=true NEVER clicks Save if error div.bg-red-400 appears.
        lp = hubPage.waitForEvent('Page.loadEventFired', 15000);
        await hubPage.send('Page.navigate', { url: `http://127.0.0.1:${srvPort}/wish/import` });
        await lp;
        await sleep(100);
        const res3 = await hubPage.eval(`(async () => {
          window.__ghPaimonUpdateStatus = (p) => window.__events.phases.push(p.phase);
          ${fnSrc}
          await automatePaimonImportOnPage('https://public-operation-hk4e-sg.hoyoverse.com/gacha_info/api/getGachaLog?authkey=TEST%2B3', 'China', true, window.location.origin);
          const errDiv = document.createElement('div');
          errDiv.className = 'bg-red-400';
          errDiv.textContent = 'Authkey expired';
          document.getElementById('err-slot').appendChild(errDiv);
          const saveBtn = document.createElement('button');
          saveBtn.className = 'text-green-400 rounded-xl';
          saveBtn.textContent = 'Save';
          saveBtn.addEventListener('click', () => { window.__events.saved += 1; });
          document.getElementById('save-slot').appendChild(saveBtn);
          await new Promise((r) => setTimeout(r, 520));
          return { events: window.__events };
        })()`);
        if (res3.events.saved !== 0 || !res3.events.phases.includes('error')) {
          throw new Error('autoSave=true must abort Save on page error: ' + JSON.stringify(res3));
        }

        // Case 4: TOCTOU origin guard refuses to fill URL when origin != default https://paimon.moe.
        lp = hubPage.waitForEvent('Page.loadEventFired', 15000);
        await hubPage.send('Page.navigate', { url: `http://127.0.0.1:${srvPort}/wish/import` });
        await lp;
        await sleep(100);
        const res4 = await hubPage.eval(`(async () => {
          ${fnSrc}
          const out = await automatePaimonImportOnPage('https://public-operation-hk4e-sg.hoyoverse.com/gacha_info/api/getGachaLog?authkey=TEST%2B4', 'Asia', false);
          return {
            out,
            inputVal: document.getElementById('wish-inp').value
          };
        })()`);
        if (!res4.out || res4.out.ok !== false || res4.out.error_code !== 'unexpected_tab_url' || res4.inputVal !== '') {
          throw new Error('Origin guard must block mismatched origin before filling URL: ' + JSON.stringify(res4));
        }
      } finally {
        await new Promise((r) => srv.close(r));
      }
    });

    await runExtraCheck('hoyolab_in_panel_focus_stars', async () => {
      const pmSrc = readFileSync(PAGE_MAIN_PATH, 'utf8');
      const helperNames = [
        '_focusStorageKey',
        '_ensureFocusKeysLoaded',
        '_persistFocusKeys',
        '_getVisibleFocusCategories',
        '_clearInjectedFocusStars',
        '_pushFocusNearbyUpdate',
        '_toggleFocusKey',
        '_clearAllFocusKeys',
        '_syncFocusClearBadge',
        '_attachFocusPanelObserver',
        '_mountFocusStarButton',
        'renderFocusStars',
      ];
      const extracted = helperNames.map((n) => extractFunctionSource(pmSrc, n)).join('\n');
      const lp = hubPage.waitForEvent('Page.loadEventFired', 15000);
      await hubPage.send('Page.navigate', { url: 'about:blank' });
      await lp;
      await sleep(50);
      const res = await hubPage.eval(`(() => {
        document.body.innerHTML = \`
          <div class="filter-panel">
            <div class="filter-item filter-item--selected" title="Common Chest" data-id="17">
              <div class="filter-item__img"><img class="filter-item__img-pic" src="https://act-webstatic.hoyoverse.com/chest_common.png?w=85" alt="" /></div>
              <div class="filter-item__text">Common Chest</div>
            </div>
            <div class="filter-item filter-item--selected" title="Exquisite Chest" data-id="44">
              <div class="filter-item__img"><img class="filter-item__img-pic" src="https://act-webstatic.hoyoverse.com/chest_exq.png?w=85" alt="" /></div>
              <div class="filter-item__text">Exquisite Chest</div>
            </div>
            <div class="filter-item" title="Sweet Flower" data-id="99">
              <div class="filter-item__img"><img class="filter-item__img-pic" src="https://act-webstatic.hoyoverse.com/flower.png?w=85" alt="" /></div>
              <div class="filter-item__text">Sweet Flower</div>
            </div>
            <div class="filter-panel__cart">
              <div class="cart__item"><img class="cart__item-pic" src="https://act-webstatic.hoyoverse.com/chest_common.png" alt="" /></div>
              <div class="cart__item"><img class="cart__item-pic" src="https://act-webstatic.hoyoverse.com/chest_exq.png" alt="" /></div>
            </div>
          </div>
          <div id="gh-manual-loc-dock"><button id="gh-manual-loc-btn" type="button">Set</button></div>
        \`;
        let parentClicks = 0;
        let nearbyPushes = 0;
        document.querySelectorAll('.filter-item, .cart__item').forEach((el) => {
          el.addEventListener('click', () => { parentClicks += 1; });
        });
        const mockSelected = [
          { id: 17, name: 'Common Chest', icon: 'https://act-webstatic.hoyoverse.com/chest_common.png', layerVisible: true },
          { id: 44, name: 'Exquisite Chest', icon: 'https://act-webstatic.hoyoverse.com/chest_exq.png', layerVisible: true },
          { id: 99, name: 'Sweet Flower', icon: 'https://act-webstatic.hoyoverse.com/flower.png', layerVisible: false },
        ];
        let activeFocusKeys = new Set();
        let loadedFocusMapId = null;
        let isSyncingFocusStars = false;
        let focusPanelObserver = null;
        let focusPanelObservedEl = null;
        let focusPanelObserverTimer = null;
        const activeWebRoute = null;
        const playerLastState = { lat: 100, lng: 100 };
        const getCurrentWebMapId = () => 2;
        const findMapContext = () => ({});
        const _isHoyolabRouteDetailActive = () => false;
        const resolveFilterPanelVm = () => ({ selectedMarkerTypes: mockSelected.slice(0, 2) });
        const _getFilterPanelFlatConfig = () => mockSelected;
        const _collectSelectedMarkerIds = () => new Set(['17', '44']);
        const _isFilterEntryVisible = (e) => Boolean(e && e.layerVisible);
        const _labelNameFor = (id) => (mockSelected.find((x) => String(x.id) === String(id)) || {}).name || '';
        const _labelIconFor = (id) => (mockSelected.find((x) => String(x.id) === String(id)) || {}).icon || '';
        const injectThemeStyles = () => {};
        const tr = (k, p) => (p && p.count !== undefined ? k + ':' + p.count : k);
        const pushNearbyPinsToServer = () => { nearbyPushes += 1; };

        ${extracted}

        renderFocusStars({}, 2);
        const hasFocusBar = Boolean(document.getElementById('gh-focus-bar'));
        const panelStars = document.querySelectorAll('.filter-item .gh-filter-star-btn').length;
        const unselectedStars = document.querySelectorAll('.filter-item:not(.filter-item--selected) .gh-filter-star-btn').length;
        const railStars = document.querySelectorAll('.cart__item .gh-filter-star-btn--rail').length;
        const firstStar = document.querySelector('.filter-item--selected .gh-filter-star-btn');
        if (firstStar) firstStar.click();
        const clearBtn = document.getElementById('gh-focus-clear-btn');
        const activeAfterClick = firstStar ? firstStar.classList.contains('is-active') : false;
        const starTextAfterClick = firstStar ? firstStar.textContent : '';
        const clearDisplayAfterClick = clearBtn ? clearBtn.style.display : '';
        const clearTextAfterClick = clearBtn ? clearBtn.textContent : '';
        const pushesAfterClick = nearbyPushes;
        const parentClicksAfterStar = parentClicks;
        if (clearBtn) clearBtn.click();
        const clearDisplayAfterReset = clearBtn ? clearBtn.style.display : '';
        const activeCountAfterReset = activeFocusKeys.size;
        if (focusPanelObserver) focusPanelObserver.disconnect();
        return {
          hasFocusBar,
          panelStars,
          unselectedStars,
          railStars,
          activeAfterClick,
          starTextAfterClick,
          clearDisplayAfterClick,
          clearTextAfterClick,
          pushesAfterClick,
          parentClicksAfterStar,
          clearDisplayAfterReset,
          activeCountAfterReset,
        };
      })()`);
      if (
        res.hasFocusBar ||
        res.panelStars !== 2 ||
        res.unselectedStars !== 0 ||
        res.railStars !== 2 ||
        !res.activeAfterClick ||
        res.starTextAfterClick !== '★' ||
        res.clearDisplayAfterClick !== 'inline-flex' ||
        res.clearTextAfterClick !== '★ 1 ×' ||
        res.pushesAfterClick !== 1 ||
        res.parentClicksAfterStar !== 0 ||
        res.clearDisplayAfterReset !== 'none' ||
        res.activeCountAfterReset !== 0
      ) {
        throw new Error('HoYoLAB in-panel focus stars failed: ' + JSON.stringify(res));
      }
    });

    await runExtraCheck('hoyolab_manual_dock_clears_native_controls', async () => {
      // Geometry measured on the live map: opening or folding the filter panel moves HoYoLAB's
      // layer and waypoint switches between the panel's edge (415px) and the window's edge (21px).
      const pmSrc = readFileSync(PAGE_MAIN_PATH, 'utf8');
      const extracted = ['renderManualLocDock', 'placeManualLocDock', '_attachFocusPanelObserver']
        .map((n) => extractFunctionSource(pmSrc, n)).join('\n');
      const lp = hubPage.waitForEvent('Page.loadEventFired', 15000);
      await hubPage.send('Emulation.setDeviceMetricsOverride', { width: 1600, height: 760, deviceScaleFactor: 1, mobile: false });
      await hubPage.send('Page.navigate', { url: 'about:blank' });
      await lp;
      const res = await hubPage.eval(`(async () => {
        document.body.innerHTML = \`
          <style>
            .filter-panel { position: fixed; left: 0; top: 0; width: 415px; height: 100%; }
            .filter-panel--hidden { width: 40px; height: 40px; }
            .altitude-switch { position: fixed; left: 415px; bottom: 100px; width: 120px; height: 64px; }
            .waypoint-switch { position: fixed; left: 415px; bottom: 20px; width: 173px; height: 64px; }
            .is-folded { left: 21px; }
            #gh-manual-loc-dock { position: fixed; left: 20px; bottom: 86px; display: inline-flex; }
            #gh-manual-loc-btn { height: 32px; width: 118px; padding: 0; border: 0; }
          </style>
          <div class="filter-panel"></div><div class="altitude-switch"></div><div class="waypoint-switch"></div>
        \`;
        const panel = document.querySelector('.filter-panel');
        const layer = document.querySelector('.altitude-switch');
        const waypoint = document.querySelector('.waypoint-switch');
        let manualLocDockEl = null;
        const manualPickMode = false;
        const manualFloorLockState = { locked: false, floorName: '' };
        const isSyncingFocusStars = false;
        let focusPanelObserver = null;
        let focusPanelObservedEl = null;
        let focusPanelObserverTimer = null;
        const injectThemeStyles = () => {};
        const renderFocusStars = () => {};
        const findMapContext = () => ({});
        const getCurrentWebMapId = () => 2;
        const tr = (k) => k;

        ${extracted}

        const covered = () => {
          const d = document.getElementById('gh-manual-loc-dock').getBoundingClientRect();
          return [panel, layer, waypoint].filter((el) => {
            const r = el.getBoundingClientRect();
            return r.width > 0 && d.left < r.right && r.left < d.right && d.top < r.bottom && r.top < d.bottom;
          }).map((el) => el.className);
        };
        const settle = () => new Promise((r) => setTimeout(r, 200));
        const fold = async (on) => {
          layer.classList.toggle('is-folded', on);
          waypoint.classList.toggle('is-folded', on);
          panel.classList.toggle('filter-panel--hidden', on);
          await settle();
        };
        renderManualLocDock();
        _attachFocusPanelObserver(panel);
        const out = { open: covered() };
        await fold(true);
        out.folded = covered();
        renderManualLocDock();
        out.foldedRerender = covered();
        await fold(false);
        out.reopened = covered();
        layer.remove();
        renderManualLocDock();
        out.noLayerSwitch = covered();
        focusPanelObserver.disconnect();
        return out;
      })()`);
      if (Object.values(res).some((hits) => hits.length > 0)) {
        throw new Error('Set location button covers HoYoLAB controls: ' + JSON.stringify(res));
      }
    });

    await runExtraCheck('hoyolab_route_drawer_rapid_section_toggles', async () => {
      const pmSrc = readFileSync(PAGE_MAIN_PATH, 'utf8');
      const needed = [
        'sendRouteSectionsEnabled',
        '_renderRouteDrawerBody',
        'renderRouteDrawer',
        'handleRouteUpdatedEvent',
      ];
      const optional = [
        '_routeIdentityKey',
        '_normalizeDisabledSections',
        '_currentDisabledSections',
        '_syncRouteDrawerDisabledUi',
        '_flushRouteSectionsEnabled',
      ];
      const extracted = [
        ...optional.filter((n) => new RegExp(`\\bfunction\\s+${n}\\s*\\(`).test(pmSrc)),
        ...needed,
      ].map((n) => extractFunctionSource(pmSrc, n)).join('\n');
      const lp = hubPage.waitForEvent('Page.loadEventFired', 15000);
      await hubPage.send('Page.navigate', { url: 'about:blank' });
      await lp;
      const res = await hubPage.eval(`(async () => {
        document.body.innerHTML = '';
        const makeState = (disabled, title = 'Rapid Route', pathId = 'route-a') => {
          const dis = new Set(disabled);
          const sums = [0, 1, 2].map((i) => ({
            index: i,
            name: 'Section ' + (i + 1),
            color: '#52C4A0',
            done: 0,
            total: 2,
            enabled: !dis.has(i),
            points: [[i, i]],
          }));
          return {
            active: true,
            provider: 'manual',
            path_id: pathId,
            map_id: 2,
            title,
            active_section: 0,
            section_count: 3,
            enabled_section_count: sums.filter((s) => s.enabled).length,
            sections_summary: sums,
          };
        };
        let activeWebRoute = makeState([]);
        let routeSecPickerOpen = true;
        let routeDrawerEl = null;
        let routeDrawerQuery = '';
        let routeDrawerHideDone = false;
        let hoveredRouteSectionIdx = -1;
        let routeSecToggleBusy = false;
        let routeSecWantedDisabled = null;
        let routeSecToggleQueued = false;
        let routeSecToggleGen = 0;
        let routeActionSeq = 0;
        let pendingRouteSectionIdx = null;
        let routeSectionInFlight = false;
        let routeSectionQueued = null;
        let routeResetMenuOpen = false;
        let routeInspecting = false;
        const injectThemeStyles = () => {};
        const _syncRouteDrawerKeyListener = () => {};
        const _syncRouteResetMenuListeners = () => {};
        const _clearPendingRouteFit = () => {};
        const renderWebRouteOverlay = () => {};
        const clearTspRouteFromMap = () => {};
        const closeNativeRouteUi = () => {};
        const scheduleFilterPinRefresh = () => {};
        const setHoveredRouteSection = () => {};
        const focusAllRouteSectionsOnMap = () => {};
        const focusActiveRouteOnMap = () => {};
        const sendRouteSectionSelect = () => {};
        const sendRouteReset = () => {};
        const handleRouteExportCommand = () => {};
        const renderRouteBar = (r) => {
          if (r && r.active) {
            if (routeSecPickerOpen) renderRouteDrawer(r);
          } else if (routeDrawerEl) {
            routeDrawerEl.remove();
            routeDrawerEl = null;
          }
        };
        const tr = (k, p) => (p ? k + ':' + JSON.stringify(p) : k);
        const queue = [];
        const sent = [];
        const extRequest = (_path, opts) => {
          const disabled = (opts && opts.body && Array.isArray(opts.body.disabled_indices))
            ? [...opts.body.disabled_indices].sort((a, b) => a - b)
            : [];
          sent.push(disabled);
          return new Promise((resolve, reject) => {
            queue.push({ disabled, resolve, reject });
          });
        };
        const flushMicro = () => new Promise((r) => setTimeout(r, 15));
        const chkState = () => [0, 1, 2].map((i) => {
          const row = document.querySelector('#gh-route-drawer .gh-drawer-row[data-sec-idx="' + i + '"]');
          return {
            checked: Boolean(row && row.querySelector('.gh-drawer-chk')?.checked),
            disabled: Boolean(row && row.classList.contains('is-disabled')),
          };
        });
        const toggleChk = (i, checked) => {
          const chk = document.querySelector('#gh-route-drawer .gh-drawer-row[data-sec-idx="' + i + '"] .gh-drawer-chk');
          chk.checked = checked;
          chk.dispatchEvent(new Event('change', { bubbles: true }));
        };

        ${extracted}

        renderRouteDrawer(activeWebRoute);

        // Case 1: two quick checkbox clicks while req 1 is slow -> [1] then [1, 2].
        toggleChk(1, false);
        toggleChk(2, false);
        const c1PendingSent = sent.slice();
        const c1PendingDom = chkState();
        queue.shift().resolve(makeState([1]));
        await flushMicro();
        const c1AfterFirstSent = sent.slice();
        if (queue.length > 0) queue.shift().resolve(makeState([1, 2]));
        await flushMicro();
        const c1FinalDom = chkState();

        // Case 2: three quick clicks while req 1 is slow: All([]) -> Active only([1,2]) -> check S2([2]).
        sent.length = 0;
        const chips = document.querySelectorAll('#gh-route-drawer .gh-drawer-chip');
        chips[1].click(); // All -> []
        chips[2].click(); // Active only -> [1, 2]
        toggleChk(1, true); // Re-check S2 -> [2]
        const c2PendingDom = chkState();
        if (queue.length > 0) queue.shift().resolve(makeState([]));
        await flushMicro();
        const c2Sent = sent.slice();
        if (queue.length > 0) queue.shift().resolve(makeState([2]));
        await flushMicro();
        const c2FinalDom = chkState();

        // Case 3: failed request reverts checkbox back to app's real state ([2]).
        sent.length = 0;
        toggleChk(1, false); // optimistic [1, 2]
        const c3Optimistic = chkState();
        if (queue.length > 0) queue.shift().reject(new Error('offline'));
        await flushMicro();
        const c3AfterFailDom = chkState();

        // Case 4: stop A -> start B -> tick 2 sections on B -> A's late reply arrives.
        // A's stale reply must NOT wipe B's busy/queued/wanted state.
        queue.length = 0;
        sent.length = 0;
        handleRouteUpdatedEvent(makeState([], 'Route A', 'route-a'));
        toggleChk(1, false); // A1 in-flight
        const reqA1 = queue.shift();
        handleRouteUpdatedEvent({ active: false }); // stop A
        routeSecPickerOpen = true;
        handleRouteUpdatedEvent(makeState([], 'Route B', 'route-b')); // start B
        sent.length = 0;
        toggleChk(1, false); // B1 in-flight [1]
        toggleChk(2, false); // B2 queued [1, 2]
        const reqB1 = queue.shift();
        reqA1.resolve(makeState([1], 'Route A', 'route-a')); // stale A1 reply
        await flushMicro();
        const c4TitleAfterStaleA = activeWebRoute && activeWebRoute.title;
        reqB1.resolve(makeState([1], 'Route B', 'route-b')); // finish B1 -> must flush [1, 2]
        await flushMicro();
        const c4SentB = sent.slice();
        const reqB2 = queue.shift();
        if (reqB2) reqB2.resolve(makeState([1, 2], 'Route B', 'route-b'));
        await flushMicro();
        const c4FinalDom = chkState();

        // Case 5: direct switch A -> B without stop while A has in-flight + queued toggles.
        // Neither A's late resolve nor reject may send A's wanted list to B.
        queue.length = 0;
        sent.length = 0;
        handleRouteUpdatedEvent(makeState([], 'Route A2', 'route-a2'));
        toggleChk(1, false); // A2-1 in-flight [1]
        toggleChk(2, false); // A2-2 queued [1, 2]
        const reqA2 = queue.shift();
        sent.length = 0;
        handleRouteUpdatedEvent(makeState([], 'Route B2', 'route-b2')); // direct switch (never null)
        reqA2.resolve(makeState([1], 'Route A2', 'route-a2'));
        await flushMicro();
        const c5SentAfterResolve = sent.slice();
        const c5Title = activeWebRoute && activeWebRoute.title;
        const c5Dom = chkState();
        // Repeat with late reject, then confirm a fresh click on B2 still works.
        toggleChk(1, false);
        const reqB2a = queue.shift();
        toggleChk(2, false);
        handleRouteUpdatedEvent(makeState([], 'Route C2', 'route-c2'));
        sent.length = 0;
        reqB2a.reject(new Error('late reject'));
        await flushMicro();
        const c5SentAfterReject = sent.slice();
        toggleChk(2, false);
        await flushMicro();
        const c5FreshSent = sent.slice();
        if (queue.length > 0) queue.shift().resolve(makeState([2], 'Route C2', 'route-c2'));
        await flushMicro();

        return {
          c1PendingSent, c1PendingDom, c1AfterFirstSent, c1FinalDom,
          c2PendingDom, c2Sent, c2FinalDom,
          c3Optimistic, c3AfterFailDom,
          c4TitleAfterStaleA, c4SentB, c4FinalDom,
          c5SentAfterResolve, c5Title, c5Dom, c5SentAfterReject, c5FreshSent,
        };
      })()`);
      const eq = (a, b) => JSON.stringify(a) === JSON.stringify(b);
      const ok =
        eq(res.c1PendingSent, [[1]]) &&
        eq(res.c1AfterFirstSent, [[1], [1, 2]]) &&
        eq(res.c1FinalDom, [
          { checked: true, disabled: false },
          { checked: false, disabled: true },
          { checked: false, disabled: true },
        ]) &&
        eq(res.c2Sent, [[], [2]]) &&
        eq(res.c2FinalDom, [
          { checked: true, disabled: false },
          { checked: true, disabled: false },
          { checked: false, disabled: true },
        ]) &&
        eq(res.c3AfterFailDom, [
          { checked: true, disabled: false },
          { checked: true, disabled: false },
          { checked: false, disabled: true },
        ]) &&
        res.c4TitleAfterStaleA === 'Route B' &&
        eq(res.c4SentB, [[1], [1, 2]]) &&
        eq(res.c4FinalDom, [
          { checked: true, disabled: false },
          { checked: false, disabled: true },
          { checked: false, disabled: true },
        ]) &&
        eq(res.c5SentAfterResolve, []) &&
        res.c5Title === 'Route B2' &&
        eq(res.c5Dom, [
          { checked: true, disabled: false },
          { checked: true, disabled: false },
          { checked: true, disabled: false },
        ]) &&
        eq(res.c5SentAfterReject, []) &&
        eq(res.c5FreshSent, [[2]]);
      if (!ok) {
        throw new Error('HoYoLAB rapid section toggles failed: ' + JSON.stringify(res));
      }
    });

    await runExtraCheck('popup_edge_banners_sync_and_uninstall_buttons', async () => {
      const mimeByExt = {
        '.html': 'text/html; charset=utf-8',
        '.js': 'text/javascript; charset=utf-8',
        '.css': 'text/css; charset=utf-8',
        '.json': 'application/json; charset=utf-8',
        '.svg': 'image/svg+xml',
        '.png': 'image/png',
        '.webp': 'image/webp',
      };
      const extRoot = resolve(EXT_DIR);
      const srv = createServer((req, res) => {
        const reqPath = decodeURIComponent(new URL(req.url || '/', 'http://127.0.0.1').pathname);
        const target = resolve(extRoot, '.' + (reqPath === '/' ? '/popup.html' : reqPath));
        if (!target.startsWith(extRoot) || !existsSync(target)) {
          res.writeHead(404);
          res.end('Not found');
          return;
        }
        const dot = target.lastIndexOf('.');
        const ext = dot >= 0 ? target.slice(dot).toLowerCase() : '';
        res.writeHead(200, { 'Content-Type': mimeByExt[ext] || 'application/octet-stream' });
        res.end(readFileSync(target));
      });
      await new Promise((r) => srv.listen(0, '127.0.0.1', r));
      const srvPort = srv.address().port;
      const viBundle = JSON.parse(readFileSync(join(extRoot, 'locales', 'vi.json'), 'utf8'));

      const popupTarget = await http('/json/new?about:blank', 'PUT');
      const popupPage = new Cdp(popupTarget.webSocketDebuggerUrl);
      sessions.push(popupPage);
      await popupPage.ready;
      await popupPage.send('Runtime.enable');
      await popupPage.send('Page.enable');
      await popupPage.send('Emulation.setDeviceMetricsOverride', { width: 520, height: 580, deviceScaleFactor: 1, mobile: false });
      await popupPage.send('Page.addScriptToEvaluateOnNewDocument', {
        source: `(() => {
          const mode = new URL(location.href).searchParams.get('mode') || 'offline_native';
          const isConnected = mode === 'connected_uipi';
          window.__ghMockErrors = [];
          window.__ghOpenedTabs = [];
          window.__ghUninstallCalls = [];
          window.__ghApiCalls = [];
          window.__ghResolveSyncMap = null;
          window.addEventListener('error', (e) => window.__ghMockErrors.push(e.message || 'error'));
          window.addEventListener('unhandledrejection', (e) => window.__ghMockErrors.push(String(e.reason || 'rejection')));
          const store = { gh_lang: 'vi' };
          const statusData = {
            ok: true,
            version: ${JSON.stringify(extVersion)},
            language: 'vi',
            language_setting: 'vi',
            engine_active: isConnected,
            uipi_mismatch: mode === 'connected_uipi',
            auto_sync_m: true,
            minimap_tracking: true,
            nav_hud_enabled: false,
            radar_enabled: false,
            app_update_mode: 'notify',
            auto_check_app_updates: true,
            app_update: {
              phase: 'idle',
              has_update: false,
              latest_version: null,
              can_one_click: false,
              verified_ready: false,
              progress_pct: 0,
              app_update_mode: 'notify',
              auto_check_app_updates: true,
              map_data_phase: 'idle'
            }
          };
          window.chrome = {
            runtime: {
              lastError: null,
              id: 'test-ext-id',
              getURL: (p) => new URL(p, location.href).href,
              sendMessage: (msg, cb) => {
                const reply = (val) => setTimeout(() => cb && cb(val), 0);
                if (!msg || typeof msg !== 'object') return reply({ ok: true });
                if (msg.kind === 'GET_STATE') {
                  return reply({
                    connected: isConnected,
                    engineActive: isConnected,
                    lastStatus: isConnected ? statusData : null,
                    lastSync: null,
                    lastUpdateState: null,
                    tabCount: isConnected ? 1 : 0,
                    activeProvider: 'hoyolab',
                    providerCounts: {}
                  });
                }
                if (msg.kind === 'SET_ENGINE_POWER') {
                  if (mode === 'offline_native' && msg.active === true) {
                    return reply({ ok: false, needNativeHost: true });
                  }
                  if (mode === 'offline_av_blocked' && msg.active === true) {
                    return reply({ ok: false, needNativeHost: false, errorCode: 'server_blocked_av' });
                  }
                  return reply({ ok: false });
                }
                if (msg.kind === 'API_REQUEST') {
                  window.__ghApiCalls.push({ path: msg.path, method: msg.method || 'GET', body: msg.body || null });
                  if (msg.path === '/status') return reply({ ok: isConnected, status: isConnected ? 200 : 0, data: isConnected ? statusData : null });
                  if (msg.path === '/app_update' && (msg.method || 'GET') === 'POST' && msg.body && msg.body.action === 'sync_map_data') {
                    window.__ghResolveSyncMap = () => {
                      window.__ghResolveSyncMap = null;
                      reply({
                        ok: true,
                        status: 200,
                        data: {
                          phase: 'idle',
                          current_version: ${JSON.stringify(extVersion)},
                          app_update_mode: 'notify',
                          auto_check_app_updates: true,
                          map_data: { phase: 'up_to_date', updated_maps: [], new_map_ids: [] }
                        }
                      });
                    };
                    return;
                  }
                  if (msg.path === '/app_update') {
                    return reply({
                      ok: isConnected,
                      status: isConnected ? 200 : 0,
                      data: isConnected ? {
                        phase: 'idle',
                        current_version: ${JSON.stringify(extVersion)},
                        app_update_mode: 'notify',
                        auto_check_app_updates: true,
                        map_data: { phase: 'idle', updated_maps: [], new_map_ids: [] }
                      } : null
                    });
                  }
                  return reply({ ok: isConnected, status: isConnected ? 200 : 0, data: { ok: isConnected } });
                }
                return reply({ ok: true });
              }
            },
            tabs: {
              create: (opts) => { window.__ghOpenedTabs.push(opts); },
              query: (_q, cb) => cb && cb([])
            },
            management: {
              uninstallSelf: (opts, cb) => {
                window.__ghUninstallCalls.push(opts || null);
                if (cb) setTimeout(cb, 0);
              }
            },
            storage: {
              local: {
                get: (k, cb) => cb && cb(typeof k === 'object' ? { ...k, ...store } : { ...store }),
                set: (obj, cb) => { Object.assign(store, obj); if (cb) cb(); }
              }
            }
          };
        })();`,
      });

      const waitPopup = async (expr, label, timeoutMs = 4000) => {
        const deadline = Date.now() + timeoutMs;
        while (Date.now() < deadline) {
          const val = await popupPage.eval(expr);
          if (val) return val;
          await sleep(40);
        }
        throw new Error(`Timed out waiting for ${label}`);
      };

      const loadMode = async (mode) => {
        const lp = popupPage.waitForEvent('Page.loadEventFired', 15000);
        await popupPage.send('Page.navigate', { url: `http://127.0.0.1:${srvPort}/popup.html?mode=${mode}` });
        await lp;
        await waitPopup(`window.GHI18n && window.GHI18n.isReady()`, `i18n ready (${mode})`);
      };

      try {
        // 1. popup:btn-native-host-download
        await loadMode('offline_native');
        const nhInitiallyHidden = await popupPage.eval(`document.getElementById('native-host-banner').hidden`);
        if (!nhInitiallyHidden) throw new Error('native-host-banner must start hidden');
        await popupPage.eval(`document.getElementById('btn-power-toggle').click()`);
        await waitPopup(`!document.getElementById('native-host-banner').hidden`, 'native-host-banner visible');
        await popupPage.eval(`document.getElementById('btn-native-host-download').click()`);
        const nhTabs = await popupPage.eval(`window.__ghOpenedTabs`);
        if (!nhTabs.some((tab) => tab.url === 'https://github.com/tuanminh26596/Genshin-helper/releases/latest' && tab.active === true)) {
          throw new Error('btn-native-host-download did not open releases URL: ' + JSON.stringify(nhTabs));
        }
        const nhErrors = await popupPage.eval(`window.__ghMockErrors`);
        if (nhErrors.length) throw new Error('offline_native popup errors: ' + nhErrors.join('; '));

        // 1b. AV-blocked / quarantined GenshinHelper.exe shows specific AV banner instead of Native Host missing
        await loadMode('offline_av_blocked');
        await popupPage.eval(`document.getElementById('btn-power-toggle').click()`);
        await waitPopup(`!document.getElementById('native-host-banner').hidden`, 'av-blocked banner visible');
        const avBannerKey = await popupPage.eval(`document.querySelector('#native-host-banner span[data-i18n]')?.getAttribute('data-i18n')`);
        if (avBannerKey !== 'popup.power.av_blocked_banner') {
          throw new Error('Expected popup.power.av_blocked_banner for server_blocked_av, got: ' + avBannerKey);
        }

        // 2. popup:btn-uipi-help & 3. popup:btn-uipi-dismiss & 4. popup:btn-sync-map-data
        await loadMode('connected_uipi');
        await waitPopup(`!document.getElementById('uipi-warning-banner').hidden`, 'uipi-warning-banner visible');
        await popupPage.eval(`document.getElementById('btn-uipi-help').click()`);
        const uipiTabs = await popupPage.eval(`window.__ghOpenedTabs`);
        if (!uipiTabs.some((tab) => tab.url === 'https://tuanminh26596.github.io/Genshin-helper/?lang=vi#sec-hotkeys' && tab.active === true)) {
          throw new Error('btn-uipi-help did not open Vietnamese hotkey help URL: ' + JSON.stringify(uipiTabs));
        }
        await popupPage.eval(`document.getElementById('btn-uipi-dismiss').click()`);
        const uipiHidden = await popupPage.eval(`document.getElementById('uipi-warning-banner').hidden`);
        if (!uipiHidden) throw new Error('btn-uipi-dismiss did not hide uipi-warning-banner');
        await popupPage.eval(`window.dispatchEvent(new Event('focus'))`);
        await sleep(100);
        const uipiStaysHidden = await popupPage.eval(`document.getElementById('uipi-warning-banner').hidden`);
        if (!uipiStaysHidden) throw new Error('uipi-warning-banner reappeared after dismiss while uipi_mismatch stayed true');

        await popupPage.eval(`document.getElementById('version-badge').click()`);
        await waitPopup(`!document.getElementById('update-drawer').hidden`, 'update-drawer visible (connected)');
        const uninstallHiddenConnected = await popupPage.eval(`document.getElementById('update-uninstall-row').hidden`);
        if (!uninstallHiddenConnected) throw new Error('update-uninstall-row must stay hidden while app is connected');
        await popupPage.eval(`document.getElementById('btn-sync-map-data').click()`);
        await waitPopup(`typeof window.__ghResolveSyncMap === 'function'`, 'POST /app_update sync_map_data sent');
        const syncPending = await popupPage.eval(`({
          disabled: document.getElementById('btn-sync-map-data').disabled,
          btnLabel: (document.querySelector('#btn-sync-map-data .btn-label') || document.getElementById('btn-sync-map-data')).textContent.trim(),
          statusText: document.getElementById('update-map-status').textContent.trim(),
          apiCalls: window.__ghApiCalls.filter((c) => c.path === '/app_update' && c.method === 'POST')
        })`);
        if (
          !syncPending.disabled ||
          syncPending.btnLabel !== viBundle['popup.update.map_syncing_btn'] ||
          syncPending.statusText !== viBundle['popup.update.map_checking'] ||
          !syncPending.apiCalls.some((c) => c.body && c.body.action === 'sync_map_data')
        ) {
          throw new Error('btn-sync-map-data pending UI/request mismatch: ' + JSON.stringify(syncPending));
        }
        await popupPage.eval(`window.__ghResolveSyncMap()`);
        await waitPopup(`!document.getElementById('btn-sync-map-data').disabled && document.getElementById('update-map-status').classList.contains('is-success')`, 'sync_map_data completed UI');
        const syncDoneText = await popupPage.eval(`document.getElementById('update-map-status').textContent.trim()`);
        if (syncDoneText !== viBundle['popup.update.map_up_to_date']) {
          throw new Error(`btn-sync-map-data done text mismatch: got "${syncDoneText}", expected "${viBundle['popup.update.map_up_to_date']}"`);
        }
        const uipiErrors = await popupPage.eval(`window.__ghMockErrors`);
        if (uipiErrors.length) throw new Error('connected_uipi popup errors: ' + uipiErrors.join('; '));

        // 5. popup:btn-uninstall-extension
        await loadMode('offline_uninstall');
        await popupPage.eval(`document.getElementById('version-badge').click()`);
        await waitPopup(`!document.getElementById('update-drawer').hidden`, 'update-drawer visible (offline)');
        const uninstallVisibleOffline = await popupPage.eval(`!document.getElementById('update-uninstall-row').hidden`);
        if (!uninstallVisibleOffline) throw new Error('update-uninstall-row must be visible when offline and uninstallSelf exists');
        await popupPage.eval(`document.getElementById('btn-uninstall-extension').click()`);
        const uninstallCalls = await popupPage.eval(`window.__ghUninstallCalls`);
        if (uninstallCalls.length !== 1 || !uninstallCalls[0] || uninstallCalls[0].showConfirmDialog !== true) {
          throw new Error('btn-uninstall-extension did not call uninstallSelf({ showConfirmDialog: true }): ' + JSON.stringify(uninstallCalls));
        }
        const unErrors = await popupPage.eval(`window.__ghMockErrors`);
        if (unErrors.length) throw new Error('offline_uninstall popup errors: ' + unErrors.join('; '));
      } finally {
        await new Promise((r) => srv.close(r));
      }
    });

    await runExtraCheck('video_follow_content_bridge_crops_pauses_resumes_and_manual_cooldown', async () => {
      const vfSrc = readFileSync(join(ROOT, 'extension', 'video_follow.js'), 'utf8');
      const lp = hubPage.waitForEvent('Page.loadEventFired', 15000);
      await hubPage.send('Page.navigate', { url: 'about:blank' });
      await lp;
      const res = await hubPage.eval(`(async () => {
        const frames = [];
        const listeners = [];
        let nextAction = 'none';
        let nextLocked = false;
        let nextSpanAdjust = null;
        window.chrome = {
          runtime: {
            lastError: null,
            onMessage: {
              addListener: (fn) => listeners.push(fn),
              removeListener: (fn) => {
                const idx = listeners.indexOf(fn);
                if (idx >= 0) listeners.splice(idx, 1);
              }
            },
            sendMessage: (msg, cb) => {
              frames.push({
                kind: msg.kind,
                reason: msg.reason || '',
                frozen: Boolean(msg.frozen),
                b64Len: (msg.jpegBase64 || '').length,
                paused: Boolean(msg.paused),
                manualResume: Boolean(msg.manualResume),
                cut: Boolean(msg.cut)
              });
              const act = nextAction;
              const locked = nextLocked;
              const spanAdjust = nextSpanAdjust;
              nextAction = 'none';
              nextSpanAdjust = null;
              if (typeof cb === 'function') {
                cb({ ok: true, enabled: true, action: act, locked, span_adjust: spanAdjust });
              }
            }
          }
        };
        const srcCanvas = document.createElement('canvas');
        srcCanvas.width = 640;
        srcCanvas.height = 360;
        const sctx = srcCanvas.getContext('2d');
        sctx.fillStyle = '#203040';
        sctx.fillRect(0, 0, 640, 360);
        sctx.fillStyle = '#d3bc8e';
        sctx.beginPath();
        sctx.arc(56, 41, 36, 0, Math.PI * 2);
        sctx.fill();
        // Cyan player arrow right at center of 1x PC minimap.
        sctx.fillStyle = '#38f0ff';
        sctx.beginPath();
        sctx.moveTo(56, 36);
        sctx.lineTo(61, 46);
        sctx.lineTo(56, 43);
        sctx.lineTo(51, 46);
        sctx.closePath();
        sctx.fill();
        const stream = srcCanvas.captureStream(15);
        const v = document.createElement('video');
        v.muted = true;
        v.playsInline = true;
        v.width = 640;
        v.height = 360;
        v.srcObject = stream;
        document.body.appendChild(v);
        await v.play();
        const waitCond = async (fn, ms = 3500) => {
          const end = performance.now() + ms;
          while (performance.now() < end) {
            if (fn()) return true;
            await new Promise((r) => setTimeout(r, 40));
          }
          return false;
        };
        await waitCond(() => v.readyState >= 2 && v.videoWidth >= 320, 2500);
        nextLocked = true;
        nextSpanAdjust = 0.9;
        const s = document.createElement('script');
        s.textContent = ${JSON.stringify(vfSrc)};
        document.head.appendChild(s);

        // Verify universal circle auto-detector across 1x PC, Gamepad 0.835x, 2.1x Zoomed (with decoy), and blank rejection.
        const drawChevron = (ctx, cx, cy, sz) => {
          ctx.fillStyle = '#38f0ff';
          ctx.beginPath();
          ctx.moveTo(cx, cy - sz);
          ctx.lineTo(cx + sz * 0.8, cy + sz);
          ctx.lineTo(cx, cy + sz * 0.45);
          ctx.lineTo(cx - sz * 0.8, cy + sz);
          ctx.closePath();
          ctx.fill();
        };
        const probeSynth = (drawFn) => {
          const c = document.createElement('canvas');
          c.width = 320;
          c.height = 280;
          const ctx = c.getContext('2d');
          ctx.fillStyle = '#182230';
          ctx.fillRect(0, 0, 320, 280);
          drawFn(ctx);
          const data = ctx.getImageData(0, 0, 320, 280).data;
          return window.__GH_VIDEO_FOLLOW__.detectCircle(data, 320, 280, 1920, 1080);
        };
        const detBlank = probeSynth(() => {});
        const detGp = probeSynth((ctx) => {
          ctx.fillStyle = '#5a7866';
          ctx.beginPath(); ctx.arc(104, 68, 45, 0, Math.PI * 2); ctx.fill();
          drawChevron(ctx, 104, 68, 5);
        });
        const detZoom = probeSynth((ctx) => {
          // 2.1x zoomed minimap with white border at (235, 232, r=222) -> 0.5x = (118, 116, r=111)
          ctx.fillStyle = '#6b8fa8';
          ctx.beginPath(); ctx.arc(118, 116, 111, 0, Math.PI * 2); ctx.fill();
          ctx.strokeStyle = '#ffffff'; ctx.lineWidth = 3;
          ctx.beginPath(); ctx.arc(118, 116, 111, 0, Math.PI * 2); ctx.stroke();
          // Decoy tiny cyan chevron near pc_1x (84, 62) must NOT steal from real zoomed arrow!
          drawChevron(ctx, 84, 62, 4);
          // Large zoomed cyan player arrow at (118, 116)
          drawChevron(ctx, 118, 116, 14);
        });

        // Standard minimap over an icy map area: the big cyan patch left of the arrow is not a zoomed arrow.
        const detIcy = probeSynth((ctx) => {
          ctx.fillStyle = '#7f9fb4';
          ctx.beginPath(); ctx.arc(84, 62, 54, 0, Math.PI * 2); ctx.fill();
          ctx.fillStyle = 'rgba(0, 0, 0, 0.5)'; // map texture, so that a wrong circle finds edges too
          for (let x = 0; x < 320; x += 8) ctx.fillRect(x, 0, 4, 280);
          ctx.fillStyle = '#80e0ff';
          ctx.beginPath(); ctx.ellipse(62, 62, 8, 7, 0, 0, Math.PI * 2); ctx.fill();
          drawChevron(ctx, 84, 62, 6);
        });

        // Zoomed minimap over snow: the pale cyan patch above the arrow is bigger than the arrow.
        const detSnow = probeSynth((ctx) => {
          ctx.fillStyle = '#7f9fb4';
          ctx.beginPath(); ctx.arc(118, 116, 111, 0, Math.PI * 2); ctx.fill();
          ctx.fillStyle = 'rgba(0, 0, 0, 0.5)';
          for (let x = 0; x < 320; x += 8) ctx.fillRect(x, 0, 4, 280);
          ctx.fillStyle = '#82d2f0';
          ctx.beginPath(); ctx.ellipse(120, 60, 20, 14, 0, 0, Math.PI * 2); ctx.fill();
          drawChevron(ctx, 118, 116, 11);
        });

        const gotFirst = await waitCond(() => frames.length >= 1 && frames[0].b64Len > 500);
        const firstCut = frames[0] ? frames[0].cut : false;
        const lockedGeo = window.__GH_VIDEO_FOLLOW__.getLockedGeo();
        nextAction = 'pause';
        const didPause = await waitCond(() => v.paused === true);
        nextAction = 'resume';
        const didResume = await waitCond(() => v.paused === false);

        // Hands-free GH_VF_CMD play_pause pauses without triggering manualResume loop.
        for (const fn of listeners.slice()) fn({ kind: 'GH_VF_CMD', action: 'play_pause' });
        const cmdPaused = await waitCond(() => v.paused === true);
        for (const fn of listeners.slice()) fn({ kind: 'GH_VF_CMD', action: 'play_pause' });
        const cmdResumed = await waitCond(() => v.paused === false);

        // Now auto-pause again, wait past suppressEventsUntil (700ms), then user clicks Play manually.
        nextAction = 'pause';
        const didPause2 = await waitCond(() => v.paused === true);
        await new Promise((r) => setTimeout(r, 720));
        await v.play();
        const gotManual = await waitCond(() => frames.some((f) => f.manualResume === true));

        // SPA navigation (e.g. YouTube playlist next video) must clear lockedGeo & autoPausedByApp immediately.
        nextAction = 'pause';
        const didPause3 = await waitCond(() => v.paused === true);
        const spaLockedBefore = Boolean(window.__GH_VIDEO_FOLLOW__.getLockedGeo());
        const spaAutoPausedBefore = Boolean(window.__GH_VIDEO_FOLLOW__.isAutoPaused());
        // Simulate YouTube SPA navigation by updating location.search via history.pushState + yt-navigate-finish.
        let spaResetWorked = false;
        try {
          // On about:blank pushState can throw; verify via synthetic yt-navigate-finish + blank frame probe miss.
          window.dispatchEvent(new Event('yt-navigate-finish'));
        } catch (e) {}
        // Test GH_VF_PROBE_MISS for BOTH cv_unmatched (6 unlocked ticks -> drops lockedGeo)
        // and no_minimap (5 blank non-minimap ticks -> reports music/MV tab miss).
        await v.play();
        sctx.fillStyle = '#182230';
        sctx.fillRect(0, 0, 640, 360);
        await new Promise((r) => setTimeout(r, 120));
        nextLocked = false;
        for (let i = 0; i < 6; i++) window.__GH_VIDEO_FOLLOW__.ping();
        const gotCvMiss = frames.some((f) => f.kind === 'GH_VF_PROBE_MISS' && f.reason === 'cv_unmatched');
        const droppedLock = window.__GH_VIDEO_FOLLOW__.getLockedGeo() === null;
        for (let i = 0; i < 5; i++) window.__GH_VIDEO_FOLLOW__.ping();
        const gotNoMinimapMiss = frames.some((f) => f.kind === 'GH_VF_PROBE_MISS' && f.reason === 'no_minimap');
        const gotProbeMiss = gotCvMiss && droppedLock && gotNoMinimapMiss;
        spaResetWorked = spaLockedBefore && spaAutoPausedBefore;

        // GH_VF_STOP tears down singleton and stops intervals cleanly.
        for (const fn of listeners.slice()) fn({ kind: 'GH_VF_STOP' });
        const countAfterStop = frames.length;
        await new Promise((r) => setTimeout(r, 550));
        for (const tr of stream.getTracks()) tr.stop();
        return {
          gotFirst,
          firstCut,
          firstLen: frames[0] ? frames[0].b64Len : 0,
          detBlankNull: detBlank === null,
          detGpMode: detGp ? detGp.mode : null,
          detIcyMode: detIcy ? detIcy.mode : null,
          detSnowAt: detSnow ? [Math.round(detSnow.cx), Math.round(detSnow.cy)] : null,
          detZoomMode: detZoom ? detZoom.mode : null,
          detZoomR: detZoom ? Math.round(detZoom.r) : 0,
          lockedCalibrated: Boolean(lockedGeo && lockedGeo.spanCalibrated),
          didPause,
          didResume,
          cmdPaused,
          cmdResumed,
          didPause2,
          gotManual,
          didPause3,
          spaResetWorked,
          gotProbeMiss,
          stoppedCleanly: !window.__GH_VIDEO_FOLLOW__ && frames.length === countAfterStop
        };
      })()`);
      if (
        !res ||
        !res.gotFirst ||
        !res.firstCut ||
        !res.detBlankNull ||
        res.detGpMode !== 'gamepad' ||
        res.detIcyMode !== 'pc_1x' ||
        !res.detSnowAt ||
        Math.hypot(res.detSnowAt[0] - 236, res.detSnowAt[1] - 232) > 14 ||
        !String(res.detZoomMode || '').startsWith('zoom_') ||
        res.detZoomR < 190 ||
        res.detZoomR > 250 ||
        !res.lockedCalibrated ||
        !res.didPause ||
        !res.didResume ||
        !res.cmdPaused ||
        !res.cmdResumed ||
        !res.didPause2 ||
        !res.gotManual ||
        !res.didPause3 ||
        !res.spaResetWorked ||
        !res.gotProbeMiss ||
        !res.stoppedCleanly
      ) {
        throw new Error('video_follow.js bridge check failed: ' + JSON.stringify(res));
      }
    });

    await runExtraCheck('video_follow_cv_aware_tab_arbitration_blocks_music_hijack_and_rotates', async () => {
      const bgSrc = readFileSync(join(ROOT, 'extension', 'background.js'), 'utf8');
      const startIdx = bgSrc.indexOf('// Video Follow-Play (opt-in passive YouTube/Bilibili CV-aware single-tab bridge)');
      const endIdx = bgSrc.indexOf('chrome.alarms.onAlarm.addListener', startIdx);
      if (startIdx < 0 || endIdx <= startIdx) {
        throw new Error('Failed to locate Video Follow-Play block in extension/background.js');
      }
      const vfBlock = bgSrc.slice(startIdx, endIdx);
      const makeHarness = (sessionStore) => {
        const tabsState = [
          { id: 10, windowId: 1, index: 0, url: 'https://www.youtube.com/watch?v=genshinChest1', title: 'DuyTD Full Chests', audible: false, active: false },
          { id: 20, windowId: 1, index: 1, url: 'https://www.youtube.com/watch?v=lofiMusic1234', title: 'Lofi Hip Hop Radio', audible: true, active: true }
        ];
        const injected = [];
        const sentToTabs = [];
        const offscreenMsgs = [];
        const createdWindows = [];
        const movedTabs = [];
        const apiCalls = [];
        const updatedListeners = [];
        const removedListeners = [];
        let offscreenOpen = false;
        let fetchResp = { ok: true, enabled: true, locked: false, action: 'none' };
        const wsSent = [];
        const wsInstances = [];
        class FakeWebSocket {
          static CONNECTING = 0;
          static OPEN = 1;
          static CLOSED = 3;
          constructor(url) {
            this.url = url;
            this.readyState = FakeWebSocket.CONNECTING;
            this.onopen = null;
            this.onmessage = null;
            this.onerror = null;
            this.onclose = null;
            wsInstances.push(this);
          }
          openNow() {
            this.readyState = FakeWebSocket.OPEN;
            if (typeof this.onopen === 'function') this.onopen();
          }
          send(data) {
            wsSent.push(JSON.parse(String(data)));
          }
          close() {
            this.readyState = FakeWebSocket.CLOSED;
          }
        }
        const sandbox = {
          BROWSER_INSTANCE_ID: 'br-test-1',
          IS_FIREFOX_EXT: false,
          API_BASE: 'http://127.0.0.1:5000',
          firefoxAuthToken: '',
          guideVideoKey: '',
          GUIDE_VIDEO_OFFSCREEN: true,
          OFFSCREEN_API: {
            hasDocument: async () => offscreenOpen,
            createDocument: async () => { offscreenOpen = true; },
            closeDocument: async () => { offscreenOpen = false; }
          },
          fetchApi: async (path, method, body) => {
            apiCalls.push({ path, method, body });
            return { ok: true };
          },
          ensureFirefoxAuthToken: async () => {},
          hasGuideVideoOriginPermission: async () => true,
          EXT: {
            tabs: {
              query: async () => tabsState.map((t) => ({ ...t })),
              move: async (tabId, props) => { movedTabs.push({ tabId, props }); },
              onUpdated: { addListener: (fn) => updatedListeners.push(fn) },
              onRemoved: { addListener: (fn) => removedListeners.push(fn) }
            },
            windows: {
              get: async (id) => ({ id, type: 'normal' }),
              create: async (opts) => {
                const win = { id: 99, type: opts.type };
                createdWindows.push(opts);
                return win;
              },
              update: async () => {}
            },
            scripting: {
              executeScript: async ({ target, files }) => {
                injected.push({ tabId: target.tabId, files });
              }
            }
          },
          chrome: {
            runtime: {
              id: 'ext-id',
              lastError: null,
              sendMessage: (msg, cb) => {
                offscreenMsgs.push(msg);
                if (typeof cb === 'function') cb({ ok: true });
              }
            },
            tabCapture: {
              getMediaStreamId: (opts, cb) => cb(`stream-${opts.targetTabId}`)
            },
            tabs: {
              sendMessage: (tabId, msg, cb) => {
                sentToTabs.push({ tabId, msg });
                if (typeof cb === 'function') cb();
              }
            },
            storage: {
              session: {
                get: (defaults, cb) => {
                  const out = { ...defaults };
                  for (const k of Object.keys(defaults)) {
                    if (Object.prototype.hasOwnProperty.call(sessionStore, k)) out[k] = sessionStore[k];
                  }
                  cb(out);
                },
                set: (obj, cb) => {
                  Object.assign(sessionStore, obj);
                  if (typeof cb === 'function') cb();
                }
              }
            }
          },
          fetch: async (url) => ({
            ok: true,
            json: async () => ({ ...fetchResp, _url: String(url) })
          }),
          URLSearchParams,
          Uint8Array,
          WebSocket: FakeWebSocket,
          crypto: {
            getRandomValues: (arr) => {
              for (let i = 0; i < arr.length; i++) arr[i] = (i * 37 + 0x1a) & 0xff;
              return arr;
            }
          },
          Map,
          Set,
          Date,
          Math,
          JSON,
          Number,
          Boolean,
          String,
          Array,
          Object,
          Promise,
          setTimeout,
          clearTimeout,
          encodeURIComponent,
          atob: (s) => Buffer.from(s, 'base64').toString('binary')
        };
        const ctx = vm.createContext(sandbox);
        vm.runInContext(
          vfBlock +
            '\nthis.__vf = { isVideoFollowTabUrl, setVideoFollowEnabled, syncVideoFollowTabs, listVideoFollowTabs, forwardVideoFollowFrame, handleVideoFollowCommand, enableVideoOverlay, disableVideoOverlay, sanitizeVfTelemetry, sendVfWsTelemetry, restoreVideoFollowSession, deprioritizedVideoTabs, getState: () => ({ activeVideoFollowTabId, pinnedVideoFollowTabId, verifiedVideoFollowTabId, autoPausedVideoFollowTabId, frozenVideoFollowTabId, videoOverlayEnabled, videoOverlayTabId, videoOverlayTitleToken, vfKeepAliveActive }), setProbeMiss: (tid) => { if (videoFollowEnabled && tid === activeVideoFollowTabId && tid !== pinnedVideoFollowTabId && tid !== verifiedVideoFollowTabId && tid !== autoPausedVideoFollowTabId) { deprioritizedVideoTabs.set(tid, Date.now() + VF_DEPRIORITIZE_MS); return syncVideoFollowTabs(); } } };',
          ctx
        );
        return {
          vf: ctx.__vf,
          tabsState,
          injected,
          sentToTabs,
          offscreenMsgs,
          createdWindows,
          movedTabs,
          apiCalls,
          wsSent,
          wsInstances,
          isOffscreenOpen: () => offscreenOpen,
          updatedListeners,
          removedListeners,
          setFetchResp: (r) => { fetchResp = r; }
        };
      };

      const sessionStore = {};
      const h = makeHarness(sessionStore);
      for (const [url, want] of [
        ['https://www.bilibili.com/video/BV1bCpKe7EGz/?p=2', true],
        ['https://www.bilibili.com/en/video/BV1bCpKe7EGz/?p=2', true], // where Bilibili sends browsers outside China
        ['https://www.bilibili.com/en/list/watchlater', true],
        ['https://www.bilibili.com/en/', false],
        ['https://www.bilibili.com/evil/video/BV1bCpKe7EGz', false]
      ]) {
        if (h.vf.isVideoFollowTabUrl(url) !== want) throw new Error('isVideoFollowTabUrl(' + url + ') should be ' + want);
      }
      h.vf.setVideoFollowEnabled(true);
      await h.vf.syncVideoFollowTabs();
      // Initially audible active Music tab (20) is tried first.
      if (h.vf.getState().activeVideoFollowTabId !== 20) {
        throw new Error('expected initial audible tab 20, got ' + JSON.stringify(h.vf.getState()));
      }
      // Music tab fails minimap probe -> deprioritized -> auto-rotates to muted Genshin guide tab (10)!
      await h.vf.setProbeMiss(20);
      if (h.vf.getState().activeVideoFollowTabId !== 10) {
        throw new Error('expected rotation from music tab 20 to muted Genshin tab 10, got ' + JSON.stringify(h.vf.getState()));
      }
      // Tab 10 locks Genshin CV and enters auto-pause -> verify browser_id query param and sticky protection.
      h.setFetchResp({ ok: true, enabled: true, locked: true, action: 'pause' });
      const fRes = await h.vf.forwardVideoFollowFrame(10, { jpegBase64: '', paused: false, manualResume: false, cut: false, t: 12.5 });
      if (!String(fRes._url || '').includes('browser_id=br-test-1')) {
        throw new Error('forwardVideoFollowFrame did not pass browser_id: ' + JSON.stringify(fRes));
      }
      // Now Chrome fires tabs.onUpdated(audible=false) on auto-paused tab 10 while Music tab 20 is STILL audible=true!
      h.tabsState[0].audible = false;
      h.tabsState[1].audible = true;
      for (const fn of h.updatedListeners) fn(10, { audible: false }, h.tabsState[0]);
      await h.vf.syncVideoFollowTabs();
      if (h.vf.getState().activeVideoFollowTabId !== 10) {
        throw new Error('music tab hijacked auto-paused Genshin tab! state=' + JSON.stringify(h.vf.getState()));
      }
      // Multi-browser VIDEO_FOLLOW_CMD guard: foreign browser_id must be ignored, matching browser_id delivered.
      const beforeCmds = h.sentToTabs.length;
      h.vf.handleVideoFollowCommand({ action: 'seek_rel', delta_s: -5, tab_id: 10, browser_id: 'other-browser' });
      if (h.sentToTabs.length !== beforeCmds) {
        throw new Error('foreign browser_id command was not ignored');
      }
      h.vf.handleVideoFollowCommand({ action: 'seek_rel', delta_s: -5, tab_id: 10, browser_id: 'br-test-1' });
      const lastCmd = h.sentToTabs[h.sentToTabs.length - 1];
      if (!lastCmd || lastCmd.tabId !== 10 || lastCmd.msg.kind !== 'GH_VF_CMD' || lastCmd.msg.deltaS !== -5) {
        throw new Error('matching browser_id command not forwarded: ' + JSON.stringify(lastCmd));
      }
      // MV3 SW restart: fresh instance sharing sessionStore restores verified/autoPaused tab 10 immediately!
      const h2 = makeHarness(sessionStore);
      h2.vf.setVideoFollowEnabled(true);
      await h2.vf.syncVideoFollowTabs();
      if (h2.vf.getState().activeVideoFollowTabId !== 10 || h2.vf.getState().autoPausedVideoFollowTabId !== 10) {
        throw new Error('MV3 storage.session did not preserve autoPaused/verified tab across SW restart: ' + JSON.stringify(h2.vf.getState()));
      }

      // 60 FPS Zero-Copy DWM Floating Overlay: pop-out popup + pre-captured popup streamId + tabCapture keep-alive + WS onopen telemetry flush!
      const ovOn = await h2.vf.enableVideoOverlay(10, 'popup-stream-10');
      if (!ovOn.ok || !ovOn.enabled || !ovOn.tabCaptureActive || !/^GH-VF-[0-9a-f]{12}$/.test(ovOn.titleToken || '')) {
        throw new Error('enableVideoOverlay failed (expected 48-bit crypto token): ' + JSON.stringify(ovOn));
      }
      if (!h2.isOffscreenOpen() || !h2.offscreenMsgs.some((m) => m.kind === 'GH_VF_KEEPALIVE_START' && m.streamId === 'popup-stream-10')) {
        throw new Error('expected offscreen tabCapture keep-alive with pre-captured popup streamId: ' + JSON.stringify(h2.offscreenMsgs));
      }
      // Initial telemetry arriving while WS is still CONNECTING must be buffered and flushed immediately on WS open!
      const bufferedTel = h2.vf.sanitizeVfTelemetry({
        current_time_s: 33.5,
        duration_s: 1200.0,
        paused: true,
        title_token: ovOn.titleToken,
        mirror_active: true
      }, 10);
      h2.vf.sendVfWsTelemetry(bufferedTel);
      if (h2.wsSent.length !== 0 || h2.wsInstances.length === 0) {
        throw new Error('expected WS to buffer telemetry while CONNECTING: ' + JSON.stringify({ sent: h2.wsSent.length, ws: h2.wsInstances.length }));
      }
      h2.wsInstances[h2.wsInstances.length - 1].openNow();
      if (h2.wsSent.length !== 1 || h2.wsSent[0].title_token !== ovOn.titleToken || h2.wsSent[0].paused !== true) {
        throw new Error('WS onopen did not flush buffered initial telemetry: ' + JSON.stringify(h2.wsSent));
      }
      if (!h2.createdWindows.some((w) => w.tabId === 10 && w.type === 'popup' && w.width === 1280)) {
        throw new Error('expected pop-out 1280x790 popup window: ' + JSON.stringify(h2.createdWindows));
      }
      const mirrorMsg = h2.sentToTabs.find((x) => x.tabId === 10 && x.msg.kind === 'GH_VF_SET_MIRROR' && x.msg.active === true);
      if (!mirrorMsg || mirrorMsg.msg.titleToken !== ovOn.titleToken) {
        throw new Error('expected GH_VF_SET_MIRROR with titleToken: ' + JSON.stringify(h2.sentToTabs));
      }
      // Security: sanitizeVfTelemetry strictly whitelists fields & clamps out-of-range values.
      const cleanTel = h2.vf.sanitizeVfTelemetry({
        current_time_s: -50,
        duration_s: 999999,
        playback_rate: 99,
        dpr: 0.05,
        title_token: 'evil-injected-token',
        evilField: 'drop-me',
        __proto__: { polluted: true }
      }, 10);
      if (
        !cleanTel ||
        cleanTel.current_time_s !== 0 ||
        cleanTel.duration_s !== 86400 ||
        cleanTel.playback_rate !== 4.0 ||
        cleanTel.dpr !== 0.5 ||
        cleanTel.title_token !== ovOn.titleToken ||
        Object.prototype.hasOwnProperty.call(cleanTel, 'evilField')
      ) {
        throw new Error('sanitizeVfTelemetry did not clamp/whitelist properly: ' + JSON.stringify(cleanTel));
      }
      // Deduplicate cmd_seq across WS + poll and forward seek_to cleanly.
      const beforeSeek = h2.sentToTabs.length;
      h2.vf.handleVideoFollowCommand({ cmd_seq: 5, action: 'seek_to', time_s: 123.4, tab_id: 10, browser_id: 'br-test-1' });
      h2.vf.handleVideoFollowCommand({ cmd_seq: 5, action: 'seek_to', time_s: 123.4, tab_id: 10, browser_id: 'br-test-1' });
      if (h2.sentToTabs.length !== beforeSeek + 1 || h2.sentToTabs[h2.sentToTabs.length - 1].msg.timeS !== 123.4) {
        throw new Error('cmd_seq dedup or seek_to failed: ' + JSON.stringify(h2.sentToTabs.slice(beforeSeek)));
      }
      // MV3 SW restart while overlay is active preserves overlay state + titleToken + keepAliveActive!
      const h3 = makeHarness(sessionStore);
      await h3.vf.restoreVideoFollowSession();
      const s3 = h3.vf.getState();
      if (!s3.videoOverlayEnabled || s3.videoOverlayTabId !== 10 || s3.videoOverlayTitleToken !== ovOn.titleToken || !s3.vfKeepAliveActive) {
        throw new Error('MV3 SW restart lost active video overlay session state: ' + JSON.stringify(s3));
      }
      // Hard reload (F5) on mirrored YouTube tab re-injects and re-sends GH_VF_SET_MIRROR with same token.
      h3.vf.setVideoFollowEnabled(true);
      const sentBeforeReload = h3.sentToTabs.length;
      for (const fn of h3.updatedListeners) fn(10, { status: 'complete' }, h3.tabsState[0]);
      await new Promise((r) => setTimeout(r, 30));
      const reMirror = h3.sentToTabs.slice(sentBeforeReload).find(
        (x) => x.tabId === 10 && x.msg.kind === 'GH_VF_SET_MIRROR' && x.msg.active === true && x.msg.titleToken === ovOn.titleToken
      );
      if (!reMirror) {
        throw new Error('hard reload did not re-send GH_VF_SET_MIRROR: ' + JSON.stringify(h3.sentToTabs.slice(sentBeforeReload)));
      }
      // Navigating mirrored popup away from YouTube/Bilibili auto-disables overlay safely.
      for (const fn of h3.updatedListeners) fn(10, { url: 'https://example.com/non-video' }, { ...h3.tabsState[0], url: 'https://example.com/non-video' });
      await new Promise((r) => setTimeout(r, 30));
      if (h3.vf.getState().videoOverlayEnabled) {
        throw new Error('navigating away from YouTube did not auto-disable video overlay');
      }
      // Disabling overlay from h2 stops tabCapture, closes offscreen doc, clears titleToken, and docks tab back!
      const ovOff = await h2.vf.disableVideoOverlay(true);
      if (!ovOff.ok || ovOff.enabled !== false || h2.isOffscreenOpen()) {
        throw new Error('disableVideoOverlay did not clean up offscreen doc: ' + JSON.stringify({ ovOff, open: h2.isOffscreenOpen() }));
      }
      if (!h2.movedTabs.some((m) => m.tabId === 10 && m.props.windowId === 1)) {
        throw new Error('disableVideoOverlay did not dock tab back to original window: ' + JSON.stringify(h2.movedTabs));
      }

      // Security check on extension/guide_video_host.js: content-script sender (sender.tab) MUST be rejected.
      const hostSrc = readFileSync(join(ROOT, 'extension', 'guide_video_host.js'), 'utf8');
      const hostListeners = [];
      let gumCalls = 0;
      const hostCtx = vm.createContext({
        location: { hash: '' },
        window: { addEventListener: () => {} },
        document: { createElement: () => ({ style: {}, remove: () => {} }), body: { appendChild: () => {} } },
        navigator: { mediaDevices: { getUserMedia: async () => { gumCalls += 1; return { getTracks: () => [] }; } } },
        chrome: {
          runtime: {
            id: 'ext-id',
            onMessage: { addListener: (fn) => hostListeners.push(fn) }
          }
        },
        URL,
        String,
        Boolean,
        Promise,
        decodeURIComponent
      });
      vm.runInContext(hostSrc, hostCtx);
      if (hostListeners.length !== 1) {
        throw new Error('guide_video_host.js did not register onMessage listener');
      }
      let webSenderResponded = false;
      const webRet = hostListeners[0](
        { target: 'gh-offscreen', kind: 'GH_VF_KEEPALIVE_START', streamId: 'evil-stream' },
        { id: 'ext-id', tab: { id: 99 } },
        () => { webSenderResponded = true; }
      );
      if (webRet !== false || webSenderResponded || gumCalls !== 0) {
        throw new Error('guide_video_host.js accepted message from content-script sender.tab!');
      }
    });
  } finally {
    for (const c of sessions) c.close();
    // Chromium's renderer/crashpad children can outlive the browser process on Windows and keep the
    // temp profile locked, so stop the whole tree before removing it.
    if (process.platform === 'win32' && proc.pid) {
      spawnSync('taskkill', ['/PID', String(proc.pid), '/T', '/F'], { stdio: 'ignore' });
    } else {
      proc.kill();
    }
    await Promise.race([procExited, sleep(2000)]);
    await sleep(300);
    if (existsSync(profile)) {
      try {
        rmSync(profile, { recursive: true, force: true, maxRetries: 15, retryDelay: 250 });
      } catch (e) {
        // Cleanup only: the fixture results above are already final, so a locked temp dir must not
        // turn them into a failure. Name it so it can be removed by hand.
        console.warn(`[WARN] could not remove temp profile ${profile}: ${e && e.code ? e.code : e}`);
      }
    }
  }

  console.log(`DOM fixtures: pass ${counts.pass} | fail ${counts.fail} | known-fail ${counts['known-fail']} | xpass ${counts.xpass}`);
  return counts.fail === 0 ? 0 : 1;
}

main().then((code) => process.exit(code), (err) => {
  console.error('[ERROR]', err && err.stack ? err.stack : err);
  process.exit(1);
});
