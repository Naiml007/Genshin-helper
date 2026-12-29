// Offline regression tests for extension and docs faults (Node >= 22, zero npm deps).
// Runs via: node tests/ext_faults_unit.test.mjs
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import vm from 'node:vm';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const ROUTES_JS = readFileSync(join(ROOT, 'extension', 'routes.js'), 'utf8');
const PAGE_MAIN_JS = readFileSync(join(ROOT, 'extension', 'page_main.js'), 'utf8');
const PROVIDER_RUNTIME_JS = readFileSync(join(ROOT, 'extension', 'provider_runtime.js'), 'utf8');
const CONTENT_BRIDGE_JS = readFileSync(join(ROOT, 'extension', 'content_bridge.js'), 'utf8');
const IMPORTER_JS = readFileSync(join(ROOT, 'extension', 'importer.js'), 'utf8');
const BACKGROUND_JS = readFileSync(
  process.env.GH_BACKGROUND_JS_PATH
    ? resolve(process.env.GH_BACKGROUND_JS_PATH)
    : join(ROOT, 'extension', 'background.js'),
  'utf8'
);
const PROVIDERS_REGISTRY_JS = readFileSync(join(ROOT, 'extension', 'providers_registry.js'), 'utf8');
const POPUP_HTML = readFileSync(join(ROOT, 'extension', 'popup.html'), 'utf8');
const POPUP_JS = readFileSync(join(ROOT, 'extension', 'popup.js'), 'utf8');
const LAN_UI_HTML = readFileSync(join(ROOT, 'rust', 'crates', 'gh-net', 'src', 'lan_companion_ui.html'), 'utf8');
const DOCS_HTML = readFileSync(join(ROOT, 'docs', 'index.html'), 'utf8');
const EXT_VERSION = JSON.parse(readFileSync(join(ROOT, 'extension', 'manifest.json'), 'utf8')).version;

const LOCALES = ['vi', 'en', 'ja', 'ru', 'zh-hans'];
const EXT_BUNDLES = Object.fromEntries(
  LOCALES.map((lang) => [
    lang,
    JSON.parse(readFileSync(join(ROOT, 'extension', 'locales', `${lang}.json`), 'utf8')),
  ])
);

const results = [];
async function test(name, fn) {
  try {
    await fn();
    results.push({ name, ok: true });
    console.log(`  [PASS] ${name}`);
  } catch (err) {
    results.push({ name, ok: false, err });
    console.error(`  [FAIL] ${name}: ${err && err.message ? err.message : err}`);
  }
}

class FakeClassList {
  constructor() { this.set = new Set(); }
  add(...names) { names.forEach((n) => this.set.add(n)); }
  remove(...names) { names.forEach((n) => this.set.delete(n)); }
  toggle(name, force) {
    if (force === undefined) {
      if (this.set.has(name)) { this.set.delete(name); return false; }
      this.set.add(name); return true;
    }
    if (force) this.set.add(name);
    else this.set.delete(name);
    return Boolean(force);
  }
  contains(name) { return this.set.has(name); }
}

class FakeElement {
  constructor(id = '', tag = 'div') {
    this.id = id;
    this.tagName = tag.toUpperCase();
    this.hidden = false;
    this.disabled = false;
    this.checked = false;
    this.textContent = '';
    this.value = '';
    this.className = '';
    this.dataset = {};
    this.style = { setProperty() {}, removeProperty() {} };
    this.files = [];
    this.options = [];
    this.attributes = {};
    this.listeners = new Map();
    this.classList = new FakeClassList();
    this.children = [];
    this.isConnected = true;
  }
  addEventListener(type, fn) {
    if (!this.listeners.has(type)) this.listeners.set(type, []);
    this.listeners.get(type).push(fn);
  }
  setAttribute(k, v) { this.attributes[k] = String(v); }
  getAttribute(k) { return this.attributes[k] ?? null; }
  removeAttribute(k) { delete this.attributes[k]; }
  focus() {}
  contains(node) { return node === this || this.children.some((c) => c === node || (c.contains && c.contains(node))); }
  querySelector() { return null; }
  querySelectorAll() { return []; }
  closest() { return null; }
  appendChild(el) { this.children.push(el); return el; }
  append(...els) { this.children.push(...els); }
  replaceChildren(...els) { this.children = [...els]; }
  remove() { this.isConnected = false; }
  async click() {
    for (const fn of this.listeners.get('click') || []) {
      await fn({ target: this, preventDefault() {}, stopPropagation() {} });
    }
  }
  async dispatch(type, ev = {}) {
    for (const fn of this.listeners.get(type) || []) {
      await fn({ target: this, preventDefault() {}, stopPropagation() {}, ...ev });
    }
  }
}

async function flushMicrotasks(rounds = 10) {
  for (let i = 0; i < rounds; i += 1) {
    await new Promise((r) => setImmediate(r));
  }
}

function createRoutesHarness({ lang = 'en', bgHandler, manualIntervals = false }) {
  const elements = new Map();
  const getEl = (id, tag = 'div') => {
    if (!elements.has(id)) {
      const el = new FakeElement(id, tag);
      el.closest = () => new FakeElement(`${id}-parent`, 'label');
      elements.set(id, el);
    }
    return elements.get(id);
  };

  const tabNames = ['library', 'import', 'builder', 'community'];
  const tabBtns = tabNames.map((name) => {
    const b = new FakeElement(`tab-${name}`, 'button');
    b.setAttribute('data-tab', name);
    b.className = name === 'library' ? 'hub-tab is-active' : 'hub-tab';
    b.setAttribute('aria-selected', name === 'library' ? 'true' : 'false');
    if (name === 'library') b.classList.add('is-active');
    return b;
  });
  for (const name of tabNames) {
    const p = getEl(`panel-${name}`, 'section');
    p.hidden = name !== 'library';
  }
  getEl('import-save-chk', 'input').checked = true;
  getEl('import-activate-chk', 'input').checked = true;
  getEl('import-map-filter', 'select').value = '0';

  const docListeners = new Map();
  const document = {
    getElementById: (id) => getEl(id),
    createElement: (tag) => new FakeElement('', tag),
    querySelectorAll: (sel) => (sel === '.hub-tab[data-tab]' ? tabBtns : []),
    addEventListener: (type, fn) => {
      if (!docListeners.has(type)) docListeners.set(type, []);
      docListeners.get(type).push(fn);
    },
    body: new FakeElement('body', 'body'),
    activeElement: null,
  };

  let curLang = lang;
  const bundleFor = (l) => EXT_BUNDLES[l] || EXT_BUNDLES.en;
  const windowObj = {
    GHI18n: {
      init: async () => curLang,
      getLang: () => curLang,
      setLang: async (l) => { curLang = l; return l; },
      applyDom: () => {},
      t: (key, params) => {
        let s = bundleFor(curLang)[key] || EXT_BUNDLES.en[key] || key;
        if (params && typeof params === 'object') {
          for (const [k, v] of Object.entries(params)) {
            s = s.replaceAll(`{${k}}`, String(v));
          }
        }
        return s;
      },
    },
  };

  const timers = [];
  const intervalMap = new Map();
  let nextIntervalId = 1;
  const sandbox = {
    window: windowObj,
    document,
    HTMLElement: FakeElement,
    URL,
    URLSearchParams,
    Blob,
    console,
    Date,
    Math,
    Number,
    String,
    Boolean,
    Array,
    Object,
    Set,
    Map,
    Promise,
    JSON,
    RegExp,
    setTimeout: (fn, ms) => { const id = setTimeout(fn, ms); timers.push(id); return id; },
    clearTimeout: (id) => clearTimeout(id),
    setInterval: manualIntervals
      ? (fn) => { const id = nextIntervalId++; intervalMap.set(id, fn); return id; }
      : (fn, ms) => { const id = setInterval(fn, ms); timers.push(id); return id; },
    clearInterval: manualIntervals
      ? (id) => { intervalMap.delete(id); }
      : (id) => clearInterval(id),
    chrome: {
      runtime: {
        lastError: null,
        sendMessage: (msg, cb) => {
          Promise.resolve(bgHandler(msg)).then((res) => cb(res));
        },
      },
    },
  };
  vm.createContext(sandbox);
  vm.runInContext(ROUTES_JS, sandbox, { filename: 'extension/routes.js' });

  return {
    getEl,
    tabBtns,
    setLang: (l) => { curLang = l; },
    fireIntervals: () => {
      for (const fn of [...intervalMap.values()]) fn();
    },
    activeIntervalCount: () => intervalMap.size,
    cleanup: () => {
      for (const id of timers) {
        clearTimeout(id);
        clearInterval(id);
      }
      intervalMap.clear();
    },
  };
}

// Fault 1 & 5 (extension background.js):
// - stopPolling resets lastEventSeq to -1 so reloaded tab polls since=-1 and gets current position
// - newly connected tab sending PAGE_READY receives cached MINIMAP_POSITION even while standing still
// - HEARTBEAT with _seq < lastEventSeq (after server restart) resets lastEventSeq to -1 so next poll grabs live position
await test('fault1_and_5_background_resets_seq_on_reload_replays_pos_on_page_ready_and_resyncs_on_restart', async () => {
  const portListeners = [];
  const pollUrls = [];
  let fetchStep = 0;
  let pendingFetchResolve = null;

  const sandbox = {
    console,
    Date,
    Math,
    Number,
    String,
    Boolean,
    Array,
    Object,
    Set,
    Map,
    Promise,
    JSON,
    RegExp,
    URL,
    URLSearchParams,
    AbortController,
    setTimeout,
    clearTimeout,
    setInterval: () => 0,
    clearInterval: () => {},
    importScripts: () => {},
    self: {},
    fetch: (url) => {
      pollUrls.push(String(url));
      if (String(url).includes('/status')) {
        const body = { engine_active: true, latest_seq: 10 };
        return Promise.resolve({
          ok: true,
          status: 200,
          text: async () => JSON.stringify(body),
          json: async () => body,
        });
      }
      if (String(url).includes('/poll?')) {
        fetchStep += 1;
        if (fetchStep === 1) {
          return Promise.resolve({
            ok: true,
            status: 200,
            json: async () => ({
              type: 'MINIMAP_POSITION',
              _seq: 10,
              map_id: 2,
              lat: 55.5,
              lng: -66.6,
              heading: 45,
            }),
          });
        }
        if (fetchStep === 2) {
          // Park until released or aborted (standing still)
          return new Promise((resolve, reject) => {
            pendingFetchResolve = resolve;
            void reject;
          });
        }
        if (fetchStep === 3) {
          // After server restart (seq dropped to 1), server returns immediate HEARTBEAT _seq: 1
          return Promise.resolve({
            ok: true,
            status: 200,
            json: async () => ({ type: 'HEARTBEAT', _seq: 1 }),
          });
        }
        if (fetchStep === 4) {
          return Promise.resolve({
            ok: true,
            status: 200,
            json: async () => ({
              type: 'MINIMAP_POSITION',
              _seq: 1,
              map_id: 2,
              lat: 77.7,
              lng: -88.8,
            }),
          });
        }
        return new Promise(() => {});
      }
      return Promise.resolve({ ok: true, status: 200, text: async () => '{}', json: async () => ({}) });
    },
    chrome: {
      runtime: {
        id: 'test-ext',
        lastError: null,
        getURL: (p) => `chrome-extension://test-ext/${p}`,
        getManifest: () => ({ version: EXT_VERSION }),
        onConnect: { addListener: (fn) => portListeners.push(fn) },
        onMessage: { addListener: () => {} },
        onInstalled: { addListener: () => {} },
        onStartup: { addListener: () => {} },
      },
      action: {
        setBadgeText: () => {},
        setBadgeBackgroundColor: () => {},
        setBadgeTextColor: () => {},
      },
      alarms: {
        create: () => {},
        onAlarm: { addListener: () => {} },
      },
      tabs: {
        query: (_q, cb) => cb && cb([]),
        onActivated: { addListener: () => {} },
        onRemoved: { addListener: () => {} },
      },
      windows: {
        onFocusChanged: { addListener: () => {} },
        getLastFocused: (_o, cb) => cb && cb(null),
      },
      storage: {
        local: {
          get: (_k, cb) => cb && cb({}),
          set: (_v, cb) => cb && cb(),
        },
        onChanged: { addListener: () => {} },
      },
    },
  };
  sandbox.self = sandbox;
  vm.createContext(sandbox);
  vm.runInContext(PROVIDERS_REGISTRY_JS, sandbox, { filename: 'extension/providers_registry.js' });
  vm.runInContext(BACKGROUND_JS, sandbox, { filename: 'extension/background.js' });

  const makePort = (tabId) => {
    const msgs = [];
    const onMsg = [];
    const onDisc = [];
    return {
      name: 'gh-map-tab',
      sender: { tab: { id: tabId, active: true, url: 'https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2' } },
      postMessage: (m) => msgs.push(m),
      onMessage: { addListener: (fn) => onMsg.push(fn) },
      onDisconnect: { addListener: (fn) => onDisc.push(fn) },
      msgs,
      sendToBg: (m) => onMsg.forEach((fn) => fn(m)),
      disconnect: () => onDisc.forEach((fn) => fn()),
    };
  };

  assert.ok(portListeners.length > 0, 'onConnect listener registered');
  const connect = (p) => portListeners.forEach((fn) => fn(p));

  // 1. Tab 1 connects -> gets MINIMAP_POSITION seq=10
  const p1 = makePort(1);
  connect(p1);
  await flushMicrotasks(20);
  assert.ok(
    p1.msgs.some((m) => m.kind === 'SERVER_EVENT' && m.data && m.data.type === 'MINIMAP_POSITION' && m.data.lat === 55.5),
    `Tab 1 must receive initial MINIMAP_POSITION, got: ${JSON.stringify(p1.msgs)}`
  );

  // 2. Tab 2 opens while Tab 1 is still connected & character stands still -> sends PAGE_READY -> gets cached MINIMAP_POSITION at once
  const p2 = makePort(2);
  connect(p2);
  p2.sendToBg({ type: 'PAGE_READY' });
  await flushMicrotasks(10);
  assert.ok(
    p2.msgs.some((m) => m.kind === 'SERVER_EVENT' && m.data && m.data.type === 'MINIMAP_POSITION' && m.data.lat === 55.5),
    `Tab 2 must get cached MINIMAP_POSITION on PAGE_READY while standing still, got: ${JSON.stringify(p2.msgs)}`
  );

  // 3. Server restarted while Tab 1/2 stay open: release parked poll with HEARTBEAT {_seq: 1 < 10}
  const waitDeadline = Date.now() + 500;
  while (!pendingFetchResolve && Date.now() < waitDeadline) {
    await new Promise((r) => setTimeout(r, 10));
  }
  assert.ok(pendingFetchResolve, 'second poll should be parked');
  const pollCountBeforeRestart = pollUrls.filter((u) => u.includes('/poll?')).length;
  pendingFetchResolve({
    ok: true,
    status: 200,
    json: async () => ({ type: 'HEARTBEAT', _seq: 1 }),
  });
  await new Promise((r) => setTimeout(r, 30));
  await flushMicrotasks(20);
  const pollsAfterRestart = pollUrls.filter((u) => u.includes('/poll?')).slice(pollCountBeforeRestart);
  assert.ok(
    pollsAfterRestart.some((u) => u.includes('/poll?since=-1')),
    `After HEARTBEAT _seq < lastEventSeq, background must re-sync with since=-1 to fetch restarted app position, saw: ${JSON.stringify(pollsAfterRestart)}`
  );

  // 4. All tabs disconnect (reload of only tab) -> stopPolling must reset lastEventSeq to -1
  p1.disconnect();
  p2.disconnect();
  const pollsBeforeReload = pollUrls.filter((u) => u.includes('/poll?')).length;
  const p3 = makePort(3);
  connect(p3);
  await new Promise((r) => setTimeout(r, 30));
  await flushMicrotasks(20);
  const pollsOnReload = pollUrls.filter((u) => u.includes('/poll?')).slice(pollsBeforeReload);
  assert.ok(
    pollsOnReload.some((u) => u.includes('/poll?since=-1')),
    `Reloading the sole map tab must poll with since=-1, saw: ${JSON.stringify(pollsOnReload)}`
  );
  p3.disconnect();
});

