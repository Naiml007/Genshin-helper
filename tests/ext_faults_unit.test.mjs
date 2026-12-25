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
const BACKGROUND_JS = readFileSync(join(ROOT, 'extension', 'background.js'), 'utf8');
const PROVIDERS_REGISTRY_JS = readFileSync(join(ROOT, 'extension', 'providers_registry.js'), 'utf8');
const POPUP_JS = readFileSync(join(ROOT, 'extension', 'popup.js'), 'utf8');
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

function createRoutesHarness({ lang = 'en', bgHandler }) {
  const elements = new Map();
  const getEl = (id, tag = 'div') => {
    if (!elements.has(id)) elements.set(id, new FakeElement(id, tag));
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
    setInterval: (fn, ms) => { const id = setInterval(fn, ms); timers.push(id); return id; },
    clearInterval: (id) => clearInterval(id),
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
    cleanup: () => {
      for (const id of timers) {
        clearTimeout(id);
        clearInterval(id);
      }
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

const failed = results.filter((r) => !r.ok);
console.log(`\nExt/docs fault tests: ${results.length - failed.length} passed, ${failed.length} failed`);
process.exit(failed.length === 0 ? 0 : 1);