// Fault 1 (page_main.js):
// If MINIMAP_POSITION arrives before Leaflet's ctx.map finishes mounting on a newly opened/reloaded
// page, handleContinuousMinimapUpdate must queue it and apply it once ctx.map appears.
await test('fault1_page_main_applies_minimap_position_received_before_map_mounts', async () => {
  const startIdx = PAGE_MAIN_JS.indexOf('function clearPendingMinimapPos()');
  assert.ok(startIdx > 0, 'pending minimap helper present in page_main.js');
  const endMarker = '    // =========================================================================\r\n    // 5. Core Map Position Sync';
  const endMarkerLf = '    // =========================================================================\n    // 5. Core Map Position Sync';
  const endIdx = PAGE_MAIN_JS.includes(endMarker)
    ? PAGE_MAIN_JS.indexOf(endMarker)
    : PAGE_MAIN_JS.indexOf(endMarkerLf);
  assert.ok(endIdx > startIdx, 'handleContinuousMinimapUpdate slice located');
  const slice = PAGE_MAIN_JS.slice(startIdx, endIdx);

  let mapMounted = false;
  const drawn = [];
  const pushed = [];
  let nowMs = 0;
  let nextId = 1;
  const scheduled = new Map();

  const sandbox = {
    pendingMinimapPos: null,
    pendingMinimapPosTimer: null,
    pendingMinimapPosTries: 0,
    routeInspecting: false,
    autoPanEnabled: true,
    autoSwitchLayerEnabled: false,
    lastMinimapLayerSig: null,
    lastMinimapLayerSyncTs: 0,
    lastMinimapAreaSwitchId: null,
    lastMinimapAreaSwitchTs: 0,
    lastSyncedView: null,
    pendingVisibleRefresh: false,
    smoothAnim: { wantPan: false, panLat: null, panLng: null, panZoom: null, activeCtx: null },
    document: { hidden: false },
    Date: { now: () => nowMs },
    Math,
    Number,
    String,
    Boolean,
    parseInt,
    findMapContext: () => (mapMounted ? { map: { getCenter: () => ({ lat: 0, lng: 0 }), getZoom: () => 0, setView: () => {}, setMaxBounds: () => {} } } : null),
    _ensureMarkRedrawHooks: () => {},
    bindDragUnpinListeners: () => {},
    getCurrentWebMapId: () => 2,
    getWebLayerState: () => ({ inLayer: false, activeFloorId: null, gisVm: null }),
    buildLayerSyncSig: () => 'surface',
    ensureAreaSwitch: () => 'none',
    _cancelSmoothAnim: () => {},
    updatePlayerMarker: (_ctx, data) => drawn.push(data),
    pushNearbyPinsToServer: (lat, lng) => pushed.push({ lat, lng }),
    schedulePostAreaOrLayerRefresh: () => {},
    setTimeout: (fn, ms) => { const id = nextId++; scheduled.set(id, { at: nowMs + ms, fn }); return id; },
    clearTimeout: (id) => { scheduled.delete(id); },
  };
  vm.createContext(sandbox);
  vm.runInContext(`${slice}\nthis.__handle = handleContinuousMinimapUpdate;`, sandbox);

  // Position arrives at t=0 before Leaflet mounts.
  sandbox.__handle({ type: 'MINIMAP_POSITION', map_id: 2, lat: 42.5, lng: -18.25, heading: 90 });
  assert.equal(drawn.length, 0, 'cannot draw before map exists');

  // Map finishes mounting at t=350ms; retry timer picks it up and draws the arrow!
  while (scheduled.size > 0 && nowMs < 2000) {
    let earliest = null;
    for (const [id, e] of scheduled.entries()) {
      if (!earliest || e.at < earliest.at) earliest = { id, ...e };
    }
    nowMs = earliest.at;
    scheduled.delete(earliest.id);
    if (nowMs >= 350) mapMounted = true;
    earliest.fn();
  }

  assert.equal(drawn.length, 1, `Expected player arrow drawn once map mounted, got ${drawn.length}`);
  assert.equal(drawn[0].lat, 42.5);
  assert.equal(drawn[0].lng, -18.25);
  assert.equal(pushed.length, 1, 'Expected nearby pins pushed once map mounted');
});

// Fault 2 (extension/page_main.js):
// scheduleFilterPinRefresh must retry after 220 ms so pins drawn slightly later while standing still
// are still pushed to the server (preventing "No pins nearby" from sticking on HUD).
await test('fault2_scheduleFilterPinRefresh_catches_pins_drawn_after_220ms_while_standing_still', async () => {
  // Locate the scheduleFilterPinRefresh block in extension/page_main.js
  const startIdx = PAGE_MAIN_JS.indexOf('scheduleFilterPinRefresh');
  assert.ok(startIdx > 0, 'scheduleFilterPinRefresh present in page_main.js');
  // Extract the helper definition starting at `const scheduleFilterPinRefresh` or `function scheduleFilterPinRefresh`
  const declRe = /(?:const\s+scheduleFilterPinRefresh\s*=\s*\([^)]*\)\s*=>|function\s+scheduleFilterPinRefresh\s*\([^)]*\))\s*\{/;
  const m = declRe.exec(PAGE_MAIN_JS);
  assert.ok(m, 'scheduleFilterPinRefresh declaration found');
  let i = m.index + m[0].length - 1;
  let depth = 0;
  for (; i < PAGE_MAIN_JS.length; i += 1) {
    if (PAGE_MAIN_JS[i] === '{') depth += 1;
    else if (PAGE_MAIN_JS[i] === '}') {
      depth -= 1;
      if (depth === 0) break;
    }
  }
  const fnSrc = PAGE_MAIN_JS.slice(m.index, i + 1);

  // Fake clock to run deterministically and fast (0 real sleep!)
  let nowMs = 0;
  let nextId = 1;
  const scheduled = new Map();
  const pushes = [];
  let markersDrawn = false;

  const sandbox = {
    filterRefreshTimer: null,
    filterRefreshTimers: [],
    playerLastState: { lat: 100, lng: 200, floor_id: null, floor_short: 'G' },
    getCurrentWebMapId: () => 2,
    findMapContext: () => ({ map: {} }),
    clearFilterRefreshTimers: () => {
      for (const id of sandbox.filterRefreshTimers) scheduled.delete(id);
      sandbox.filterRefreshTimers.length = 0;
    },
    pushNearbyPinsToServer: (lat, lng, mapId, floor, opts) => {
      pushes.push({ atMs: nowMs, lat, lng, mapId, floor, opts, sawPins: markersDrawn });
    },
    pushLanPinsSnapshot: () => {},
    setTimeout: (fn, ms) => {
      const id = nextId++;
      scheduled.set(id, { at: nowMs + ms, fn });
      return id;
    },
    clearTimeout: (id) => { scheduled.delete(id); },
  };
  vm.createContext(sandbox);
  vm.runInContext(`${fnSrc};\nthis.__trigger = scheduleFilterPinRefresh;`, sandbox);

  sandbox.__trigger(true, true);

  // Advance simulated clock to 2000 ms; HoYoLAB finishes drawing pins at 500 ms (after the 220 ms tick).
  while (true) {
    let earliest = null;
    for (const [id, entry] of scheduled.entries()) {
      if (entry.at <= 3500 && (!earliest || entry.at < earliest.at)) {
        earliest = { id, ...entry };
      }
    }
    if (!earliest) break;
    nowMs = earliest.at;
    scheduled.delete(earliest.id);
    if (nowMs >= 500) markersDrawn = true;
    earliest.fn();
  }

  assert.ok(pushes.length >= 2, `Expected follow-up pushes after 220 ms, got ${JSON.stringify(pushes)}`);
  assert.ok(
    pushes.some((p) => p.sawPins),
    `Expected at least one push after pins were drawn at 500 ms, got ${JSON.stringify(pushes)}`
  );
});

// Review Item A (extension/page_main.js):
// Follow-up pushes at 750, 1600, 3000 ms must:
//   1. Skip sending when drawn pins did not change since the last push.
//   2. Never repeat filter_changed: true or user_initiated: true (even if pins appear late
//      after the player switched back to the game and pressed Alt+E within 3 s).
await test('fault2_follow_up_skips_unchanged_pins_and_never_resets_player_choice_after_click', async () => {
  const extractBlock = (startNeedle) => {
    const startIdx = PAGE_MAIN_JS.indexOf(startNeedle);
    assert.ok(startIdx > 0, `Could not locate "${startNeedle}" in page_main.js`);
    const arrowOpen = PAGE_MAIN_JS.indexOf('=> {', startIdx);
    const fnOpen = PAGE_MAIN_JS.indexOf(') {', startIdx);
    const braceStart = (arrowOpen > 0 && (fnOpen < 0 || arrowOpen < fnOpen))
      ? arrowOpen + 3
      : fnOpen + 2;
    let depth = 0;
    let i = braceStart;
    for (; i < PAGE_MAIN_JS.length; i += 1) {
      if (PAGE_MAIN_JS[i] === '{') depth += 1;
      else if (PAGE_MAIN_JS[i] === '}') {
        depth -= 1;
        if (depth === 0) break;
      }
    }
    return PAGE_MAIN_JS.slice(startIdx, i + 1);
  };

  const pushFnSrc = extractBlock('function pushNearbyPinsToServer(');
  const clearFnSrc = extractBlock('function clearFilterRefreshTimers()');
  const schedFnSrc = extractBlock('const scheduleFilterPinRefresh =');

  let nowMs = 10000;
  let nextId = 1;
  const scheduled = new Map();
  let drawnPins = [];
  let catSig = 'cat:5';
  const nearbyRequests = [];
  const lanCalls = [];

  const sandbox = {
    window: { __GH_BRIDGE__: null },
    document: { hidden: false, hasFocus: () => true },
    Date: { now: () => nowMs },
    Math,
    Number,
    String,
    Boolean,
    Array,
    Set,
    Map,
    Promise,
    parseInt,
    isNaN,
    Infinity,
    GH_TAB_ID: 'tab-1',
    MAP_PROVIDER_ID: 'hoyolab',
    NEARBY_QUERY_RADIUS: 260,
    NEARBY_QUERY_LIMIT: 40,
    lastNearbyPushTs: 0,
    lastNearbyPushLat: null,
    lastNearbyPushLng: null,
    lastNearbyPushMapId: null,
    lastNearbyPushFloorId: null,
    lastNearbyPushedSig: null,
    lastEnabledCatSig: null,
    activeFocusKeys: new Set(),
    filterRefreshTimers: [],
    playerLastState: { lat: 100, lng: 200, floor_id: null, floor_short: 'G' },
    getCurrentWebMapId: () => 2,
    findMapContext: () => ({ map: {} }),
    _refreshMarkedPinIds: () => {},
    _ensureLabelNames: () => {},
    renderFocusStars: () => {},
    _isHoyolabRouteDetailActive: () => false,
    _getEnabledCategorySignature: () => catSig,
    _collectMarkedPinIds: () => new Set(),
    _getMarkerMetaLookup: () => new Map(),
    _collectIndividualMarkers: () => [],
    _pinMatchesFocusSet: () => true,
    queryNearbyUncollectedPins: () => drawnPins.slice(),
    tr: (k) => k,
    extRequest: (path, opts) => {
      if (path === '/nearby_pins') {
        nearbyRequests.push({ atMs: nowMs, body: opts.body });
      }
      return Promise.resolve({ ok: true });
    },
    pushLanPinsSnapshot: (_ctx, _mid, force, userInitiated) => {
      lanCalls.push({ atMs: nowMs, force, userInitiated });
    },
    setTimeout: (fn, ms) => {
      const id = nextId++;
      scheduled.set(id, { at: nowMs + ms, fn });
      return id;
    },
    clearTimeout: (id) => { scheduled.delete(id); },
  };
  vm.createContext(sandbox);
  vm.runInContext(
    `${pushFnSrc}\n${clearFnSrc}\n${schedFnSrc};\nthis.__trigger = scheduleFilterPinRefresh;`,
    sandbox
  );

  const runUntil = (endMs, onTick) => {
    while (true) {
      let earliest = null;
      for (const [id, entry] of scheduled.entries()) {
        if (entry.at <= endMs && (!earliest || entry.at < earliest.at)) {
          earliest = { id, ...entry };
        }
      }
      if (!earliest) break;
      nowMs = earliest.at;
      scheduled.delete(earliest.id);
      if (onTick) onTick(nowMs);
      earliest.fn();
    }
    nowMs = endMs;
  };

  // Story 1: pins already drawn by 220 ms -> follow-ups at 750/1600/3000 ms must NOT send again.
  drawnPins = [
    { id: 'p1', name: 'Oculus 1', label_name: 'Oculus', lat: 110, lng: 200, distance: 10 },
    { id: 'p2', name: 'Oculus 2', label_name: 'Oculus', lat: 130, lng: 200, distance: 30 },
  ];
  const t0 = nowMs;
  sandbox.__trigger(true, true);
  runUntil(t0 + 3500);
  assert.equal(
    nearbyRequests.length,
    1,
    `Unchanged pins must produce only the initial 220 ms push, got ${nearbyRequests.length}: ${JSON.stringify(nearbyRequests)}`
  );
  assert.equal(nearbyRequests[0].body.filter_changed, true);
  assert.equal(nearbyRequests[0].body.user_initiated, true);

  // Story 2: player clicks a filter, returns to game and presses Alt+E at +400 ms;
  // HoYoLAB finishes drawing a late pin p3 (and updates catSig late) at +500 ms.
  // Follow-up at 750 ms sends ONCE with filter_changed=false and user_initiated=false;
  // 1600 ms and 3000 ms skip because pins no longer differ.
  nearbyRequests.length = 0;
  lanCalls.length = 0;
  const t1 = nowMs + 5000;
  nowMs = t1;
  sandbox.__trigger(true, true);
  runUntil(t1 + 3500, (t) => {
    if (t >= t1 + 500 && drawnPins.length === 2) {
      catSig = 'cat:5,44';
      drawnPins = [
        ...drawnPins,
        { id: 'p3', name: 'Chest 3', label_name: 'Chest', lat: 105, lng: 200, distance: 5 },
      ];
    }
  });
  assert.equal(
    nearbyRequests.length,
    2,
    `Expected 1 initial push + 1 follow-up when pins changed, got ${nearbyRequests.length}: ${JSON.stringify(nearbyRequests)}`
  );
  assert.equal(nearbyRequests[0].body.filter_changed, true);
  assert.equal(nearbyRequests[0].body.user_initiated, true);
  assert.equal(
    nearbyRequests[1].body.filter_changed,
    false,
    'follow-up must NOT set filter_changed: true (would reset player Alt+E order/lock)'
  );
  assert.equal(
    nearbyRequests[1].body.user_initiated,
    false,
    'follow-up must NOT set user_initiated: true'
  );
  assert.equal(nearbyRequests[1].body.pins.length, 3);
  assert.equal(
    lanCalls[1].userInitiated,
    false,
    'follow-up LAN pin snapshot must also keep userInitiated: false'
  );
});

// Fault 8 (extension/routes.js):
// Importing a single file must keep the route's own title instead of replacing it with the filename.
await test('fault8_routes_js_single_file_keeps_route_title_multi_keeps_filename_plus_n', async () => {
  const h = createRoutesHarness({
    lang: 'en',
    bgHandler: async (msg) => {
      if (msg.path === '/status') return { ok: true, data: { engine_active: true } };
      if (msg.path === '/route' && msg.method === 'GET') return { ok: true, data: { active: false } };
      if (msg.path === '/route' && msg.body && msg.body.action === 'list_saved') return { ok: true, data: { routes: [] } };
      return { ok: true, data: {} };
    },
  });
  try {
    await flushMicrotasks(12);
    const input = h.getEl('import-files', 'input');
    const titleInput = h.getEl('import-title', 'input');

    // Single .ghroute.json file with distinct filename vs internal title
    const singleFile = {
      name: 'export_001.ghroute.json',
      text: async () => JSON.stringify({
        format: 'genshin-helper-route',
        version: 1,
        title: 'Mondstadt Crystal Route',
        description: 'Custom desc',
        map_id: 2,
        sections: [{ index: 0, name: 'S1', color: '#abcdef', stops: [] }],
      }),
    };
    input.files = [singleFile];
    await input.dispatch('change', { target: input });
    await flushMicrotasks(8);
    assert.equal(
      titleInput.value,
      'Mondstadt Crystal Route',
      `Single .ghroute.json must keep its own title, got "${titleInput.value}"`
    );

    // Clear and test single BetterGI JSON (info.name)
    await h.getEl('btn-import-clear-files', 'button').click();
    titleInput.value = '';
    const bgiFile = {
      name: 'raw_bgi_42.json',
      text: async () => JSON.stringify({
        info: { name: 'Liyue Mora Farm', map_name: 'Teyvat' },
        positions: [],
      }),
    };
    input.files = [bgiFile];
    await input.dispatch('change', { target: input });
    await flushMicrotasks(8);
    assert.equal(
      titleInput.value,
      'Liyue Mora Farm',
      `Single BetterGI file must keep info.name, got "${titleInput.value}"`
    );

    // Clear and test multi-file import keeps `<base> (+N)`
    await h.getEl('btn-import-clear-files', 'button').click();
    titleInput.value = '';
    input.files = [singleFile, bgiFile];
    await input.dispatch('change', { target: input });
    await flushMicrotasks(8);
    assert.equal(
      titleInput.value,
      'export_001 (+1)',
      `Multi-file import must keep '<base> (+1)', got "${titleInput.value}"`
    );
  } finally {
    h.cleanup();
  }
});

// Fault 9 (extension/routes.js):
// With an empty library, boot() must NOT jump to Community if the player already clicked another tab.
await test('fault9_routes_boot_does_not_steal_tab_after_user_clicks_another_tab', async () => {
  let releaseListSaved = null;
  const h = createRoutesHarness({
    lang: 'en',
    bgHandler: (msg) => {
      if (msg.path === '/status') return Promise.resolve({ ok: true, data: { engine_active: true } });
      if (msg.path === '/route' && msg.method === 'GET') return Promise.resolve({ ok: true, data: { active: false } });
      if (msg.path === '/route' && msg.body && msg.body.action === 'list_saved') {
        return new Promise((resolve) => {
          releaseListSaved = () => resolve({ ok: true, data: { routes: [] } });
        });
      }
      return Promise.resolve({ ok: true, data: {} });
    },
  });
  try {
    await flushMicrotasks(8);
    assert.ok(releaseListSaved, 'list_saved should be in flight');

    // User clicks Import tab while boot() is still awaiting loadSavedLibrary()
    const importBtn = h.tabBtns.find((b) => b.getAttribute('data-tab') === 'import');
    await importBtn.click();
    assert.equal(h.getEl('panel-import').hidden, false, 'import panel visible right after click');

    // Now boot() finishes with engineOnline=true and savedRoutes=[]
    releaseListSaved();
    await flushMicrotasks(15);

    assert.equal(
      h.getEl('panel-import').hidden,
      false,
      'boot() must stay on user-selected Import tab instead of jumping to Community'
    );
    assert.equal(
      h.getEl('panel-community').hidden,
      true,
      'Community tab must remain hidden after user clicked Import'
    );
  } finally {
    h.cleanup();
  }
});

// Fault 10 (extension/routes.js + extension/locales/*.json):
// "No matching route sections to merge" must be translated in vi, en, ja, ru, zh-hans.
await test('fault10_no_matching_route_sections_error_translated_in_all_locales', async () => {
  const enMsg = 'No matching route sections to merge';
  for (const lang of LOCALES) {
    const val = EXT_BUNDLES[lang]['routes.err.no_matching_sections'];
    assert.ok(typeof val === 'string' && val.trim().length > 0, `${lang}.json missing routes.err.no_matching_sections`);
    if (lang !== 'en') {
      assert.notEqual(val.trim(), enMsg, `${lang}.json routes.err.no_matching_sections must be translated, not English`);
    }
  }

  for (const lang of LOCALES) {
    const h = createRoutesHarness({
      lang,
      bgHandler: async (msg) => {
        if (msg.path === '/status') return { ok: true, data: { engine_active: true } };
        if (msg.path === '/route' && msg.method === 'GET') return { ok: true, data: { active: false } };
        if (msg.path === '/route' && msg.body && msg.body.action === 'list_saved') return { ok: true, data: { routes: [] } };
        if (msg.path === '/route' && msg.body && msg.body.action === 'import_multi') {
          return { ok: false, error: enMsg };
        }
        return { ok: true, data: {} };
      },
    });
    try {
      await flushMicrotasks(12);
      const input = h.getEl('import-files', 'input');
      input.files = [{
        name: 'teyvat.ghroute.json',
        text: async () => JSON.stringify({ format: 'genshin-helper-route', version: 1, title: 'T', map_id: 2, sections: [] }),
      }];
      await input.dispatch('change', { target: input });
      await flushMicrotasks(6);
      h.getEl('import-map-filter', 'select').value = '7';
      await h.getEl('btn-import-merge', 'button').click();
      await flushMicrotasks(12);

      const banner = h.getEl('global-banner');
      const bannerText = banner.children.map((c) => c.textContent).join('') || banner.textContent;
      assert.equal(
        bannerText,
        EXT_BUNDLES[lang]['routes.err.no_matching_sections'],
        `Banner in [${lang}] should show localized error, got: "${bannerText}"`
      );
    } finally {
      h.cleanup();
    }
  }
});

// Fault 11 (docs/index.html):
// Farm auto-pass default must consistently say ON across s6.safe_l1 and s6.c2_p in every language.
await test('fault11_docs_auto_pass_default_is_consistently_on_in_all_languages', async () => {
  const safeL1Matches = [
    ...DOCS_HTML.matchAll(/data-i18n="s6\.safe_l1">([\s\S]*?)<\/li>/g),
    ...DOCS_HTML.matchAll(/'s6\.safe_l1':\s*'([^']*)'/g),
  ].map((m) => m[1]);
  const c2pMatches = [
    ...DOCS_HTML.matchAll(/data-i18n="s6\.c2_p">([\s\S]*?)<\/p>/g),
    ...DOCS_HTML.matchAll(/'s6\.c2_p':\s*'([^']*)'/g),
  ].map((m) => m[1]);

  assert.equal(safeL1Matches.length, 5, `Expected 5 languages for s6.safe_l1, found ${safeL1Matches.length}`);
  assert.equal(c2pMatches.length, 5, `Expected 5 languages for s6.c2_p, found ${c2pMatches.length}`);

  const offPatterns = [
    /mặc định\s*(?:<b>)?TẮT/i,
    /defaults?\s+to\s*(?:<b>)?OFF/i,
    /既定\s*(?:<b>)?OFF/i,
    /по умолчанию\s*(?:<b>)?ВЫКЛ/i,
    /默认\s*(?:<b>)?关闭/,
  ];

  for (const [label, list] of [['s6.safe_l1', safeL1Matches], ['s6.c2_p', c2pMatches]]) {
    for (const text of list) {
      for (const re of offPatterns) {
        assert.ok(
          !re.test(text),
          `${label} still claims auto-pass defaults OFF (${re}): ${text}`
        );
      }
    }
  }
});

// Fault 16 (extension/popup.js):
// The 2 s setInterval(refreshFromBg) must NOT run before GHI18n.init() finishes, and no raw
// i18n keys (such as popup.status.active or popup.route.idle) may be rendered in the DOM
// while GHI18n is not ready yet.
await test('fault16_popup_does_not_render_raw_i18n_keys_before_i18n_init_completes', async () => {
  const elements = new Map();
  const getEl = (id, tag = 'div') => {
    if (!elements.has(id)) {
      const el = new FakeElement(id, tag);
      if (id === 'status-text') el.textContent = 'Offline';
      if (id === 'route-status-text') el.textContent = 'Chưa có tuyến nào';
      if (id === 'power-title') el.textContent = 'Desktop App đang tắt';
      if (id === 'map-tab-status') el.textContent = '0 tab bản đồ';
      elements.set(id, el);
    }
    return elements.get(id);
  };

  const docListeners = new Map();
  const document = {
    title: 'Genshin Helper',
    getElementById: (id) => getEl(id),
    createElement: (tag) => new FakeElement('', tag),
    querySelector: (sel) => {
      if (sel.startsWith('#')) return getEl(sel.slice(1));
      return new FakeElement(sel, 'div');
    },
    querySelectorAll: () => [],
    addEventListener: (type, fn) => {
      if (!docListeners.has(type)) docListeners.set(type, []);
      docListeners.get(type).push(fn);
    },
    body: new FakeElement('body', 'body'),
    documentElement: new FakeElement('html', 'html'),
    activeElement: null,
  };

  let i18nReady = false;
  let resolveI18nInit = null;
  const i18nListeners = new Set();
  const windowObj = {
    addEventListener: () => {},
    open: () => {},
    GHI18n: {
      init: () => new Promise((resolve) => {
        resolveI18nInit = () => {
          i18nReady = true;
          for (const fn of i18nListeners) fn('en');
          resolve('en');
        };
      }),
      isReady: () => i18nReady,
      getLang: () => 'en',
      setLang: async () => 'en',
      hasExplicitPreference: () => true,
      applyDom: () => {},
      onChange: (fn) => { i18nListeners.add(fn); return () => i18nListeners.delete(fn); },
      t: (key, params) => {
        if (!i18nReady) return key;
        let s = EXT_BUNDLES.en[key] || key;
        if (params && typeof params === 'object') {
          for (const [k, v] of Object.entries(params)) {
            s = s.replaceAll(`{${k}}`, String(v));
          }
        }
        return s;
      },
    },
  };

  const intervals = [];
  const timeouts = [];
  const sandbox = {
    window: windowObj,
    document,
    navigator: { clipboard: { writeText: async () => {} } },
    HTMLElement: FakeElement,
    URL,
    URLSearchParams,
    Blob,
    console,
    Date,
    Math,
    Number,
    String,
    Boolean,
    Array,
    Object,
    Set,
    Map,
    Promise,
    JSON,
    RegExp,
    setTimeout: (fn, ms) => { const entry = { fn, ms, cleared: false }; timeouts.push(entry); return timeouts.length; },
    clearTimeout: (id) => { if (timeouts[id - 1]) timeouts[id - 1].cleared = true; },
    setInterval: (fn, ms) => { const entry = { fn, ms, cleared: false }; intervals.push(entry); return intervals.length; },
    clearInterval: (id) => { if (intervals[id - 1]) intervals[id - 1].cleared = true; },
    chrome: {
      runtime: {
        lastError: null,
        getURL: (p) => `chrome-extension://test/${p}`,
        sendMessage: (msg, cb) => {
          if (msg && msg.kind === 'GET_STATE') {
            cb({
              connected: true,
              engineActive: true,
              tabCount: 1,
              lastStatus: {
                version: EXT_VERSION,
                engine_active: true,
                language: 'en',
                language_setting: 'en',
              },
              lastSync: null,
            });
            return;
          }
          if (msg && msg.kind === 'API_REQUEST' && msg.path === '/status') {
            cb({
              ok: true,
              data: {
                version: EXT_VERSION,
                engine_active: true,
                language: 'en',
                language_setting: 'en',
              },
            });
            return;
          }
          if (msg && msg.kind === 'API_REQUEST' && msg.path === '/route') {
            cb({ ok: true, data: { active: false, routes: [] } });
            return;
          }
          cb({ ok: true, data: {} });
        },
      },
      storage: {
        local: {
          get: (_k, cb) => cb({}),
          set: (_v, cb) => cb && cb(),
        },
      },
      tabs: {
        query: (_q, cb) => cb([]),
        create: () => {},
      },
      permissions: {
        contains: (_p, cb) => cb(true),
      },
    },
  };
  vm.createContext(sandbox);
  vm.runInContext(POPUP_JS, sandbox, { filename: 'extension/popup.js' });

  // Trigger DOMContentLoaded; GHI18n.init() is STILL pending.
  for (const fn of docListeners.get('DOMContentLoaded') || []) {
    fn();
  }
  await flushMicrotasks(8);
  assert.ok(resolveI18nInit, 'popup must invoke GHI18n.init()');

  // Simulate 2 s passing while GHI18n.init() is still in flight.
  assert.equal(
    intervals.length,
    0,
    `2 s refreshFromBg interval must NOT start before GHI18n.init() completes (started ${intervals.length} intervals)`
  );
  for (const iv of intervals) {
    if (!iv.cleared) await iv.fn();
  }
  await flushMicrotasks(10);

  const rawKeyRe = /^popup\.[a-z0-9_.]+$/;
  for (const id of ['status-text', 'power-title', 'route-status-text', 'map-tab-status']) {
    const txt = getEl(id).textContent;
    assert.ok(
      !rawKeyRe.test(txt),
      `Element #${id} must never show a raw i18n key before GHI18n.init() finishes, got: "${txt}"`
    );
  }

  // Once GHI18n.init() finishes, translated text renders and the 2 s refresh interval starts.
  resolveI18nInit();
  await flushMicrotasks(20);
  assert.equal(
    getEl('status-text').textContent,
    EXT_BUNDLES.en['popup.status.active'],
    `Expected translated status text after GHI18n.init(), got "${getEl('status-text').textContent}"`
  );
  assert.ok(
    intervals.some((iv) => !iv.cleared && iv.ms === 2000),
    '2 s refreshFromBg interval must start once initPopup() finishes'
  );
});

// Fault 18 (extension/popup.js):
// Saving with a duplicate hotkey (and any other error feedback omitting autoHideMs) must schedule
// an auto-hide timer long enough to read (3.5-6 s) instead of sticking permanently, and clicking
// the feedback bar must dismiss it immediately.
await test('fault18_popup_duplicate_hotkey_and_other_error_feedback_auto_hide_after_readable_delay', async () => {
  const elements = new Map();
  const getEl = (id, tag = 'div') => {
    if (!elements.has(id)) {
      const el = new FakeElement(id, tag);
      if (id === 'popup-feedback') el.hidden = true;
      elements.set(id, el);
    }
    return elements.get(id);
  };

  const docListeners = new Map();
  const document = {
    title: 'Genshin Helper',
    getElementById: (id) => getEl(id),
    createElement: (tag) => new FakeElement('', tag),
    querySelector: (sel) => (sel.startsWith('#') ? getEl(sel.slice(1)) : new FakeElement(sel, 'div')),
    querySelectorAll: () => [],
    addEventListener: (type, fn) => {
      if (!docListeners.has(type)) docListeners.set(type, []);
      docListeners.get(type).push(fn);
    },
    body: new FakeElement('body', 'body'),
    documentElement: new FakeElement('html', 'html'),
    activeElement: null,
  };

  const windowObj = {
    addEventListener: () => {},
    open: () => {},
    GHI18n: {
      init: async () => 'en',
      isReady: () => true,
      getLang: () => 'en',
      setLang: async () => 'en',
      hasExplicitPreference: () => true,
      applyDom: () => {},
      onChange: () => () => {},
      t: (key, params) => {
        let s = EXT_BUNDLES.en[key] || key;
        if (params && typeof params === 'object') {
          for (const [k, v] of Object.entries(params)) {
            s = s.replaceAll(`{${k}}`, String(v));
          }
        }
        return s;
      },
    },
  };

  const timeouts = [];
  const intervals = [];
  const sandbox = {
    window: windowObj,
    document,
    navigator: { clipboard: { writeText: async () => {} } },
    HTMLElement: FakeElement,
    URL,
    URLSearchParams,
    Blob,
    console,
    Date,
    Math,
    Number,
    String,
    Boolean,
    Array,
    Object,
    Set,
    Map,
    Promise,
    JSON,
    RegExp,
    setTimeout: (fn, ms) => { const entry = { fn, ms, cleared: false }; timeouts.push(entry); return timeouts.length; },
    clearTimeout: (id) => { if (timeouts[id - 1]) timeouts[id - 1].cleared = true; },
    setInterval: (fn, ms) => { const entry = { fn, ms, cleared: false }; intervals.push(entry); return intervals.length; },
    clearInterval: (id) => { if (intervals[id - 1]) intervals[id - 1].cleared = true; },
    chrome: {
      runtime: {
        lastError: null,
        getURL: (p) => `chrome-extension://test/${p}`,
        sendMessage: (msg, cb) => {
          if (msg && msg.kind === 'GET_STATE') {
            cb({
              connected: true,
              engineActive: true,
              tabCount: 1,
              lastStatus: {
                version: EXT_VERSION,
                engine_active: true,
                language: 'en',
                language_setting: 'en',
                // Deliberately give two actions the same hotkey so clicking Save hits duplicate_error.
                hotkey_switch: 'alt+f',
                display_name_switch: 'Alt + F',
                hotkey_nav_mark: 'alt+f',
                display_name_nav_mark: 'Alt + F',
              },
              lastSync: null,
            });
            return;
          }
          if (msg && msg.kind === 'API_REQUEST' && msg.path === '/status') {
            cb({
              ok: true,
              data: {
                version: EXT_VERSION,
                engine_active: true,
                language: 'en',
                language_setting: 'en',
                hotkey_switch: 'alt+f',
                display_name_switch: 'Alt + F',
                hotkey_nav_mark: 'alt+f',
                display_name_nav_mark: 'Alt + F',
              },
            });
            return;
          }
          if (msg && msg.kind === 'API_REQUEST' && msg.path === '/quick_switch') {
            cb({ ok: false, error: 'offline' });
            return;
          }
          cb({ ok: true, data: {} });
        },
      },
      storage: {
        local: {
          get: (_k, cb) => cb({}),
          set: (_v, cb) => cb && cb(),
        },
      },
      tabs: { query: (_q, cb) => cb([]), create: () => {} },
      permissions: { contains: (_p, cb) => cb(true) },
    },
  };
  vm.createContext(sandbox);
  vm.runInContext(POPUP_JS, sandbox, { filename: 'extension/popup.js' });

  for (const fn of docListeners.get('DOMContentLoaded') || []) {
    fn();
  }
  await flushMicrotasks(20);

  const fb = getEl('popup-feedback');
  const btnSave = getEl('btn-save-hotkeys', 'button');
  const btnSwitch = getEl('btn-switch-game', 'button');

  // 1. Clicking Save with a duplicate hotkey shows error feedback and schedules an auto-hide timer.
  const beforeSaveTimers = timeouts.length;
  await btnSave.click();
  await flushMicrotasks(8);
  assert.equal(fb.hidden, false, 'duplicate hotkey error must be shown');
  assert.ok(fb.classList.contains('is-error'), 'duplicate hotkey feedback must have is-error');
  const saveAutoHide = timeouts.slice(beforeSaveTimers).find((t) => !t.cleared && t.ms >= 3500 && t.ms <= 6000);
  assert.ok(
    saveAutoHide,
    `duplicate hotkey error must schedule a readable auto-hide timer (3500-6000 ms), saw timers: ${JSON.stringify(timeouts.slice(beforeSaveTimers).map((t) => t.ms))}`
  );

  // Firing the auto-hide timer clears the feedback bar cleanly.
  saveAutoHide.fn();
  assert.equal(fb.hidden, true, 'feedback bar must hide after auto-hide timeout');
  assert.equal(fb.textContent, '');

  // 2. Other previously permanent errors (e.g., quick-switch offline error) also auto-hide,
  //    and clicking the feedback bar dismisses it immediately.
  const beforeSwitchTimers = timeouts.length;
  await btnSwitch.click();
  await flushMicrotasks(8);
  assert.equal(fb.hidden, false, 'switch offline error must be shown');
  const switchAutoHide = timeouts.slice(beforeSwitchTimers).find((t) => !t.cleared && t.ms >= 3500 && t.ms <= 6000);
  assert.ok(
    switchAutoHide,
    `other error toasts without explicit autoHideMs must also auto-hide, saw: ${JSON.stringify(timeouts.slice(beforeSwitchTimers).map((t) => t.ms))}`
  );

  await fb.click();
  assert.equal(fb.hidden, true, 'clicking the feedback bar must dismiss it immediately');
});

// Fault 20 (extension/page_main.js, extension/provider_runtime.js, extension/content_bridge.js):
// Map-page file downloads (HoYoLAB quick export, HoYoLAB route export, AppSample/Kongying route export)
// must never append+click an <a> inside document.body where a page listener can cancel and hijack it via
// window.open(blob, '_blank'), and must never report success when nothing was downloaded.
await test('fault20_map_page_downloads_resist_page_hijack_and_never_report_false_success', async () => {
  const pmStart = PAGE_MAIN_JS.indexOf('function _triggerClientFileDownload(');
  const pmEnd = PAGE_MAIN_JS.indexOf('async function _fetchHoyolabOriginJson(', pmStart);
  assert.ok(pmStart >= 0 && pmEnd > pmStart, 'could not find _triggerClientFileDownload in page_main.js');
  const pmExportStart = PAGE_MAIN_JS.indexOf('async function exportMarkedPins(', pmEnd);
  const pmExportEnd = PAGE_MAIN_JS.indexOf('// 7.3 Web-Native Route Companion', pmExportStart);
  assert.ok(pmExportStart >= 0 && pmExportEnd > pmExportStart, 'could not find exportMarkedPins in page_main.js');
  const pmRouteExpStart = PAGE_MAIN_JS.indexOf('async function handleRouteExportCommand(');
  const pmRouteExpEnd = PAGE_MAIN_JS.indexOf('function renderWebRouteOverlay(', pmRouteExpStart);
  assert.ok(pmRouteExpStart >= 0 && pmRouteExpEnd > pmRouteExpStart, 'could not find handleRouteExportCommand in page_main.js');

  const prStart = PROVIDER_RUNTIME_JS.indexOf('function triggerClientFileDownload(');
  const prEnd = PROVIDER_RUNTIME_JS.indexOf('let routeSecPickerOpen =', prStart);
  assert.ok(prStart >= 0 && prEnd > prStart, 'could not find triggerClientFileDownload in provider_runtime.js');
  const prRouteExpStart = PROVIDER_RUNTIME_JS.indexOf('async function handleRouteExportCommand(');
  const prRouteExpEnd = PROVIDER_RUNTIME_JS.indexOf('function maybeSmartReattach(', prRouteExpStart);
  assert.ok(prRouteExpStart >= 0 && prRouteExpEnd > prRouteExpStart, 'could not find handleRouteExportCommand in provider_runtime.js');

  function makeDownloadEnv({ allowDownload = true, bridgeReplies = true } = {}) {
    let bodyClickHijacks = 0;
    let bodyAnchorAppends = 0;
    const savedDownloads = [];
    const logs = [];
    const winListeners = [];
    const makeAnchor = () => {
      const a = {
        tagName: 'A',
        href: '',
        download: '',
        style: {},
        parentNode: null,
        remove() { this.parentNode = null; },
        click() {
          if (this.parentNode === body) {
            bodyClickHijacks += 1;
            return;
          }
          if (allowDownload && this.download && this.href) {
            savedDownloads.push({ filename: this.download, href: this.href });
          }
        },
        dispatchEvent(ev) {
          if (this.parentNode === body && ev && ev.bubbles !== false) {
            bodyClickHijacks += 1;
            return false;
          }
          if (!allowDownload) return false;
          if (this.download && this.href) {
            savedDownloads.push({ filename: this.download, href: this.href });
          }
          return true;
        },
      };
      return a;
    };
    const body = {
      appendChild(el) {
        if (el && el.tagName === 'A') bodyAnchorAppends += 1;
        el.parentNode = body;
        return el;
      },
    };
    const document = {
      body,
      documentElement: body,
      createElement: (tag) => (String(tag).toLowerCase() === 'a' ? makeAnchor() : { style: {} }),
    };
    const windowObj = {
      location: { origin: 'https://act.hoyolab.com' },
      addEventListener: (type, fn) => { if (type === 'message') winListeners.push(fn); },
      removeEventListener: (type, fn) => {
        const idx = winListeners.indexOf(fn);
        if (idx >= 0) winListeners.splice(idx, 1);
      },
      postMessage: (msg, origin) => {
        if (bridgeReplies && msg && msg.__gh_ext === true && msg.dir === 'to-isolated' && msg.kind === 'TRIGGER_DOWNLOAD') {
          const reply = allowDownload
            ? { __gh_ext: true, dir: 'to-page', kind: 'TRIGGER_DOWNLOAD_RESULT', reqId: msg.reqId, ok: true }
            : { __gh_ext: true, dir: 'to-page', kind: 'TRIGGER_DOWNLOAD_RESULT', reqId: msg.reqId, ok: false, error: 'Download blocked' };
          if (allowDownload) {
            savedDownloads.push({ filename: msg.filename, content: msg.content, mimeType: msg.mimeType, viaBridge: true });
          }
          queueMicrotask(() => {
            for (const fn of [...winListeners]) {
              fn({ source: windowObj, origin, data: reply });
            }
          });
        }
      },
    };
    return { bodyClickHijacks: () => bodyClickHijacks, bodyAnchorAppends: () => bodyAnchorAppends, savedDownloads, logs, document, windowObj };
  }

  // 1) HoYoLAB page_main.js: quick pin export + route export must not append/click inside document.body.
  {
    const env = makeDownloadEnv({ allowDownload: true, bridgeReplies: true });
    const ctx = {
      window: env.windowObj,
      document: env.document,
      Blob,
      URL: { createObjectURL: () => 'blob:https://act.hoyolab.com/test-1', revokeObjectURL: () => {} },
      MouseEvent: class MouseEvent { constructor(type, init = {}) { this.type = type; Object.assign(this, init); } },
      setTimeout: (fn) => { void fn; return 1; },
      clearTimeout: () => {},
      exportInProgress: false,
      routeExportInFlight: false,
      getCurrentWebMapId: () => 2,
      _ghHoyolabApiLang: () => 'en-us',
      MAP_API_BASE: 'https://sg-public-api.hoyolab.com/common/map_user/ys_obc',
      mapSiteName: () => 'HoYoLAB',
      _fetchHoyolabOriginJson: async () => ({ retcode: 0, data: { point_list: [], list: [] } }),
      extRequest: async (path) => (path === '/route'
        ? { ok: true, filename: 'r.ghroute.json', doc: { title: 'R', sections: [] } }
        : { ok: true, payload: { schema: 'genshin-helper.canonical-pins.v1', pins: [{ hoyolab_id: 1 }] }, report: { matched_count: 1, unmatched_count: 0 } }),
      tr: (k, p) => (p && p.error ? `${k}:${p.error}` : k),
      setLog: (msg) => env.logs.push(msg),
    };
    vm.createContext(ctx);
    vm.runInContext(
      `${PAGE_MAIN_JS.slice(pmStart, pmEnd)}\n${PAGE_MAIN_JS.slice(pmExportStart, pmExportEnd)}\n${PAGE_MAIN_JS.slice(pmRouteExpStart, pmRouteExpEnd)}`,
      ctx,
      { filename: 'extension/page_main.js' }
    );
    const expRes = await ctx.exportMarkedPins('canonical');
    assert.equal(expRes.ok, true, `expected canonical export ok, got ${JSON.stringify(expRes)}`);
    const routeRes = await ctx.handleRouteExportCommand();
    assert.equal(routeRes.ok, true, `expected route export ok, got ${JSON.stringify(routeRes)}`);
    assert.equal(env.bodyClickHijacks(), 0, 'HoYoLAB body click listener hijacked the download');
    assert.equal(env.bodyAnchorAppends(), 0, 'map-page download must not append <a> inside document.body');
    assert.equal(env.savedDownloads.length, 2, 'both pin export and route export must trigger real downloads');
  }

  // 2) HoYoLAB page_main.js: when download fails/is blocked, neither exportMarkedPins nor handleRouteExportCommand may report success.
  {
    const env = makeDownloadEnv({ allowDownload: false, bridgeReplies: true });
    const ctx = {
      window: env.windowObj,
      document: env.document,
      Blob,
      URL: { createObjectURL: () => 'blob:https://act.hoyolab.com/test-2', revokeObjectURL: () => {} },
      MouseEvent: class MouseEvent { constructor(type, init = {}) { this.type = type; Object.assign(this, init); } },
      setTimeout: (fn) => { void fn; return 1; },
      clearTimeout: () => {},
      exportInProgress: false,
      routeExportInFlight: false,
      getCurrentWebMapId: () => 2,
      _ghHoyolabApiLang: () => 'en-us',
      MAP_API_BASE: 'https://sg-public-api.hoyolab.com/common/map_user/ys_obc',
      mapSiteName: () => 'HoYoLAB',
      _fetchHoyolabOriginJson: async () => ({ retcode: 0, data: { point_list: [], list: [] } }),
      extRequest: async (path) => (path === '/route'
        ? { ok: true, filename: 'r.ghroute.json', doc: { title: 'R', sections: [] } }
        : { ok: true, payload: { schema: 'genshin-helper.canonical-pins.v1', pins: [{ hoyolab_id: 1 }] }, report: { matched_count: 1, unmatched_count: 0 } }),
      tr: (k, p) => (p && p.error ? `${k}:${p.error}` : k),
      setLog: (msg) => env.logs.push(msg),
    };
    vm.createContext(ctx);
    vm.runInContext(
      `${PAGE_MAIN_JS.slice(pmStart, pmEnd)}\n${PAGE_MAIN_JS.slice(pmExportStart, pmExportEnd)}\n${PAGE_MAIN_JS.slice(pmRouteExpStart, pmRouteExpEnd)}`,
      ctx,
      { filename: 'extension/page_main.js' }
    );
    const expRes = await ctx.exportMarkedPins('canonical');
    assert.equal(expRes.ok, false, 'exportMarkedPins must return ok:false when nothing was saved');
    assert.ok(!env.logs.some((l) => l.startsWith('page.export.done')), `must not log page.export.done when download failed: ${JSON.stringify(env.logs)}`);
    const routeRes = await ctx.handleRouteExportCommand();
    assert.equal(routeRes.ok, false, 'handleRouteExportCommand must return ok:false when nothing was saved');
  }

  // 3) AppSample/Kongying provider_runtime.js: route export must also avoid document.body hijack and report failure when blocked.
  {
    const envOk = makeDownloadEnv({ allowDownload: true, bridgeReplies: true });
    const ctxOk = {
      window: envOk.windowObj,
      document: envOk.document,
      Blob,
      URL: { createObjectURL: () => 'blob:https://genshin-impact-map.appsample.com/r1', revokeObjectURL: () => {} },
      MouseEvent: class MouseEvent { constructor(type, init = {}) { this.type = type; Object.assign(this, init); } },
      setTimeout: (fn) => { void fn; return 1; },
      clearTimeout: () => {},
      routeExportInFlight: false,
      extRequest: async () => ({ ok: true, data: { ok: true, filename: 'r.ghroute.json', doc: { title: 'R', sections: [] } } }),
    };
    vm.createContext(ctxOk);
    vm.runInContext(
      `${PROVIDER_RUNTIME_JS.slice(prStart, prEnd)}\n${PROVIDER_RUNTIME_JS.slice(prRouteExpStart, prRouteExpEnd)}`,
      ctxOk,
      { filename: 'extension/provider_runtime.js' }
    );
    const rOk = await ctxOk.handleRouteExportCommand();
    assert.equal(rOk.ok, true);
    assert.equal(envOk.bodyClickHijacks(), 0, 'provider_runtime download must not trigger body click listener');
    assert.equal(envOk.bodyAnchorAppends(), 0, 'provider_runtime download must not append <a> inside document.body');

    const envBlocked = makeDownloadEnv({ allowDownload: false, bridgeReplies: true });
    const ctxBlocked = {
      window: envBlocked.windowObj,
      document: envBlocked.document,
      Blob,
      URL: { createObjectURL: () => 'blob:https://genshin-impact-map.appsample.com/r2', revokeObjectURL: () => {} },
      MouseEvent: class MouseEvent { constructor(type, init = {}) { this.type = type; Object.assign(this, init); } },
      setTimeout: (fn) => { void fn; return 1; },
      clearTimeout: () => {},
      routeExportInFlight: false,
      extRequest: async () => ({ ok: true, data: { ok: true, filename: 'r.ghroute.json', doc: { title: 'R', sections: [] } } }),
    };
    vm.createContext(ctxBlocked);
    vm.runInContext(
      `${PROVIDER_RUNTIME_JS.slice(prStart, prEnd)}\n${PROVIDER_RUNTIME_JS.slice(prRouteExpStart, prRouteExpEnd)}`,
      ctxBlocked,
      { filename: 'extension/provider_runtime.js' }
    );
    const rFail = await ctxBlocked.handleRouteExportCommand();
    assert.equal(rFail.ok, false, 'provider_runtime handleRouteExportCommand must report ok:false when blocked');
  }

  // 4) Isolated-world content_bridge.js must handle TRIGGER_DOWNLOAD without appending to document.body.
  assert.ok(
    CONTENT_BRIDGE_JS.includes("kind === 'TRIGGER_DOWNLOAD'") || CONTENT_BRIDGE_JS.includes("e.data.kind === 'TRIGGER_DOWNLOAD'"),
    'content_bridge.js must handle isolated-world TRIGGER_DOWNLOAD requests'
  );
});

// Fault 22 (extension/popup.html, extension/popup.js, extension/page_main.js, locales):
// genshinmap.github.io (GM_007~) has no calibrated affine or target catalog and never worked in popup quick export.
// It must not be offered in #select-export-format, and quick export must never surface raw English backend errors.
await test('fault22_popup_omits_broken_genshinmap_and_localizes_export_errors', async () => {
  const selMatch = POPUP_HTML.match(/<select[^>]*id="select-export-format"[\s\S]*?<\/select>/);
  assert.ok(selMatch, 'select-export-format not found in popup.html');
  assert.ok(!selMatch[0].includes('value="genshinmap"'), 'popup.html must not offer broken genshinmap quick-export format');
  const opts = [...selMatch[0].matchAll(/value="([^"]+)"/g)].map((m) => m[1]);
  assert.deepEqual(opts, ['kongying', 'appsample', 'canonical'], `unexpected export options: ${JSON.stringify(opts)}`);

  const pmStart = PAGE_MAIN_JS.indexOf('function _triggerClientFileDownload(');
  const pmEnd = PAGE_MAIN_JS.indexOf('async function _fetchHoyolabOriginJson(', pmStart);
  const pmExportStart = PAGE_MAIN_JS.indexOf('async function exportMarkedPins(', pmEnd);
  const pmExportEnd = PAGE_MAIN_JS.indexOf('// 7.3 Web-Native Route Companion', pmExportStart);

  for (const lang of LOCALES) {
    const bundle = EXT_BUNDLES[lang];
    assert.ok(bundle['page.export.err_kongying_offline'], `missing page.export.err_kongying_offline in ${lang}`);
    assert.ok(bundle['page.export.err_format_unavailable'], `missing page.export.err_format_unavailable in ${lang}`);
    assert.ok(bundle['page.export.err_download_blocked'], `missing page.export.err_download_blocked in ${lang}`);

    const logs = [];
    const ctx = {
      window: { location: { origin: 'https://act.hoyolab.com' }, addEventListener: () => {}, removeEventListener: () => {}, postMessage: () => {} },
      document: { body: { appendChild: () => {} }, createElement: () => ({ style: {}, dispatchEvent: () => true }) },
      Blob,
      URL: { createObjectURL: () => 'blob:test', revokeObjectURL: () => {} },
      MouseEvent: class MouseEvent { constructor(type, init = {}) { this.type = type; Object.assign(this, init); } },
      setTimeout: () => 1,
      clearTimeout: () => {},
      exportInProgress: false,
      routeExportInFlight: false,
      getCurrentWebMapId: () => 2,
      _ghHoyolabApiLang: () => 'vi-vn',
      MAP_API_BASE: 'https://sg-public-api.hoyolab.com/common/map_user/ys_obc',
      mapSiteName: () => 'HoYoLAB',
      _fetchHoyolabOriginJson: async () => ({ retcode: 0, data: { point_list: [], list: [] } }),
      extRequest: async () => ({
        ok: false,
        error_code: 'no_calibrated_affine',
        error: 'No calibrated affine transform available for target="genshinmap", map_id=2',
      }),
      tr: (k, params) => {
        let s = bundle[k] || k;
        if (params) {
          for (const [pk, pv] of Object.entries(params)) s = s.replaceAll(`{${pk}}`, String(pv));
        }
        return s;
      },
      setLog: (msg) => logs.push(msg),
    };
    vm.createContext(ctx);
    vm.runInContext(
      `${PAGE_MAIN_JS.slice(pmStart, pmEnd)}\n${PAGE_MAIN_JS.slice(pmExportStart, pmExportEnd)}`,
      ctx,
      { filename: 'extension/page_main.js' }
    );
    const res = await ctx.exportMarkedPins('genshinmap');
    assert.equal(res.ok, false);
    const errLog = logs[logs.length - 1] || '';
    assert.ok(
      !/No calibrated affine transform available/i.test(errLog),
      `[${lang}] leaked raw English backend error: ${errLog}`
    );
  }
});

// Fault 23 (rust/crates/gh-net/src/lan_companion_ui.html):
// resolveActiveFloors must match exact floor_id first before falling back to floor_short/floor_name,
// so a distant cave sharing short name "B2" never shadows the player's actual floor_id.
await test('fault23_lan_resolve_active_floors_matches_floor_id_before_short_name', async () => {
  const fnStart = LAN_UI_HTML.indexOf('function resolveActiveFloors()');
  const fnEnd = LAN_UI_HTML.indexOf('function renderCategoryChips()', fnStart);
  assert.ok(fnStart >= 0 && fnEnd > fnStart, 'could not locate resolveActiveFloors in lan_companion_ui.html');

  const ctx = {
    currentMeta: {
      floors: [
        { group_id: 10, floor_id: 101, floor_short: 'B2', floor_name: 'Far Cave B2', bounds: [-5000, -4800, -5000, -4800] },
        { group_id: 234, floor_id: 346, floor_short: 'B2', floor_name: 'Target Cave B2', bounds: [100, 300, 200, 400] },
      ],
    },
    manualFloorOverride: null,
    state: { is_underground: true, group_id: 234, floor_id: 346, floor_name: 'B2', lat: 300, lng: 200 },
  };
  vm.createContext(ctx);
  vm.runInContext(LAN_UI_HTML.slice(fnStart, fnEnd), ctx, { filename: 'lan_companion_ui.html' });

  const exactRes = ctx.resolveActiveFloors();
  assert.equal(exactRes.length, 1, 'should resolve one active floor');
  assert.equal(exactRes[0].floor_id, 346, `must match exact floor_id 346 instead of distant B2 floor_id ${exactRes[0].floor_id}`);

  // When floor_id is unavailable, name fallback should prefer the cave nearest to the player's position.
  ctx.state = { is_underground: true, group_id: null, floor_id: null, floor_name: 'B2', lat: 300, lng: 200 };
  const nearRes = ctx.resolveActiveFloors();
  assert.equal(nearRes.length, 1);
  assert.equal(nearRes[0].floor_id, 346, `name fallback must prefer nearby floor 346 over distant 101, got ${nearRes[0].floor_id}`);
});

// Fault 24 (extension/background.js):
// When a third-party map tab closes, port.onDisconnect must send POST /tab_visibility { closing: true }
// immediately so sync_server drops its pin ownership without waiting for the 22 s TTL, and then refresh
// the remaining HoYoLAB tab's pins.
await test('fault24_background_port_disconnect_sends_closing_tab_visibility_and_refreshes_remaining_tab', async () => {
  const onConnectListeners = [];
  const fetchCalls = [];
  let resolveClosingFetch = null;

  const sandbox = {
    importScripts: () => {},
    URL,
    AbortController,
    Headers: globalThis.Headers,
    Response: globalThis.Response,
    fetch: async (url, init = {}) => {
      const parsedUrl = new URL(url);
      const body = init.body ? JSON.parse(init.body) : null;
      fetchCalls.push({ path: parsedUrl.pathname, method: init.method || 'GET', body });
      if (parsedUrl.pathname === '/tab_visibility' && body && body.closing === true) {
        await new Promise((r) => { resolveClosingFetch = r; });
        return {
          ok: true,
          status: 200,
          text: async () => JSON.stringify({ ok: true, visible: false, any_visible: false, is_owner: false }),
        };
      }
      if (parsedUrl.pathname === '/poll') {
        return new Promise(() => {});
      }
      return {
        ok: true,
        status: 200,
        text: async () => JSON.stringify({ ok: true, version: EXT_VERSION, engine_active: true }),
      };
    },
    setTimeout: () => 1,
    clearTimeout: () => {},
    setInterval: () => 1,
    clearInterval: () => {},
    console,
    Date,
    Math,
    JSON,
    Map,
    Set,
    Array,
    Object,
    Promise,
    Error,
    RegExp,
    Number,
    String,
    Boolean,
    crypto: globalThis.crypto,
    chrome: {
      runtime: {
        id: 'test-ext-id',
        lastError: null,
        getManifest: () => ({ version: EXT_VERSION }),
        getURL: (p) => `chrome-extension://test/${p}`,
        onConnect: { addListener: (fn) => onConnectListeners.push(fn) },
        onMessage: { addListener: () => {} },
        onInstalled: { addListener: () => {} },
        onStartup: { addListener: () => {} },
      },
      storage: {
        local: { get: (_k, cb) => cb({}), set: (_v, cb) => cb && cb() },
        session: { get: (_k, cb) => cb({}), set: (_v, cb) => cb && cb() },
      },
      alarms: { create: () => {}, onAlarm: { addListener: () => {} } },
      tabs: {
        query: (_q, cb) => cb([]),
        onActivated: { addListener: () => {} },
        onRemoved: { addListener: () => {} },
      },
      windows: {
        getLastFocused: (_o, cb) => cb({ id: 1, focused: true }),
        onFocusChanged: { addListener: () => {} },
      },
      action: { setBadgeText: () => {}, setBadgeBackgroundColor: () => {} },
      offscreen: null,
    },
  };
  sandbox.self = sandbox;
  vm.createContext(sandbox);
  vm.runInContext(PROVIDERS_REGISTRY_JS, sandbox, { filename: 'extension/providers_registry.js' });
  vm.runInContext(BACKGROUND_JS, sandbox, { filename: 'extension/background.js' });

  const makePort = (tabId, url, active) => {
    const disconnectCbs = [];
    const posted = [];
    return {
      name: 'gh-map-tab',
      sender: { tab: { id: tabId, url, active, windowId: 1 } },
      posted,
      onMessage: { addListener: () => {} },
      onDisconnect: { addListener: (fn) => disconnectCbs.push(fn) },
      postMessage: (m) => posted.push(m),
      disconnectNow: () => { for (const fn of disconnectCbs) fn(); },
    };
  };

  assert.ok(onConnectListeners.length >= 1, 'background.js registered no onConnect listener');
  const hoyoPort = makePort(11, 'https://act.hoyolab.com/ys/app/interactive-map/index.html', false);
  const asPort = makePort(22, 'https://genshin-impact-map.appsample.com/', true);
  onConnectListeners[0](hoyoPort);
  onConnectListeners[0](asPort);
  await flushMicrotasks(10);

  const postedBefore = hoyoPort.posted.length;
  asPort.disconnectNow();
  await flushMicrotasks(8);

  const closingCall = fetchCalls.find((c) => c.path === '/tab_visibility' && c.body && c.body.closing === true);
  assert.ok(closingCall, `port.onDisconnect must POST /tab_visibility { closing: true }, saw: ${JSON.stringify(fetchCalls)}`);
  assert.equal(closingCall.body.provider_id, 'appsample');
  assert.equal(closingCall.body.visible, false);
  assert.ok(String(closingCall.body.tab_id || '').endsWith(':22'), `expected authoritative tab_id ending with :22, got ${closingCall.body.tab_id}`);

  // Refresh command to remaining HoYoLAB tab must wait until /tab_visibility { closing: true } finishes
  // so HoYoLAB's /nearby_pins push never races ahead of pin_owner release.
  const refreshedTooEarly = hoyoPort.posted.slice(postedBefore).some((m) => m && m.data && m.data.type === 'GH_CMD_REFRESH_PINS');
  assert.equal(refreshedTooEarly, false, 'GH_CMD_REFRESH_PINS must not fire before closing /tab_visibility resolves');

  resolveClosingFetch();
  await flushMicrotasks(10);

  const refreshedAfter = hoyoPort.posted.slice(postedBefore).some((m) => m && m.data && m.data.type === 'GH_CMD_REFRESH_PINS');
  assert.equal(refreshedAfter, true, 'HoYoLAB tab must receive GH_CMD_REFRESH_PINS after closing /tab_visibility resolves');
});

// Miyoushe (miHoYo's Chinese map) runs the same page script as HoYoLAB with its own account and API.
await test('miyoushe_page_script_uses_its_own_api_and_reads_a_signed_out_export_as_signed_out', async () => {
  const head = PAGE_MAIN_JS.slice(PAGE_MAIN_JS.indexOf('const _ghHost'), PAGE_MAIN_JS.indexOf('const SCRIPT_VERSION'));
  const siteOf = (hostname, pathname) => vm.runInNewContext(
    `(function () { ${head} return { id: MAP_PROVIDER_ID, api: MAP_API_BASE }; })()`,
    { window: { location: { hostname, pathname } } }
  );
  const map = '/ys/app/interactive-map/index.html';
  assert.equal(JSON.stringify(siteOf('act.hoyolab.com', map)),
    JSON.stringify({ id: 'hoyolab', api: 'https://sg-public-api.hoyolab.com/common/map_user/ys_obc' }));
  assert.equal(JSON.stringify(siteOf('act.mihoyo.com', map)),
    JSON.stringify({ id: 'miyoushe', api: 'https://api-takumi.mihoyo.com/common/map_user/ys_obc' }));
  for (const [host, path] of [['act.mihoyo.com', '/ys/event/signin/index.html'], ['act.mihoyo.com.evil.com', map], ['v3.yuanshen.site', map]]) {
    assert.equal(siteOf(host, path), undefined, `${host}${path} must not boot the official-map script`);
  }

  // The account's marks may only be asked from the site the tab is on.
  const hosts = [...PAGE_MAIN_JS.matchAll(/https:\/\/[a-z-]+\.(?:hoyolab|mihoyo)\.com\/common/g)].map((m) => m[0]);
  assert.equal(hosts.length, 2, `API hosts belong in MAP_API_BASE only, found ${hosts}`);

  const start = PAGE_MAIN_JS.indexOf('async function exportMarkedPins');
  const end = PAGE_MAIN_JS.indexOf('// 7.3 Web-Native Route Companion');
  const urls = [];
  const logs = [];
  const ctx = {
    exportInProgress: false,
    getCurrentWebMapId: () => 2,
    _ghHoyolabApiLang: () => 'zh-cn',
    MAP_API_BASE: siteOf('act.mihoyo.com', map).api,
    mapSiteName: () => '米游社',
    _fetchHoyolabOriginJson: async (u) => {
      urls.push(u);
      return u.includes('mark_map_point_list') ? { retcode: -2004, message: '请先登录', data: null } : { retcode: 0, data: { point_list: [] } };
    },
    extRequest: async () => { throw new Error('a signed-out export must not reach the app'); },
    tr: (k) => k,
    setLog: (m) => logs.push(m),
  };
  vm.createContext(ctx);
  vm.runInContext(PAGE_MAIN_JS.slice(start, PAGE_MAIN_JS.lastIndexOf('// ====', end)), ctx, { filename: 'extension/page_main.js' });
  const res = await ctx.exportMarkedPins('canonical');
  assert.equal(res.ok, false);
  assert.ok(logs.includes('page.export.login_required'), `expected the sign-in hint, got ${JSON.stringify(logs)}`);
  assert.ok(urls.length === 2 && urls.every((u) => u.startsWith('https://api-takumi.mihoyo.com/')), JSON.stringify(urls));
});

// Fault 25 (extension/importer.js):
// handleAppsampleFile and handleKongyingFile previously called showPermissionRetryBanner(files) with an
// undefined `files` variable, throwing ReferenceError when optional host permission was denied.
await test('fault25_importer_permission_denied_for_appsample_and_kongying_shows_retry_without_reference_error', async () => {
  const elements = new Map();
  const getEl = (id, tag = 'div') => {
    if (!elements.has(id)) {
      const el = new FakeElement(id, tag);
      el.closest = () => new FakeElement(`${id}-parent`, 'label');
      elements.set(id, el);
    }
    return elements.get(id);
  };
  const docListeners = new Map();
  const document = {
    title: 'Importer',
    getElementById: (id) => getEl(id),
    createElement: (tag) => new FakeElement('', tag),
    querySelector: (sel) => (sel.startsWith('#') ? getEl(sel.slice(1)) : new FakeElement(sel, 'div')),
    querySelectorAll: () => [],
    addEventListener: (type, fn) => {
      if (!docListeners.has(type)) docListeners.set(type, []);
      docListeners.get(type).push(fn);
    },
    body: new FakeElement('body', 'body'),
    documentElement: new FakeElement('html', 'html'),
  };

  let allowPermission = false;
  const previewRequests = [];
  const windowObj = {
    addEventListener: () => {},
    GHI18n: {
      init: async () => 'en',
      isReady: () => true,
      getLang: () => 'en',
      setLang: async () => 'en',
      applyDom: () => {},
      onChange: () => () => {},
      t: (k, params) => {
        let s = EXT_BUNDLES.en[k] || k;
        if (params) {
          for (const [pk, pv] of Object.entries(params)) s = s.replaceAll(`{${pk}}`, String(pv));
        }
        return s;
      },
    },
  };

  const sandbox = {
    window: windowObj,
    document,
    navigator: { clipboard: { writeText: async () => {} } },
    HTMLElement: FakeElement,
    URL,
    Blob,
    console,
    Date,
    Math,
    Number,
    String,
    Boolean,
    Array,
    Object,
    Set,
    Map,
    Promise,
    JSON,
    RegExp,
    Uint8Array,
    setTimeout: () => 1,
    clearTimeout: () => {},
    chrome: {
      runtime: {
        lastError: null,
        getURL: (p) => `chrome-extension://test/${p}`,
        sendMessage: (msg, cb) => {
          if (msg && msg.kind === 'API_REQUEST' && msg.path === '/cross_map_import_preview') {
            previewRequests.push(msg.body);
            cb({ ok: true, data: { ok: true, maps: [], totals: { source_pins: 1, already_marked: 0, exact: 0, high: 0, medium: 0, ambiguous: 0, unmatched: 0, categories: {} } } });
            return;
          }
          cb({ ok: true, data: { ok: true, engine_active: true, history: [] } });
        },
      },
      storage: { local: { get: (_k, cb) => cb({}), set: (_v, cb) => cb && cb() } },
      permissions: {
        contains: (_p, cb) => cb(allowPermission),
        request: (_p, cb) => cb(allowPermission),
      },
      tabs: { query: (_q, cb) => cb([]) },
    },
  };
  vm.createContext(sandbox);
  vm.runInContext(IMPORTER_JS, sandbox, { filename: 'extension/importer.js' });

  for (const fn of docListeners.get('DOMContentLoaded') || []) fn();
  await flushMicrotasks(15);

  const sourceBanner = getEl('source-banner');

  // 1. AppSample JSON file with denied permission -> shows permission_denied + Retry button, NEVER ReferenceError/invalid_json.
  const asInput = getEl('input-appsample-file', 'input');
  asInput.files = [{
    name: 'appsample.json',
    text: async () => JSON.stringify({ found_ids: [101], markers: [{ id: 101, type: 'o17', mapId: 2, position: { x: 1, y: 2 } }] }),
  }];
  await asInput.dispatch('change', { target: asInput });
  await flushMicrotasks(12);
  assert.equal(sourceBanner.textContent, EXT_BUNDLES.en['importer.err.permission_denied'],
    `AppSample permission denial must show permission_denied banner, got: "${sourceBanner.textContent}"`);
  assert.ok(sourceBanner.children.length >= 1, 'AppSample permission denial must append a Retry button');

  // Clicking Retry after granting permission must run the AppSample preview (not Travel Guide).
  allowPermission = true;
  await sourceBanner.children[0].click();
  await flushMicrotasks(15);
  assert.ok(previewRequests.some((r) => r && r.source === 'appsample'),
    `AppSample Retry button must re-run AppSample preview, saw: ${JSON.stringify(previewRequests)}`);

  // 2. Kongying JSON file with denied permission -> shows permission_denied + Retry button, NEVER ReferenceError/invalid_json.
  allowPermission = false;
  previewRequests.length = 0;
  const kyInput = getEl('input-kongying-file', 'input');
  kyInput.files = [{
    name: 'kongying.json',
    text: async () => JSON.stringify({ Data_KYJG: [501, 502] }),
  }];
  await kyInput.dispatch('change', { target: kyInput });
  await flushMicrotasks(12);
  assert.equal(sourceBanner.textContent, EXT_BUNDLES.en['importer.err.permission_denied'],
    `Kongying permission denial must show permission_denied banner, got: "${sourceBanner.textContent}"`);
  assert.ok(sourceBanner.children.length >= 1, 'Kongying permission denial must append a Retry button');

  // Clicking Retry after granting permission must run the Kongying preview.
  allowPermission = true;
  await sourceBanner.children[0].click();
  await flushMicrotasks(15);
  assert.ok(previewRequests.some((r) => r && r.source === 'kongying'),
    `Kongying Retry button must re-run Kongying preview, saw: ${JSON.stringify(previewRequests)}`);
});

function createBackgroundClockHarness({ isFirefox = false, fetchHandler, nativeHandler, tabsQueryHandler, executeScriptHandler } = {}) {
  let nowMs = 10000;
  let nextTimerId = 1;
  const timers = new Map();
  const portListeners = [];
  const messageListeners = [];
  const alarmListeners = [];
  const badgeLog = [];
  let badgeText = '';
  const executeScriptCalls = [];

  const origSetTimeout = (fn, ms = 0) => {
    const id = nextTimerId++;
    timers.set(id, { at: nowMs + Math.max(0, Number(ms) || 0), fn, interval: null });
    return id;
  };
  const origSetInterval = (fn, ms = 0) => {
    const id = nextTimerId++;
    const step = Math.max(1, Number(ms) || 1);
    timers.set(id, { at: nowMs + step, fn, interval: step });
    return id;
  };
  const clearAny = (id) => { timers.delete(id); };

  class FakeDate extends Date {
    constructor(...args) {
      super(...(args.length === 0 ? [nowMs] : args));
    }
    static now() { return nowMs; }
  }

  const sandbox = {
    console,
    Date: FakeDate,
    Math,
    Number,
    String,
    Boolean,
    Array,
    Object,
    Set,
    Map,
    Promise,
    JSON,
    RegExp,
    URL,
    URLSearchParams,
    Uint8Array,
    AbortController,
    crypto: globalThis.crypto,
    setTimeout: origSetTimeout,
    clearTimeout: clearAny,
    setInterval: origSetInterval,
    clearInterval: clearAny,
    importScripts: () => {},
    self: {},
    fetch: (url, opts) => fetchHandler(String(url), opts || {}, nowMs),
    chrome: {
      runtime: {
        id: 'test-ext',
        lastError: null,
        getURL: (p) => `${isFirefox ? 'moz-extension' : 'chrome-extension'}://test-ext/${p}`,
        getManifest: () => ({ version: EXT_VERSION }),
        onConnect: { addListener: (fn) => portListeners.push(fn) },
        onMessage: { addListener: (fn) => messageListeners.push(fn) },
        onInstalled: { addListener: () => {} },
        onStartup: { addListener: () => {} },
        sendNativeMessage: (_host, msg, cb) => {
          Promise.resolve(nativeHandler ? nativeHandler(msg, nowMs) : { ok: false, error: 'unavailable' })
            .then((res) => cb && cb(res));
        },
      },
      action: {
        setBadgeText: ({ text }) => { badgeText = text; badgeLog.push({ t: nowMs, text }); },
        setBadgeBackgroundColor: () => {},
        setBadgeTextColor: () => {},
      },
      alarms: {
        create: () => {},
        onAlarm: { addListener: (fn) => alarmListeners.push(fn) },
      },
      tabs: {
        query: (q, cb) => cb && cb(tabsQueryHandler ? tabsQueryHandler(q) : []),
        onActivated: { addListener: () => {} },
        onRemoved: { addListener: () => {} },
      },
      windows: {
        onFocusChanged: { addListener: () => {} },
        getLastFocused: (_o, cb) => cb && cb(null),
      },
      scripting: {
        executeScript: async (args) => {
          executeScriptCalls.push(args);
          return executeScriptHandler ? executeScriptHandler(args) : [{ result: true }];
        },
      },
      storage: {
        local: {
          get: (_k, cb) => cb && cb({}),
          set: (_v, cb) => cb && cb(),
        },
        session: {
          get: (d, cb) => cb && cb(d || {}),
          set: (_v, cb) => cb && cb(),
        },
        onChanged: { addListener: () => {} },
      },
    },
  };
  sandbox.self = sandbox;
  vm.createContext(sandbox);
  vm.runInContext(PROVIDERS_REGISTRY_JS, sandbox, { filename: 'extension/providers_registry.js' });
  vm.runInContext(BACKGROUND_JS, sandbox, { filename: 'extension/background.js' });

  const makePort = (tabId, url = 'https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2') => {
    const msgs = [];
    const onMsg = [];
    const onDisc = [];
    return {
      name: 'gh-map-tab',
      sender: { tab: { id: tabId, active: true, url } },
      postMessage: (m) => msgs.push({ t: nowMs, ...m }),
      onMessage: { addListener: (fn) => onMsg.push(fn) },
      onDisconnect: { addListener: (fn) => onDisc.push(fn) },
      msgs,
      sendToBg: (m) => onMsg.forEach((fn) => fn(m)),
      disconnect: () => onDisc.forEach((fn) => fn()),
    };
  };

  const sendMsg = (msg, sender = { id: 'test-ext', url: 'chrome-extension://test-ext/popup.html' }) =>
    new Promise((resolve) => {
      let replied = false;
      const cb = (res) => { if (!replied) { replied = true; resolve(res); } };
      let asyncKeep = false;
      for (const fn of messageListeners) {
        if (fn(msg, sender, cb) === true) asyncKeep = true;
      }
      if (!asyncKeep && !replied) resolve(undefined);
    });

  const advanceTo = async (targetMs) => {
    while (true) {
      let nextId = null;
      let nextEntry = null;
      for (const [id, entry] of timers.entries()) {
        if (entry.at <= targetMs && (!nextEntry || entry.at < nextEntry.at)) {
          nextId = id;
          nextEntry = entry;
        }
      }
      if (!nextEntry) break;
      nowMs = nextEntry.at;
      if (nextEntry.interval !== null) {
        nextEntry.at = nowMs + nextEntry.interval;
      } else {
        timers.delete(nextId);
      }
      nextEntry.fn();
      await flushMicrotasks(12);
    }
    nowMs = targetMs;
    await flushMicrotasks(12);
  };

  const jsonRes = (body, status = 200) => Promise.resolve({
    ok: status >= 200 && status < 300,
    status,
    text: async () => JSON.stringify(body),
    json: async () => body,
  });

  return {
    now: () => nowMs,
    setNow: (ms) => { nowMs = ms; },
    badge: () => badgeText,
    badgeLog,
    executeScriptCalls,
    connect: (p) => portListeners.forEach((fn) => fn(p)),
    makePort,
    sendMsg,
    triggerAlarm: (name = 'gh-keepalive-poll') => alarmListeners.forEach((fn) => fn({ name })),
    advanceBy: (ms) => advanceTo(nowMs + ms),
    advanceTo,
    jsonRes,
  };
}

// Miyoushe shares HoYoLAB's pin ids: what needs an official map goes to the one the player uses, and
// never to a third-party map.
await test('miyoushe_background_sends_official_map_work_to_the_map_in_use', async () => {
  const CN = 'https://act.mihoyo.com/ys/app/interactive-map/index.html#/map/2';
  const OS = 'https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2';
  const queried = [];
  const makeHarness = (active) => {
    const h = createBackgroundClockHarness({
      fetchHandler: (url) => {
        if (url.includes('/status')) return h.jsonRes({ ok: true, active_map_provider: active, latest_seq: 1 });
        return new Promise(() => {});
      },
      tabsQueryHandler: (q) => {
        queried.push(q && q.url);
        const urls = [].concat((q && q.url) || []);
        return [{ id: 1, url: OS }, { id: 2, url: CN }].filter((t) => urls.some((u) => t.url.startsWith(u.replace('*', ''))));
      },
      executeScriptHandler: ({ args }) => [{ result: { ok: true, loggedIn: true, asked: args } }],
    });
    return h;
  };
  const exportTargets = async (active, urls) => {
    const h = makeHarness(active);
    const ports = urls.map((u, i) => h.makePort(i + 1, u));
    ports.forEach((p) => h.connect(p));
    await h.sendMsg({ kind: 'GET_STATE' });
    await flushMicrotasks(20);
    const res = await h.sendMsg({ kind: 'GH_CMD_EXPORT_PINS', targetFormat: 'canonical' });
    const got = ports.map((p) => p.msgs.some((m) => m.data && m.data.type === 'GH_CMD_EXPORT_PINS'));
    return { h, res, got };
  };

  const AS = 'https://genshin-impact-map.appsample.com/';
  let r = await exportTargets('miyoushe', [OS, CN, AS]);
  assert.deepEqual(r.got, [false, true, false], 'the export must come from the Miyoushe tab in use');
  // Community routes skip pins marked on the map in use; the importer still reads HoYoLAB itself.
  const marked = await r.h.sendMsg({ kind: 'HOYOLAB_GET_MARKED', mapIds: [2], anyOfficialMap: true });
  assert.equal(marked.tabId, 2);
  assert.equal(JSON.stringify(marked.asked.slice(1)), JSON.stringify(['https://api-takumi.mihoyo.com/common/map_user/ys_obc', 'miyoushe']));
  const importer = await r.h.sendMsg({ kind: 'HOYOLAB_GET_MARKED', mapIds: [2] });
  assert.equal(importer.tabId, 1);
  assert.equal(JSON.stringify(importer.asked.slice(1)), JSON.stringify(['https://sg-public-api.hoyolab.com/common/map_user/ys_obc', 'hoyolab']));

  // The importer writes to the account it names, whatever map is in use.
  for (const [provider, tabId, host] of [['miyoushe', 2, 'api-takumi.mihoyo.com'], ['hoyolab', 1, 'sg-public-api.hoyolab.com']]) {
    r.h.executeScriptCalls.length = 0;
    await r.h.sendMsg({ kind: 'HOYOLAB_BATCH_MARK', provider, tabId, mapId: 2, pointIds: [5], isDelete: true, expectedAccountId: `${provider}:x` });
    const call = r.h.executeScriptCalls[0];
    assert.equal(call.target.tabId, tabId);
    assert.equal(new URL(call.args[4]).host, host);
    assert.equal(call.args[5], provider);
  }
  const crossed = await r.h.sendMsg({ kind: 'HOYOLAB_BATCH_MARK', provider: 'miyoushe', tabId: 1, mapId: 2, pointIds: [5] });
  assert.equal(crossed.error, 'tab_closed', 'a Miyoushe write must never land in a HoYoLAB tab');

  r = await exportTargets('hoyolab', [OS, CN, AS]);
  assert.deepEqual(r.got, [true, false, false]);
  r = await exportTargets('appsample', [AS]);
  assert.equal(r.res.ok, false, 'AppSample must never answer an official-map export');
  assert.deepEqual(r.got, [false]);

  const h = makeHarness('hoyolab');
  const bad = await h.sendMsg({ kind: 'GH_CMD_OPEN_ROUTE_URL', url: 'https://act.mihoyo.com/ys/event/x.html' });
  assert.equal(bad.ok, false);
  queried.length = 0;
  void h.sendMsg({ kind: 'GH_CMD_OPEN_ROUTE_URL', url: `${CN}?share_id=9` }).catch(() => {});
  assert.deepEqual(queried, ['https://act.mihoyo.com/ys/app/interactive-map/*'], 'a Miyoushe link must reuse a Miyoushe tab');
});

// Task A1: replies during the 750 ms shutdown drain (200 on /tab_visibility, 200 {engine_active:true} on /status, 503 on /route)
// must never flip the extension badge back to ON or broadcast connected=true.
await test('task_a1_shutdown_drain_replies_do_not_flip_badge_on', async () => {
  const h = createBackgroundClockHarness({
    fetchHandler: (url) => {
      if (url.includes('/status')) return h.jsonRes({ engine_active: true, version: EXT_VERSION });
      if (url.includes('/shutdown')) return h.jsonRes({ ok: true, shutting_down: true });
      if (url.includes('/tab_visibility')) return h.jsonRes({ ok: true });
      if (url.includes('/route')) return h.jsonRes({ error: 'shutting down' }, 503);
      if (url.includes('/poll?')) return new Promise(() => {});
      return h.jsonRes({ ok: true });
    },
  });
  const port = h.makePort(1);
  h.connect(port);
  await flushMicrotasks(20);
  assert.equal(h.badge(), 'ON', 'starts ON');

  const shutRes = await h.sendMsg({ kind: 'HARD_SHUTDOWN' });
  assert.equal(shutRes && shutRes.ok, true);
  assert.equal(h.badge(), 'OFF', 'OFF right after HARD_SHUTDOWN');

  const msgsBeforeDrain = port.msgs.length;
  await h.advanceBy(100);
  await h.sendMsg({ kind: 'API_REQUEST', path: '/tab_visibility', method: 'POST', body: { visible: true } });
  await h.sendMsg({ kind: 'API_REQUEST', path: '/status', method: 'GET' });
  await h.sendMsg({ kind: 'API_REQUEST', path: '/route', method: 'GET' });
  await flushMicrotasks(15);

  const st = await h.sendMsg({ kind: 'GET_STATE' });
  assert.equal(h.badge(), 'OFF', `drain replies must keep badge OFF, saw: ${JSON.stringify(h.badgeLog)}`);
  assert.equal(st.connected, false, 'drain replies must keep connected=false');
  assert.equal(st.engineActive, false, 'drain replies must keep engineActive=false');
  assert.ok(
    !port.msgs.slice(msgsBeforeDrain).some((m) => m.kind === 'CONNECTION_STATUS' && m.connected === true),
    `drain replies must not broadcast connected=true: ${JSON.stringify(port.msgs.slice(msgsBeforeDrain))}`
  );
  port.disconnect();
});

// Task A2: hard quit + fast restart resumes /poll immediately without waiting for the 20 s PING.
await test('task_a2_hard_quit_fast_restart_resumes_polling_without_20s_stall', async () => {
  // Subcase 2a: old app dies (network error on /tab_visibility), new app comes up before post-shutdown timer.
  let appState = 'up';
  const pollLog = [];
  let deliveredInitial = false;
  let deliveredRestart = false;
  const h = createBackgroundClockHarness({
    fetchHandler: (url, _opts, t) => {
      if (appState === 'down') return Promise.reject(new TypeError('Failed to fetch'));
      if (url.includes('/shutdown')) return h.jsonRes({ ok: true, shutting_down: true });
      if (url.includes('/status')) return h.jsonRes({ engine_active: true, version: EXT_VERSION });
      if (url.includes('/tab_visibility')) return h.jsonRes({ ok: true });
      if (url.includes('/poll?')) {
        pollLog.push({ t, url });
        if (appState === 'restarted' && !deliveredRestart) {
          deliveredRestart = true;
          return h.jsonRes({ type: 'MINIMAP_POSITION', _seq: 1, map_id: 2, lat: 9, lng: 10 });
        }
        if (!deliveredInitial) {
          deliveredInitial = true;
          return h.jsonRes({ type: 'MINIMAP_POSITION', _seq: 5, map_id: 2, lat: 1, lng: 2 });
        }
        return new Promise(() => {});
      }
      return h.jsonRes({ ok: true });
    },
  });
  const port = h.makePort(1);
  h.connect(port);
  await flushMicrotasks(20);
  await h.sendMsg({ kind: 'HARD_SHUTDOWN' });
  appState = 'down';
  await h.advanceBy(200);
  await h.sendMsg({ kind: 'API_REQUEST', path: '/tab_visibility', method: 'POST', body: { visible: true } });
  const pollsBeforeRestart = pollLog.length;
  appState = 'restarted';
  await h.advanceBy(200); // well before the 1000/2000 ms timer
  await h.sendMsg({ kind: 'API_REQUEST', path: '/tab_visibility', method: 'POST', body: { visible: true } });
  await flushMicrotasks(20);
  const pollsAfterRestart = pollLog.slice(pollsBeforeRestart);
  assert.ok(
    pollsAfterRestart.some((p) => p.url.includes('/poll?since=-1')),
    `fast restart 2a must resume /poll?since=-1 right away, saw: ${JSON.stringify(pollsAfterRestart)}`
  );
  assert.equal(h.badge(), 'ON', 'badge returns ON after fast restart 2a');
  assert.ok(port.msgs.some((m) => m.kind === 'SERVER_EVENT' && m.data && m.data.lat === 9),
    `restarted position delivered (msgs=${JSON.stringify(port.msgs.slice(-4))})`);
  port.disconnect();

  // Subcase 2b: no /tab_visibility call at all; post-shutdown probe at ~1000 ms restores polling & ON badge.
  let shutB = false;
  let initialB = false;
  let restartB = false;
  const pollLogB = [];
  const hb = createBackgroundClockHarness({
    fetchHandler: (url, _opts, t) => {
      if (url.includes('/shutdown')) { shutB = true; return hb.jsonRes({ ok: true, shutting_down: true }); }
      if (url.includes('/status')) return hb.jsonRes({ engine_active: true, version: EXT_VERSION });
      if (url.includes('/poll?')) {
        pollLogB.push({ t, url });
        if (shutB && !restartB) {
          restartB = true;
          return hb.jsonRes({ type: 'MINIMAP_POSITION', _seq: 1, map_id: 2, lat: 20, lng: 30 });
        }
        if (!initialB) {
          initialB = true;
          return hb.jsonRes({ type: 'MINIMAP_POSITION', _seq: 4, map_id: 2, lat: 1, lng: 2 });
        }
        return new Promise(() => {});
      }
      return hb.jsonRes({ ok: true });
    },
  });
  const portB = hb.makePort(1);
  hb.connect(portB);
  await flushMicrotasks(20);
  await hb.sendMsg({ kind: 'HARD_SHUTDOWN' });
  const beforeB = pollLogB.length;
  await hb.advanceBy(1100);
  const afterB = pollLogB.slice(beforeB);
  assert.ok(afterB.some((p) => p.url.includes('/poll?since=-1')), `subcase 2b must probe /poll by ~1 s, saw: ${JSON.stringify(afterB)}`);
  assert.equal(hb.badge(), 'ON', 'badge returns ON in subcase 2b');
  portB.disconnect();
});

// Task A3: closed app uses backoff (1000 x3, 2500 x5, 4000 steady) and never busy-loops on PING or failed fetchApi.
await test('task_a3_closed_app_keeps_backoff_without_busy_retry_loop', async () => {
  const closedTimes = [];
  let appDown = false;
  const h2 = createBackgroundClockHarness({
    fetchHandler: (url, _opts, t) => {
      if (url.includes('/shutdown')) { appDown = true; return h2.jsonRes({ ok: true, shutting_down: true }); }
      if (url.includes('/poll?')) {
        closedTimes.push(t);
        if (appDown) return Promise.reject(new TypeError('Failed to fetch'));
        return new Promise(() => {});
      }
      if (appDown) return Promise.reject(new TypeError('Failed to fetch'));
      if (url.includes('/status')) return h2.jsonRes({ engine_active: true, version: EXT_VERSION });
      return h2.jsonRes({ ok: true });
    },
  });
  const p2 = h2.makePort(1);
  h2.connect(p2);
  await flushMicrotasks(20);
  closedTimes.length = 0;
  const tShut = h2.now();
  await h2.sendMsg({ kind: 'HARD_SHUTDOWN' });
  // Inject PINGs and failed /tab_visibility during 20 s of downtime.
  for (let s = 1; s <= 19; s += 2) {
    await h2.advanceTo(tShut + s * 1000 + 200);
    p2.sendToBg({ type: 'PING' });
    await h2.sendMsg({ kind: 'API_REQUEST', path: '/tab_visibility', method: 'POST', body: { visible: true } });
  }
  await h2.advanceTo(tShut + 20500);
  const gaps = closedTimes.slice(1).map((t, i) => t - closedTimes[i]);
  assert.ok(gaps.length >= 6, `expected multiple backoff polls in 20 s, got times=${JSON.stringify(closedTimes)}`);
  assert.equal(gaps[0], 1000, `first retry gap must be 1000 ms, got ${JSON.stringify(gaps)}`);
  assert.equal(gaps[1], 1000, `second retry gap must be 1000 ms, got ${JSON.stringify(gaps)}`);
  assert.equal(gaps[2], 1000, `third retry gap must be 1000 ms, got ${JSON.stringify(gaps)}`);
  assert.equal(gaps[3], 2500, `fourth retry gap must back off to 2500 ms, got ${JSON.stringify(gaps)}`);
  assert.ok(gaps.every((g) => g >= 1000), `no gap may drop below 1000 ms, got ${JSON.stringify(gaps)}`);
  assert.ok(closedTimes.length <= 12, `closed app must not busy-loop (got ${closedTimes.length} polls in 20.5 s)`);
  p2.disconnect();
});

// Task A4: tray quit delivers {type:'SHUTDOWN'} on /poll; drain replies stay OFF, restart resumes immediately.
await test('task_a4_poll_shutdown_event_guards_drain_and_resumes_after_restart', async () => {
  let stage = 'initial';
  let pollN = 0;
  const polls = [];
  const h = createBackgroundClockHarness({
    fetchHandler: (url, _opts, t) => {
      if (stage === 'down') return Promise.reject(new TypeError('Failed to fetch'));
      if (url.includes('/status')) return h.jsonRes({ engine_active: true, version: EXT_VERSION });
      if (url.includes('/tab_visibility')) return h.jsonRes({ ok: true });
      if (url.includes('/poll?')) {
        polls.push({ t, url });
        pollN += 1;
        if (pollN === 1) return h.jsonRes({ type: 'SHUTDOWN' });
        return h.jsonRes({ type: 'MINIMAP_POSITION', _seq: 1, map_id: 2, lat: 33, lng: 44 });
      }
      return h.jsonRes({ ok: true });
    },
  });
  const port = h.makePort(1);
  h.connect(port);
  await flushMicrotasks(20);
  assert.equal(h.badge(), 'OFF', 'SHUTDOWN event sets badge OFF');

  // Drain reply while SHUTDOWN guard is active must not flip ON.
  await h.advanceBy(150);
  await h.sendMsg({ kind: 'API_REQUEST', path: '/tab_visibility', method: 'POST', body: { visible: true } });
  assert.equal(h.badge(), 'OFF', 'drain reply after poll SHUTDOWN must keep badge OFF');

  // Old app dies, new app starts -> immediate /poll resume.
  stage = 'down';
  await h.advanceBy(200);
  await h.sendMsg({ kind: 'API_REQUEST', path: '/tab_visibility', method: 'POST', body: { visible: true } });
  const before = polls.length;
  stage = 'restarted';
  await h.advanceBy(100);
  await h.sendMsg({ kind: 'API_REQUEST', path: '/tab_visibility', method: 'POST', body: { visible: true } });
  await flushMicrotasks(20);
  assert.ok(polls.slice(before).some((p) => p.url.includes('/poll?since=-1')), `must resume polling immediately, saw: ${JSON.stringify(polls.slice(before))}`);
  assert.equal(h.badge(), 'ON');
  port.disconnect();
});

// Task A5: wake from backoff, update restart (same version), SW wake alarm / orphan bridge, and Firefox token refresh failure.
await test('task_a5_other_reconnect_paths_wake_update_sw_alarm_and_firefox', async () => {
  // 5a: SET_ENGINE_POWER wake cancels 4 s error backoff and polls immediately.
  let appUp = false;
  const wakePolls = [];
  const hWake = createBackgroundClockHarness({
    fetchHandler: (url, _opts, t) => {
      if (url.includes('/poll?')) {
        wakePolls.push(t);
        if (!appUp) return Promise.reject(new TypeError('Failed to fetch'));
        return new Promise(() => {});
      }
      if (!appUp) return Promise.reject(new TypeError('Failed to fetch'));
      if (url.includes('/status')) return hWake.jsonRes({ engine_active: true, version: EXT_VERSION });
      return hWake.jsonRes({ ok: true, engine_active: true });
    },
    nativeHandler: (msg) => {
      if (msg.cmd === 'start_server') { appUp = true; return { ok: true }; }
      return { ok: false };
    },
  });
  const pw = hWake.makePort(1);
  hWake.connect(pw);
  await hWake.advanceBy(16000); // now sleeping on 2500/4000 ms backoff
  const beforeWake = wakePolls.length;
  const wakeT = hWake.now();
  const wakePromise = hWake.sendMsg({ kind: 'SET_ENGINE_POWER', active: true });
  let wakeDone = false;
  wakePromise.then(() => { wakeDone = true; });
  for (let i = 0; i < 8 && !wakeDone; i += 1) {
    await flushMicrotasks(15);
    if (!wakeDone) await hWake.advanceBy(250);
  }
  assert.equal(wakeDone, true, 'native wake must resolve');
  await wakePromise;
  const afterWake = wakePolls.slice(beforeWake);
  assert.ok(afterWake.length >= 1 && afterWake[0] - wakeT <= 1000, `native wake must cancel backoff and poll immediately, saw: ${JSON.stringify(afterWake)} from ${wakeT}`);
  pw.disconnect();

  // 5b: post-update reconnect watch resumes /poll immediately on same-version /status 200.
  let updUp = false;
  const updPolls = [];
  const hUpd = createBackgroundClockHarness({
    fetchHandler: (url, _opts, t) => {
      if (url.includes('/poll?')) {
        updPolls.push(t);
        if (!updUp) return Promise.reject(new TypeError('Failed to fetch'));
        return new Promise(() => {});
      }
      if (url.includes('/app_update')) return hUpd.jsonRes({ phase: 'installing' });
      if (!updUp) return Promise.reject(new TypeError('Failed to fetch'));
      if (url.includes('/status')) return hUpd.jsonRes({ engine_active: true, version: EXT_VERSION, app_update: { phase: 'idle' } });
      return hUpd.jsonRes({ ok: true });
    },
  });
  const pu = hUpd.makePort(1);
  hUpd.connect(pu);
  await hUpd.advanceBy(16000);
  // Trigger update installing state via /app_update API response; post-update watch polls /status (same version).
  const beforeUpd = updPolls.length;
  await hUpd.sendMsg({ kind: 'API_REQUEST', path: '/app_update', method: 'GET' });
  updUp = true;
  await hUpd.advanceBy(1600);
  await flushMicrotasks(15);
  assert.ok(updPolls.slice(beforeUpd).length >= 1, 'update restart /status 200 must resume /poll immediately even during backoff');
  pu.disconnect();

  // 5c: SW woken by alarm with ports.size === 0 reinjects/reconnects open map tabs and passes force=true.
  let sawForceReconnect = false;
  const hSw = createBackgroundClockHarness({
    fetchHandler: (url) => (url.includes('/status') ? hSw.jsonRes({ engine_active: true, version: EXT_VERSION }) : hSw.jsonRes({ ok: true })),
    tabsQueryHandler: () => [{ id: 7, url: 'https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2' }],
    executeScriptHandler: ({ func }) => {
      if (typeof func === 'function' && String(func).includes('__gh_bridge_reconnect_now(true)')) {
        sawForceReconnect = true;
      }
      return [{ result: true }];
    },
  });
  hSw.triggerAlarm('gh-keepalive-poll');
  await flushMicrotasks(20);
  assert.ok(hSw.executeScriptCalls.length >= 1, 'alarm with ports.size === 0 must call reinjectOpenMapTabs');
  assert.equal(sawForceReconnect, true, 'tabHasLiveBridge must call window.__gh_bridge_reconnect_now(true)');

  // 5d: content_bridge reconnectNow(true) disconnects an orphaned port and reconnects; API_REQUEST reconnects when !port.
  const createdPorts = [];
  const cbWinListeners = [];
  const cbSandbox = {
    window: {
      location: { hostname: 'act.hoyolab.com', pathname: '/ys/app/interactive-map/index.html', origin: 'https://act.hoyolab.com' },
      addEventListener: (type, fn) => { if (type === 'message') cbWinListeners.push(fn); },
      postMessage: () => {},
    },
    document: { createElement: () => ({ dispatchEvent: () => true }) },
    URL,
    Blob,
    MouseEvent: class {},
    setTimeout: () => 1,
    clearTimeout: () => {},
    setInterval: () => 2,
    clearInterval: () => {},
    chrome: {
      runtime: {
        id: 'test-ext',
        lastError: null,
        connect: () => {
          const dListeners = [];
          const p = {
            disconnected: false,
            postMessage: () => {},
            onMessage: { addListener: () => {} },
            onDisconnect: { addListener: (fn) => dListeners.push(fn) },
            disconnect: () => { p.disconnected = true; dListeners.forEach((fn) => fn()); },
          };
          createdPorts.push(p);
          return p;
        },
        sendMessage: (_m, cb) => cb && cb({ ok: true }),
      },
    },
  };
  cbSandbox.window.window = cbSandbox.window;
  vm.createContext(cbSandbox);
  vm.runInContext(CONTENT_BRIDGE_JS, cbSandbox, { filename: 'extension/content_bridge.js' });
  assert.equal(createdPorts.length, 1, 'content_bridge opens initial port');
  cbSandbox.window.__gh_bridge_reconnect_now(true);
  assert.equal(createdPorts[0].disconnected, true, 'reconnectNow(true) must disconnect orphaned port');
  assert.equal(createdPorts.length, 2, 'reconnectNow(true) must open a fresh port');
  // Simulate disconnect leaving port=null; API_REQUEST from page must reconnect.
  createdPorts[1].disconnect();
  cbWinListeners.forEach((fn) => fn({
    source: cbSandbox.window,
    origin: 'https://act.hoyolab.com',
    data: { __gh_ext: true, dir: 'to-bg', kind: 'API_REQUEST', reqId: 9, path: '/status', method: 'GET' },
  }));
  assert.equal(createdPorts.length, 3, 'API_REQUEST while port is disconnected must reconnect port');

  // 5e: Firefox token refresh failure clears stale token and skips duplicate guaranteed-403 request.
  let statusCalls = 0;
  let pingCount = 0;
  const hFf = createBackgroundClockHarness({
    isFirefox: true,
    fetchHandler: (url, opts) => {
      if (url.includes('/status')) {
        statusCalls += 1;
        const tok = opts && opts.headers && opts.headers['X-GH-Firefox-Token'];
        if (tok === 'stale-tok') return hFf.jsonRes({ error: 'bad token' }, 403);
        return hFf.jsonRes({ engine_active: true, version: EXT_VERSION });
      }
      return hFf.jsonRes({ ok: true });
    },
    nativeHandler: (msg) => {
      if (msg.cmd === 'ping') {
        pingCount += 1;
        return pingCount === 1 ? { ok: true, firefox_token: 'stale-tok' } : { ok: false, error: 'app closed' };
      }
      return { ok: false };
    },
  });
  await flushMicrotasks(15);
  const statusCallsBefore = statusCalls;
  await hFf.sendMsg({ kind: 'API_REQUEST', path: '/status', method: 'GET' });
  assert.equal(statusCalls - statusCallsBefore, 1, `Firefox must not retry /status with stale token after failed refresh (calls=${statusCalls - statusCallsBefore})`);
});

// Task B: routes.js must await library refresh before showing "cleared" banner so armed inline-confirm buttons are not wiped.
await test('task_b_routes_clear_active_waits_for_library_refresh_before_banner', async () => {
  let releaseList = null;
  let listCalls = 0;
  const h = createRoutesHarness({
    lang: 'vi',
    bgHandler: async (msg) => {
      if (msg.path === '/status') return { ok: true, data: { engine_active: true } };
      if (msg.path === '/route' && msg.method === 'GET') {
        return { ok: true, data: { active: listCalls === 0, title: 'Lake Loop', section_count: 2 } };
      }
      if (msg.path === '/route' && msg.body && msg.body.action === 'clear') return { ok: true, data: { ok: true } };
      if (msg.path === '/route' && msg.body && msg.body.action === 'list_saved') {
        listCalls += 1;
        if (listCalls >= 2) {
          return new Promise((resolve) => {
            releaseList = () => resolve({ ok: true, data: { routes: [{ filename: 'a.ghroute.json', title: 'Lake Loop', is_active: false, section_count: 2, collectible_count: 4, done_count: 0 }] } });
          });
        }
        return { ok: true, data: { routes: [{ filename: 'a.ghroute.json', title: 'Lake Loop', is_active: true, section_count: 2, collectible_count: 4, done_count: 0 }] } };
      }
      return { ok: true, data: {} };
    },
  });
  try {
    await flushMicrotasks(15);
    const bannerEl = h.getEl('global-banner');
    bannerEl.hidden = true;
    const clearClick = h.getEl('btn-clear-active-top', 'button').click();
    await flushMicrotasks(12);
    assert.ok(releaseList, 'clear must trigger list_saved refresh');
    assert.equal(bannerEl.hidden, true, 'global-banner must stay hidden until list_saved finishes');
    releaseList();
    await clearClick;
    await flushMicrotasks(12);
    assert.equal(bannerEl.hidden, false, 'global-banner shows after list_saved completes');
    const bannerText = bannerEl.children[0] ? bannerEl.children[0].textContent : bannerEl.textContent;
    assert.match(bannerText, /Đã dừng/, 'cleared banner text shown');
  } finally {
    h.cleanup();
  }
});

// Task B2: executeCommunityDownload must stop its progress poll before refresh and banner so a late tick cannot overwrite is-success.
await test('task_b2_routes_community_download_stops_progress_poll_before_refresh_and_banner', async () => {
  let releaseDownload = null;
  let releaseProgress = null;
  let releaseList = null;
  let listCalls = 0;
  let progressCalls = 0;
  const h = createRoutesHarness({
    lang: 'vi',
    manualIntervals: true,
    bgHandler: async (msg) => {
      if (msg.path === '/status') return { ok: true, data: { engine_active: true } };
      if (msg.path === '/route' && msg.method === 'GET') return { ok: true, data: { active: false } };
      if (msg.kind === 'HOYOLAB_GET_MARKED') return { ok: true, loggedIn: false };
      if (msg.kind === 'GH_CMD_ROUTE_IMPORT') return { ok: true };
      if (msg.path === '/route' && msg.body && msg.body.action === 'list_saved') {
        listCalls += 1;
        if (listCalls >= 2) {
          return new Promise((resolve) => {
            releaseList = () => resolve({ ok: true, data: { routes: [] } });
          });
        }
        return { ok: true, data: { routes: [] } };
      }
      if (msg.path === '/route' && msg.body && msg.body.action === 'community_catalog') {
        return {
          ok: true,
          data: {
            packs: [{
              pack_id: 'oculi_cryoculus',
              source: 'hoyolab_oculi',
              map_id: 2,
              category: 'oculi',
              title: 'Băng Thần Đồng (Snezhnaya)',
              section_hint: 1,
            }],
            total: 1,
            has_more: false,
          },
        };
      }
      if (msg.path === '/route' && msg.body && msg.body.action === 'community_download') {
        return new Promise((resolve) => {
          releaseDownload = () => resolve({
            ok: true,
            data: {
              document: {
                title: 'Băng Thần Đồng (Snezhnaya)',
                sections: [{ index: 0, stops: [] }],
              },
            },
          });
        });
      }
      if (msg.path === '/route' && msg.body && msg.body.action === 'community_progress') {
        progressCalls += 1;
        if (progressCalls === 1) {
          return new Promise((resolve) => {
            releaseProgress = () => resolve({ ok: true, data: { done: 1, total: 1 } });
          });
        }
        return { ok: true, data: { done: 1, total: 1 } };
      }
      return { ok: true, data: {} };
    },
  });
  try {
    await flushMicrotasks(15);
    const commTab = h.tabBtns.find((b) => b.getAttribute('data-tab') === 'community');
    await commTab.click();
    await flushMicrotasks(15);
    const commList = h.getEl('comm-list');
    const card = commList.children[0];
    assert.ok(card, 'community card rendered');
    const actions = card.children.find((c) => c.className === 'route-item-actions');
    const dlBtn = actions && actions.children.find((c) => c.className.includes('btn-primary'));
    assert.ok(dlBtn, 'download button rendered');

    const bannerEl = h.getEl('global-banner');
    await dlBtn.click();
    await flushMicrotasks(10);
    assert.ok(releaseDownload, 'community_download started');
    assert.equal(h.activeIntervalCount(), 1, 'progress poll interval active during download');

    // Fire one in-flight progress poll while download is running.
    h.fireIntervals();
    await flushMicrotasks(8);
    assert.ok(releaseProgress, 'in-flight community_progress request started');

    // Finish download; post-download list_saved is held pending.
    releaseDownload();
    await flushMicrotasks(15);
    assert.ok(releaseList, 'post-download list_saved refresh started');
    assert.equal(h.activeIntervalCount(), 0, 'progress poll must stop before refresh/banner');

    // Neither a new interval tick nor the late in-flight progress reply may overwrite the banner.
    h.fireIntervals();
    releaseProgress();
    await flushMicrotasks(15);
    assert.equal(bannerEl.className.includes('is-success'), false, 'banner waits for refresh before showing success');

    releaseList();
    await flushMicrotasks(15);
    assert.equal(bannerEl.hidden, false, 'global-banner visible after refresh');
    assert.equal(bannerEl.className.includes('is-success'), true, `expected is-success banner, got "${bannerEl.className}"`);
  } finally {
    h.cleanup();
  }
});

// Fault 26 (extension/background.js):
// Polling MINIMAP_TRACKING_UPDATED (both `minimap_tracking` and legacy `enabled` keys) and
// APP_UPDATE_UPDATED must update cached GET_STATE status so the popup stays in sync with the app.
await test('fault26_background_syncs_minimap_tracking_and_app_update_events', async () => {
  const onConnectListeners = [];
  const onMessageListeners = [];
  const nextTestVersion = [Number(EXT_VERSION.split('.')[0]) + 1, 0, 0].join('.');
  const pollQueue = [
    { type: 'HEARTBEAT', _seq: 1 },
    { type: 'MINIMAP_TRACKING_UPDATED', _seq: 2, minimap_tracking: false },
    { type: 'MINIMAP_TRACKING_UPDATED', _seq: 3, enabled: true },
    {
      type: 'APP_UPDATE_UPDATED',
      _seq: 4,
      phase: 'available',
      has_update: true,
      latest_version: nextTestVersion,
      can_one_click: true,
      verified_ready: false,
      progress_pct: 42,
      app_update_mode: 'auto',
      auto_check_app_updates: true,
      will_install_on_exit: false,
      map_data: { phase: 'up_to_date', restart_recommended: false },
    },
  ];
  let pollIdx = 0;
  let releaseNextPoll = null;
  let pollCount = 0;

  const sandbox = {
    importScripts: () => {},
    URL,
    AbortController,
    Headers: globalThis.Headers,
    Response: globalThis.Response,
    fetch: async (url) => {
      const parsedUrl = new URL(url);
      if (parsedUrl.pathname === '/poll') {
        const idx = pollIdx++;
        pollCount += 1;
        if (idx >= pollQueue.length) {
          return new Promise(() => {});
        }
        await new Promise((r) => { releaseNextPoll = r; });
        const payload = pollQueue[idx];
        return {
          ok: true,
          status: 200,
          json: async () => payload,
          text: async () => JSON.stringify(payload),
        };
      }
      const statusPayload = {
        ok: true,
        version: EXT_VERSION,
        engine_active: true,
        minimap_tracking: true,
        app_update_mode: 'notify',
        auto_check_app_updates: true,
      };
      return {
        ok: true,
        status: 200,
        json: async () => statusPayload,
        text: async () => JSON.stringify(statusPayload),
      };
    },
    setTimeout: (fn, ms) => {
      if (typeof fn === 'function' && Number(ms) <= 50) {
        setImmediate(fn);
      }
      return 1;
    },
    clearTimeout: () => {},
    setInterval: () => 1,
    clearInterval: () => {},
    console,
    Date,
    Math,
    JSON,
    Map,
    Set,
    Array,
    Object,
    Promise,
    Error,
    RegExp,
    Number,
    String,
    Boolean,
    crypto: globalThis.crypto,
    chrome: {
      runtime: {
        id: 'test-ext-id',
        lastError: null,
        getManifest: () => ({ version: EXT_VERSION }),
        getURL: (p) => `chrome-extension://test/${p}`,
        onConnect: { addListener: (fn) => onConnectListeners.push(fn) },
        onMessage: { addListener: (fn) => onMessageListeners.push(fn) },
        onInstalled: { addListener: () => {} },
        onStartup: { addListener: () => {} },
      },
      storage: {
        local: { get: (_k, cb) => cb({}), set: (_v, cb) => cb && cb() },
        session: { get: (_k, cb) => cb({}), set: (_v, cb) => cb && cb() },
      },
      alarms: { create: () => {}, onAlarm: { addListener: () => {} } },
      tabs: {
        query: (_q, cb) => cb([]),
        onActivated: { addListener: () => {} },
        onRemoved: { addListener: () => {} },
      },
      windows: {
        getLastFocused: (_o, cb) => cb({ id: 1, focused: true }),
        onFocusChanged: { addListener: () => {} },
      },
      action: { setBadgeText: () => {}, setBadgeBackgroundColor: () => {} },
      offscreen: null,
    },
  };
  sandbox.self = sandbox;
  vm.createContext(sandbox);
  vm.runInContext(PROVIDERS_REGISTRY_JS, sandbox, { filename: 'extension/providers_registry.js' });
  vm.runInContext(BACKGROUND_JS, sandbox, { filename: 'extension/background.js' });

  const port = {
    name: 'gh-map-tab',
    sender: { tab: { id: 11, url: 'https://act.hoyolab.com/ys/app/interactive-map/index.html', active: true, windowId: 1 } },
    onMessage: { addListener: () => {} },
    onDisconnect: { addListener: () => {} },
    postMessage: () => {},
  };
  onConnectListeners[0](port);

  const trustedPopupSender = { id: 'test-ext-id', url: 'chrome-extension://test/popup.html' };
  const getState = async () => new Promise((resolveState) => {
    for (const fn of onMessageListeners) {
      fn({ kind: 'GET_STATE' }, trustedPopupSender, (res) => resolveState(res));
    }
  });
  const stepPoll = async (expectedCount) => {
    for (let i = 0; i < 30 && (!releaseNextPoll || pollCount < expectedCount); i += 1) {
      await flushMicrotasks(4);
    }
    assert.ok(releaseNextPoll, `poll #${expectedCount} did not start`);
    const go = releaseNextPoll;
    releaseNextPoll = null;
    go();
    await flushMicrotasks(12);
    return getState();
  };

  await stepPoll(1); // HEARTBEAT establishes connected=true and initial /status baseline
  const st1 = await stepPoll(2);
  assert.equal(st1?.lastStatus?.minimap_tracking, false,
    `MINIMAP_TRACKING_UPDATED(minimap_tracking=false) must set lastStatus.minimap_tracking=false, got ${JSON.stringify(st1?.lastStatus)}`);

  const st2 = await stepPoll(3);
  assert.equal(st2?.lastStatus?.minimap_tracking, true,
    `MINIMAP_TRACKING_UPDATED(enabled=true) must set lastStatus.minimap_tracking=true, got ${JSON.stringify(st2?.lastStatus)}`);

  const st3 = await stepPoll(4);
  const upd = st3?.lastStatus?.app_update;
  assert.equal(upd?.phase, 'available', `APP_UPDATE_UPDATED must set app_update.phase='available', got ${JSON.stringify(upd)}`);
  assert.equal(upd?.has_update, true, 'APP_UPDATE_UPDATED must set has_update=true');
  assert.equal(upd?.latest_version, nextTestVersion, 'APP_UPDATE_UPDATED must set latest_version');
  assert.equal(upd?.progress_pct, 42, 'APP_UPDATE_UPDATED must set progress_pct=42');
  assert.equal(upd?.app_update_mode, 'auto', 'APP_UPDATE_UPDATED must set app_update_mode=auto');
  assert.equal(upd?.map_data_phase, 'up_to_date', 'APP_UPDATE_UPDATED must set map_data_phase=up_to_date');
  assert.equal(st3?.lastStatus?.app_update_mode, 'auto', 'APP_UPDATE_UPDATED must update top-level app_update_mode');
  assert.equal(st3?.lastUpdateState?.latest_version, nextTestVersion, 'APP_UPDATE_UPDATED must update lastUpdateState');
});

// Round 2 Item 2 (extension/background.js):
// /set_gamepad must update cached lastStatus.gamepad, and a slow /status reply started before
// that mutation must NOT revert lastStatus.gamepad when it resolves late.
await test('background_set_gamepad_updates_cache_and_ignores_stale_status_reply', async () => {
  const onMessageListeners = [];
  let releaseSlowStatus = null;
  let statusStarted = false;

  const sandbox = {
    importScripts: () => {},
    URL,
    AbortController,
    Headers: globalThis.Headers,
    Response: globalThis.Response,
    fetch: async (url) => {
      const parsedUrl = new URL(url);
      if (parsedUrl.pathname === '/status') {
        statusStarted = true;
        await new Promise((r) => { releaseSlowStatus = r; });
        const payload = {
          ok: true,
          version: EXT_VERSION,
          engine_active: true,
          gamepad: { enabled: true, hud_safe_area: false, glyph_style: 'xbox' },
        };
        return {
          ok: true,
          status: 200,
          text: async () => JSON.stringify(payload),
          json: async () => payload,
        };
      }
      if (parsedUrl.pathname === '/set_gamepad') {
        const payload = {
          ok: true,
          gamepad: { enabled: true, hud_safe_area: true, glyph_style: 'playstation' },
        };
        return {
          ok: true,
          status: 200,
          text: async () => JSON.stringify(payload),
          json: async () => payload,
        };
      }
      return {
        ok: true,
        status: 200,
        text: async () => '{}',
        json: async () => ({}),
      };
    },
    setTimeout: () => 1,
    clearTimeout: () => {},
    setInterval: () => 1,
    clearInterval: () => {},
    console,
    Date,
    Math,
    JSON,
    Map,
    Set,
    Array,
    Object,
    Promise,
    Error,
    RegExp,
    Number,
    String,
    Boolean,
    crypto: globalThis.crypto,
    chrome: {
      runtime: {
        id: 'test-ext-id',
        lastError: null,
        getManifest: () => ({ version: EXT_VERSION }),
        getURL: (p) => `chrome-extension://test/${p}`,
        onConnect: { addListener: () => {} },
        onMessage: { addListener: (fn) => onMessageListeners.push(fn) },
        onInstalled: { addListener: () => {} },
        onStartup: { addListener: () => {} },
      },
      storage: {
        local: { get: (_k, cb) => cb({}), set: (_v, cb) => cb && cb() },
        session: { get: (_k, cb) => cb({}), set: (_v, cb) => cb && cb() },
      },
      alarms: { create: () => {}, onAlarm: { addListener: () => {} } },
      tabs: {
        query: (_q, cb) => cb([]),
        onActivated: { addListener: () => {} },
        onRemoved: { addListener: () => {} },
      },
      windows: {
        getLastFocused: (_o, cb) => cb({ id: 1, focused: true }),
        onFocusChanged: { addListener: () => {} },
      },
      action: { setBadgeText: () => {}, setBadgeBackgroundColor: () => {} },
      offscreen: null,
    },
  };
  sandbox.self = sandbox;
  vm.createContext(sandbox);
  vm.runInContext(PROVIDERS_REGISTRY_JS, sandbox, { filename: 'extension/providers_registry.js' });
  vm.runInContext(BACKGROUND_JS, sandbox, { filename: 'extension/background.js' });

  const trustedSender = { id: 'test-ext-id', url: 'chrome-extension://test/popup.html' };
  const sendMsg = (msg) => new Promise((resolveMsg) => {
    for (const fn of onMessageListeners) {
      fn(msg, trustedSender, (res) => resolveMsg(res));
    }
  });

  // Start slow /status before mutation.
  const slowStatusPromise = sendMsg({ kind: 'API_REQUEST', path: '/status', method: 'GET' });
  for (let i = 0; i < 20 && !statusStarted; i += 1) {
    await flushMicrotasks(2);
  }
  assert.ok(releaseSlowStatus, 'slow /status request started');

  // Mutation finishes while /status is still in flight.
  const setRes = await sendMsg({
    kind: 'API_REQUEST',
    path: '/set_gamepad',
    method: 'POST',
    body: { hud_safe_area: true, glyph_style: 'playstation' },
  });
  assert.equal(setRes?.ok, true, '/set_gamepad succeeded');
  const mid = await sendMsg({ kind: 'GET_STATE' });
  assert.equal(mid?.lastStatus?.gamepad?.hud_safe_area, true, '/set_gamepad must update lastStatus.gamepad.hud_safe_area');
  assert.equal(mid?.lastStatus?.gamepad?.glyph_style, 'playstation', '/set_gamepad must update lastStatus.gamepad.glyph_style');

  // Late /status resolves with older gamepad state and must NOT overwrite lastStatus.gamepad.
  releaseSlowStatus();
  await slowStatusPromise;
  await flushMicrotasks(8);
  const after = await sendMsg({ kind: 'GET_STATE' });
  assert.equal(after?.lastStatus?.gamepad?.hud_safe_area, true, 'stale /status must not revert hud_safe_area');
  assert.equal(after?.lastStatus?.gamepad?.glyph_style, 'playstation', 'stale /status must not revert glyph_style');
});

// Round 2 Item 3 (extension/page_main.js & extension/provider_runtime.js):
// Two quick Next/Prev clicks while the first /route POST is still in flight must step two sections.
await test('route_bar_rapid_next_prev_steps_two_sections_in_page_main_and_provider_runtime', async () => {
  const extractFn = (src, fnName) => {
    const startIdx = src.indexOf(`function ${fnName}(`);
    assert.ok(startIdx > 0, `Could not locate ${fnName}`);
    const bodyOpen = src.indexOf(') {', startIdx);
    assert.ok(bodyOpen > startIdx, `Could not locate body of ${fnName}`);
    const braceStart = bodyOpen + 2;
    let depth = 0;
    let i = braceStart;
    for (; i < src.length; i += 1) {
      if (src[i] === '{') depth += 1;
      else if (src[i] === '}') {
        depth -= 1;
        if (depth === 0) break;
      }
    }
    return src.slice(startIdx, i + 1);
  };

  for (const [label, src, wrapResp] of [
    ['page_main.js', PAGE_MAIN_JS, (d) => d],
    ['provider_runtime.js', PROVIDER_RUNTIME_JS, (d) => ({ ok: true, data: d })],
  ]) {
    const stepSrc = extractFn(src, 'stepRouteSection');
    const sendSrc = extractFn(src, 'sendRouteSectionSelect');
    const calls = [];
    const pending = [];
    const updated = [];

    const sandbox = {
      activeWebRoute: { active: true, section_count: 3, active_section: 0 },
      routeInspecting: false,
      routeActionSeq: 0,
      pendingRouteSectionIdx: null,
      routeSectionInFlight: false,
      routeSectionQueued: null,
      Math,
      Number,
      Boolean,
      Promise,
      extRequest: (path, opts) => new Promise((res) => {
        calls.push({ path, body: opts.body });
        pending.push({ body: opts.body, resolve: res });
      }),
      handleRouteUpdatedEvent: (res) => {
        sandbox.activeWebRoute = res;
        updated.push(res.active_section);
      },
    };
    vm.createContext(sandbox);
    vm.runInContext(`${stepSrc}\n${sendSrc}\nthis.__step = stepRouteSection;`, sandbox);

    // Two quick Next clicks (0 -> 1 -> 2) while POST 1 is in flight.
    sandbox.__step(1, { focus: true });
    sandbox.__step(1, { focus: true });
    assert.equal(calls.length, 1, `${label}: second click must wait in queue`);
    assert.equal(calls[0].body.section_index, 1, `${label}: first POST targets section 1`);

    pending.shift().resolve(wrapResp({ active: true, section_count: 3, active_section: 1 }));
    await flushMicrotasks(8);
    assert.equal(calls.length, 2, `${label}: queued click fires after POST 1`);
    assert.equal(calls[1].body.section_index, 2, `${label}: second POST targets section 2 (not stale 1)`);

    pending.shift().resolve(wrapResp({ active: true, section_count: 3, active_section: 2 }));
    await flushMicrotasks(8);
    assert.equal(sandbox.activeWebRoute.active_section, 2, `${label}: ends on section 2`);
    assert.deepEqual(updated, [2], `${label}: only final response redraws`);

    // Two quick Prev clicks (2 -> 1 -> 0) while POST 3 is in flight.
    sandbox.__step(-1, { focus: true });
    sandbox.__step(-1, { focus: true });
    assert.equal(calls.length, 3, `${label}: prev #2 waits in queue`);
    assert.equal(calls[2].body.section_index, 1, `${label}: prev #1 targets section 1`);

    pending.shift().resolve(wrapResp({ active: true, section_count: 3, active_section: 1 }));
    await flushMicrotasks(8);
    assert.equal(calls.length, 4, `${label}: prev #2 fires after prev #1`);
    assert.equal(calls[3].body.section_index, 0, `${label}: prev #2 targets section 0`);

    pending.shift().resolve(wrapResp({ active: true, section_count: 3, active_section: 0 }));
    await flushMicrotasks(8);
    assert.equal(sandbox.activeWebRoute.active_section, 0, `${label}: ends back on section 0`);
  }
});

await test('HOYOLAB_GET_MARKED anyOfficialMap falls back to Miyoushe tab and uses lang=zh-cn', async () => {
  const onMsgListeners = [];
  const fetchCalls = [];
  const queriedUrls = [];
  const miyousheTab = {
    id: 42,
    active: true,
    url: 'https://act.mihoyo.com/ys/app/interactive-map/index.html#/map/2',
  };
  const sandbox = {
    console: { log: () => {}, warn: () => {}, error: () => {}, info: () => {} },
    Map,
    Set,
    Promise,
    JSON,
    RegExp,
    URL,
    URLSearchParams,
    AbortController,
    TextEncoder,
    Uint8Array,
    performance: { now: () => 1 },
    document: { cookie: 'ltuid_v2=777' },
    crypto: {
      subtle: {
        digest: async () => new Uint8Array(32).fill(0xab).buffer,
      },
    },
    setTimeout,
    clearTimeout,
    setInterval: () => 0,
    clearInterval: () => {},
    importScripts: () => {},
    self: {},
    fetch: async (url, opts) => {
      fetchCalls.push({ url: String(url), body: opts && opts.body ? JSON.parse(opts.body) : null });
      return {
        ok: true,
        status: 200,
        json: async () => ({ retcode: 0, data: { list: [{ point_id: 107596 }] } }),
      };
    },
    chrome: {
      runtime: {
        id: 'test-ext',
        lastError: null,
        getURL: (p) => `chrome-extension://test-ext/${p}`,
        getManifest: () => ({ version: EXT_VERSION }),
        onConnect: { addListener: () => {} },
        onMessage: { addListener: (fn) => onMsgListeners.push(fn) },
        onInstalled: { addListener: () => {} },
        onStartup: { addListener: () => {} },
      },
      action: { setBadgeText: () => {}, setBadgeBackgroundColor: () => {}, setBadgeTextColor: () => {} },
      alarms: { create: () => {}, onAlarm: { addListener: () => {} } },
      tabs: {
        query: (q, cb) => {
          queriedUrls.push(q.url);
          cb(String(q.url).includes('act.mihoyo.com') ? [miyousheTab] : []);
        },
        onActivated: { addListener: () => {} },
        onRemoved: { addListener: () => {} },
      },
      windows: { onFocusChanged: { addListener: () => {} }, getLastFocused: (_o, cb) => cb && cb(null) },
      storage: { local: { get: (_k, cb) => cb && cb({}), set: (_v, cb) => cb && cb() }, onChanged: { addListener: () => {} } },
      scripting: {
        executeScript: async ({ func, args }) => [{ result: await func(...args) }],
      },
    },
  };
  sandbox.self = sandbox;
  vm.createContext(sandbox);
  vm.runInContext(PROVIDERS_REGISTRY_JS, sandbox, { filename: 'extension/providers_registry.js' });
  vm.runInContext(BACKGROUND_JS, sandbox, { filename: 'extension/background.js' });

  const sendMsg = (msg) => new Promise((resolve) => {
    let handled = false;
    for (const fn of onMsgListeners) {
      if (fn(msg, { id: 'test-ext', url: 'chrome-extension://test-ext/importer.html' }, (resp) => { handled = true; resolve(resp); })) {
        return;
      }
    }
    if (!handled) resolve(null);
  });

  // Strict provider lookup without anyOfficialMap must NOT fall back to Miyoushe.
  const strictRes = await sendMsg({ kind: 'HOYOLAB_GET_MARKED', mapIds: [2] });
  assert.equal(strictRes.noTab, true, 'strict HoYoLAB query must not fall back to Miyoushe');

  // anyOfficialMap: true falls back from default HoYoLAB to open Miyoushe tab with lang=zh-cn.
  const anyRes = await sendMsg({ kind: 'HOYOLAB_GET_MARKED', anyOfficialMap: true, mapIds: [2] });
  assert.equal(anyRes.ok, true, `expected fallback ok, got ${JSON.stringify(anyRes)}`);
  assert.match(anyRes.accountId, /^miyoushe:[0-9a-f]{16}$/);
  assert.deepEqual(Array.from(anyRes.markedByMap['2']), [107596]);
  assert.ok(
    fetchCalls.some((c) => c.url.includes('api-takumi.mihoyo.com') && c.url.includes('lang=zh-cn')),
    `expected Miyoushe lang=zh-cn fetch, got ${JSON.stringify(fetchCalls)}`
  );

  // Batch mark on Miyoushe sends lang=zh-cn in both query string and JSON body.
  fetchCalls.length = 0;
  const batchRes = await sendMsg({
    kind: 'HOYOLAB_BATCH_MARK',
    provider: 'miyoushe',
    tabId: 42,
    mapId: 2,
    pointIds: [107596],
    isDelete: false,
  });
  assert.equal(batchRes.ok, true);
  assert.equal(fetchCalls.length, 1);
  assert.ok(fetchCalls[0].url.includes('api-takumi.mihoyo.com') && fetchCalls[0].url.includes('lang=zh-cn'));
  assert.equal(fetchCalls[0].body.lang, 'zh-cn');
  assert.ok(queriedUrls.some((u) => u.includes('act.hoyolab.com')) && queriedUrls.some((u) => u.includes('act.mihoyo.com')));
});

const failed = results.filter((r) => !r.ok);
console.log(`\nExt/docs fault tests: ${results.length - failed.length} passed, ${failed.length} failed`);
process.exit(failed.length === 0 ? 0 : 1);
