// Multi-Provider Map Runtime & Open Provider SDK for Genshin-Helper (MAIN world).
// Runs on non-HoYoLAB supported maps (Kongying Tavern v3, AppSample, and any
// adapter registered via window.__GH_REGISTER_MAP_PROVIDER__).
// The official maps (HoYoLAB and Miyoushe) are handled by page_main.js.
(function () {
  'use strict';

  const hostLower = String(window.location.hostname || '').toLowerCase();
  if ((hostLower.includes('hoyolab.com') || hostLower === 'act.mihoyo.com') && window.location.pathname.includes('/interactive-map/')) {
    return;
  }

  // Idempotent hot-reload guard
  if (typeof window.__gh_provider_teardown === 'function') {
    try { window.__gh_provider_teardown(); } catch (e) {}
  }

  const CT = window.GHCoordTransform;
  const GH_TAB_ID = `gh_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 8)}`;
  const SCRIPT_VERSION = '5.17.0';
  const SCRIPT_BUILD = 'multi-provider-v7';

  // =========================================================================
  // 1. Open Provider Registry & Built-in Tier 1 Adapters
  // =========================================================================

  const registeredAdapters = new Map();

  function registerProviderAdapter(adapter) {
    if (!adapter || typeof adapter.id !== 'string' || typeof adapter.matchesLocation !== 'function') {
      return false;
    }
    registeredAdapters.set(adapter.id.toLowerCase(), adapter);
    return true;
  }

  window.__GH_REGISTER_MAP_PROVIDER__ = registerProviderAdapter;
  window.__GH_MAP_PROVIDERS__ = registeredAdapters;

  // --- Built-in Adapter A: Kongying Tavern v3 (https://v3.yuanshen.site/) ---
  const KONGYING_AREA_CODE_TO_MAP_ID = {
    'A:DQ:YUANXIAGONG': 7,
    'A:DQ:SANJIE': 7,
    'A:LY:CENGYAN_UG': 9,
    'A:FD:ANCIENT_SEA': 34,
    'A:NT:NATA4': 36,
    'A:MD:SHENDIAN': 37,
    'A:NDKL:SY': 40
  };

  const KONGYING_MAP_ID_TO_NAME_HINT = {
    2: ['蒙德', '璃月', '稻妻', '须弥', '枫丹', '纳塔', '挪德卡莱', '至冬'],
    7: ['渊下宫'],
    9: ['地下矿区'],
    34: ['旧日之海'],
    36: ['远古圣山'],
    37: ['空之神殿'],
    40: ['霜月']
  };

  const KONGYING_LANDMARK_RE = /^(传送锚点|七天神像|秘境|征讨领域|浪船锚点|奖励秘境)$/;

  function kongyingReadMarkedSet() {
    try {
      const raw = localStorage.getItem('marked_layers');
      if (!raw) return new Set();
      const arr = JSON.parse(raw);
      return new Set(Array.isArray(arr) ? arr.map((x) => String(x)) : []);
    } catch (e) {
      return new Set();
    }
  }

  function kongyingWriteMarkedSet(idSet) {
    try {
      const nums = Array.from(idSet).map((s) => {
        const n = Number(s);
        return Number.isFinite(n) ? n : s;
      });
      localStorage.setItem('marked_layers', JSON.stringify(nums));
      return true;
    } catch (e) {
      return false;
    }
  }

  function kongyingEachMarkerLayer(map, fn) {
    if (!map || !map._layers) return;
    const seen = new Set();
    const visit = (layer) => {
      if (!layer || seen.has(layer)) return;
      seen.add(layer);
      if (layer.options && layer.options.data && layer.options.data.id !== undefined) {
        fn(layer);
        return;
      }
      if (typeof layer.getLayers === 'function') {
        try {
          for (const child of layer.getLayers()) visit(child);
        } catch (e) {}
      } else if (typeof layer.eachLayer === 'function') {
        try {
          layer.eachLayer((child) => visit(child));
        } catch (e) {}
      }
    };
    for (const l of Object.values(map._layers)) visit(l);
  }

  function hashStringSet(iter) {
    let count = 0;
    let xorAcc = 0;
    let sumAcc = 0;
    if (iter) {
      for (const item of iter) {
        const s = String(item);
        let h = 0x811c9dc5;
        for (let i = 0; i < s.length; i++) {
          h ^= s.charCodeAt(i);
          h = Math.imul(h, 0x01000193) >>> 0;
        }
        xorAcc = (xorAcc ^ h) >>> 0;
        sumAcc = (sumAcc + h) >>> 0;
        count += 1;
      }
    }
    return `${count}:${xorAcc.toString(16)}:${sumAcc.toString(16)}`;
  }

  const kongyingObservedMapById = new Map();

  function kongyingRecordObservedLayers(ctx, mapId) {
    if (!ctx || !ctx.map || !Number.isInteger(mapId) || mapId <= 0) return;
    kongyingEachMarkerLayer(ctx.map, (layer) => {
      const d = layer.options && layer.options.data;
      if (d && d.id !== undefined && d.id !== null) {
        kongyingObservedMapById.set(String(d.id), mapId);
      }
    });
  }

  function kongyingResolveStoreCatalogMapIds(ctx) {
    const store = ctx && ctx.mainStore;
    if (!store || typeof store !== 'object') return null;
    const rawList = Array.isArray(store.marker_list)
      ? store.marker_list
      : (Array.isArray(store.markerList)
          ? store.markerList
          : (Array.isArray(store.all_markers) ? store.all_markers : null));
    if (!rawList || rawList.length === 0) return null;
    if (
      ctx._ghKyCatalogCacheSrc === rawList &&
      ctx._ghKyCatalogCacheLen === rawList.length &&
      ctx._ghKyCatalogCache instanceof Map
    ) {
      return ctx._ghKyCatalogCache;
    }
    const areaIdToMapId = new Map();
    if (Array.isArray(store.area_list)) {
      for (const a of store.area_list) {
        if (!a || a.id === undefined || a.id === null) continue;
        const code = typeof a.code === 'string' ? a.code.trim() : '';
        const mid = (code && KONGYING_AREA_CODE_TO_MAP_ID[code]) ? KONGYING_AREA_CODE_TO_MAP_ID[code] : 2;
        areaIdToMapId.set(Number(a.id), mid);
      }
    }
    const byId = new Map();
    for (let i = 0; i < rawList.length; i++) {
      const m = rawList[i];
      if (!m || m.id === undefined || m.id === null) continue;
      let mid = null;
      const directMapId = Number(m.mapId ?? m.map_id);
      if (Number.isInteger(directMapId) && directMapId > 0) {
        mid = directMapId;
      } else if (typeof m.areaCode === 'string' && m.areaCode.trim()) {
        mid = KONGYING_AREA_CODE_TO_MAP_ID[m.areaCode.trim()] || 2;
      } else if (m.areaId !== undefined || m.area_id !== undefined) {
        const aid = Number(m.areaId ?? m.area_id);
        if (areaIdToMapId.has(aid)) mid = areaIdToMapId.get(aid);
      }
      if (mid !== null) {
        byId.set(String(m.id), mid);
      }
    }
    ctx._ghKyCatalogCacheSrc = rawList;
    ctx._ghKyCatalogCacheLen = rawList.length;
    ctx._ghKyCatalogCache = byId;
    return byId.size > 0 ? byId : null;
  }

  const KongyingV3Adapter = {
    id: 'kongying',
    name: 'Kongying Tavern',
    capabilities: {
      markInGuest: true,
      layeredFloors: 'toggle',
      compactUi: true,
      pinGuideInline: true
    },
    matchesLocation(loc) {
      const h = String((loc && loc.hostname) || '').toLowerCase();
      return h === 'v3.yuanshen.site' || h === 'yuanshen.site';
    },
    findContext() {
      const qapp = document.querySelector('#q-app');
      const router = qapp && qapp.__vue_app__ && qapp.__vue_app__.config &&
        qapp.__vue_app__.config.globalProperties && qapp.__vue_app__.config.globalProperties.$router;
      const matched = router && router.currentRoute && router.currentRoute.value && router.currentRoute.value.matched;
      let vm = null;
      if (Array.isArray(matched)) {
        for (const r of matched) {
          const def = r && r.instances && r.instances.default;
          if (def && (def.map_tiles || def.BXGroup || def.mainStore)) {
            vm = def;
            break;
          }
        }
      }
      if (!vm) return null;
      const map = (vm.map_tiles && vm.map_tiles._map) ||
        (vm.BXGroup && vm.BXGroup._map) ||
        (vm.teleport_group && vm.teleport_group._map) || null;
      if (!map || typeof map.setView !== 'function') return null;
      return { vm, map, mainStore: vm.mainStore || null, providerId: 'kongying' };
    },
    isAlive(ctx) {
      return Boolean(ctx && ctx.map && ctx.map._container && ctx.map._container.isConnected);
    },
    getCurrentMapId(ctx) {
      const child = ctx && ctx.mainStore && ctx.mainStore.selected_child_area;
      const code = child && typeof child.code === 'string' ? child.code.trim() : '';
      if (code && KONGYING_AREA_CODE_TO_MAP_ID[code]) {
        return KONGYING_AREA_CODE_TO_MAP_ID[code];
      }
      return 2;
    },
    switchMap(ctx, targetMapId) {
      const cur = this.getCurrentMapId(ctx);
      if (cur === Number(targetMapId)) return true;
      const hints = KONGYING_MAP_ID_TO_NAME_HINT[Number(targetMapId)];
      if (!hints || !ctx || !ctx.mainStore || !Array.isArray(ctx.mainStore.area_list)) return false;
      const targetArea = ctx.mainStore.area_list.find((a) =>
        a && typeof a.name === 'string' && hints.some((h) => a.name.includes(h))
      );
      if (!targetArea) return false;
      try {
        ctx.mainStore.selected_child_area = targetArea;
        return true;
      } catch (e) {
        return false;
      }
    },
    ratioToZoom(ctx, zoomRatio) {
      const minZ = typeof ctx.map.getMinZoom === 'function' ? ctx.map.getMinZoom() : -4;
      const maxZ = typeof ctx.map.getMaxZoom === 'function' ? ctx.map.getMaxZoom() : 2;
      // Avoid -4 where maxBounds clamps map center on wide screens
      const floorZ = Math.max(minZ, -2.5);
      const t = Number.isFinite(zoomRatio) ? Math.max(0, Math.min(1, zoomRatio)) : 0.45;
      return Math.max(floorZ, Math.min(maxZ, floorZ + (maxZ - floorZ) * t));
    },
    collectCalibrationAnchors(ctx) {
      const anchors = [];
      kongyingEachMarkerLayer(ctx.map, (layer) => {
        const d = layer.options && layer.options.data;
        if (!d || typeof d.position !== 'string') return;
        const title = String(d.markerTitle || '').trim();
        const isTp = Boolean(layer.options && layer.options.icon && layer.options.icon.options && layer.options.icon.options.teleport) ||
          KONGYING_LANDMARK_RE.test(title);
        if (!isTp) return;
        const parts = d.position.split(',');
        const x = Number(parts[0]);
        const y = Number(parts[1]);
        if (!Number.isFinite(x) || !Number.isFinite(y)) return;
        anchors.push({
          x,
          y,
          is_statue: title.includes('七天神像'),
          category: title
        });
      });
      return anchors;
    },
    getFilterSignature(ctx) {
      const sel = (ctx.mainStore && Array.isArray(ctx.mainStore.selected_item_list))
        ? ctx.mainStore.selected_item_list.map((i) => i && i.id).filter((id) => id !== undefined).sort((a, b) => a - b).join(',')
        : '';
      const ug = ctx.vm && ctx.vm.underground_opacity ? 1 : 0;
      return `ky:${this.getCurrentMapId(ctx)}:${sel}:${ug}`;
    },
    getMarkedSignature() {
      try {
        const raw = localStorage.getItem('marked_layers');
        return (!raw || raw === '[]') ? '' : raw;
      } catch (e) {
        return '';
      }
    },
    getActiveCategories(ctx) {
      const list = (ctx && ctx.mainStore && Array.isArray(ctx.mainStore.selected_item_list))
        ? ctx.mainStore.selected_item_list
        : [];
      const out = [];
      const seen = new Set();
      for (const it of list) {
        if (!it || typeof it !== 'object') continue;
        const name = String(it.name || '').trim();
        if (!name || KONGYING_LANDMARK_RE.test(name)) continue;
        const key = `cat:${name.toLowerCase()}`;
        if (seen.has(key)) continue;
        seen.add(key);
        let icon = typeof it.iconUrl === 'string' ? it.iconUrl.trim() : '';
        if (icon.startsWith('/') && window.location && window.location.origin) {
          icon = `${window.location.origin}${icon}`;
        }
        out.push({ key, name, icon: icon.startsWith('https://') ? icon : '' });
      }
      return out;
    },
    collectVisiblePins(ctx, tf) {
      const mapId = this.getCurrentMapId(ctx);
      const markedSet = kongyingReadMarkedSet();
      const pins = [];
      const seenIds = new Set();
      kongyingEachMarkerLayer(ctx.map, (layer) => {
        const d = layer.options && layer.options.data;
        if (!d || d.id === undefined) return;
        const rawId = String(d.id);
        kongyingObservedMapById.set(rawId, mapId);
        if (seenIds.has(rawId)) return;
        const title = String(d.markerTitle || '').trim();
        const isLandmark = Boolean(layer.options && layer.options.icon && layer.options.icon.options && layer.options.icon.options.teleport) ||
          KONGYING_LANDMARK_RE.test(title);
        if (isLandmark) return;
        let lat = NaN;
        let lng = NaN;
        if (typeof layer.getLatLng === 'function') {
          const ll = layer.getLatLng();
          if (ll) { lat = Number(ll.lat); lng = Number(ll.lng); }
        }
        if ((!Number.isFinite(lat) || !Number.isFinite(lng)) && typeof d.position === 'string') {
          const parts = d.position.split(',');
          lat = Number(parts[0]);
          lng = Number(parts[1]);
        }
        if (!Number.isFinite(lat) || !Number.isFinite(lng)) return;
        const canon = CT.leafletToCanonical(tf, lat, lng);
        if (!canon) return;
        seenIds.add(rawId);
        let extra = d.extra;
        if (typeof extra === 'string') {
          try { extra = JSON.parse(extra); } catch (e) { extra = {}; }
        }
        const isUg = Boolean((extra && extra.underground && extra.underground.is_underground) || Number(d.hiddenFlag) === 2);
        const rawImg = typeof d.picture === 'string' ? d.picture.trim() : '';
        const rawVideo = typeof d.videoPath === 'string' ? d.videoPath.trim() : '';
        const icoOpts = (layer.options && layer.options.icon && layer.options.icon.options)
          ? layer.options.icon.options
          : null;
        let rawIconUrl = (icoOpts && typeof icoOpts.iconUrl === 'string') ? icoOpts.iconUrl.trim() : '';
        if (!rawIconUrl && icoOpts && typeof icoOpts.html === 'string') {
          const imgMatch = icoOpts.html.match(/<img[^>]+src=["']([^"']+)["']/i);
          if (imgMatch && imgMatch[1]) rawIconUrl = String(imgMatch[1]).trim();
        }
        if (rawIconUrl.startsWith('/') && window.location && window.location.origin) {
          rawIconUrl = `${window.location.origin}${rawIconUrl}`;
        }
        pins.push({
          id: `kongying:${rawId}`,
          rawId,
          map_id: mapId,
          lat: canon.lat,
          lng: canon.lng,
          name: title || `Pin ${rawId}`,
          category: title,
          icon_url: rawIconUrl.startsWith('https://') ? rawIconUrl : '',
          is_underground: isUg,
          floor_id: null,
          floor_name: isUg ? 'B1' : '',
          description: typeof d.content === 'string' ? d.content.trim() : '',
          image_url: rawImg.startsWith('https://') ? rawImg : '',
          video_url: rawVideo.startsWith('https://') ? rawVideo : '',
          marked: markedSet.has(rawId)
        });
      });
      return pins;
    },
    closeNativeRoute(_ctx) {
      return false;
    },
    getMarkedRawIds() {
      return kongyingReadMarkedSet();
    },
    subscribe(ctx, onChange) {
      if (!ctx || typeof onChange !== 'function') return null;
      const getAreaCode = () => {
        const child = ctx.mainStore && ctx.mainStore.selected_child_area;
        return child && typeof child.code === 'string' ? child.code.trim() : '';
      };
      const getItemsSig = () => {
        const list = ctx.mainStore && Array.isArray(ctx.mainStore.selected_item_list)
          ? ctx.mainStore.selected_item_list
          : [];
        return list.map((i) => i && i.id).filter((id) => id !== undefined).sort((a, b) => a - b).join(',');
      };
      const getMarkedSig = () => {
        try {
          const raw = localStorage.getItem('marked_layers');
          return (!raw || raw === '[]') ? '' : raw;
        } catch (e) {
          return '';
        }
      };
      const getUg = () => (ctx.vm && ctx.vm.underground_opacity ? 1 : 0);

      let prevArea = getAreaCode();
      let prevItems = getItemsSig();
      let prevMarked = getMarkedSig();
      let prevUg = getUg();

      const checkDiff = () => {
        const area = getAreaCode();
        const items = getItemsSig();
        const marked = getMarkedSig();
        const ug = getUg();
        const mapChanged = area !== prevArea;
        const foundChanged = marked !== prevMarked;
        const filterChanged = items !== prevItems || mapChanged || ug !== prevUg;
        if (filterChanged || foundChanged) {
          prevArea = area;
          prevItems = items;
          prevMarked = marked;
          prevUg = ug;
          onChange({ filterChanged, mapChanged, routeChanged: false, foundChanged, authChanged: false });
        }
      };

      ctx._ghKongyingCheckDiff = checkDiff;
      let piniaUnsub = null;
      if (ctx.mainStore && typeof ctx.mainStore.$subscribe === 'function') {
        try {
          piniaUnsub = ctx.mainStore.$subscribe(() => checkDiff());
        } catch (e) {}
      }
      const onStorage = (ev) => {
        if (!ev || ev.key === 'marked_layers' || ev.key === null) {
          checkDiff();
        }
      };
      let clickTimer = null;
      const onDocClick = () => {
        if (clickTimer) clearTimeout(clickTimer);
        clickTimer = setTimeout(() => {
          clickTimer = null;
          checkDiff();
        }, 100);
      };
      const pollTimer = setInterval(checkDiff, 1000);
      window.addEventListener('storage', onStorage);
      document.addEventListener('click', onDocClick, true);
      return () => {
        window.removeEventListener('storage', onStorage);
        document.removeEventListener('click', onDocClick, true);
        if (clickTimer) {
          clearTimeout(clickTimer);
          clickTimer = null;
        }
        clearInterval(pollTimer);
        if (ctx._ghKongyingCheckDiff === checkDiff) {
          delete ctx._ghKongyingCheckDiff;
        }
        if (typeof piniaUnsub === 'function') {
          try { piniaUnsub(); } catch (e) {}
        }
      };
    },
    async markPin(ctx, rawId, action) {
      const targetId = String(rawId || '').trim();
      if (!targetId) return { ok: false, error: 'Missing pin id' };
      const wantMarked = action !== 'unmark';
      const markedSet = kongyingReadMarkedSet();
      const currentlyMarked = markedSet.has(targetId);
      if (currentlyMarked === wantMarked) {
        return { ok: true, already: true };
      }
      if (wantMarked) {
        markedSet.add(targetId);
      } else {
        markedSet.delete(targetId);
      }
      if (!kongyingWriteMarkedSet(markedSet)) {
        return { ok: false, error: 'Failed to persist marked_layers' };
      }
      try {
        if (ctx.vm && typeof ctx.vm.refresh_layergroup === 'function') {
          ctx.vm.refresh_layergroup();
        }
      } catch (e) {}
      if (ctx && typeof ctx._ghKongyingCheckDiff === 'function') {
        try { ctx._ghKongyingCheckDiff(); } catch (e) {}
      }
      return { ok: true };
    },
    setFloor(ctx, req) {
      try {
        const wantUnderground = !(req && req.isSurface);
        if (!ctx || !ctx.vm || !ctx.vm.underground_show) {
          return { ok: false, supported: false, reason: 'underground_unavailable' };
        }
        if (Boolean(ctx.vm.underground_opacity) !== wantUnderground && typeof ctx.vm.underground_opacity_switch === 'function') {
          ctx.vm.underground_opacity_switch();
        }
        return { ok: true, mode: wantUnderground ? 'underground' : 'surface', granularity: 'toggle' };
      } catch (e) {
        return { ok: false, error: e && e.message ? e.message : 'setFloor failed' };
      }
    },
    syncUnderground(ctx, isUnderground) {
      this.setFloor(ctx, { isSurface: !isUnderground });
    },
    focusPin(ctx, rawId, ll) {
      const wantId = String(rawId || '').trim();
      let targetLayer = null;
      let bestDist = Infinity;
      kongyingEachMarkerLayer(ctx.map, (layer) => {
        const d = layer.options && layer.options.data;
        if (!d || d.id === undefined) return;
        if (wantId && String(d.id) === wantId) {
          targetLayer = layer;
          bestDist = -1;
          return;
        }
        if (!wantId && bestDist >= 0 && ll && typeof layer.getLatLng === 'function') {
          const lll = layer.getLatLng();
          if (lll && Number.isFinite(lll.lat) && Number.isFinite(lll.lng)) {
            const dist = Math.hypot(lll.lat - ll[0], lll.lng - ll[1]);
            if (dist < bestDist) {
              bestDist = dist;
              targetLayer = layer;
            }
          }
        }
      });
      if (!targetLayer) return { ok: false };
      const layerLatLng = typeof targetLayer.getLatLng === 'function'
        ? targetLayer.getLatLng()
        : (ll ? { lat: ll[0], lng: ll[1] } : null);
      if (typeof targetLayer.fire === 'function') {
        try {
          targetLayer.fire('click', { target: targetLayer, latlng: layerLatLng });
        } catch (e) {}
      }
      const opened = Boolean(ctx.vm && ctx.vm.handle_layer && ctx.vm.handle_layer.target === targetLayer);
      if (!opened) {
        if (ctx.vm && typeof ctx.vm.popup_callback === 'function') {
          try {
            ctx.vm.popup_callback({ target: targetLayer, latlng: layerLatLng });
          } catch (e) {}
        } else if (typeof targetLayer.openPopup === 'function') {
          try {
            targetLayer.openPopup();
          } catch (e) {}
        }
      }
      return { ok: true, layer: targetLayer };
    },
    getOpenPopupPin(ctx, tf) {
      const popupEl = document.querySelector('#popup_window');
      if (!popupEl || popupEl.style.display === 'none' || !popupEl.offsetParent) return null;
      const layer = ctx.vm && ctx.vm.handle_layer && ctx.vm.handle_layer.target;
      const d = layer && layer.options && layer.options.data;
      if (!d || d.id === undefined) return null;
      const rawId = String(d.id);
      const ll = typeof layer.getLatLng === 'function' ? layer.getLatLng() : null;
      if (!ll) return null;
      const canon = CT.leafletToCanonical(tf, ll.lat, ll.lng);
      if (!canon) return null;
      let extra = d.extra;
      if (typeof extra === 'string') {
        try { extra = JSON.parse(extra); } catch (e) { extra = {}; }
      }
      const isUg = Boolean((extra && extra.underground && extra.underground.is_underground) || Number(d.hiddenFlag) === 2);
      return {
        container: popupEl,
        anchorEl: popupEl.querySelector('.toggle_btn') || popupEl.querySelector('.content') || popupEl,
        pin: {
          id: `kongying:${rawId}`,
          map_id: this.getCurrentMapId(ctx),
          lat: canon.lat,
          lng: canon.lng,
          name: String(d.markerTitle || `Pin ${rawId}`),
          category: String(d.markerTitle || ''),
          description: typeof d.content === 'string' ? d.content.trim() : '',
          image_url: typeof d.picture === 'string' && d.picture.startsWith('https://') ? d.picture.trim() : '',
          video_url: typeof d.videoPath === 'string' && d.videoPath.trim().startsWith('https://') ? d.videoPath.trim() : '',
          is_underground: isUg,
          floor_id: null,
          floor_name: isUg ? 'B1' : ''
        }
      };
    },
    compactCss: [
      'body.gh-compact-ui .extra_btn { opacity: 0.25; transition: opacity 0.2s; }',
      'body.gh-compact-ui .extra_btn:hover { opacity: 1; }',
      'body.gh-compact-ui footer.footer { display: none !important; }'
    ].join('\n'),
    getPinReticleMetrics(ctx, target, tf) {
      const fullId = target && target.id !== undefined ? String(target.id) : '';
      const rawId = fullId.startsWith('kongying:') ? fullId.slice('kongying:'.length) : fullId;
      let targetLayer = null;
      if (rawId && ctx && ctx.map) {
        kongyingEachMarkerLayer(ctx.map, (layer) => {
          if (targetLayer) return;
          const d = layer.options && layer.options.data;
          if (d && d.id !== undefined && String(d.id) === rawId) {
            targetLayer = layer;
          }
        });
      }
      let latLng = null;
      let boxSize = 44;
      let offsetX = 0;
      let offsetY = -18;
      if (targetLayer) {
        if (typeof targetLayer.getLatLng === 'function') {
          const lll = targetLayer.getLatLng();
          if (lll && Number.isFinite(lll.lat) && Number.isFinite(lll.lng)) {
            latLng = [Number(lll.lat), Number(lll.lng)];
          }
        }
        const io = targetLayer.options && targetLayer.options.icon && targetLayer.options.icon.options;
        if (io && Array.isArray(io.iconSize) && io.iconSize.length >= 2) {
          const w = Number(io.iconSize[0]);
          const h = Number(io.iconSize[1]);
          if (Number.isFinite(w) && Number.isFinite(h) && w > 0 && h > 0) {
            boxSize = Math.max(36, Math.min(56, Math.round(Math.max(w, h) + 12)));
            if (Array.isArray(io.iconAnchor) && io.iconAnchor.length >= 2) {
              const ax = Number(io.iconAnchor[0]);
              const ay = Number(io.iconAnchor[1]);
              if (Number.isFinite(ax) && Number.isFinite(ay)) {
                offsetX = Math.round(w / 2 - ax);
                offsetY = Math.round(h / 2 - ay);
              }
            }
          }
        }
      }
      if (!latLng && tf && target) {
        latLng = CT.canonicalToLeaflet(tf, Number(target.lat), Number(target.lng));
      }
      return { latLng, boxSize, offsetX, offsetY };
    }
  };

  // --- Built-in Adapter B: AppSample (https://genshin-impact-map.appsample.com/) ---
  const APPSAMPLE_KEY_TO_MAP_ID = {
    'teyvat': 2,
    'enkanomiya': 7,
    'chasm': 9,
    'sea-of-bygone-eras': 34,
    'ancient_sacred_mountain': 36,
    'temple_of_space': 37,
    'frost_moon': 40
  };
  const APPSAMPLE_MAP_ID_TO_PATH = {
    2: '/',
    7: '/enkanomiya/',
    9: '/chasm/',
    34: '/sea-of-bygone-eras/',
    36: '/ancient_sacred_mountain/',
    37: '/temple_of_space/',
    40: '/frost_moon/'
  };
  const APPSAMPLE_LANDMARK_TYPES = new Set(['o2', 'o3', 'o154', 'entrance', 'route', 'community-route']);
  const APPSAMPLE_TELEPORT_TYPES = new Set(['o2', 'o3', 'o154']);
  const APPSAMPLE_SECTION_COLORS = ['#fde047', '#fb923c', '#4ade80', '#f472b6', '#38bdf8', '#c084fc', '#2dd4bf', '#f87171'];
  const APPSAMPLE_LANG_PREFIX_RE = /^\/(zh|ko|ja|ru|pt|es|id|fr|de)(?:\/|$)/i;

  // Mirrors the AppSample page: comments (and with them the summary and screenshots) show for
  // markers whose level reaches config.rules.commentMinLevel while the comments feature is on.
  function appsampleHasCommunityGuide(ctx, m) {
    const cfg = (ctx && ctx.catalog && ctx.catalog.config) || {};
    if (cfg.features && cfg.features.comments === false) return false;
    const rules = cfg.rules || {};
    const minLevel = Number.isFinite(Number(rules.commentMinLevel)) ? Number(rules.commentMinLevel) : 4;
    const level = Number(m && m.level);
    return Number.isFinite(level) && level >= minLevel;
  }

  function appsampleFindMarkerById(ctx, targetId) {
    const idStr = String(targetId || '').trim();
    if (!idStr || !ctx || !ctx.catalog) return null;
    if (typeof ctx.catalog.get === 'function') {
      const hit = ctx.catalog.get(idStr);
      if (hit) return hit;
    }
    if (Array.isArray(ctx.catalog.allMarkers)) {
      const hit = ctx.catalog.allMarkers.find((it) => it && String(it.id) === idStr);
      if (hit) return hit;
    }
    if (Array.isArray(ctx.catalog.officialMarkers)) {
      const hit = ctx.catalog.officialMarkers.find((it) => it && String(it.id) === idStr);
      if (hit) return hit;
    }
    return null;
  }

  // Mirrors the AppSample page: progress marking is only available when features.progress is
  // enabled and marker.level reaches config.rules.progressMinLevel (5 on live AppSample).
  function appsampleCanMarkFound(ctx, m) {
    if (!m || typeof m !== 'object') return false;
    if (ctx && ctx.progress && typeof ctx.progress.canMarkFound === 'function') {
      try {
        return Boolean(ctx.progress.canMarkFound(m));
      } catch (e) {}
    }
    const cfg = (ctx && ctx.data && ctx.data.config) || (ctx && ctx.catalog && ctx.catalog.config) || {};
    if (cfg.features && cfg.features.progress === false) return false;
    const rules = cfg.rules || {};
    const minLevel = Number.isFinite(Number(rules.progressMinLevel)) ? Number(rules.progressMinLevel) : 5;
    const level = Number(m.level);
    return Number.isFinite(level) && level >= minLevel;
  }

  function appsampleParseLabelId(typeCode) {
    if (typeof typeCode !== 'string') return null;
    const m = typeCode.trim().match(/^o(\d+)$/i);
    return m ? Number(m[1]) : null;
  }

  function appsampleCategoryLabel(ctx, typeCode) {
    try {
      const msg = ctx.data && ctx.data.messages;
      if (msg && msg.markers && msg.markers[typeCode]) {
        return String(msg.markers[typeCode]);
      }
      const cfg = ctx.catalog && ctx.catalog.config;
      const types = cfg && (cfg.types || cfg.categories);
      if (types && types[typeCode] && types[typeCode].name) return String(types[typeCode].name);
    } catch (e) {}
    return String(typeCode || '');
  }

  function appsampleGetOverlays(ctx) {
    try {
      const curMap = ctx && ctx.appCtx && ctx.appCtx.mapSync && ctx.appCtx.mapSync.deps &&
        typeof ctx.appCtx.mapSync.deps.currentMap === 'function'
        ? ctx.appCtx.mapSync.deps.currentMap()
        : null;
      if (curMap && Array.isArray(curMap.overlays)) return curMap.overlays;
      if (ctx && ctx.adapter && ctx.adapter.overlays instanceof Map) {
        return Array.from(ctx.adapter.overlays.values());
      }
    } catch (e) {}
    return [];
  }

  function appsampleResolveOverlayTarget(ctx, req) {
    const rawPinId = req && req.rawPinId ? String(req.rawPinId).trim() : '';
    if (rawPinId && ctx && ctx.catalog && typeof ctx.catalog.get === 'function') {
      const m = ctx.catalog.get(rawPinId);
      if (m && m.layer && Number(m.layer.floorId) > 0) {
        const fid = Number(m.layer.floorId);
        const gid = Number(m.layer.groupId || 0);
        if (gid > 0) return { groupId: gid, floorId: fid };
      }
    }

    const overlays = appsampleGetOverlays(ctx);
    const wantFloorId = req && req.floorId !== undefined && req.floorId !== null ? Number(req.floorId) : 0;
    const wantGroupId = req && req.groupId !== undefined && req.groupId !== null ? Number(req.groupId) : 0;
    if (Number.isFinite(wantFloorId) && wantFloorId > 0) {
      const ovMatch = (wantGroupId > 0
        ? overlays.find((ov) => ov && Number(ov.id) === wantFloorId && Number(ov.groupId) === wantGroupId)
        : null) || overlays.find((ov) => ov && Number(ov.id) === wantFloorId);
      if (ovMatch && Number(ovMatch.groupId) > 0) {
        return { groupId: Number(ovMatch.groupId), floorId: wantFloorId };
      }
      const all = (ctx && ctx.catalog && (ctx.catalog.allMarkers || ctx.catalog.officialMarkers)) || [];
      for (const m of all) {
        if (m && m.layer && Number(m.layer.floorId) === wantFloorId && Number(m.layer.groupId) > 0) {
          return { groupId: Number(m.layer.groupId), floorId: wantFloorId };
        }
      }
      if (Number.isFinite(wantGroupId) && wantGroupId > 0) {
        return { groupId: wantGroupId, floorId: wantFloorId };
      }
    }

    const pt = req && req.providerPoint;
    if (pt && Number.isFinite(pt.x) && Number.isFinite(pt.y)) {
      const floorHint = req && req.floorName ? String(req.floorName).trim().toLowerCase() : '';
      let fallbackMatch = null;
      for (const ov of overlays) {
        if (!ov || !ov.bounds) continue;
        const b = ov.bounds;
        if (pt.x >= b.west && pt.x <= b.east && pt.y >= b.south && pt.y <= b.north) {
          const oid = Number(ov.id);
          const gid = Number(ov.groupId);
          if (oid > 0 && gid > 0) {
            if (floorHint && String(ov.name || '').trim().toLowerCase() === floorHint) {
              return { groupId: gid, floorId: oid };
            }
            if (!fallbackMatch) fallbackMatch = { groupId: gid, floorId: oid };
          }
        }
      }
      if (fallbackMatch) return fallbackMatch;
    }
    return null;
  }

  function appsampleFindCatalogMarkerAt(ctx, mapId, pos) {
    if (!ctx || !ctx.catalog || !pos) return null;
    const px = Number(pos.x);
    const py = Number(pos.y);
    if (!Number.isFinite(px) || !Number.isFinite(py)) return null;
    const pool = ctx.catalog.officialMarkers || ctx.catalog.allMarkers || [];
    let best = null;
    let bestDist = 1e-4;
    for (const m of pool) {
      if (!m || m.id === undefined || !m.position) continue;
      if (m.mapId !== undefined && Number(m.mapId) !== Number(mapId)) continue;
      const mx = Number(m.position.x);
      const my = Number(m.position.y);
      if (!Number.isFinite(mx) || !Number.isFinite(my)) continue;
      const d = Math.hypot(mx - px, my - py);
      if (d < bestDist) {
        bestDist = d;
        best = m;
      }
    }
    return best;
  }

  function appsampleResolveRouteRecord(ctx, routeId) {
    const rid = String(routeId || '').trim();
    if (!rid || !ctx) return null;
    try {
      if (ctx.appCtx && ctx.appCtx.userMarkers && typeof ctx.appCtx.userMarkers.get === 'function') {
        const entry = ctx.appCtx.userMarkers.get(rid);
        const rec = entry && (entry.marker || entry);
        if (rec && rec.type === 'route') return rec;
      }
    } catch (e) {}
    try {
      const st = ctx.store && typeof ctx.store.getState === 'function' ? ctx.store.getState() : {};
      for (const list of [st.community, st.mine]) {
        if (!Array.isArray(list)) continue;
        const found = list.find((r) => r && String(r.id) === rid && r.type === 'route');
        if (found) return found;
      }
    } catch (e) {}
    return null;
  }

  function buildAppSampleRouteDocument(ctx, rec, tf, curMapId) {
    if (!ctx || !rec || !tf) return null;
    const routeId = String(rec.id || '').trim();
    const mapId = Number(rec.mapId || curMapId || 2);
    if (!routeId || !Number.isFinite(mapId)) return null;

    const rawPts = (rec.props && Array.isArray(rec.props.points)) ? rec.props.points : [];
    const orderedRaw = [];
    const firstPt = rawPts[0];
    if (rec.position && Number.isFinite(Number(rec.position.x)) && Number.isFinite(Number(rec.position.y))) {
      const sx = Number(rec.position.x);
      const sy = Number(rec.position.y);
      const startMarker = appsampleFindCatalogMarkerAt(ctx, mapId, { x: sx, y: sy });
      if (startMarker) {
        const smId = String(startMarker.id);
        const sameAsFirst = firstPt && firstPt.markerId !== undefined && String(firstPt.markerId) === smId;
        if (!sameAsFirst) {
          orderedRaw.push({
            x: sx,
            y: sy,
            markerId: smId,
            markerType: String(startMarker.type || '')
          });
        }
      } else {
        const fx = firstPt ? Number(firstPt.x) : NaN;
        const fy = firstPt ? Number(firstPt.y) : NaN;
        const distFirst = (Number.isFinite(fx) && Number.isFinite(fy)) ? Math.hypot(fx - sx, fy - sy) : Infinity;
        if (distFirst > 1e-5) {
          orderedRaw.push({ x: sx, y: sy });
        }
      }
    }
    for (const pt of rawPts) {
      if (!pt) continue;
      orderedRaw.push(pt);
    }
    if (orderedRaw.length === 0) return null;

    const st = ctx.store && typeof ctx.store.getState === 'function' ? ctx.store.getState() : {};
    const foundSet = st.found instanceof Set ? st.found : new Set(Array.isArray(st.found) ? st.found : []);
    const markedSet = new Set();
    const routeStopRawSet = new Set();
    const communityMap = new Map();
    const convertedStops = [];

    for (let idx = 0; idx < orderedRaw.length; idx++) {
      const pt = orderedRaw[idx];
      const px = Number(pt.x);
      const py = Number(pt.y);
      if (!Number.isFinite(px) || !Number.isFinite(py)) continue;
      const canon = CT.leafletToCanonical(tf, py, px);
      if (!canon || !Number.isFinite(canon.lat) || !Number.isFinite(canon.lng)) continue;

      const rawId = (pt.markerId !== undefined && pt.markerId !== null && String(pt.markerId).trim() !== '')
        ? String(pt.markerId).trim()
        : '';

      if (rawId) {
        const m = (ctx.catalog && typeof ctx.catalog.get === 'function') ? ctx.catalog.get(rawId) : null;
        const mineMatch = (!m && Array.isArray(st.mine))
          ? st.mine.find((it) => it && String(it.id) === rawId)
          : null;
        const pinMeta = m || mineMatch;
        const typeCode = String(pt.markerType || (pinMeta && pinMeta.type) || '');
        const lid = appsampleParseLabelId(typeCode) || 0;
        const isTeleport = APPSAMPLE_TELEPORT_TYPES.has(typeCode);
        const ugFloor = (pinMeta && pinMeta.layer && typeof pinMeta.layer === 'object' && Number(pinMeta.layer.floorId) > 0)
          ? Number(pinMeta.layer.floorId)
          : 0;
        let imgUrl = '';
        try {
          if (m && ctx.catalog && typeof ctx.catalog.markerImageUrl === 'function') {
            const rawImg = String(ctx.catalog.markerImageUrl(m) || '');
            if (rawImg.startsWith('https://')) imgUrl = rawImg;
          }
        } catch (e) {}
        let iconUrl = '';
        try {
          if (m && ctx.catalog && typeof ctx.catalog.markerIconUrl === 'function') {
            const rawIcon = String(ctx.catalog.markerIconUrl(m) || '').trim();
            if (rawIcon.startsWith('https://')) iconUrl = rawIcon;
          }
        } catch (e) {}
        const catName = appsampleCategoryLabel(ctx, typeCode);
        const fullId = `appsample:${rawId}`;
        if (!isTeleport) {
          routeStopRawSet.add(rawId);
          if (foundSet.has(rawId)) markedSet.add(fullId);
          if (m && appsampleHasCommunityGuide(ctx, m) && typeCode) {
            communityMap.set(fullId, typeCode);
          }
        }
        convertedStops.push({
          id: fullId,
          kind: isTeleport ? 'teleport' : 'collectible',
          lat: canon.lat,
          lng: canon.lng,
          label_id: lid,
          floor_id: ugFloor > 0 ? String(ugFloor) : null,
          floor_name: ugFloor > 0 ? 'B1' : '',
          is_underground: ugFloor > 0,
          name: String((pinMeta && (pinMeta.title || pinMeta.name)) || catName || (isTeleport ? 'Teleport' : `Pin ${rawId}`)),
          note: (pinMeta && typeof pinMeta.description === 'string') ? pinMeta.description.trim() : '',
          img_url: imgUrl,
          video_url: '',
          icon_url: iconUrl
        });
      } else {
        convertedStops.push({
          id: `appsample:route:${routeId}:wp:${idx}`,
          kind: 'waypoint',
          lat: canon.lat,
          lng: canon.lng,
          label_id: 0,
          floor_id: null,
          floor_name: '',
          is_underground: false,
          name: `Waypoint ${idx + 1}`,
          note: '',
          img_url: '',
          video_url: ''
        });
      }
    }

    if (convertedStops.length === 0) return null;

    const rawSections = [];
    let curStops = [];
    let hasNonTeleport = false;
    const pushSection = (stopsList) => {
      if (!stopsList || stopsList.length === 0) return;
      if (!stopsList.some((s) => s.kind === 'collectible')) {
        for (const s of stopsList) {
          if (s.kind === 'waypoint') s.kind = 'collectible';
        }
      }
      const edges = [];
      for (let i = 0; i < stopsList.length - 1; i++) {
        edges.push([i, i + 1]);
      }
      rawSections.push({
        index: rawSections.length,
        name: '',
        color: APPSAMPLE_SECTION_COLORS[rawSections.length % APPSAMPLE_SECTION_COLORS.length],
        stops: stopsList,
        edges
      });
    };

    for (const stop of convertedStops) {
      if (stop.kind === 'teleport') {
        if (hasNonTeleport) {
          pushSection(curStops);
          curStops = [stop];
          hasNonTeleport = false;
        } else if (curStops.length === 0) {
          curStops.push(stop);
        } else {
          curStops[curStops.length - 1] = stop;
        }
      } else {
        if (curStops.length > 0 && curStops[curStops.length - 1].id === stop.id) {
          continue;
        }
        curStops.push(stop);
        hasNonTeleport = true;
      }
    }
    if (curStops.length > 0 && (hasNonTeleport || rawSections.length === 0)) {
      pushSection(curStops);
    }
    if (rawSections.length === 0) return null;

    const communitySources = Array.from(communityMap.entries()).map(([pin_id, type_code]) => ({
      pin_id,
      type_code
    }));

    return {
      doc: {
        format: 'genshin-helper-route',
        version: 1,
        title: String(rec.title || `AppSample Route #${routeId}`).trim(),
        description: String(rec.body || '').trim(),
        map_id: mapId,
        source: {
          provider: 'appsample',
          path_id: routeId,
          share_url: `${window.location.origin}${window.location.pathname}?m=${encodeURIComponent(routeId)}`,
          author: rec.ownerName ? String(rec.ownerName).trim() : undefined
        },
        sections: rawSections
      },
      markedIds: Array.from(markedSet),
      communitySources,
      routeStopRawIds: Array.from(routeStopRawSet)
    };
  }

  const AppSampleAdapter = {
    id: 'appsample',
    name: 'AppSample Map',
    capabilities: {
      markInGuest: false,
      layeredFloors: 'toggle',
      compactUi: true,
      pinGuideInline: true
    },
    matchesLocation(loc) {
      return String((loc && loc.hostname) || '').toLowerCase() === 'genshin-impact-map.appsample.com';
    },
    findContext() {
      const lc = document.querySelector('.leaflet-container');
      if (!lc) return null;
      const fk = Object.keys(lc).find((k) => k.startsWith('__reactFiber$') || k.startsWith('__reactInternalInstance$'));
      if (!fk) return null;
      let node = lc[fk];
      let depth = 0;
      let appCtx = null;
      while (node && depth < 20) {
        const val = node.memoizedProps && node.memoizedProps.value;
        if (val && typeof val === 'object' && val.mapSync && val.store && val.catalog) {
          appCtx = val;
          break;
        }
        node = node.return;
        depth += 1;
      }
      if (!appCtx || !appCtx.mapSync || !appCtx.mapSync.adapter || !appCtx.mapSync.adapter.map) return null;
      return {
        appCtx,
        adapter: appCtx.mapSync.adapter,
        map: appCtx.mapSync.adapter.map,
        store: appCtx.store,
        catalog: appCtx.catalog,
        progress: appCtx.progress,
        data: appCtx.data,
        providerId: 'appsample'
      };
    },
    isAlive(ctx) {
      return Boolean(ctx && ctx.map && ctx.map._container && ctx.map._container.isConnected);
    },
    getCurrentMapId(ctx) {
      try {
        const st = ctx.store && typeof ctx.store.getState === 'function' ? ctx.store.getState() : null;
        const key = (st && st.mapKey) || (ctx.data && ctx.data.mapKey) || '';
        if (key && APPSAMPLE_KEY_TO_MAP_ID[key] !== undefined) {
          return APPSAMPLE_KEY_TO_MAP_ID[key];
        }
      } catch (e) {}
      const path = String(window.location.pathname || '').toLowerCase();
      for (const [slug, mid] of Object.entries(APPSAMPLE_KEY_TO_MAP_ID)) {
        if (slug !== 'teyvat' && path.includes(`/${slug}`)) return mid;
      }
      return 2;
    },
    switchMap(ctx, targetMapId) {
      const cur = this.getCurrentMapId(ctx);
      if (cur === Number(targetMapId)) return true;
      const slugPath = APPSAMPLE_MAP_ID_TO_PATH[Number(targetMapId)];
      if (!slugPath) return false;
      const langMatch = String(window.location.pathname || '').match(APPSAMPLE_LANG_PREFIX_RE);
      const langPrefix = langMatch ? `/${langMatch[1].toLowerCase()}` : '';
      const targetUrl = `${window.location.origin}${langPrefix}${slugPath}`;
      try {
        window.location.assign(targetUrl);
        return true;
      } catch (e) {
        return false;
      }
    },
    ratioToZoom(ctx, zoomRatio) {
      const minZ = typeof ctx.map.getMinZoom === 'function' ? ctx.map.getMinZoom() : 10;
      const maxZ = typeof ctx.map.getMaxZoom === 'function' ? ctx.map.getMaxZoom() : 16;
      const t = Number.isFinite(zoomRatio) ? Math.max(0, Math.min(1, zoomRatio)) : 0.45;
      return Math.max(minZ, Math.min(maxZ, minZ + (maxZ - minZ) * (0.2 + 0.7 * t)));
    },
    collectCalibrationAnchors(ctx, mapId) {
      const all = (ctx.catalog && (ctx.catalog.allMarkers || ctx.catalog.officialMarkers)) || [];
      const out = [];
      for (const m of all) {
        if (!m || Number(m.mapId) !== Number(mapId)) continue;
        if (m.type !== 'o2' && m.type !== 'o3') continue;
        const x = m.position && Number(m.position.x);
        const y = m.position && Number(m.position.y);
        if (!Number.isFinite(x) || !Number.isFinite(y)) continue;
        out.push({ x, y, is_statue: m.type === 'o2', type: m.type });
      }
      return out;
    },
    getFilterSignature(ctx) {
      const st = ctx.store && typeof ctx.store.getState === 'function' ? ctx.store.getState() : {};
      const types = Array.isArray(st.types) ? [...st.types].sort().join(',') : '';
      const sid = Number(st.sid || 0);
      return `as:${this.getCurrentMapId(ctx)}:${types}:${sid}`;
    },
    getMarkedSignature(ctx) {
      const st = ctx && ctx.store && typeof ctx.store.getState === 'function' ? ctx.store.getState() : {};
      const found = st.found instanceof Set ? st.found : (Array.isArray(st.found) ? st.found : null);
      return hashStringSet(found);
    },
    getActiveCategories(ctx) {
      const st = ctx && ctx.store && typeof ctx.store.getState === 'function' ? ctx.store.getState() : {};
      const types = Array.isArray(st.types) ? st.types : [];
      const out = [];
      const seen = new Set();
      for (const rawType of types) {
        const typeCode = String(rawType || '').trim();
        if (!typeCode || APPSAMPLE_LANDMARK_TYPES.has(typeCode)) continue;
        const name = String(appsampleCategoryLabel(ctx, typeCode) || typeCode).trim();
        if (!name) continue;
        const key = `cat:${name.toLowerCase()}`;
        if (seen.has(key)) continue;
        seen.add(key);
        out.push({ key, name, typeCode, icon: '' });
      }
      return out;
    },
    collectVisiblePins(ctx, tf) {
      const mapId = this.getCurrentMapId(ctx);
      const st = ctx.store && typeof ctx.store.getState === 'function' ? ctx.store.getState() : {};
      const activeTypes = new Set(Array.isArray(st.types) ? st.types : []);
      if (activeTypes.size === 0) return [];
      const foundSet = st.found instanceof Set ? st.found : new Set(Array.isArray(st.found) ? st.found : []);
      const sourceList = (Array.isArray(st.markers) && st.markers.length > 0)
        ? st.markers
        : ((ctx.catalog && ctx.catalog.allMarkers) || []);
      const pins = [];
      for (const m of sourceList) {
        if (!m || m.id === undefined) continue;
        if (m.mapId !== undefined && Number(m.mapId) !== mapId) continue;
        const typeCode = String(m.type || '');
        if (!activeTypes.has(typeCode) || APPSAMPLE_LANDMARK_TYPES.has(typeCode)) continue;
        const x = m.position && Number(m.position.x);
        const y = m.position && Number(m.position.y);
        if (!Number.isFinite(x) || !Number.isFinite(y)) continue;
        const canon = CT.leafletToCanonical(tf, y, x);
        if (!canon) continue;
        const rawId = String(m.id);
        const lid = appsampleParseLabelId(typeCode);
        const catName = appsampleCategoryLabel(ctx, typeCode);
        let iconUrl = '';
        try {
          if (ctx.catalog && typeof ctx.catalog.markerIconUrl === 'function') {
            iconUrl = String(ctx.catalog.markerIconUrl(m) || '');
          }
        } catch (e) {}
        // Guide image: AppSample's own rule (m.img and level >= rules.imageMinLevel) lives in
        // catalog.markerImageUrl; ~5.6% of markers have one (game-cdn.appsample.com/gim/item-imgs).
        let imageUrl = '';
        try {
          if (ctx.catalog && typeof ctx.catalog.markerImageUrl === 'function') {
            imageUrl = String(ctx.catalog.markerImageUrl(m) || '');
          }
        } catch (e) {}
        // Community guide: AppSample's popup shows the comments thread (summary + player
        // screenshots) only for markers at or above rules.commentMinLevel; the app fetches it
        // on demand for the target pin, keyed by the marker type (`o17`) and id.
        const communityGuide = appsampleHasCommunityGuide(ctx, m);
        // Underground markers carry layer.{groupId, floorId}. m.level is the marker's zoom level
        // (4..6 on live surface markers), not a floor, so it must not mark a pin underground.
        const ugFloor = (m.layer && typeof m.layer === 'object' && Number(m.layer.floorId) > 0)
          ? Number(m.layer.floorId) : 0;
        pins.push({
          id: `appsample:${rawId}`,
          rawId,
          map_id: mapId,
          lat: canon.lat,
          lng: canon.lng,
          name: String(m.title || m.name || catName || `Pin ${rawId}`),
          category: catName || typeCode,
          label_id: lid,
          icon_url: iconUrl.startsWith('https://') ? iconUrl : '',
          is_underground: ugFloor > 0,
          floor_id: ugFloor > 0 ? String(ugFloor) : null,
          floor_name: ugFloor > 0 ? 'B1' : '',
          description: typeof m.description === 'string' ? m.description.trim() : '',
          image_url: imageUrl.startsWith('https://') ? imageUrl : '',
          type_code: typeCode,
          community_guide: communityGuide,
          markable: appsampleCanMarkFound(ctx, m),
          marked: foundSet.has(rawId)
        });
      }
      return pins;
    },
    getMarkedRawIds(ctx) {
      const st = ctx && ctx.store && typeof ctx.store.getState === 'function' ? ctx.store.getState() : {};
      return st.found instanceof Set ? st.found : new Set(Array.isArray(st.found) ? st.found : []);
    },
    subscribe(ctx, onChange) {
      if (ctx.store && typeof ctx.store.subscribe === 'function') {
        const initSt = typeof ctx.store.getState === 'function' ? (ctx.store.getState() || {}) : {};
        let prevTypes = Array.isArray(initSt.types) ? initSt.types.join(',') : '';
        let prevFound = initSt.found instanceof Set ? initSt.found.size : (Array.isArray(initSt.found) ? initSt.found.length : 0);
        let prevFoundRef = initSt.found;
        let prevUid = (initSt.user && initSt.user.uid) ? String(initSt.user.uid).trim() : '';
        let prevMap = String(initSt.mapKey || '');
        let prevRoute = initSt.shownRouteId !== undefined && initSt.shownRouteId !== null ? String(initSt.shownRouteId) : '';
        let prevCommLen = Array.isArray(initSt.community) ? initSt.community.length : 0;
        let prevMineLen = Array.isArray(initSt.mine) ? initSt.mine.length : 0;
        return ctx.store.subscribe((maybeState) => {
          const state = (maybeState && typeof maybeState === 'object')
            ? maybeState
            : (typeof ctx.store.getState === 'function' ? (ctx.store.getState() || {}) : {});
          const tSig = Array.isArray(state && state.types) ? state.types.join(',') : '';
          const fRef = state ? state.found : undefined;
          const fSize = fRef instanceof Set ? fRef.size : (Array.isArray(fRef) ? fRef.length : 0);
          const uid = (state && state.user && state.user.uid) ? String(state.user.uid).trim() : '';
          const mKey = String((state && state.mapKey) || '');
          const rId = state && state.shownRouteId !== undefined && state.shownRouteId !== null ? String(state.shownRouteId) : '';
          const cLen = Array.isArray(state && state.community) ? state.community.length : 0;
          const mineLen = Array.isArray(state && state.mine) ? state.mine.length : 0;
          const foundChanged = fSize !== prevFound || fRef !== prevFoundRef;
          const authChanged = uid !== prevUid;
          const mapChanged = mKey !== prevMap;
          const filterChanged = tSig !== prevTypes || mapChanged;
          const routeChanged = rId !== prevRoute || (Boolean(rId) && (cLen !== prevCommLen || mineLen !== prevMineLen));
          if (filterChanged || foundChanged || routeChanged || authChanged) {
            prevTypes = tSig;
            prevFound = fSize;
            prevFoundRef = fRef;
            prevUid = uid;
            prevMap = mKey;
            prevRoute = rId;
            prevCommLen = cLen;
            prevMineLen = mineLen;
            onChange({ filterChanged, mapChanged, routeChanged, foundChanged, authChanged });
          }
        });
      }
      return null;
    },
    getActiveNativeRoute(ctx) {
      const st = ctx && ctx.store && typeof ctx.store.getState === 'function' ? ctx.store.getState() : null;
      const shownId = st && st.shownRouteId !== undefined && st.shownRouteId !== null
        ? String(st.shownRouteId).trim()
        : '';
      if (!shownId) return null;
      return {
        routeId: shownId,
        record: appsampleResolveRouteRecord(ctx, shownId)
      };
    },
    closeNativeRoute(ctx) {
      let closed = false;
      try {
        const st = ctx && ctx.store && typeof ctx.store.getState === 'function' ? ctx.store.getState() : null;
        const shownId = st && st.shownRouteId !== undefined && st.shownRouteId !== null
          ? String(st.shownRouteId).trim()
          : '';
        if (shownId && ctx && ctx.store && typeof ctx.store.setState === 'function') {
          const patch = { shownRouteId: null };
          let closePopup = false;
          if (st.selectedId !== undefined && st.selectedId !== null && String(st.selectedId).trim() === shownId) {
            patch.selectedId = null;
            patch.popupOpen = false;
            closePopup = true;
          }
          ctx.store.setState(patch);
          if (ctx.appCtx && ctx.appCtx.mapSync) {
            if (typeof ctx.appCtx.mapSync.applyRoutes === 'function') {
              ctx.appCtx.mapSync.applyRoutes();
            }
            if (closePopup && typeof ctx.appCtx.mapSync.applyPopup === 'function') {
              ctx.appCtx.mapSync.applyPopup();
            }
          }
          closed = true;
        }
        if (document.body) {
          document.body.classList.remove('gh-appsample-native-route');
        }
      } catch (e) {}
      return closed;
    },
    async markPin(ctx, rawId, action) {
      const targetId = String(rawId || '').trim();
      if (!targetId) return { ok: false, error: 'Missing pin id' };
      const wantMarked = action !== 'unmark';
      const getSt = () => (ctx.store && typeof ctx.store.getState === 'function' ? ctx.store.getState() : {});
      const isMarkedNow = (s) => (s.found instanceof Set ? s.found.has(targetId) : false);
      let st = getSt();
      const marker = appsampleFindMarkerById(ctx, targetId);
      const canMark = Boolean(marker && appsampleCanMarkFound(ctx, marker));
      // Refuse writing unmarkable pins (level < progressMinLevel, e.g. Merchant/Specialty/Ore) to
      // AppSample cloud because the UI hides Mark/Unmark buttons for them; still allow unmark if stuck.
      if (!canMark && (wantMarked || !isMarkedNow(st))) {
        return {
          ok: false,
          unmarkable: true,
          error: 'AppSample does not support marking this pin type'
        };
      }
      if (!st.user) {
        return {
          ok: false,
          authRequired: true,
          error: 'Sign in on AppSample to mark/unmark pins'
        };
      }
      if (isMarkedNow(st) === wantMarked) {
        return { ok: true, already: true };
      }
      if (ctx.progress && typeof ctx.progress.toggleFound === 'function') {
        const deadline = Date.now() + 2000;
        while (st.foundPending && Date.now() < deadline) {
          await new Promise((r) => setTimeout(r, 60));
          st = getSt();
        }
        if (isMarkedNow(st) === wantMarked) {
          return { ok: true, already: true };
        }
        await ctx.progress.toggleFound(targetId);
        const afterSt = getSt();
        if (isMarkedNow(afterSt) === wantMarked) {
          return { ok: true };
        }
        return {
          ok: false,
          authRequired: !afterSt.user,
          error: 'AppSample cloud sync did not update pin state'
        };
      }
      return { ok: false, error: 'AppSample progress controller unavailable' };
    },
    setFloor(ctx, req) {
      try {
        if (!ctx) return { ok: false };
        const applyOverlay = () => {
          if (ctx.appCtx && ctx.appCtx.mapSync && typeof ctx.appCtx.mapSync.applyOverlay === 'function') {
            ctx.appCtx.mapSync.applyOverlay();
            return true;
          }
          return false;
        };
        if (req && req.isSurface) {
          if (ctx.store && typeof ctx.store.setState === 'function') {
            ctx.store.setState({ overlay: { mode: 'none' } });
          }
          if (!applyOverlay() && ctx.adapter && typeof ctx.adapter.showOverlays === 'function') {
            ctx.adapter.showOverlays([]);
          }
          return { ok: true, mode: 'none' };
        }
        const target = appsampleResolveOverlayTarget(ctx, req);
        if (target && target.groupId > 0 && target.floorId > 0) {
          const nextOverlay = { mode: 'group', groupId: target.groupId, floorId: target.floorId };
          if (ctx.store && typeof ctx.store.setState === 'function') {
            ctx.store.setState({ overlay: nextOverlay });
          }
          if (!applyOverlay() && ctx.adapter && typeof ctx.adapter.showOverlays === 'function') {
            ctx.adapter.showOverlays([target.floorId]);
          }
          return { ok: true, mode: 'group', groupId: target.groupId, floorId: target.floorId };
        }
        if (ctx.store && typeof ctx.store.setState === 'function') {
          ctx.store.setState({ overlay: { mode: 'all' } });
        }
        if (!applyOverlay() && ctx.adapter && typeof ctx.adapter.showOverlays === 'function') {
          const fid = req && req.floorId !== undefined ? Number(req.floorId) : 0;
          ctx.adapter.showOverlays(Number.isFinite(fid) && fid > 0 ? [fid] : []);
        }
        return { ok: true, mode: 'all' };
      } catch (e) {
        return { ok: false, error: e && e.message ? e.message : 'setFloor failed' };
      }
    },
    syncUnderground(ctx, isUnderground, opts) {
      try {
        const st = ctx.store && typeof ctx.store.getState === 'function' ? ctx.store.getState() : {};
        const curMode = st.overlay && st.overlay.mode ? st.overlay.mode : 'none';
        const curFloorId = st.overlay && st.overlay.floorId !== undefined && st.overlay.floorId !== null
          ? Number(st.overlay.floorId) : 0;
        const wantFloorId = opts && opts.floorId !== undefined && opts.floorId !== null
          ? Number(opts.floorId) : 0;
        if (isUnderground) {
          const needsFloorChange = curMode === 'none' ||
            (Number.isFinite(wantFloorId) && wantFloorId > 0 && curFloorId !== wantFloorId);
          if (needsFloorChange) {
            this.setFloor(ctx, {
              isSurface: false,
              floorId: opts && opts.floorId,
              groupId: opts && opts.groupId,
              floorName: opts && opts.floorName,
              providerPoint: opts && opts.providerPoint
            });
          }
        } else if (curMode !== 'none') {
          this.setFloor(ctx, { isSurface: true });
        }
      } catch (e) {}
    },
    focusPin(ctx, rawId) {
      const targetId = String(rawId || '').trim();
      if (!targetId) return { ok: false };
      const m = (ctx.catalog && typeof ctx.catalog.get === 'function') ? ctx.catalog.get(targetId) : null;
      if (ctx.appCtx && ctx.appCtx.mapSync && ctx.appCtx.mapSync.deps &&
        typeof ctx.appCtx.mapSync.deps.onMarkerClick === 'function') {
        try {
          ctx.appCtx.mapSync.deps.onMarkerClick(targetId);
          return { ok: true, marker: m };
        } catch (e) {}
      }
      if (m && m.layer && Number(m.layer.floorId) > 0) {
        this.setFloor(ctx, { isSurface: false, floorId: m.layer.floorId, groupId: m.layer.groupId, rawPinId: targetId });
      }
      if (ctx.store && typeof ctx.store.setState === 'function') {
        ctx.store.setState({ selectedId: targetId, popupOpen: true });
      }
      if (ctx.appCtx && ctx.appCtx.mapSync && typeof ctx.appCtx.mapSync.applyPopup === 'function') {
        ctx.appCtx.mapSync.applyPopup();
      } else if (ctx.adapter && typeof ctx.adapter.setMarkerState === 'function') {
        ctx.adapter.setMarkerState(targetId, { selected: true });
      }
      return { ok: Boolean(m || targetId), marker: m };
    },
    getOpenPopupPin(ctx, tf) {
      const infoWin = document.querySelector('[data-testid="info-window"][data-marker-id]');
      if (!infoWin) return null;
      const rawId = infoWin.getAttribute('data-marker-id');
      if (!rawId) return null;
      const m = (ctx.catalog && typeof ctx.catalog.get === 'function') ? ctx.catalog.get(rawId) : null;
      if (!m || !m.position || m.type === 'route' || String(m.type || '').toLowerCase().includes('route')) return null;
      const canon = CT.leafletToCanonical(tf, Number(m.position.y), Number(m.position.x));
      if (!canon) return null;
      const typeCode = String(m.type || '');
      const lid = appsampleParseLabelId(m.type);
      const titleEl = infoWin.querySelector('p.font-semibold, h3, h4');
      const title = (titleEl && titleEl.textContent && titleEl.textContent.trim()) ||
        String(m.title || appsampleCategoryLabel(ctx, m.type) || `Pin ${rawId}`);
      const ugFloor = (m.layer && typeof m.layer === 'object' && Number(m.layer.floorId) > 0)
        ? Number(m.layer.floorId) : 0;
      let imageUrl = '';
      try {
        if (ctx.catalog && typeof ctx.catalog.markerImageUrl === 'function') {
          imageUrl = String(ctx.catalog.markerImageUrl(m) || '');
        }
      } catch (e) {}
      return {
        container: infoWin,
        anchorEl: infoWin.querySelector('footer') || infoWin,
        pin: {
          id: `appsample:${rawId}`,
          map_id: this.getCurrentMapId(ctx),
          lat: canon.lat,
          lng: canon.lng,
          name: title,
          category: appsampleCategoryLabel(ctx, m.type),
          label_id: lid,
          is_underground: ugFloor > 0,
          floor_id: ugFloor > 0 ? String(ugFloor) : null,
          floor_name: ugFloor > 0 ? 'B1' : '',
          description: typeof m.description === 'string' ? m.description.trim() : '',
          image_url: imageUrl.startsWith('https://') ? imageUrl : '',
          type_code: typeCode,
          community_guide: appsampleHasCommunityGuide(ctx, m),
          markable: appsampleCanMarkFound(ctx, m)
        }
      };
    },
    compactCss: [
      'body.gh-compact-ui header, body.gh-compact-ui [data-testid="top-nav"] { display: none !important; }'
    ].join('\n'),
    getPinReticleMetrics(ctx, target, tf) {
      const fullId = target && target.id !== undefined ? String(target.id) : '';
      const rawId = fullId.startsWith('appsample:') ? fullId.slice('appsample:'.length) : fullId;
      const m = (rawId && ctx && ctx.catalog && typeof ctx.catalog.get === 'function')
        ? ctx.catalog.get(rawId)
        : null;
      let latLng = null;
      if (m && m.position && Number.isFinite(Number(m.position.x)) && Number.isFinite(Number(m.position.y))) {
        latLng = [Number(m.position.y), Number(m.position.x)];
      } else if (tf && target) {
        latLng = CT.canonicalToLeaflet(tf, Number(target.lat), Number(target.lng));
      }
      let cfg = null;
      try {
        if (m && m.type && ctx && ctx.adapter && typeof ctx.adapter.getIconConfig === 'function') {
          cfg = ctx.adapter.getIconConfig(m.type);
        }
      } catch (e) {}
      const size = Number(cfg && cfg.size) || 34;
      const anchor = String((cfg && cfg.anchor) || 'bottom').toLowerCase();
      const boxSize = Math.max(36, Math.min(54, Math.round(size + 12)));
      const offsetX = 0;
      const offsetY = anchor === 'center' ? 0 : -Math.round(size * 0.52);
      return { latLng, boxSize, offsetX, offsetY };
    }
  };

  registerProviderAdapter(KongyingV3Adapter);
  registerProviderAdapter(AppSampleAdapter);

  function resolveActiveAdapter() {
    for (const adapter of registeredAdapters.values()) {
      try {
        if (adapter.matchesLocation(window.location)) return adapter;
      } catch (e) {}
    }
    return null;
  }

  const activeAdapter = resolveActiveAdapter();
  if (!activeAdapter) {
    return;
  }

  // =========================================================================
  // 2. Shared Runtime State, IPC Bridge, Styles & Overlay Helpers
  // =========================================================================

  let extReqSeq = 0;
  const pendingExtRequests = new Map();
  let autoSyncEnabled = true;
  let engineActive = true;
  let autoPanPinned = true;
  let lastPlayerState = null;
  let lastCanonicalPos = null;
  let lastFilterSig = '';
  let lastMarkedSig = '';
  let lastNearbyPushTs = 0;
  let lastNearbyPos = null;
  let lastLanPinsFp = '';
  let lastLanPinsTs = 0;
  let lastLanPinsPos = null;
  let lanPinsReqSeq = 0;
  let localSyncCtrl = null;
  let lockedTarget = null;
  let activeNavTarget = null;
  let targetReticleMarker = null;
  let targetReticleDomEl = null;
  let targetReticleMoveHandler = null;
  let targetReticleBoundMap = null;
  let lastTargetReticleSpec = null;
  let compactUiEnabled = false;
  let navMarkChain = Promise.resolve();
  let playerMarker = null;
  let playerDomEl = null;
  let playerMoveHandler = null;
  let boundDragContainer = null;
  let dragListenersCleanup = null;
  let storeUnsub = null;
  let activeCtx = null;
  let activeTspRoute = null;
  let activeWebRoute = null;
  let lastSyncedNativeRouteSig = '';
  let lastObservedNativeRouteId = '';
  let userClearedNativeRouteId = '';
  let lastSyncedNativeFoundSig = '';
  let nativeRouteStopRawIds = [];
  let nativeRouteSyncInFlight = false;
  let routeInspecting = false;
  let tspSvgEl = null;
  let tspMoveHandler = null;
  let tspBoundMap = null;
  let renderedOverviewHits = [];
  let playerBoundMap = null;
  let routeBarEl = null;
  let lastObservedMapId = null;
  let lastCalibratedKey = '';
  let lastCalibrationCheckTs = 0;
  let lastCalibrationCheckMapId = null;
  let calibrationInFlight = false;
  let pendingVisiblePanLl = null;
  let pendingVisibleMapSwitch = null;
  let lastHiddenHeadingState = null;
  let prevArrowAngle = null;
  let prevFovAngle = null;
  const smoothAnim = {
    rafId: null,
    lastTs: 0,
    lastPanTs: 0,
    ctx: null,
    curLat: null,
    curLng: null,
    tgtLat: null,
    tgtLng: null,
    curDir: null,
    tgtDir: null,
    curRot: null,
    tgtRot: null,
    hasFov: false,
    wantPan: false,
    panLat: null,
    panLng: null
  };
  let isActiveOwnerTab = false;
  let lastMapSwitchTs = 0;
  let lastToastSpec = null;
  let lastNoteModalFolder = '';
  let lastNoteModalTs = 0;
  let activeDiagModalRefresh = null;
  let activeDiagModalClose = null;
  let i18nUnsub = null;
  let manualPickMode = false;
  let manualPickLockFloor = false;
  let manualFloorLockState = { locked: false, floorName: '' };
  let manualLocDockEl = null;
  let manualLocBannerEl = null;
  let manualLocCtxEl = null;
  let manualLocCleanup = null;

  function isEventForThisProviderTab(ev) {
    if (!ev || typeof ev !== 'object') return true;
    if (ev.target_provider && String(ev.target_provider).toLowerCase() !== activeAdapter.id) return false;
    if (ev.owner_tab_id && String(ev.owner_tab_id) !== GH_TAB_ID) return false;
    return true;
  }

  function interpolateFallback(template, params) {
    if (!params || typeof params !== 'object') return String(template || '');
    return String(template || '').replace(/\{(\w+)\}/g, (match, name) => {
      if (Object.prototype.hasOwnProperty.call(params, name) && params[name] !== undefined && params[name] !== null) {
        return String(params[name]);
      }
      return match;
    });
  }

  function tr(key, params, fallback) {
    if (window.GHI18n && typeof window.GHI18n.t === 'function') {
      const val = window.GHI18n.t(key, params);
      if (val && val !== key) return val;
    }
    return fallback !== undefined ? interpolateFallback(fallback, params) : key;
  }

  function unwrapAngle(prev, next) {
    if (!Number.isFinite(next)) return prev || 0;
    if (prev === null || prev === undefined || !Number.isFinite(prev)) return next;
    let delta = ((next - prev) % 360 + 540) % 360 - 180;
    return prev + delta;
  }

  function extRequest(path, opts = {}) {
    return new Promise((resolve) => {
      const reqId = `pr_${Date.now()}_${++extReqSeq}`;
      const timer = setTimeout(() => {
        pendingExtRequests.delete(reqId);
        resolve({ ok: false, status: 0, data: null, error: 'timeout' });
      }, opts.timeoutMs || 10000);
      pendingExtRequests.set(reqId, { resolve, timer });
      window.postMessage(
        {
          __gh_ext: true,
          dir: 'to-bg',
          kind: 'API_REQUEST',
          reqId,
          path,
          method: opts.method || 'GET',
          body: opts.body
        },
        window.location.origin
      );
    });
  }

  function injectStyles() {
    if (document.getElementById('gh-provider-styles')) return;
    const style = document.createElement('style');
    style.id = 'gh-provider-styles';
    style.textContent = `
      .gh-player-marker-wrap {
        position: relative; width: 44px; height: 44px; pointer-events: none;
        transform-origin: 22px 22px; will-change: transform;
      }
      .gh-player-pulse {
        position: absolute; left: 50%; top: 50%; width: 22px; height: 22px;
        margin: -11px 0 0 -11px; border-radius: 50%;
        background: rgba(126, 232, 255, 0.24);
        animation: ghProvPulse 2.1s ease-out infinite;
      }
      @keyframes ghProvPulse {
        0% { transform: scale(0.75); opacity: 0.9; }
        100% { transform: scale(2.15); opacity: 0; }
      }
      .gh-player-fov-svg {
        position: absolute; left: -18px; top: -18px; width: 80px; height: 80px;
        opacity: 0; pointer-events: none;
        transform: rotate(calc(var(--gh-rot, 0) * 1deg));
        transition: opacity 0.18s ease;
      }
      .gh-player-marker-wrap.gh-has-fov .gh-player-fov-svg { opacity: 0.85; }
      .gh-player-arrow-svg {
        position: absolute; left: 6px; top: 6px; width: 32px; height: 32px;
        transform: rotate(calc(var(--gh-dir, 0) * 1deg));
        filter: drop-shadow(0 2px 5px rgba(20, 24, 34, 0.88));
      }
      .gh-streamer-leaflet-icon {
        background: transparent !important; border: 0 !important;
        pointer-events: none !important; overflow: visible !important;
      }
      .gh-streamer-marker-wrap {
        position: relative; width: 40px; height: 40px;
        pointer-events: none; --gh-sdir: 0;
      }
      .gh-streamer-marker-wrap::before {
        content: ''; position: absolute; left: 50%; top: 50%; width: 24px; height: 24px;
        transform: translate(-50%, -50%); border-radius: 50%;
        background: rgba(20, 14, 28, 0.88); border: 2px solid #F472B6;
        box-shadow: 0 0 0 3px rgba(244, 114, 182, 0.36), 0 2px 10px rgba(8, 10, 16, 0.65);
      }
      .gh-streamer-arrow-svg {
        position: absolute; left: 7px; top: 7px; width: 26px; height: 26px;
        transform: rotate(calc(var(--gh-sdir, 0) * 1deg));
        filter: drop-shadow(0 2px 5px rgba(20, 14, 28, 0.9));
      }
      .gh-streamer-pill {
        position: absolute; left: 50%; bottom: calc(100% + 2px);
        transform: translateX(-50%); white-space: nowrap;
        padding: 2px 7px; border-radius: 6px;
        background: rgba(14, 18, 28, 0.9);
        border: 1px solid rgba(244, 114, 182, 0.78);
        color: #FBCFE8; font: 700 10.5px/13px system-ui, -apple-system, sans-serif;
        box-shadow: 0 2px 8px rgba(0, 0, 0, 0.45);
      }
      .gh-streamer-marker-wrap.is-paused .gh-streamer-pill {
        border-color: rgba(251, 191, 36, 0.85); color: #FDE68A;
      }
      .gh-target-reticle-leaflet-icon {
        background: transparent !important; border: 0 !important;
        pointer-events: none !important; overflow: visible !important;
      }
      .gh-target-reticle-wrap {
        position: relative; width: 44px; height: 44px;
        pointer-events: none; will-change: transform;
      }
      .gh-target-reticle-halo {
        position: absolute; inset: 4px; border-radius: 50%;
        opacity: 0; pointer-events: none; transition: opacity 0.16s ease;
      }
      .gh-target-reticle-wrap.is-locked .gh-target-reticle-halo {
        opacity: 1; background: rgba(251, 191, 36, 0.22);
        box-shadow: 0 0 0 1.5px rgba(251, 191, 36, 0.85), 0 0 12px rgba(251, 191, 36, 0.45);
      }
      .gh-target-reticle-wrap.is-route .gh-target-reticle-halo {
        opacity: 1;
        background: color-mix(in srgb, var(--gh-reticle-accent, #FCD34D) 22%, transparent);
        box-shadow: 0 0 0 1.6px var(--gh-reticle-accent, #FCD34D), 0 0 12px color-mix(in srgb, var(--gh-reticle-accent, #FCD34D) 55%, transparent);
      }
      .gh-target-reticle-svg {
        width: 100%; height: 100%; display: block; overflow: visible;
        transform-origin: 50% 50%; animation: ghTargetReticlePulse 2.0s ease-in-out infinite;
        filter: drop-shadow(0 0 4px rgba(126, 232, 255, 0.78)) drop-shadow(0 2px 4px rgba(10, 14, 24, 0.88));
      }
      .gh-target-reticle-wrap .gh-reticle-corner {
        fill: #F4EFE8; stroke: #141822; stroke-width: 2.2;
        stroke-linejoin: round; paint-order: stroke fill;
      }
      .gh-target-reticle-wrap.is-locked .gh-target-reticle-svg {
        filter: drop-shadow(0 0 5px rgba(251, 191, 36, 0.85)) drop-shadow(0 2px 4px rgba(10, 14, 24, 0.88));
      }
      .gh-target-reticle-wrap.is-locked .gh-reticle-corner { fill: #FCD34D; }
      .gh-target-reticle-wrap.is-route .gh-target-reticle-svg {
        filter: drop-shadow(0 0 5px color-mix(in srgb, var(--gh-reticle-accent, #FCD34D) 80%, transparent)) drop-shadow(0 2px 4px rgba(10, 14, 24, 0.88));
      }
      .gh-target-reticle-wrap.is-route .gh-reticle-corner {
        fill: var(--gh-reticle-accent, #FCD34D);
      }
      .gh-target-reticle-lock {
        position: absolute; left: 50%; top: -6px; width: 15px; height: 15px;
        transform: translateX(-50%); border-radius: 50%;
        background: rgba(20, 24, 34, 0.96); border: 1.5px solid #FCD34D;
        box-shadow: 0 1px 4px rgba(10, 14, 24, 0.85);
        display: none; align-items: center; justify-content: center;
        pointer-events: none; z-index: 2;
      }
      .gh-target-reticle-wrap.is-locked .gh-target-reticle-lock {
        display: flex;
      }
      .gh-target-reticle-lock svg {
        width: 9px; height: 9px; display: block;
      }
      @keyframes ghTargetReticlePulse {
        0%, 100% { transform: scale(1); }
        50% { transform: scale(1.08); }
      }
      @media (prefers-reduced-motion: reduce) {
        .gh-target-reticle-svg,
        .gh-player-pulse { animation: none !important; }
      }
      #gh-recenter-btn:focus-visible,
      #gh-target-lock-pill :focus-visible,
      #gh-popup-navigate-btn:focus-visible,
      #gh-manual-loc-dock :focus-visible,
      .gh-filter-star-btn:focus-visible {
        outline: 2px solid #E4CF9F !important;
        outline-offset: 2px !important;
      }
      #gh-recenter-btn {
        position: fixed; left: 50%; bottom: 24px; transform: translateX(-50%); z-index: 2147483645;
        display: none; align-items: center; gap: 6px;
        padding: 8px 14px; border-radius: 999px; border: 1px solid rgba(211,188,142,0.52);
        background: rgba(26, 30, 40, 0.94); color: #F2ECE0; font: 600 12px/1 'Be Vietnam Pro', system-ui, sans-serif;
        cursor: pointer; box-shadow: inset 0 0 0 1px rgba(211,188,142,0.14), 0 6px 20px rgba(8,10,16,0.52);
      }
      #gh-recenter-btn.is-visible { display: inline-flex; }
      #gh-target-lock-pill {
        position: fixed; left: 50%; bottom: 22px; transform: translateX(-50%); z-index: 2147483644;
        display: none; align-items: center; gap: 8px; padding: 7px 12px;
        border-radius: 999px; border: 1px solid rgba(211,188,142,0.55);
        background: rgba(26, 30, 40, 0.94); color: #F2ECE0; font: 600 12px/1.2 'Be Vietnam Pro', system-ui, sans-serif;
        box-shadow: inset 0 0 0 1px rgba(211,188,142,0.14), 0 6px 22px rgba(8,10,16,0.55);
        transition: bottom 0.2s cubic-bezier(0.16, 1, 0.3, 1);
      }
      body.gh-recenter-shown #gh-target-lock-pill { bottom: 68px; }
      #gh-target-lock-pill.is-visible { display: inline-flex; }
      #gh-target-lock-pill button {
        border: 1px solid rgba(238, 130, 125, 0.62); border-radius: 999px; padding: 3px 9px; cursor: pointer;
        background: rgba(238, 130, 125, 0.2); color: #FDE2E1; font: 600 11px/1 'Be Vietnam Pro', system-ui, sans-serif;
      }
      #gh-target-lock-pill button:hover { background: rgba(238, 130, 125, 0.38); color: #FFFFFF; }
      #gh-mini-toast {
        position: fixed; top: 16px; left: 50%; transform: translateX(-50%); z-index: 2147483646;
        padding: 8px 14px; border-radius: 10px; border: 1px solid rgba(211,188,142,0.48);
        background: rgba(26, 30, 40, 0.94); color: #F2ECE0; font: 600 12px/1.35 system-ui, sans-serif;
        box-shadow: inset 0 0 0 1px rgba(211,188,142,0.14), 0 8px 24px rgba(8,10,16,0.55); opacity: 0; pointer-events: none;
        transition: opacity 0.18s ease;
      }
      #gh-mini-toast.is-visible { opacity: 1; }
      #gh-popup-navigate-btn {
        margin-left: 6px; padding: 5px 10px; border-radius: 8px;
        border: 1px solid rgba(211,188,142,0.58); background: rgba(43, 50, 68, 0.94);
        color: #DFC48C; font: 600 12px/1.2 system-ui, sans-serif; cursor: pointer;
      }
      #gh-popup-navigate-btn:hover { background: rgba(52, 60, 82, 0.98); }
      #gh-popup-navigate-btn.is-locked {
        border-color: rgba(238, 130, 125, 0.65); background: rgba(127, 29, 29, 0.85); color: #FDE8E8;
      }
      body.gh-has-route-bar #gh-mini-toast { top: 62px; }
      body.gh-appsample-native-route #gh-route-bar { top: 56px; }
      body.gh-has-route-bar.gh-appsample-native-route #gh-mini-toast { top: 104px; }
      #gh-manual-loc-dock {
        position: fixed; left: 20px; bottom: 86px; z-index: 9998;
        display: inline-flex; align-items: center; gap: 6px; pointer-events: auto;
      }
      .gh-filter-star-host { position: relative !important; }
      .gh-filter-star-btn {
        position: absolute; top: 2px; left: 2px; z-index: 4;
        width: 22px; height: 22px; padding: 0; border-radius: 50%;
        border: 1px solid rgba(211, 188, 142, 0.48);
        background: rgba(21, 25, 35, 0.86); color: #F2ECE0;
        font: 600 12px/1 'Be Vietnam Pro', system-ui, sans-serif;
        display: inline-flex; align-items: center; justify-content: center;
        cursor: pointer; opacity: 0.88;
        box-shadow: 0 2px 5px rgba(0, 0, 0, 0.45);
        transition: transform 0.12s ease, opacity 0.12s ease, background-color 0.12s ease, border-color 0.12s ease, color 0.12s ease;
      }
      .gh-filter-star-btn::after {
        content: '';
        position: absolute;
        inset: -3px;
      }
      .gh-filter-star-btn:hover {
        opacity: 1; transform: scale(1.08);
        border-color: #E4CF9F; color: #E4CF9F; background: rgba(43, 50, 68, 0.96);
      }
      .gh-filter-star-btn.is-active {
        opacity: 1; border-color: #E0AB58;
        background: rgba(68, 52, 24, 0.96); color: #E4CF9F;
        box-shadow: 0 0 6px rgba(224, 171, 88, 0.42);
      }
      .gh-filter-star-btn--compact {
        top: 1px; left: 1px; width: 18px; height: 18px; font-size: 11px;
      }
      .gh-filter-item-focused {
        box-shadow: inset 0 0 0 1.5px rgba(224, 171, 88, 0.85) !important;
      }
      #gh-focus-clear-btn {
        display: none; align-items: center; gap: 4px; height: 30px; padding: 0 10px;
        border-radius: 999px; border: 1px solid #E0AB58;
        background: rgba(58, 42, 16, 0.94); color: #E4CF9F;
        font: 600 12px/1 'Be Vietnam Pro', -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Arial, sans-serif;
        cursor: pointer; white-space: nowrap;
        box-shadow: inset 0 0 0 1px rgba(211, 188, 142, 0.2), 0 8px 20px rgba(8, 10, 16, 0.55);
      }
      #gh-focus-clear-btn:hover { background: rgba(82, 60, 22, 0.96); color: #F2ECE0; }
      #gh-manual-loc-btn, #gh-manual-lock-badge {
        display: inline-flex; align-items: center; gap: 6px; height: 32px; padding: 0 12px;
        border-radius: 999px; border: 1px solid rgba(211, 188, 142, 0.48);
        background: rgba(26, 30, 40, 0.92); color: #F2ECE0;
        font: 600 12px/1 -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Arial, sans-serif;
        cursor: pointer; white-space: nowrap;
        box-shadow: inset 0 0 0 1px rgba(211, 188, 142, 0.12), 0 8px 22px rgba(8, 10, 16, 0.58);
      }
      #gh-manual-loc-btn:hover, #gh-manual-lock-badge:hover {
        background: rgba(43, 50, 68, 0.96); border-color: #DFC48C; color: #FFF8EA;
      }
      #gh-manual-loc-btn.is-active {
        background: rgba(68, 52, 24, 0.95); border-color: #F0C975; color: #FFF4D4;
      }
      #gh-manual-lock-badge {
        border-color: rgba(245, 185, 66, 0.62); background: rgba(58, 42, 16, 0.94); color: #FDE68A;
      }
      #gh-manual-loc-banner {
        position: fixed; top: 16px; left: 50%; transform: translateX(-50%); z-index: 9999;
        display: none; align-items: center; gap: 10px; max-width: calc(100vw - 32px);
        padding: 7px 12px; border-radius: 10px;
        background: rgba(26, 30, 40, 0.96); border: 1px solid rgba(240, 201, 117, 0.68);
        box-shadow: inset 0 0 0 1px rgba(211, 188, 142, 0.16), 0 12px 28px rgba(8, 10, 16, 0.68);
        color: #F2ECE0; font: 600 12px/1.3 -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Arial, sans-serif;
      }
      #gh-manual-loc-banner.is-visible { display: inline-flex; }
      body.gh-has-route-bar #gh-manual-loc-banner { top: 62px; }
      body.gh-has-route-bar.gh-appsample-native-route #gh-manual-loc-banner { top: 104px; }
      .gh-manual-lock-toggle {
        display: inline-flex; align-items: center; gap: 5px; padding: 3px 8px;
        border-radius: 6px; background: rgba(255, 255, 255, 0.06);
        border: 1px solid rgba(211, 188, 142, 0.28); color: #F2ECE0;
        font-size: 11px; font-weight: 600; cursor: pointer; user-select: none;
      }
      .gh-manual-lock-toggle input { margin: 0; accent-color: #D3BC8E; cursor: pointer; }
      .gh-manual-banner-cancel {
        border: 1px solid rgba(248, 113, 113, 0.55); background: rgba(220, 38, 38, 0.22);
        color: #FECACA; border-radius: 6px; padding: 4px 9px; font-size: 11px; font-weight: 600; cursor: pointer;
      }
      .gh-manual-banner-cancel:hover { background: rgba(220, 38, 38, 0.42); color: #FFFFFF; }
      #gh-manual-loc-ctx {
        position: fixed; z-index: 10001; display: none; flex-direction: column; gap: 4px;
        min-width: 220px; padding: 6px; border-radius: 10px;
        background: rgba(22, 26, 36, 0.97); border: 1px solid rgba(211, 188, 142, 0.55);
        box-shadow: inset 0 0 0 1px rgba(211, 188, 142, 0.14), 0 12px 30px rgba(8, 10, 16, 0.72);
        font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Arial, sans-serif;
      }
      #gh-manual-loc-ctx.is-visible { display: flex; }
      #gh-manual-loc-ctx button {
        width: 100%; text-align: left; border: 0; border-radius: 7px; padding: 7px 10px;
        background: transparent; color: #F2ECE0; font-size: 12px; font-weight: 600; cursor: pointer;
      }
      #gh-manual-loc-ctx button:hover { background: rgba(211, 188, 142, 0.18); color: #FFF8EA; }
      body.gh-manual-pick-active .leaflet-container { cursor: crosshair !important; }
      .gh-tsp-route-svg {
        position: absolute; left: 0; top: 0; pointer-events: none; overflow: visible; z-index: 450;
      }
      .gh-tsp-stop-label {
        font-family: 'JetBrains Mono', Consolas, monospace; font-size: 10px; font-weight: 700; fill: #F2ECE0;
      }
      #gh-route-bar {
        position: fixed; top: 12px; left: 50%; transform: translateX(-50%); z-index: 2147483000;
        display: flex; flex-wrap: wrap; align-items: center; justify-content: center; gap: 6px 10px;
        padding: 5px 5px 5px 14px; border-radius: 9px;
        background: rgba(26, 30, 40, 0.94); border: 1px solid rgba(211, 188, 142, 0.44);
        box-shadow: 0 10px 28px rgba(8, 10, 16, 0.65); color: #F2ECE0;
        font: 600 12px/1.25 -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Arial, sans-serif;
        font-variant-numeric: lining-nums tabular-nums;
        pointer-events: auto; width: max-content; max-width: calc(100vw - 24px); box-sizing: border-box;
      }
      #gh-route-bar * { box-sizing: border-box; }
      #gh-route-bar .gh-route-group { display: inline-flex; align-items: center; gap: 6px; min-width: 0; }
      #gh-route-bar .gh-route-sep { width: 1px; height: 18px; background: #232D42; flex-shrink: 0; }
      #gh-route-bar .gh-route-dot {
        width: 8px; height: 8px; border-radius: 50%; flex-shrink: 0; box-shadow: 0 0 0 3px #232D42;
      }
      #gh-route-bar .gh-route-title {
        max-width: 260px; min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
        color: #F2ECE0; font-size: 14px; font-weight: 700; letter-spacing: -0.01em;
      }
      #gh-route-bar .gh-route-sec {
        display: inline-flex; align-items: baseline; gap: 5px; min-width: 74px; justify-content: center;
        font-size: 12px; white-space: nowrap; font-variant-numeric: lining-nums tabular-nums;
      }
      #gh-route-bar .gh-route-sec-wrap {
        position: relative; display: inline-flex; align-items: center;
      }
      #gh-route-bar .gh-route-sec-btn {
        height: 28px; padding: 0 9px; border-radius: 7px;
        border: 1px solid rgba(211, 188, 142, 0.24); background: rgba(34, 40, 54, 0.72);
        cursor: pointer; transition: background-color 0.15s ease, border-color 0.15s ease;
      }
      #gh-route-bar .gh-route-sec-btn:hover:not(:disabled) {
        border-color: rgba(211, 188, 142, 0.68); background: #2B3244;
      }
      #gh-route-bar .gh-route-sec-caret {
        font-size: 10px; color: #D3BC8E; margin-left: 1px;
      }
      #gh-route-drawer {
        position: fixed; top: 66px; right: 14px; bottom: 16px; width: 312px;
        max-width: calc(100vw - 28px); z-index: 2147483002;
        display: flex; flex-direction: column; gap: 9px; padding: 12px; border-radius: 12px;
        background: rgba(20, 24, 34, 0.96); backdrop-filter: blur(8px);
        border: 1px solid rgba(211, 188, 142, 0.34);
        box-shadow: 0 14px 36px rgba(4, 6, 12, 0.72);
        color: #F2ECE0; font: 400 12px/1.35 -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Arial, sans-serif;
        font-variant-numeric: lining-nums tabular-nums; box-sizing: border-box;
      }
      #gh-route-drawer * { box-sizing: border-box; }
      #gh-route-drawer .gh-drawer-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 8px; }
      #gh-route-drawer .gh-drawer-title-col { min-width: 0; flex: 1; }
      #gh-route-drawer .gh-drawer-title { font-size: 13px; font-weight: 700; color: #E4CF9F; line-height: 1.3; word-break: break-word; }
      #gh-route-drawer .gh-drawer-count { display: block; margin-top: 2px; font-size: 11px; color: #B0A89A; }
      #gh-route-drawer .gh-drawer-close {
        width: 26px; height: 26px; flex-shrink: 0;
        border: 1px solid rgba(211, 188, 142, 0.25); border-radius: 7px;
        background: #222836; color: #B0A89A; font-size: 14px; line-height: 1;
        cursor: pointer; display: inline-flex; align-items: center; justify-content: center;
      }
      #gh-route-drawer .gh-drawer-close:hover { border-color: rgba(211, 188, 142, 0.65); color: #F2ECE0; background: #2B3244; }
      #gh-route-drawer .gh-drawer-search {
        width: 100%; height: 30px; padding: 0 9px; border-radius: 7px;
        border: 1px solid rgba(211, 188, 142, 0.24); background: #141822; color: #F2ECE0; font-size: 12px; outline: none;
      }
      #gh-route-drawer .gh-drawer-search:focus { border-color: #D3BC8E; }
      #gh-route-drawer .gh-drawer-search::placeholder { color: #7D766B; }
      #gh-route-drawer .gh-drawer-chips { display: flex; flex-wrap: wrap; gap: 5px; }
      #gh-route-drawer .gh-drawer-chip {
        height: 24px; padding: 0 8px; border-radius: 999px;
        border: 1px solid rgba(211, 188, 142, 0.24); background: #222836; color: #D8D0C2;
        font-size: 11px; font-weight: 600; cursor: pointer; white-space: nowrap;
      }
      #gh-route-drawer .gh-drawer-chip:hover { border-color: rgba(211, 188, 142, 0.58); background: #2B3244; color: #F2ECE0; }
      #gh-route-drawer .gh-drawer-chip.is-on {
        background: rgba(82, 196, 160, 0.18); border-color: rgba(82, 196, 160, 0.6); color: #7AE0BE;
      }
      #gh-route-drawer .gh-drawer-list {
        flex: 1 1 auto; min-height: 0; overflow-y: auto; display: flex; flex-direction: column; gap: 5px; padding-right: 2px;
      }
      #gh-route-drawer .gh-drawer-row {
        display: flex; align-items: center; gap: 7px; width: 100%; padding: 7px 8px;
        border: 1px solid rgba(211, 188, 142, 0.14); border-radius: 8px;
        background: rgba(34, 40, 54, 0.72); color: #F2ECE0; font-size: 12px; cursor: pointer;
      }
      #gh-route-drawer .gh-drawer-row:hover,
      #gh-route-drawer .gh-drawer-row.is-hovered { background: #293142; border-color: rgba(211, 188, 142, 0.48); }
      #gh-route-drawer .gh-drawer-row.is-active { background: rgba(211, 188, 142, 0.16); border-color: rgba(228, 207, 159, 0.72); }
      #gh-route-drawer .gh-drawer-row.is-disabled { opacity: 0.48; background: rgba(22, 26, 36, 0.56); }
      #gh-route-drawer .gh-drawer-row.is-done { opacity: 0.76; }
      #gh-route-drawer .gh-drawer-chk { width: 14px; height: 14px; margin: 0; accent-color: #D3BC8E; flex-shrink: 0; cursor: pointer; }
      #gh-route-drawer .gh-drawer-dot { width: 8px; height: 8px; border-radius: 50%; flex-shrink: 0; }
      #gh-route-drawer .gh-drawer-badge {
        flex-shrink: 0; padding: 1px 5px; border-radius: 4px; background: rgba(255, 255, 255, 0.08);
        color: #E4CF9F; font-family: 'JetBrains Mono', Consolas, monospace; font-size: 10.5px; font-weight: 700;
      }
      #gh-route-drawer .gh-drawer-name { flex: 1 1 auto; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-weight: 500; }
      #gh-route-drawer .gh-drawer-prog { flex-shrink: 0; font-size: 11px; color: #B0A89A; }
      #gh-route-drawer .gh-drawer-age {
        flex-shrink: 0; font-size: 10px; padding: 1px 5px; border-radius: 4px;
        background: rgba(255, 255, 255, 0.06); color: #9E9689;
        font-family: 'JetBrains Mono', Consolas, monospace;
      }
      #gh-route-drawer .gh-drawer-age.is-respawned {
        background: rgba(82, 196, 160, 0.16); color: #52C4A0;
        border: 1px solid rgba(82, 196, 160, 0.35);
      }
      #gh-route-drawer .gh-drawer-reset {
        width: 22px; height: 22px; flex-shrink: 0; margin: 0; padding: 0;
        border: 1px solid rgba(211, 188, 142, 0.24); border-radius: 6px; background: #222836;
        color: #B0A89A; font-size: 12px; line-height: 1; cursor: pointer;
        display: inline-flex; align-items: center; justify-content: center;
        transition: background-color 0.15s ease, border-color 0.15s ease, color 0.15s ease;
      }
      #gh-route-drawer .gh-drawer-reset:hover { border-color: rgba(211, 188, 142, 0.68); background: #2B3244; color: #E4CF9F; }
      #gh-route-drawer .gh-drawer-empty { padding: 18px 8px; text-align: center; color: #8F877A; font-size: 12px; }
      #gh-route-drawer .gh-drawer-foot {
        border-top: 1px solid rgba(211, 188, 142, 0.16); padding-top: 8px; display: flex; flex-direction: column; gap: 6px;
      }
      #gh-route-drawer .gh-drawer-hint { font-size: 11px; color: #B0A89A; line-height: 1.35; }
      #gh-route-drawer .gh-drawer-export {
        width: 100%; height: 30px; border-radius: 7px; border: 1px solid rgba(82, 196, 160, 0.55);
        background: rgba(82, 196, 160, 0.14); color: #A7F3D0; font-size: 12px; font-weight: 600; cursor: pointer;
      }
      #gh-route-drawer .gh-drawer-export:hover:not(:disabled) { background: rgba(82, 196, 160, 0.24); border-color: rgba(82, 196, 160, 0.85); }
      #gh-route-drawer .gh-drawer-export:disabled { opacity: 0.45; cursor: default; }
      .gh-route-overview-leg { fill: none; stroke-linecap: round; stroke-linejoin: round; pointer-events: none; opacity: 0.72; }
      .gh-route-overview-leg.is-disabled { opacity: 0.24; stroke-dasharray: 5 5; }
      .gh-route-overview-leg.is-hovered { opacity: 1; }
      #gh-tsp-route-svg .gh-route-overview-hit {
        fill: none; stroke: transparent; stroke-width: 14; stroke-linecap: round; stroke-linejoin: round;
        pointer-events: none;
      }
      #gh-tsp-route-svg .gh-route-sec-badge,
      #gh-tsp-route-svg .gh-route-sec-badge * { pointer-events: none; }
      .gh-route-sec-badge.is-disabled { opacity: 0.45; }
      .gh-route-sec-badge.is-hovered circle { stroke-width: 2.8; }
      #gh-route-bar .gh-route-sec b { font-weight: 700; color: #E4CF9F; }
      #gh-route-bar .gh-route-sec span { font-weight: 500; color: #B0A89A; }
      #gh-route-bar .gh-route-btn {
        display: inline-flex; align-items: center; justify-content: center; gap: 6px;
        height: 28px; margin: 0; padding: 0 11px; border: 1px solid rgba(211, 188, 142, 0.36);
        border-radius: 7px; background: #222836; color: #F2ECE0;
        font: 600 12px/1 -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Arial, sans-serif;
        white-space: nowrap; cursor: pointer;
        transition: background-color 0.15s ease, border-color 0.15s ease, color 0.15s ease;
      }
      #gh-route-bar .gh-route-btn svg { width: 14px; height: 14px; flex-shrink: 0; }
      #gh-route-bar .gh-route-btn.is-icon { width: 28px; padding: 0; }
      #gh-route-bar .gh-route-btn:hover:not(:disabled) { border-color: rgba(211, 188, 142, 0.68); background: #2B3244; }
      #gh-route-bar .gh-route-btn:disabled { opacity: 0.38; cursor: default; }
      #gh-route-bar .gh-route-btn.is-primary {
        border-color: rgba(228, 207, 159, 0.68); background: linear-gradient(135deg, #D3BC8E, #B59963); color: #141822;
      }
      #gh-route-bar .gh-route-btn.is-follow {
        border-color: rgba(211, 188, 142, 0.6); background: rgba(211, 188, 142, 0.14); color: #E4CF9F;
      }
      #gh-route-bar .gh-route-btn.is-stop:hover:not(:disabled) {
        border-color: rgba(238, 130, 125, 0.65); background: rgba(238, 130, 125, 0.16); color: #FDE8E8;
      }
      #gh-route-bar .gh-route-reset-wrap { position: relative; display: inline-flex; align-items: center; }
      #gh-route-bar .gh-route-reset-caret { font-size: 10px; color: #D3BC8E; margin-left: 1px; }
      #gh-route-reset-menu {
        position: absolute; top: calc(100% + 6px); right: 0; min-width: 210px; padding: 5px;
        border-radius: 10px; background: rgba(20, 24, 34, 0.98); backdrop-filter: blur(8px);
        border: 1px solid rgba(211, 188, 142, 0.36); box-shadow: 0 12px 28px rgba(4, 6, 12, 0.72);
        display: flex; flex-direction: column; gap: 3px; z-index: 2147483003;
      }
      #gh-route-reset-menu .gh-reset-opt {
        display: flex; align-items: center; width: 100%; padding: 7px 10px; border: 0;
        border-radius: 7px; background: transparent; color: #F2ECE0; font-size: 12px;
        font-weight: 500; text-align: left; cursor: pointer; white-space: nowrap;
      }
      #gh-route-reset-menu .gh-reset-opt:hover { background: #293142; color: #E4CF9F; }
      #gh-route-reset-menu .gh-reset-opt.is-danger { color: #fca5a5; }
      #gh-route-reset-menu .gh-reset-opt.is-danger:hover { background: rgba(248, 113, 113, 0.16); color: #fecaca; }
      #gh-diag-note-modal {
        position: fixed; inset: 0; width: 100vw; height: 100vh;
        background: rgba(8, 10, 16, 0.74); backdrop-filter: blur(10px);
        z-index: 2147483647; display: flex; align-items: center; justify-content: center;
        font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Arial, sans-serif;
      }
      #gh-diag-note-modal * { box-sizing: border-box; font-variant-numeric: lining-nums tabular-nums; }
      ${activeAdapter.compactCss || ''}
    `;
    (document.head || document.documentElement).appendChild(style);
  }

  let toastTimer = null;
  function showMiniToast(text, durationMs = 2600, toastSpec = null) {
    let el = document.getElementById('gh-mini-toast');
    if (!el && document.body) {
      el = document.createElement('div');
      el.id = 'gh-mini-toast';
      document.body.appendChild(el);
    }
    if (!el) return;
    lastToastSpec = toastSpec || null;
    el.textContent = String(text || '');
    el.classList.add('is-visible');
    if (toastTimer) clearTimeout(toastTimer);
    toastTimer = setTimeout(() => {
      lastToastSpec = null;
      el.classList.remove('is-visible');
    }, durationMs);
  }

  function showLocalizedToast(key, params = null, fallback = undefined, durationMs = 2600) {
    showMiniToast(tr(key, params, fallback), durationMs, { key, params, fallback });
  }

  function applyCompactUi(enabled) {
    compactUiEnabled = Boolean(enabled);
    if (document.body) {
      document.body.classList.toggle('gh-compact-ui', compactUiEnabled);
    }
  }

  function ensureRecenterBtn() {
    let btn = document.getElementById('gh-recenter-btn');
    if (!btn && document.body) {
      btn = document.createElement('button');
      btn.id = 'gh-recenter-btn';
      btn.type = 'button';
      btn.addEventListener('click', () => {
        routeInspecting = false;
        autoPanPinned = true;
        btn.classList.remove('is-visible');
        if (document.body) document.body.classList.remove('gh-recenter-shown');
        if (activeWebRoute && activeWebRoute.active) {
          renderRouteBar(activeWebRoute);
        }
        const ctx = getLiveContext();
        if (ctx && lastCanonicalPos) {
          const tf = CT.getTransform(activeAdapter.id, lastCanonicalPos.map_id);
          const ll = tf ? CT.canonicalToLeaflet(tf, lastCanonicalPos.lat, lastCanonicalPos.lng) : null;
          if (ll) ctx.map.panTo(ll, { animate: true, duration: 0.25 });
        }
      });
      document.body.appendChild(btn);
    }
    if (btn) {
      const labelText = tr('page.unpin.recenter_btn', null, 'Re-center');
      btn.textContent = `⌖ ${labelText}`;
      btn.title = tr('page.unpin.recenter_title', null, 'Resume auto-following player position');
      btn.setAttribute('aria-label', labelText);
      const showRecenter = !autoPanPinned && Boolean(lastCanonicalPos);
      btn.classList.toggle('is-visible', showRecenter);
      if (document.body) document.body.classList.toggle('gh-recenter-shown', showRecenter);
    }
  }

  function renderTargetLockPill() {
    let pill = document.getElementById('gh-target-lock-pill');
    if (!pill && document.body) {
      pill = document.createElement('div');
      pill.id = 'gh-target-lock-pill';
      const label = document.createElement('span');
      label.className = 'gh-lock-label';
      label.style.cursor = 'pointer';
      label.addEventListener('click', () => {
        const ctx = getLiveContext();
        if (!ctx || !lockedTarget) return;
        const tf = CT.getTransform(activeAdapter.id, lockedTarget.map_id || activeAdapter.getCurrentMapId(ctx));
        const ll = tf ? CT.canonicalToLeaflet(tf, Number(lockedTarget.lat), Number(lockedTarget.lng)) : null;
        if (ll) ctx.map.setView(ll, Math.max(ctx.map.getZoom(), activeAdapter.ratioToZoom(ctx, 0.7)), { animate: true });
      });
      const cancelBtn = document.createElement('button');
      cancelBtn.type = 'button';
      cancelBtn.className = 'gh-lock-pill-cancel';
      cancelBtn.addEventListener('click', () => {
        lockedTarget = null;
        if (activeNavTarget && activeNavTarget.is_locked) {
          setActiveNavTarget(null);
        }
        renderTargetLockPill();
        syncPopupNavigateButtonState();
        extRequest('/nav_command', {
          method: 'POST',
          body: { action: 'unlock_target', tab_id: GH_TAB_ID, provider_id: activeAdapter.id, user_initiated: true }
        });
      });
      pill.appendChild(label);
      pill.appendChild(cancelBtn);
      document.body.appendChild(pill);
    }
    if (!pill) return;
    const cancelBtn = pill.querySelector('.gh-lock-pill-cancel');
    if (cancelBtn) {
      cancelBtn.textContent = tr('page.nav.lock_pill_cancel', null, 'Cancel');
      cancelBtn.title = tr('page.nav.unlock_title', null, 'Clear the locked navigation target');
    }
    if (!lockedTarget) {
      pill.classList.remove('is-visible');
      return;
    }
    const label = pill.querySelector('.gh-lock-label');
    if (label) label.textContent = `🎯 ${lockedTarget.name || lockedTarget.id}`;
    pill.classList.add('is-visible');
  }

  function readAdapterLayerState(ctx) {
    if (activeAdapter.id === 'appsample') {
      const st = ctx && ctx.store && typeof ctx.store.getState === 'function' ? ctx.store.getState() : null;
      const ov = st && st.overlay ? st.overlay : null;
      if (ov && ov.mode && ov.mode !== 'none') {
        const fid = Number(ov.floorId);
        const gid = Number(ov.groupId);
        const floorId = Number.isFinite(fid) && fid > 0 ? fid : null;
        const groupId = Number.isFinite(gid) && gid > 0 ? gid : null;
        return {
          is_underground: true,
          group_id: groupId,
          floor_id: floorId,
          floor_name: null,
          label: floorId !== null ? `#${floorId}` : tr('page.layer.default_underground', null, 'Underground')
        };
      }
    } else if (activeAdapter.id === 'kongying') {
      if (Boolean(ctx && ctx.vm && ctx.vm.underground_opacity)) {
        return {
          is_underground: true,
          group_id: null,
          floor_id: null,
          floor_name: null,
          label: tr('page.layer.default_underground', null, 'Underground')
        };
      }
    }
    return {
      is_underground: false,
      group_id: null,
      floor_id: null,
      floor_name: 'G',
      label: tr('page.layer.surface_label', null, 'Surface')
    };
  }

  function closeManualLocCtx() {
    if (manualLocCtxEl) manualLocCtxEl.classList.remove('is-visible');
  }

  function setManualPickMode(enabled) {
    manualPickMode = Boolean(enabled);
    try {
      if (document.body) {
        document.body.classList.toggle('gh-manual-pick-active', manualPickMode);
      }
    } catch (e) {}
    if (manualPickMode) closeManualLocCtx();
    renderManualLocDock();
    renderManualLocBanner();
  }

  function renderManualLocDock() {
    const root = document.body || document.documentElement;
    if (!root) return;
    if (!manualLocDockEl || !manualLocDockEl.isConnected) {
      manualLocDockEl = document.getElementById('gh-manual-loc-dock');
    }
    if (!manualLocDockEl) {
      manualLocDockEl = document.createElement('div');
      manualLocDockEl.id = 'gh-manual-loc-dock';
      const setBtn = document.createElement('button');
      setBtn.id = 'gh-manual-loc-btn';
      setBtn.type = 'button';
      setBtn.addEventListener('click', (evt) => {
        evt.preventDefault();
        evt.stopPropagation();
        setManualPickMode(!manualPickMode);
      });
      const lockBadge = document.createElement('button');
      lockBadge.id = 'gh-manual-lock-badge';
      lockBadge.type = 'button';
      lockBadge.style.display = 'none';
      lockBadge.addEventListener('click', (evt) => {
        evt.preventDefault();
        evt.stopPropagation();
        unlockManualFloor();
      });
      manualLocDockEl.appendChild(setBtn);
      manualLocDockEl.appendChild(lockBadge);
      const focusClearBtn = document.createElement('button');
      focusClearBtn.id = 'gh-focus-clear-btn';
      focusClearBtn.type = 'button';
      focusClearBtn.style.display = 'none';
      focusClearBtn.addEventListener('click', (evt) => {
        evt.preventDefault();
        evt.stopPropagation();
        if (typeof evt.stopImmediatePropagation === 'function') evt.stopImmediatePropagation();
        clearAllFocusKeys(activeAdapter.getCurrentMapId(getLiveContext()));
      });
      manualLocDockEl.appendChild(focusClearBtn);
      root.appendChild(manualLocDockEl);
    }
    const setBtn = manualLocDockEl.querySelector('#gh-manual-loc-btn');
    if (setBtn) {
      setBtn.textContent = manualPickMode
        ? `✕ ${tr('page.manual.btn_cancel', null, 'Cancel')}`
        : `📍 ${tr('page.manual.btn_set', null, 'Set location')}`;
      setBtn.title = tr('page.manual.btn_set_title', null, 'Click then pick a point on the map to set position & floor (or Shift + Right-Click)');
      setBtn.classList.toggle('is-active', manualPickMode);
    }
    const lockBadge = manualLocDockEl.querySelector('#gh-manual-lock-badge');
    if (lockBadge) {
      if (manualFloorLockState.locked) {
        const lbl = manualFloorLockState.floorName || tr('page.layer.layered_label', null, 'Layered');
        lockBadge.textContent = `🔒 ${lbl} ×`;
        lockBadge.title = tr('page.manual.unlock_floor_title', null, 'Unlock manual floor (re-enable auto floor detection)');
        lockBadge.style.display = 'inline-flex';
      } else {
        lockBadge.style.display = 'none';
      }
    }
    try {
      let leftPx = 20;
      const sideEl = document.querySelector('aside, [class*="sidebar"], [class*="drawer-left"]');
      if (sideEl && typeof sideEl.getBoundingClientRect === 'function' && window.innerWidth > 560) {
        const r = sideEl.getBoundingClientRect();
        if (r.width >= 180 && r.width <= 460 && r.left <= 24 && r.right > 20 && r.bottom >= window.innerHeight - 200) {
          leftPx = Math.min(Math.round(r.right) + 12, Math.max(20, window.innerWidth - 260));
        }
      }
      manualLocDockEl.style.left = `${leftPx}px`;
    } catch (_) {}
  }

  function renderManualLocBanner() {
    const root = document.body || document.documentElement;
    if (!root) return;
    if (!manualLocBannerEl || !manualLocBannerEl.isConnected) {
      manualLocBannerEl = document.getElementById('gh-manual-loc-banner');
    }
    if (!manualPickMode) {
      if (manualLocBannerEl) manualLocBannerEl.classList.remove('is-visible');
      return;
    }
    if (!manualLocBannerEl) {
      manualLocBannerEl = document.createElement('div');
      manualLocBannerEl.id = 'gh-manual-loc-banner';
      const textSpan = document.createElement('span');
      textSpan.className = 'gh-manual-banner-text';

      const lockLabel = document.createElement('label');
      lockLabel.className = 'gh-manual-lock-toggle';
      const lockChk = document.createElement('input');
      lockChk.type = 'checkbox';
      lockChk.className = 'gh-manual-lock-chk';
      lockChk.checked = manualPickLockFloor;
      lockChk.addEventListener('change', () => {
        manualPickLockFloor = Boolean(lockChk.checked);
      });
      const lockTxt = document.createElement('span');
      lockTxt.className = 'gh-manual-lock-txt';
      lockLabel.appendChild(lockChk);
      lockLabel.appendChild(lockTxt);

      const cancelBtn = document.createElement('button');
      cancelBtn.type = 'button';
      cancelBtn.className = 'gh-manual-banner-cancel';
      cancelBtn.addEventListener('click', (evt) => {
        evt.preventDefault();
        evt.stopPropagation();
        setManualPickMode(false);
      });

      manualLocBannerEl.appendChild(textSpan);
      manualLocBannerEl.appendChild(lockLabel);
      manualLocBannerEl.appendChild(cancelBtn);
      root.appendChild(manualLocBannerEl);
    }
    const textSpan = manualLocBannerEl.querySelector('.gh-manual-banner-text');
    const lockChk = manualLocBannerEl.querySelector('.gh-manual-lock-chk');
    const lockTxt = manualLocBannerEl.querySelector('.gh-manual-lock-txt');
    const cancelBtn = manualLocBannerEl.querySelector('.gh-manual-banner-cancel');
    if (textSpan) textSpan.textContent = tr('page.manual.banner_pick', null, "Select floor on the map, then click your character's location (Esc to cancel)");
    if (lockChk) lockChk.checked = manualPickLockFloor;
    if (lockTxt) lockTxt.textContent = `🔒 ${tr('page.manual.lock_floor', null, 'Lock floor')}`;
    if (cancelBtn) cancelBtn.textContent = tr('page.manual.btn_cancel', null, 'Cancel');
    manualLocBannerEl.classList.add('is-visible');
  }

  function showManualLocCtx(ctx, clientX, clientY, ll) {
    const root = document.body || document.documentElement;
    if (!root) return;
    if (!manualLocCtxEl || !manualLocCtxEl.isConnected) {
      manualLocCtxEl = document.getElementById('gh-manual-loc-ctx');
    }
    if (!manualLocCtxEl) {
      manualLocCtxEl = document.createElement('div');
      manualLocCtxEl.id = 'gh-manual-loc-ctx';
      root.appendChild(manualLocCtxEl);
    }
    while (manualLocCtxEl.firstChild) {
      manualLocCtxEl.removeChild(manualLocCtxEl.firstChild);
    }
    const layer = readAdapterLayerState(ctx);
    const addItem = (label, onClick) => {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.textContent = label;
      btn.addEventListener('click', (evt) => {
        evt.preventDefault();
        evt.stopPropagation();
        closeManualLocCtx();
        onClick();
      });
      manualLocCtxEl.appendChild(btn);
    };
    addItem(tr('page.manual.ctx_set_here', { layer: layer.label }, `📍 Set location here (${layer.label})`), () => {
      submitManualLocation(ctx, ll, false);
    });
    addItem(tr('page.manual.ctx_set_lock', { layer: layer.label }, `🔒 Set location & lock floor (${layer.label})`), () => {
      submitManualLocation(ctx, ll, true);
    });
    if (manualFloorLockState.locked) {
      addItem(tr('page.manual.ctx_unlock', null, '🔓 Unlock manual floor'), () => {
        unlockManualFloor();
      });
    }
    const vw = window.innerWidth || 1280;
    const vh = window.innerHeight || 720;
    manualLocCtxEl.style.left = `${Math.max(8, Math.min(clientX, vw - 260))}px`;
    manualLocCtxEl.style.top = `${Math.max(8, Math.min(clientY, vh - 140))}px`;
    manualLocCtxEl.classList.add('is-visible');
  }

  function extractLeafletLatLngFromEvent(ctx, ev) {
    if (!ctx || !ctx.map) return null;
    if (typeof ctx.map.mouseEventToLatLng === 'function') {
      try {
        const ll = ctx.map.mouseEventToLatLng(ev);
        if (ll && Number.isFinite(ll.lat) && Number.isFinite(ll.lng)) return ll;
      } catch (e) {}
    }
    if (typeof ctx.map.containerPointToLatLng === 'function' && typeof ctx.map.getContainer === 'function') {
      try {
        const c = ctx.map.getContainer();
        const rect = c ? c.getBoundingClientRect() : null;
        if (rect) {
          const ll = ctx.map.containerPointToLatLng([ev.clientX - rect.left, ev.clientY - rect.top]);
          if (ll && Number.isFinite(ll.lat) && Number.isFinite(ll.lng)) return ll;
        }
      } catch (e) {}
    }
    return null;
  }

  async function submitManualLocation(ctx, ll, lockFloor) {
    setManualPickMode(false);
    closeManualLocCtx();
    if (!ctx || !ll || !Number.isFinite(ll.lat) || !Number.isFinite(ll.lng)) {
      showLocalizedToast('page.manual.toast_failed', null, 'Could not set manual location — check Desktop App');
      return;
    }
    ensureCalibrated(ctx);
    const mapId = activeAdapter.getCurrentMapId(ctx);
    const tf = CT.getTransform(activeAdapter.id, mapId);
    const canon = tf ? CT.leafletToCanonical(tf, ll.lat, ll.lng) : null;
    if (!canon || !Number.isFinite(canon.lat) || !Number.isFinite(canon.lng)) {
      showLocalizedToast('page.manual.toast_failed', null, 'Could not set manual location — check Desktop App');
      return;
    }
    const layer = readAdapterLayerState(ctx);
    try {
      const resp = await extRequest('/nav_command', {
        method: 'POST',
        body: {
          action: 'set_manual_location',
          map_id: mapId,
          lat: canon.lat,
          lng: canon.lng,
          is_underground: layer.is_underground,
          group_id: layer.group_id,
          floor_id: layer.floor_id,
          floor_name: layer.floor_name,
          lock_floor: Boolean(lockFloor),
          tab_id: GH_TAB_ID,
          provider_id: activeAdapter.id,
          user_initiated: true
        }
      });
      const res = resp && resp.ok ? resp.data : null;
      if (res && res.ok) {
        const resolvedLabel = res.floor_name || layer.label;
        manualFloorLockState = {
          locked: Boolean(res.manual_floor_locked),
          floorName: res.manual_floor_locked ? resolvedLabel : ''
        };
        renderManualLocDock();
        if (res.manual_floor_locked) {
          showLocalizedToast('page.manual.toast_set_locked', { layer: resolvedLabel }, `🔒 Position set & floor locked (${resolvedLabel})`);
        } else {
          showLocalizedToast('page.manual.toast_set', { layer: resolvedLabel }, `📍 Manual position set (${resolvedLabel})`);
        }
      } else {
        showLocalizedToast('page.manual.toast_failed', null, 'Could not set manual location — check Desktop App');
      }
    } catch (e) {
      showLocalizedToast('page.manual.toast_failed', null, 'Could not set manual location — check Desktop App');
    }
  }

  async function unlockManualFloor() {
    closeManualLocCtx();
    try {
      await extRequest('/nav_command', {
        method: 'POST',
        body: {
          action: 'unlock_manual_floor',
          tab_id: GH_TAB_ID,
          provider_id: activeAdapter.id,
          user_initiated: true
        }
      });
      manualFloorLockState = { locked: false, floorName: '' };
      renderManualLocDock();
      showLocalizedToast('page.manual.toast_unlocked', null, '🔓 Floor unlocked — auto detection resumed');
    } catch (e) {
      showLocalizedToast('page.manual.toast_failed', null, 'Could not set manual location — check Desktop App');
    }
  }

  function installManualLocUi() {
    renderManualLocDock();
    if (manualLocCleanup) return;
    const onPickClick = (ev) => {
      if (!manualPickMode || ev.button !== 0) return;
      const target = ev.target;
      if (target && target.closest && target.closest('#gh-manual-loc-dock, #gh-manual-loc-banner, #gh-local-sync-banner, #gh-local-sync-toast, #gh-manual-loc-ctx, #gh-focus-clear-btn, .gh-filter-star-btn, .leaflet-control-container, [class*="underground"], [class*="floor"]')) {
        return;
      }
      const mapEl = target && target.closest ? target.closest('.leaflet-container') : null;
      if (!mapEl) return;
      const ctx = getLiveContext();
      const ll = extractLeafletLatLngFromEvent(ctx, ev);
      if (!ll) return;
      ev.preventDefault();
      ev.stopPropagation();
      if (typeof ev.stopImmediatePropagation === 'function') ev.stopImmediatePropagation();
      submitManualLocation(ctx, ll, manualPickLockFloor);
    };
    const onContextMenu = (ev) => {
      if (!ev.shiftKey) return;
      const target = ev.target;
      const mapEl = target && target.closest ? target.closest('.leaflet-container') : null;
      if (!mapEl) return;
      const ctx = getLiveContext();
      const ll = extractLeafletLatLngFromEvent(ctx, ev);
      if (!ll) return;
      ev.preventDefault();
      ev.stopPropagation();
      if (typeof ev.stopImmediatePropagation === 'function') ev.stopImmediatePropagation();
      showManualLocCtx(ctx, ev.clientX, ev.clientY, ll);
    };
    const onKeyDown = (ev) => {
      if (ev.key === 'Escape') {
        if (manualLocCtxEl && manualLocCtxEl.classList.contains('is-visible')) {
          closeManualLocCtx();
        } else if (manualPickMode) {
          setManualPickMode(false);
        }
      }
    };
    const onOutsideDown = (ev) => {
      if (manualLocCtxEl && manualLocCtxEl.classList.contains('is-visible')) {
        if (!ev.target || !manualLocCtxEl.contains(ev.target)) {
          closeManualLocCtx();
        }
      }
    };
    const onWheelOrBlur = () => { closeManualLocCtx(); };
    document.addEventListener('click', onPickClick, true);
    document.addEventListener('contextmenu', onContextMenu, true);
    document.addEventListener('keydown', onKeyDown, true);
    document.addEventListener('mousedown', onOutsideDown, true);
    window.addEventListener('wheel', onWheelOrBlur, { passive: true });
    window.addEventListener('blur', onWheelOrBlur);
    manualLocCleanup = () => {
      document.removeEventListener('click', onPickClick, true);
      document.removeEventListener('contextmenu', onContextMenu, true);
      document.removeEventListener('keydown', onKeyDown, true);
      document.removeEventListener('mousedown', onOutsideDown, true);
      window.removeEventListener('wheel', onWheelOrBlur);
      window.removeEventListener('blur', onWheelOrBlur);
    };
  }

  function refreshLocalizedUi() {
    if (document.getElementById('gh-manual-loc-dock')) {
      renderManualLocDock();
    }
    if (manualPickMode || document.getElementById('gh-manual-loc-banner')) {
      renderManualLocBanner();
    }
    if (document.getElementById('gh-recenter-btn')) {
      ensureRecenterBtn();
    }
    if (document.getElementById('gh-target-lock-pill')) {
      renderTargetLockPill();
    }
    if (typeof renderFocusStars === 'function') {
      const fCtx = getLiveContext();
      if (fCtx) renderFocusStars(fCtx, activeAdapter.getCurrentMapId(fCtx));
    }
    syncPopupNavigateButtonState();
    if (activeWebRoute && activeWebRoute.active) {
      renderRouteBar(activeWebRoute);
    }
    const toastEl = document.getElementById('gh-mini-toast');
    if (toastEl && toastEl.classList.contains('is-visible') && lastToastSpec) {
      toastEl.textContent = tr(lastToastSpec.key, lastToastSpec.params, lastToastSpec.fallback);
    }
    if (typeof activeDiagModalRefresh === 'function' && document.getElementById('gh-diag-note-modal')) {
      activeDiagModalRefresh();
    }
  }

  // =========================================================================
  // 3. Context Lifecycle, Live Calibration & Player Marker Rendering
  // =========================================================================

  function bindDragUnpin(ctx) {
    const container = ctx && ctx.map && typeof ctx.map.getContainer === 'function' ? ctx.map.getContainer() : null;
    if (!container || container === boundDragContainer) return;
    if (typeof dragListenersCleanup === 'function') {
      try { dragListenersCleanup(); } catch (e) {}
      dragListenersCleanup = null;
    }
    boundDragContainer = container;
    let downTs = 0;
    let downX = 0;
    let downY = 0;
    const onDown = (ev) => {
      const pt = ev.touches ? ev.touches[0] : ev;
      if (!pt) return;
      downTs = Date.now();
      downX = pt.clientX;
      downY = pt.clientY;
    };
    const onMove = (ev) => {
      if (!downTs || !autoPanPinned) return;
      const pt = ev.touches ? ev.touches[0] : ev;
      if (!pt) return;
      const heldMs = Date.now() - downTs;
      const distPx = Math.hypot(pt.clientX - downX, pt.clientY - downY);
      if (heldMs > 100 && distPx > 20) {
        autoPanPinned = false;
        smoothAnim.wantPan = false;
        cancelSmoothAnim();
        ensureRecenterBtn();
      }
    };
    const onUp = () => { downTs = 0; };
    container.addEventListener('mousedown', onDown, { passive: true });
    container.addEventListener('mousemove', onMove, { passive: true });
    window.addEventListener('mouseup', onUp, { passive: true });
    container.addEventListener('touchstart', onDown, { passive: true });
    container.addEventListener('touchmove', onMove, { passive: true });
    window.addEventListener('touchend', onUp, { passive: true });
    window.addEventListener('touchcancel', onUp, { passive: true });
    dragListenersCleanup = () => {
      container.removeEventListener('mousedown', onDown);
      container.removeEventListener('mousemove', onMove);
      window.removeEventListener('mouseup', onUp);
      container.removeEventListener('touchstart', onDown);
      container.removeEventListener('touchmove', onMove);
      window.removeEventListener('touchend', onUp);
      window.removeEventListener('touchcancel', onUp);
    };
  }

  function cleanupMapOverlays() {
    cancelSmoothAnim();
    smoothAnim.ctx = null;
    smoothAnim.wantPan = false;
    try {
      if (playerMarker && typeof playerMarker.remove === 'function') playerMarker.remove();
    } catch (e) {}
    playerMarker = null;
    if (playerBoundMap && playerMoveHandler && typeof playerBoundMap.off === 'function') {
      try { playerBoundMap.off('move zoom viewreset zoomend', playerMoveHandler); } catch (e) {}
    }
    playerBoundMap = null;
    playerMoveHandler = null;
    if (playerDomEl && playerDomEl.parentNode) playerDomEl.parentNode.removeChild(playerDomEl);
    playerDomEl = null;
    if (tspBoundMap && tspMoveHandler && typeof tspBoundMap.off === 'function') {
      try { tspBoundMap.off('move zoom viewreset zoomend', tspMoveHandler); } catch (e) {}
    }
    tspBoundMap = null;
    tspMoveHandler = null;
    if (tspSvgEl && tspSvgEl.parentNode) tspSvgEl.parentNode.removeChild(tspSvgEl);
    tspSvgEl = null;
    clearTargetReticleOverlay();
    if (typeof dragListenersCleanup === 'function') {
      try { dragListenersCleanup(); } catch (e) {}
      dragListenersCleanup = null;
    }
    boundDragContainer = null;
  }

  function getLiveContext() {
    if (activeCtx && activeAdapter.isAlive(activeCtx)) {
      return activeCtx;
    }
    // Map recreated by SPA navigation -> tear down stale overlays & rebind
    if (activeCtx) {
      cleanupMapOverlays();
      if (typeof storeUnsub === 'function') {
        try { storeUnsub(); } catch (e) {}
        storeUnsub = null;
      }
    }
    const next = activeAdapter.findContext();
    if (!next) {
      activeCtx = null;
      return null;
    }
    activeCtx = next;
    lastObservedMapId = activeAdapter.getCurrentMapId(activeCtx);
    bindDragUnpin(activeCtx);
    if (typeof activeAdapter.subscribe === 'function') {
      storeUnsub = activeAdapter.subscribe(activeCtx, ({ filterChanged, mapChanged, routeChanged, foundChanged, authChanged }) => {
        if (mapChanged) {
          syncRouteOverlayForMapChange(activeCtx);
        }
        if (routeChanged) {
          syncNativeProviderRoute(activeCtx);
        } else if (foundChanged) {
          syncActiveRouteMarkedIds(activeCtx);
        }
        if (authChanged && activeCtx) {
          activeCtx._ghFoundHydratedOnce = false;
        }
        if (localSyncCtrl && (foundChanged || mapChanged || authChanged)) {
          localSyncCtrl.scheduleSnapshot({ force: Boolean(authChanged) });
        }
        if (filterChanged || foundChanged || mapChanged || routeChanged) {
          pushNearbyPins(activeCtx, {
            force: true,
            filterChanged: Boolean(filterChanged),
            foundChanged: Boolean(foundChanged),
            userInitiated: true
          });
        }
      });
    }
    ensureCalibrated(activeCtx);
    return activeCtx;
  }

  async function ensureCalibrated(ctx, force = false) {
    if (!ctx || calibrationInFlight) return;
    const mapId = activeAdapter.getCurrentMapId(ctx);
    const nowTs = Date.now();
    if (
      !force &&
      lastCalibrationCheckMapId === mapId &&
      lastCalibratedKey.startsWith(`${activeAdapter.id}:${mapId}:`) &&
      (nowTs - lastCalibrationCheckTs) < 15000
    ) {
      return;
    }
    lastCalibrationCheckTs = nowTs;
    lastCalibrationCheckMapId = mapId;
    const anchors = activeAdapter.collectCalibrationAnchors(ctx, mapId);
    const key = `${activeAdapter.id}:${mapId}:${anchors.length}`;
    if (!force && key === lastCalibratedKey) return;
    if (anchors.length < 3) {
      // Rely on verified default seed until map loads anchors
      return;
    }
    calibrationInFlight = true;
    try {
      const resp = await extRequest('/calibrate_provider', {
        method: 'POST',
        body: {
          provider: activeAdapter.id,
          map_id: mapId,
          swap_lat_lng: activeAdapter.id === 'kongying',
          anchors: anchors.slice(0, 1200)
        }
      });
      if (resp && resp.ok && resp.data && resp.data.ok && resp.data.transform) {
        CT.setTransform(activeAdapter.id, mapId, resp.data.transform);
        lastCalibratedKey = key;
        pushNearbyPins(ctx, { force: true, filterChanged: false, userInitiated: false });
        syncTargetReticleOverlay(ctx);
        if (typeof activeAdapter.getActiveNativeRoute === 'function' && activeAdapter.getActiveNativeRoute(ctx)) {
          syncNativeProviderRoute(ctx, { force: true, preserveSection: true, silent: true });
        } else if (activeWebRoute && activeWebRoute.active) {
          renderWebRouteOverlay(ctx, activeWebRoute);
        } else if (activeTspRoute) {
          drawRouteOverlaySvg(ctx, activeTspRoute, 'tsp');
        }
      }
    } catch (e) {
    } finally {
      calibrationInFlight = false;
    }
  }

  const PLAYER_FOV_GRADIENT_ID = 'ghProvFovGrad';
  const PLAYER_FOV_WEDGE_D = 'M40 40 L16 8 A38 38 0 0 1 64 8 Z';
  const PLAYER_FOV_RIM_D = 'M16 8 A38 38 0 0 1 64 8';
  const PLAYER_ARROW_OUTER_D = 'M16 3 L25.5 25 L16 20 L6.5 25 Z';
  const PLAYER_ARROW_INNER_D = 'M16 7.0 L22.2 21.8 L16 18.4 L9.8 21.8 Z';
  const PLAYER_ARROW_STAR_D = 'M16 12.2 L17.1 14.5 L19.4 15.6 L17.1 16.7 L16 19.0 L14.9 16.7 L12.6 15.6 L14.9 14.5 Z';

  function buildPlayerMarkerHtml() {
    return `
      <div class="gh-player-marker-wrap">
        <div class="gh-player-pulse"></div>
        <svg class="gh-player-fov-svg" viewBox="0 0 80 80" aria-hidden="true">
          <defs>
            <radialGradient id="${PLAYER_FOV_GRADIENT_ID}" cx="50%" cy="50%" r="50%">
              <stop offset="0%" stop-color="#38bdf8" stop-opacity="0.52"/>
              <stop offset="100%" stop-color="#38bdf8" stop-opacity="0"/>
            </radialGradient>
          </defs>
          <path d="${PLAYER_FOV_WEDGE_D}" fill="url(#${PLAYER_FOV_GRADIENT_ID})"/>
          <path d="${PLAYER_FOV_RIM_D}" fill="none" stroke="#D3BC8E" stroke-opacity="0.72" stroke-width="1.5"/>
        </svg>
        <svg class="gh-player-arrow-svg" viewBox="0 0 32 32" aria-hidden="true">
          <path d="${PLAYER_ARROW_OUTER_D}" fill="#7EE8FF" stroke="#141822" stroke-width="2.4" stroke-linejoin="round" paint-order="stroke fill"/>
          <path d="${PLAYER_ARROW_INNER_D}" fill="none" stroke="#F0FCFF" stroke-width="1.15" stroke-linejoin="round"/>
          <path d="${PLAYER_ARROW_STAR_D}" fill="#D3BC8E" stroke="#141822" stroke-width="1.0" stroke-linejoin="round" paint-order="stroke fill"/>
        </svg>
      </div>
    `;
  }

  function buildPlayerMarkerNode() {
    const SVG_NS = 'http://www.w3.org/2000/svg';
    const svgEl = (tag, attrs) => {
      const node = document.createElementNS(SVG_NS, tag);
      if (attrs) {
        for (const [k, v] of Object.entries(attrs)) {
          node.setAttribute(k, v);
        }
      }
      return node;
    };
    const wrap = document.createElement('div');
    wrap.className = 'gh-player-marker-wrap';
    const pulse = document.createElement('div');
    pulse.className = 'gh-player-pulse';
    wrap.appendChild(pulse);

    const fovSvg = svgEl('svg', { class: 'gh-player-fov-svg', viewBox: '0 0 80 80', 'aria-hidden': 'true' });
    const defs = svgEl('defs');
    const grad = svgEl('radialGradient', { id: PLAYER_FOV_GRADIENT_ID, cx: '50%', cy: '50%', r: '50%' });
    grad.appendChild(svgEl('stop', { offset: '0%', 'stop-color': '#38bdf8', 'stop-opacity': '0.52' }));
    grad.appendChild(svgEl('stop', { offset: '100%', 'stop-color': '#38bdf8', 'stop-opacity': '0' }));
    defs.appendChild(grad);
    fovSvg.appendChild(defs);
    fovSvg.appendChild(svgEl('path', { d: PLAYER_FOV_WEDGE_D, fill: `url(#${PLAYER_FOV_GRADIENT_ID})` }));
    fovSvg.appendChild(svgEl('path', { d: PLAYER_FOV_RIM_D, fill: 'none', stroke: '#D3BC8E', 'stroke-opacity': '0.72', 'stroke-width': '1.5' }));
    wrap.appendChild(fovSvg);

    const arrowSvg = svgEl('svg', { class: 'gh-player-arrow-svg', viewBox: '0 0 32 32', 'aria-hidden': 'true' });
    arrowSvg.appendChild(svgEl('path', { d: PLAYER_ARROW_OUTER_D, fill: '#7EE8FF', stroke: '#141822', 'stroke-width': '2.4', 'stroke-linejoin': 'round', 'paint-order': 'stroke fill' }));
    arrowSvg.appendChild(svgEl('path', { d: PLAYER_ARROW_INNER_D, fill: 'none', stroke: '#F0FCFF', 'stroke-width': '1.15', 'stroke-linejoin': 'round' }));
    arrowSvg.appendChild(svgEl('path', { d: PLAYER_ARROW_STAR_D, fill: '#D3BC8E', stroke: '#141822', 'stroke-width': '1.0', 'stroke-linejoin': 'round', 'paint-order': 'stroke fill' }));
    wrap.appendChild(arrowSvg);
    return wrap;
  }

  function cancelSmoothAnim() {
    if (smoothAnim.rafId !== null) {
      try { cancelAnimationFrame(smoothAnim.rafId); } catch (e) {}
      smoothAnim.rafId = null;
    }
    smoothAnim.lastTs = 0;
    smoothAnim.lastPanTs = 0;
  }

  function applyPlayerMarkerPose(ll, dir, hasFov, rot) {
    if (playerMarker && typeof playerMarker.setLatLng === 'function') {
      playerMarker.setLatLng(ll);
    } else if (playerDomEl && activeCtx && activeCtx.map && typeof activeCtx.map.latLngToLayerPoint === 'function') {
      const pt = activeCtx.map.latLngToLayerPoint(ll);
      playerDomEl.style.transform = `translate3d(${(pt.x - 22).toFixed(2)}px, ${(pt.y - 22).toFixed(2)}px, 0)`;
    }
    const rootEl = playerMarker && typeof playerMarker.getElement === 'function'
      ? playerMarker.getElement()
      : playerDomEl;
    const wrap = rootEl && rootEl.querySelector
      ? (rootEl.classList.contains('gh-player-marker-wrap') ? rootEl : rootEl.querySelector('.gh-player-marker-wrap'))
      : null;
    if (wrap) {
      wrap.style.setProperty('--gh-dir', dir.toFixed(1));
      wrap.style.setProperty('--gh-rot', rot.toFixed(1));
      wrap.classList.toggle('gh-has-fov', hasFov);
    }
  }

  function smoothAnimTick(ts) {
    smoothAnim.rafId = null;
    if (document.hidden || !smoothAnim.ctx || !smoothAnim.ctx.map) {
      smoothAnim.lastTs = 0;
      return;
    }
    const rawDt = smoothAnim.lastTs ? (ts - smoothAnim.lastTs) / 1000 : 1 / 60;
    smoothAnim.lastTs = ts;
    const dt = Math.max(0.001, Math.min(0.05, Number.isFinite(rawDt) ? rawDt : 1 / 60));
    const posAlpha = 1 - Math.exp(-dt * 14);
    const angAlpha = 1 - Math.exp(-dt * 18);
    const panAlpha = 1 - Math.exp(-dt * 12);

    if (smoothAnim.tgtLat !== null && smoothAnim.tgtLng !== null) {
      if (smoothAnim.curLat === null || smoothAnim.curLng === null) {
        smoothAnim.curLat = smoothAnim.tgtLat;
        smoothAnim.curLng = smoothAnim.tgtLng;
      } else {
        smoothAnim.curLat += (smoothAnim.tgtLat - smoothAnim.curLat) * posAlpha;
        smoothAnim.curLng += (smoothAnim.tgtLng - smoothAnim.curLng) * posAlpha;
      }
    }
    if (smoothAnim.tgtDir !== null) {
      smoothAnim.curDir = smoothAnim.curDir === null
        ? smoothAnim.tgtDir
        : smoothAnim.curDir + (smoothAnim.tgtDir - smoothAnim.curDir) * angAlpha;
    }
    if (smoothAnim.hasFov && smoothAnim.tgtRot !== null) {
      smoothAnim.curRot = smoothAnim.curRot === null
        ? smoothAnim.tgtRot
        : smoothAnim.curRot + (smoothAnim.tgtRot - smoothAnim.curRot) * angAlpha;
    }

    const posSpan = Math.max(Math.abs(smoothAnim.tgtLat || 0), Math.abs(smoothAnim.tgtLng || 0), 1);
    const posEps = posSpan > 10 ? 0.08 : 1e-6;
    const posErr = (smoothAnim.curLat !== null && smoothAnim.tgtLat !== null)
      ? Math.hypot(smoothAnim.tgtLat - smoothAnim.curLat, smoothAnim.tgtLng - smoothAnim.curLng)
      : 0;
    const dirErr = (smoothAnim.curDir !== null && smoothAnim.tgtDir !== null)
      ? Math.abs(smoothAnim.tgtDir - smoothAnim.curDir)
      : 0;
    const rotErr = (smoothAnim.hasFov && smoothAnim.curRot !== null && smoothAnim.tgtRot !== null)
      ? Math.abs(smoothAnim.tgtRot - smoothAnim.curRot)
      : 0;

    if (posErr < posEps && smoothAnim.tgtLat !== null) {
      smoothAnim.curLat = smoothAnim.tgtLat;
      smoothAnim.curLng = smoothAnim.tgtLng;
    }
    if (dirErr < 0.15 && smoothAnim.tgtDir !== null) smoothAnim.curDir = smoothAnim.tgtDir;
    if (rotErr < 0.15 && smoothAnim.hasFov && smoothAnim.tgtRot !== null) smoothAnim.curRot = smoothAnim.tgtRot;

    let panErr = 0;
    if (smoothAnim.wantPan && autoPanPinned && !routeInspecting && smoothAnim.tgtLat !== null && smoothAnim.tgtLng !== null) {
      const map = smoothAnim.ctx.map;
      const curC = typeof map.getCenter === 'function' ? map.getCenter() : null;
      const baseLat = smoothAnim.panLat !== null ? smoothAnim.panLat : (curC ? curC.lat : smoothAnim.tgtLat);
      const baseLng = smoothAnim.panLng !== null ? smoothAnim.panLng : (curC ? curC.lng : smoothAnim.tgtLng);
      const nLat = baseLat + (smoothAnim.tgtLat - baseLat) * panAlpha;
      const nLng = baseLng + (smoothAnim.tgtLng - baseLng) * panAlpha;
      panErr = Math.hypot(smoothAnim.tgtLat - nLat, smoothAnim.tgtLng - nLng);
      const fLat = panErr < posEps ? smoothAnim.tgtLat : nLat;
      const fLng = panErr < posEps ? smoothAnim.tgtLng : nLng;
      const moveDist = Math.hypot(fLat - baseLat, fLng - baseLng);
      const settlingFinal = panErr < posEps && moveDist > posEps * 0.05;
      const panIntervalOk = (ts - (smoothAnim.lastPanTs || 0)) >= 75;
      if (settlingFinal || (panIntervalOk && moveDist >= posEps * 0.25)) {
        smoothAnim.lastPanTs = ts;
        smoothAnim.panLat = fLat;
        smoothAnim.panLng = fLng;
        if (typeof map.panTo === 'function') {
          map.panTo([fLat, fLng], { animate: false });
        }
      }
      if (panErr < posEps) panErr = 0;
    }

    if (smoothAnim.curLat !== null && smoothAnim.curLng !== null) {
      const llNow = [smoothAnim.curLat, smoothAnim.curLng];
      lastPlayerState = { ll: llNow };
      applyPlayerMarkerPose(llNow, smoothAnim.curDir || 0, smoothAnim.hasFov, smoothAnim.curRot || 0);
    }

    if (posErr >= posEps || panErr >= posEps || dirErr >= 0.15 || rotErr >= 0.15) {
      smoothAnim.rafId = requestAnimationFrame(smoothAnimTick);
    } else {
      smoothAnim.lastTs = 0;
    }
  }

  function scheduleSmoothAnim() {
    if (document.hidden || typeof requestAnimationFrame !== 'function') return;
    if (smoothAnim.rafId === null) {
      smoothAnim.rafId = requestAnimationFrame(smoothAnimTick);
    }
  }

  let streamerMarker = null;
  let streamerDomEl = null;
  let streamerDomMap = null;
  let streamerDomLl = null;
  let streamerStaleTimer = null;

  function formatStreamerPillText(data) {
    const cd = Number(data && data.cooldown_s) || 0;
    const dist = (data && typeof data.distance_m === 'number' && Number.isFinite(data.distance_m))
      ? `${Math.round(data.distance_m)}m`
      : '';
    let base = cd > 0 ? `⏳ ${cd}s` : (data && data.paused ? `⏸ ${dist}`.trim() : `▶ ${dist}`.trim());
    const tp = data && typeof data.tp_hint === 'string' ? data.tp_hint.trim() : '';
    if (tp) base = `${base} ↗ ${tp}`;
    else if (data && data.is_underground) base = `${base} · UG`;
    return base;
  }

  function repositionStreamerDom() {
    if (!streamerDomEl || !streamerDomMap || !streamerDomLl) return;
    try {
      if (typeof streamerDomMap.latLngToLayerPoint === 'function') {
        const pt = streamerDomMap.latLngToLayerPoint(streamerDomLl);
        if (pt && Number.isFinite(pt.x) && Number.isFinite(pt.y)) {
          streamerDomEl.style.transform = `translate3d(${(pt.x - 20).toFixed(1)}px, ${(pt.y - 20).toFixed(1)}px, 0)`;
        }
      }
    } catch (e) {}
  }

  function clearStreamerMarker() {
    if (streamerStaleTimer) {
      clearTimeout(streamerStaleTimer);
      streamerStaleTimer = null;
    }
    if (streamerMarker) {
      try { streamerMarker.remove(); } catch (e) {}
      streamerMarker = null;
    }
    if (streamerDomEl) {
      if (streamerDomMap && typeof streamerDomMap.off === 'function') {
        try { streamerDomMap.off('move zoom viewreset zoomend', repositionStreamerDom); } catch (e) {}
      }
      try { streamerDomEl.remove(); } catch (e) {}
      streamerDomEl = null;
      streamerDomMap = null;
    }
    streamerDomLl = null;
  }

  function handleVideoFollowStreamer(data) {
    try {
      if (!data || data.active === false || typeof data.lat !== 'number' || typeof data.lng !== 'number') {
        clearStreamerMarker();
        return;
      }
      const ctx = getLiveContext();
      if (!ctx || !ctx.map) return;
      const targetMapId = data.map_id ? parseInt(data.map_id, 10) : 2;
      if (activeAdapter.getCurrentMapId(ctx) !== targetMapId) {
        clearStreamerMarker();
        return;
      }
      ensureCalibrated(ctx);
      const tf = CT.getTransform(activeAdapter.id, targetMapId);
      const ll = tf ? CT.canonicalToLeaflet(tf, data.lat, data.lng) : null;
      if (!ll) return;

      if (streamerStaleTimer) clearTimeout(streamerStaleTimer);
      streamerStaleTimer = setTimeout(clearStreamerMarker, 7500);

      const dir = Number.isFinite(Number(data.heading_deg)) ? Number(data.heading_deg) : 0;
      const pillText = formatStreamerPillText(data);
      const paused = Boolean(data.paused);
      const map = ctx.map;

      const applyProps = (rootEl) => {
        const wrap = rootEl && rootEl.classList && rootEl.classList.contains('gh-streamer-marker-wrap')
          ? rootEl
          : (rootEl ? rootEl.querySelector('.gh-streamer-marker-wrap') : null);
        if (!wrap) return;
        wrap.style.setProperty('--gh-sdir', dir.toFixed(1));
        wrap.classList.toggle('is-paused', paused);
        const pill = wrap.querySelector('.gh-streamer-pill');
        if (pill) pill.textContent = pillText;
      };

      let pane = typeof map.getPane === 'function' ? map.getPane('ghPlayerPane') : null;
      if (!pane && typeof map.createPane === 'function') {
        pane = map.createPane('ghPlayerPane');
        if (pane) {
          pane.style.zIndex = '690';
          pane.style.pointerEvents = 'none';
        }
      }

      if (window.L && typeof window.L.marker === 'function' && typeof window.L.divIcon === 'function') {
        if (streamerDomEl) {
          clearStreamerMarker();
          streamerStaleTimer = setTimeout(clearStreamerMarker, 7500);
        }
        if (!streamerMarker) {
          streamerMarker = window.L.marker(ll, {
            icon: window.L.divIcon({
              className: 'gh-streamer-leaflet-icon',
              html: '<div class="gh-streamer-marker-wrap"><svg class="gh-streamer-arrow-svg" viewBox="0 0 32 32" aria-hidden="true"><path d="M16 3 L26 26 L16 20.5 L6 26 Z" fill="#F472B6" stroke="#FDF2F8" stroke-width="1.8" stroke-linejoin="round"/></svg><span class="gh-streamer-pill"></span></div>',
              iconSize: [40, 40],
              iconAnchor: [20, 20]
            }),
            interactive: false,
            zIndexOffset: 8900,
            pane: pane ? 'ghPlayerPane' : undefined
          }).addTo(map);
        } else {
          streamerMarker.setLatLng(ll);
        }
        applyProps(typeof streamerMarker.getElement === 'function' ? streamerMarker.getElement() : null);
        return;
      }

      const hostPane = pane || (typeof map.getPane === 'function' ? map.getPane('overlayPane') : null) || map._container;
      if (!hostPane) return;
      if (!streamerDomEl || !streamerDomEl.isConnected || streamerDomMap !== map) {
        if (streamerDomMap && typeof streamerDomMap.off === 'function') {
          try { streamerDomMap.off('move zoom viewreset zoomend', repositionStreamerDom); } catch (e) {}
        }
        if (streamerDomEl) streamerDomEl.remove();
        streamerDomEl = document.createElement('div');
        streamerDomEl.id = 'gh-streamer-marker-dom';
        streamerDomEl.style.cssText = 'position:absolute;left:0;top:0;width:40px;height:40px;z-index:8900;pointer-events:none;will-change:transform;';
        const wrap = document.createElement('div');
        wrap.className = 'gh-streamer-marker-wrap';
        const svgNS = 'http://www.w3.org/2000/svg';
        const svg = document.createElementNS(svgNS, 'svg');
        svg.setAttribute('class', 'gh-streamer-arrow-svg');
        svg.setAttribute('viewBox', '0 0 32 32');
        svg.setAttribute('aria-hidden', 'true');
        const path = document.createElementNS(svgNS, 'path');
        path.setAttribute('d', 'M16 3 L26 26 L16 20.5 L6 26 Z');
        path.setAttribute('fill', '#F472B6');
        path.setAttribute('stroke', '#FDF2F8');
        path.setAttribute('stroke-width', '1.8');
        path.setAttribute('stroke-linejoin', 'round');
        svg.appendChild(path);
        wrap.appendChild(svg);
        const pill = document.createElement('span');
        pill.className = 'gh-streamer-pill';
        wrap.appendChild(pill);
        streamerDomEl.appendChild(wrap);
        hostPane.appendChild(streamerDomEl);
        streamerDomMap = map;
        if (typeof map.on === 'function') {
          map.on('move zoom viewreset zoomend', repositionStreamerDom);
        }
      }
      streamerDomLl = ll;
      applyProps(streamerDomEl);
      repositionStreamerDom();
    } catch (e) {}
  }

  function updatePlayerMarker(ctx, leafletLatLng, headingDeg, cameraHeadingDeg, opts = null) {
    if (!ctx || !ctx.map || !leafletLatLng) return;
    const map = ctx.map;
    const dir = Number.isFinite(headingDeg) ? unwrapAngle(prevArrowAngle, headingDeg) : (prevArrowAngle || 0);
    prevArrowAngle = dir;
    const hasFov = Number.isFinite(cameraHeadingDeg);
    const rot = hasFov ? unwrapAngle(prevFovAngle, cameraHeadingDeg) : (prevFovAngle || 0);
    if (hasFov) prevFovAngle = rot;

    const animate = Boolean(opts && opts.animate && !document.hidden);
    const snapNow = !animate || smoothAnim.ctx !== ctx || smoothAnim.curLat === null || smoothAnim.curLng === null;
    smoothAnim.ctx = ctx;
    smoothAnim.tgtLat = leafletLatLng[0];
    smoothAnim.tgtLng = leafletLatLng[1];
    smoothAnim.tgtDir = dir;
    smoothAnim.tgtRot = rot;
    smoothAnim.hasFov = hasFov;
    if (snapNow) {
      smoothAnim.curLat = leafletLatLng[0];
      smoothAnim.curLng = leafletLatLng[1];
      smoothAnim.curDir = dir;
      smoothAnim.curRot = rot;
    }
    lastHiddenHeadingState = { ll: leafletLatLng, heading: headingDeg, cameraHeading: cameraHeadingDeg };
    if (document.hidden) {
      cancelSmoothAnim();
      return;
    }

    let pane = typeof map.getPane === 'function' ? map.getPane('ghPlayerPane') : null;
    if (!pane && typeof map.createPane === 'function') {
      pane = map.createPane('ghPlayerPane');
      if (pane) {
        pane.style.zIndex = '690';
        pane.style.pointerEvents = 'none';
      }
    }

    const applyVars = (rootEl) => {
      const wrap = rootEl && rootEl.querySelector ? (rootEl.classList.contains('gh-player-marker-wrap') ? rootEl : rootEl.querySelector('.gh-player-marker-wrap')) : null;
      if (!wrap) return;
      wrap.style.setProperty('--gh-dir', smoothAnim.curDir.toFixed(1));
      wrap.style.setProperty('--gh-rot', smoothAnim.curRot.toFixed(1));
      wrap.classList.toggle('gh-has-fov', hasFov);
    };

    const drawLl = [smoothAnim.curLat, smoothAnim.curLng];
    if (window.L && typeof window.L.marker === 'function' && typeof window.L.divIcon === 'function') {
      if (!playerMarker) {
        playerMarker = window.L.marker(drawLl, {
          icon: window.L.divIcon({
            className: 'gh-player-leaflet-icon',
            html: buildPlayerMarkerHtml(),
            iconSize: [44, 44],
            iconAnchor: [22, 22]
          }),
          interactive: false,
          zIndexOffset: 9000,
          pane: pane ? 'ghPlayerPane' : undefined
        }).addTo(map);
      } else if (snapNow) {
        playerMarker.setLatLng(drawLl);
      }
      applyVars(typeof playerMarker.getElement === 'function' ? playerMarker.getElement() : null);
      if (!snapNow || smoothAnim.wantPan) scheduleSmoothAnim();
      return;
    }

    // Fallback DOM marker repositioned via map.latLngToLayerPoint (for bundled Leaflet like Kongying v3)
    const hostPane = pane || (typeof map.getPane === 'function' ? map.getPane('overlayPane') : null) || map._container;
    if (!playerDomEl && hostPane) {
      playerDomEl = document.createElement('div');
      playerDomEl.id = 'gh-player-marker-dom';
      playerDomEl.style.position = 'absolute';
      playerDomEl.style.left = '0';
      playerDomEl.style.top = '0';
      playerDomEl.style.pointerEvents = 'none';
      playerDomEl.style.zIndex = '690';
      playerDomEl.replaceChildren(buildPlayerMarkerNode());
      hostPane.appendChild(playerDomEl);
      playerMoveHandler = () => {
        if (!playerDomEl || !lastPlayerState || !activeCtx || !activeCtx.map) return;
        const pt = activeCtx.map.latLngToLayerPoint(lastPlayerState.ll);
        playerDomEl.style.transform = `translate3d(${(pt.x - 22).toFixed(2)}px, ${(pt.y - 22).toFixed(2)}px, 0)`;
      };
      map.on('move zoom viewreset zoomend', playerMoveHandler);
      playerBoundMap = map;
    }
    lastPlayerState = { ll: drawLl };
    if (playerDomEl && typeof map.latLngToLayerPoint === 'function') {
      if (snapNow) {
        const pt = map.latLngToLayerPoint(drawLl);
        playerDomEl.style.transform = `translate3d(${(pt.x - 22).toFixed(2)}px, ${(pt.y - 22).toFixed(2)}px, 0)`;
      }
      applyVars(playerDomEl);
    }
    if (!snapNow || smoothAnim.wantPan) scheduleSmoothAnim();
  }

  const TARGET_PANE_NAME = 'ghTargetPane';
  const TARGET_PANE_Z = 680;
  const TARGET_RETICLE_CORNER_PATHS = [
    'M 3 17 L 3 5.5 Q 3 3 5.5 3 L 17 3 Q 6 6 3 17 Z',
    'M 43 3 L 54.5 3 Q 57 3 57 5.5 L 57 17 Q 54 6 43 3 Z',
    'M 57 43 L 57 54.5 Q 57 57 54.5 57 L 43 57 Q 54 54 57 43 Z',
    'M 17 57 L 5.5 57 Q 3 57 3 54.5 L 3 43 Q 6 54 17 57 Z'
  ];

  function sanitizeHexColor(raw) {
    const s = typeof raw === 'string' ? raw.trim() : '';
    return /^#[0-9a-fA-F]{3,8}$/.test(s) ? s : '';
  }

  function isTargetForThisProvider(target, targetProvider) {
    if (!target || typeof target !== 'object') return false;
    const tid = target.id !== undefined && target.id !== null ? String(target.id).trim() : '';
    const lat = Number(target.lat);
    const lng = Number(target.lng);
    if (!tid || !Number.isFinite(lat) || !Number.isFinite(lng)) return false;
    const provHint = typeof targetProvider === 'string' ? targetProvider.trim().toLowerCase() : '';
    if (provHint && provHint !== activeAdapter.id) return false;
    if (tid.startsWith(`${activeAdapter.id}:`)) return true;
    return !tid.includes(':') && Boolean(target.is_route_stop) && provHint === activeAdapter.id;
  }

  function normalizeNavTarget(raw) {
    if (!raw || typeof raw !== 'object') return null;
    const id = raw.id !== undefined && raw.id !== null ? String(raw.id).trim() : '';
    const lat = Number(raw.lat);
    const lng = Number(raw.lng);
    if (!id || !Number.isFinite(lat) || !Number.isFinite(lng)) return null;
    const mapIdRaw = Number(raw.map_id);
    const ctx = activeCtx && activeAdapter.isAlive(activeCtx) ? activeCtx : null;
    const mapId = Number.isFinite(mapIdRaw) && mapIdRaw > 0
      ? Math.trunc(mapIdRaw)
      : (ctx ? activeAdapter.getCurrentMapId(ctx) : 2);
    const isLocked = Boolean(raw.is_locked);
    const isRouteStop = Boolean(raw.is_route_stop);
    let mode = typeof raw.mode === 'string' ? raw.mode.trim().toLowerCase() : '';
    if (mode !== 'locked' && mode !== 'route' && mode !== 'auto') {
      mode = isLocked ? 'locked' : (isRouteStop ? 'route' : 'auto');
    }
    const accent = sanitizeHexColor(raw.accent);
    return {
      id,
      name: String(raw.name || raw.category || `Pin #${id}`),
      lat,
      lng,
      map_id: mapId,
      is_locked: isLocked || mode === 'locked',
      is_route_stop: isRouteStop || mode === 'route',
      mode,
      accent: accent || null
    };
  }

  function ensureTargetPane(map) {
    try {
      if (!map || typeof map.getPane !== 'function') return null;
      let pane = map.getPane(TARGET_PANE_NAME);
      if (!pane && typeof map.createPane === 'function') {
        pane = map.createPane(TARGET_PANE_NAME);
      }
      if (pane) {
        pane.style.zIndex = String(TARGET_PANE_Z);
        pane.style.pointerEvents = 'none';
      }
      return pane || null;
    } catch (e) {
      return null;
    }
  }

  const TARGET_RETICLE_LOCK_SVG =
    '<svg viewBox="0 0 16 16" fill="none">' +
      '<path d="M5.2 7.2V5.3a2.8 2.8 0 0 1 5.6 0v1.9" stroke="#FCD34D" stroke-width="1.9" stroke-linecap="round"/>' +
      '<rect x="3.2" y="7.1" width="9.6" height="6.8" rx="1.7" fill="#FCD34D"/>' +
      '<circle cx="8" cy="10.1" r="1.15" fill="#141822"/>' +
      '<path d="M8 10.6v1.9" stroke="#141822" stroke-width="1.15" stroke-linecap="round"/>' +
    '</svg>';

  function buildTargetReticleHtml() {
    const paths = TARGET_RETICLE_CORNER_PATHS
      .map((d) => `<path class="gh-reticle-corner" d="${d}"/>`)
      .join('');
    return (
      '<div class="gh-target-reticle-wrap is-auto">' +
        '<div class="gh-target-reticle-halo"></div>' +
        `<svg class="gh-target-reticle-svg" viewBox="0 0 60 60" aria-hidden="true">${paths}</svg>` +
        `<div class="gh-target-reticle-lock" aria-hidden="true">${TARGET_RETICLE_LOCK_SVG}</div>` +
      '</div>'
    );
  }

  function createTargetReticleWrapNode() {
    const SVG_NS = 'http://www.w3.org/2000/svg';
    const wrap = document.createElement('div');
    wrap.className = 'gh-target-reticle-wrap is-auto';
    const halo = document.createElement('div');
    halo.className = 'gh-target-reticle-halo';
    wrap.appendChild(halo);
    const svg = document.createElementNS(SVG_NS, 'svg');
    svg.setAttribute('class', 'gh-target-reticle-svg');
    svg.setAttribute('viewBox', '0 0 60 60');
    svg.setAttribute('aria-hidden', 'true');
    for (const d of TARGET_RETICLE_CORNER_PATHS) {
      const p = document.createElementNS(SVG_NS, 'path');
      p.setAttribute('class', 'gh-reticle-corner');
      p.setAttribute('d', d);
      svg.appendChild(p);
    }
    wrap.appendChild(svg);

    const lockEl = document.createElement('div');
    lockEl.className = 'gh-target-reticle-lock';
    lockEl.setAttribute('aria-hidden', 'true');
    const lockSvg = document.createElementNS(SVG_NS, 'svg');
    lockSvg.setAttribute('viewBox', '0 0 16 16');
    lockSvg.setAttribute('fill', 'none');
    const shackle = document.createElementNS(SVG_NS, 'path');
    shackle.setAttribute('d', 'M5.2 7.2V5.3a2.8 2.8 0 0 1 5.6 0v1.9');
    shackle.setAttribute('stroke', '#FCD34D');
    shackle.setAttribute('stroke-width', '1.9');
    shackle.setAttribute('stroke-linecap', 'round');
    lockSvg.appendChild(shackle);
    const body = document.createElementNS(SVG_NS, 'rect');
    body.setAttribute('x', '3.2');
    body.setAttribute('y', '7.1');
    body.setAttribute('width', '9.6');
    body.setAttribute('height', '6.8');
    body.setAttribute('rx', '1.7');
    body.setAttribute('fill', '#FCD34D');
    lockSvg.appendChild(body);
    const hole = document.createElementNS(SVG_NS, 'circle');
    hole.setAttribute('cx', '8');
    hole.setAttribute('cy', '10.1');
    hole.setAttribute('r', '1.15');
    hole.setAttribute('fill', '#141822');
    lockSvg.appendChild(hole);
    const slot = document.createElementNS(SVG_NS, 'path');
    slot.setAttribute('d', 'M8 10.6v1.9');
    slot.setAttribute('stroke', '#141822');
    slot.setAttribute('stroke-width', '1.15');
    slot.setAttribute('stroke-linecap', 'round');
    lockSvg.appendChild(slot);
    lockEl.appendChild(lockSvg);
    wrap.appendChild(lockEl);

    return wrap;
  }

  function applyTargetReticleProps(rootEl, target, boxSize) {
    const wrap = rootEl && rootEl.querySelector
      ? (rootEl.classList.contains('gh-target-reticle-wrap') ? rootEl : rootEl.querySelector('.gh-target-reticle-wrap'))
      : null;
    if (!wrap || !target) return;
    wrap.style.width = `${boxSize}px`;
    wrap.style.height = `${boxSize}px`;
    wrap.classList.remove('is-auto', 'is-locked', 'is-route');
    if (target.mode === 'locked') wrap.classList.add('is-locked');
    else if (target.mode === 'route') wrap.classList.add('is-route');
    else wrap.classList.add('is-auto');
    wrap.setAttribute('data-target-id', target.id);
    wrap.setAttribute('data-target-mode', target.mode);
    wrap.setAttribute('data-map-id', String(target.map_id));
    if (target.accent) {
      wrap.style.setProperty('--gh-reticle-accent', target.accent);
    } else {
      wrap.style.removeProperty('--gh-reticle-accent');
    }
  }

  function positionDomTargetReticle(map) {
    if (!targetReticleDomEl || !lastTargetReticleSpec || !map || typeof map.latLngToLayerPoint !== 'function') {
      return;
    }
    const { ll, boxSize, offsetX, offsetY } = lastTargetReticleSpec;
    const pt = map.latLngToLayerPoint(ll);
    const left = pt.x + offsetX - boxSize * 0.5;
    const top = pt.y + offsetY - boxSize * 0.5;
    targetReticleDomEl.style.width = `${boxSize}px`;
    targetReticleDomEl.style.height = `${boxSize}px`;
    targetReticleDomEl.style.transform = `translate3d(${left.toFixed(2)}px, ${top.toFixed(2)}px, 0)`;
  }

  function clearTargetReticleOverlay() {
    try {
      if (targetReticleMarker && typeof targetReticleMarker.remove === 'function') {
        targetReticleMarker.remove();
      }
    } catch (e) {}
    targetReticleMarker = null;
    if (targetReticleBoundMap && targetReticleMoveHandler && typeof targetReticleBoundMap.off === 'function') {
      try { targetReticleBoundMap.off('move zoom viewreset zoomend', targetReticleMoveHandler); } catch (e) {}
    }
    targetReticleBoundMap = null;
    targetReticleMoveHandler = null;
    if (targetReticleDomEl && targetReticleDomEl.parentNode) {
      targetReticleDomEl.parentNode.removeChild(targetReticleDomEl);
    }
    targetReticleDomEl = null;
    lastTargetReticleSpec = null;
  }

  function resolvePinReticleMetrics(ctx, target, tf) {
    if (typeof activeAdapter.getPinReticleMetrics === 'function') {
      const m = activeAdapter.getPinReticleMetrics(ctx, target, tf);
      if (m && m.latLng) {
        return {
          latLng: m.latLng,
          boxSize: Number.isFinite(Number(m.boxSize)) ? Number(m.boxSize) : 44,
          offsetX: Number.isFinite(Number(m.offsetX)) ? Number(m.offsetX) : 0,
          offsetY: Number.isFinite(Number(m.offsetY)) ? Number(m.offsetY) : -18
        };
      }
    }
    const ll = tf ? CT.canonicalToLeaflet(tf, Number(target.lat), Number(target.lng)) : null;
    return { latLng: ll, boxSize: 44, offsetX: 0, offsetY: -18 };
  }

  function syncTargetReticleOverlay(ctxOverride = null) {
    if (!activeNavTarget) {
      clearTargetReticleOverlay();
      return false;
    }
    const ctx = (ctxOverride && activeAdapter.isAlive(ctxOverride)) ? ctxOverride : getLiveContext();
    if (!ctx || !ctx.map) return false;
    const curMapId = activeAdapter.getCurrentMapId(ctx);
    if (Number(activeNavTarget.map_id) !== Number(curMapId)) {
      clearTargetReticleOverlay();
      return false;
    }
    const tf = CT.getTransform(activeAdapter.id, curMapId);
    const metrics = resolvePinReticleMetrics(ctx, activeNavTarget, tf);
    if (!metrics.latLng || !Number.isFinite(Number(metrics.latLng[0])) || !Number.isFinite(Number(metrics.latLng[1]))) {
      clearTargetReticleOverlay();
      return false;
    }

    injectStyles();
    const map = ctx.map;
    const pane = ensureTargetPane(map);
    const { latLng, boxSize, offsetX, offsetY } = metrics;
    const prevSpec = lastTargetReticleSpec;
    lastTargetReticleSpec = { ll: latLng, boxSize, offsetX, offsetY };

    if (window.L && typeof window.L.marker === 'function' && typeof window.L.divIcon === 'function') {
      if (targetReticleDomEl) {
        if (targetReticleBoundMap && targetReticleMoveHandler && typeof targetReticleBoundMap.off === 'function') {
          try { targetReticleBoundMap.off('move zoom viewreset zoomend', targetReticleMoveHandler); } catch (e) {}
        }
        if (targetReticleDomEl.parentNode) targetReticleDomEl.parentNode.removeChild(targetReticleDomEl);
        targetReticleDomEl = null;
        targetReticleBoundMap = null;
        targetReticleMoveHandler = null;
      }
      const geometryChanged = !prevSpec
        || prevSpec.boxSize !== boxSize
        || prevSpec.offsetX !== offsetX
        || prevSpec.offsetY !== offsetY;
      if (targetReticleMarker && (targetReticleBoundMap !== map || geometryChanged)) {
        try { targetReticleMarker.remove(); } catch (e) {}
        targetReticleMarker = null;
      }
      if (!targetReticleMarker) {
        targetReticleMarker = window.L.marker(latLng, {
          icon: window.L.divIcon({
            className: 'gh-target-reticle-leaflet-icon',
            html: buildTargetReticleHtml(),
            iconSize: [boxSize, boxSize],
            iconAnchor: [Math.round(boxSize * 0.5 - offsetX), Math.round(boxSize * 0.5 - offsetY)]
          }),
          interactive: false,
          zIndexOffset: 8500,
          pane: pane ? TARGET_PANE_NAME : undefined
        }).addTo(map);
        targetReticleBoundMap = map;
      } else {
        targetReticleMarker.setLatLng(latLng);
      }
      applyTargetReticleProps(
        typeof targetReticleMarker.getElement === 'function' ? targetReticleMarker.getElement() : null,
        activeNavTarget,
        boxSize
      );
      return true;
    }

    if (targetReticleMarker) {
      try { targetReticleMarker.remove(); } catch (e) {}
      targetReticleMarker = null;
    }
    const hostPane = pane
      || (typeof map.getPane === 'function' ? (map.getPane('markerPane') || map.getPane('overlayPane')) : null)
      || map._container;
    if (!hostPane) return false;

    if (!targetReticleDomEl || !targetReticleDomEl.isConnected || targetReticleBoundMap !== map || targetReticleDomEl.parentNode !== hostPane) {
      if (targetReticleBoundMap && targetReticleMoveHandler && typeof targetReticleBoundMap.off === 'function') {
        try { targetReticleBoundMap.off('move zoom viewreset zoomend', targetReticleMoveHandler); } catch (e) {}
      }
      if (targetReticleDomEl && targetReticleDomEl.parentNode) targetReticleDomEl.parentNode.removeChild(targetReticleDomEl);
      targetReticleDomEl = document.createElement('div');
      targetReticleDomEl.id = 'gh-target-reticle-dom';
      targetReticleDomEl.style.cssText = 'position:absolute;left:0;top:0;pointer-events:none;z-index:8500;will-change:transform;';
      targetReticleDomEl.appendChild(createTargetReticleWrapNode());
      hostPane.appendChild(targetReticleDomEl);
      targetReticleMoveHandler = () => {
        if (activeCtx && activeCtx.map) {
          positionDomTargetReticle(activeCtx.map);
        }
      };
      map.on('move zoom viewreset zoomend', targetReticleMoveHandler);
      targetReticleBoundMap = map;
    }
    applyTargetReticleProps(targetReticleDomEl, activeNavTarget, boxSize);
    positionDomTargetReticle(map);
    return true;
  }

  function setActiveNavTarget(targetOrNull) {
    activeNavTarget = normalizeNavTarget(targetOrNull);
    syncTargetReticleOverlay();
  }

  // =========================================================================
  // 4. Nearby Pins Feed, LAN Snapshot & TSP Route Overlay
  // =========================================================================

  let activeFocusKeys = new Set();
  let loadedFocusMapKey = '';
  let isSyncingFocusStars = false;
  let focusSidebarObserver = null;
  let focusSidebarObservedEl = null;
  let focusSidebarObserverTimer = null;

  function ensureFocusKeysLoaded(mapId) {
    const key = `gh_focus_keys_v1:${activeAdapter.id}:${Number(mapId) || 2}`;
    if (loadedFocusMapKey === key) return key;
    loadedFocusMapKey = key;
    activeFocusKeys = new Set();
    try {
      const raw = sessionStorage.getItem(key);
      if (raw) {
        const parsed = JSON.parse(raw);
        if (Array.isArray(parsed)) {
          for (const item of parsed) {
            if (typeof item === 'string' && item.trim() && item.trim().length <= 64) {
              activeFocusKeys.add(item.trim().toLowerCase());
            }
            if (activeFocusKeys.size >= 256) break;
          }
        }
      }
    } catch (e) {}
    return key;
  }

  function persistFocusKeys(mapId) {
    try {
      sessionStorage.setItem(
        `gh_focus_keys_v1:${activeAdapter.id}:${Number(mapId) || 2}`,
        JSON.stringify(Array.from(activeFocusKeys))
      );
    } catch (e) {}
  }

  function pinMatchesFocusSet(pin, focusSet) {
    if (!focusSet || focusSet.size === 0) return true;
    const lid = Number(pin.label_id);
    if (Number.isFinite(lid) && lid > 0 && focusSet.has(`id:${lid}`)) return true;
    const cat = String(pin.category || '').trim().toLowerCase();
    return Boolean(cat && (focusSet.has(cat) || focusSet.has(`cat:${cat}`)));
  }

  function clearInjectedFocusStars() {
    try {
      document.querySelectorAll('.gh-filter-star-btn').forEach((el) => el.remove());
      document.querySelectorAll('.gh-filter-star-host').forEach((el) => el.classList.remove('gh-filter-star-host'));
      document.querySelectorAll('.gh-filter-item-focused').forEach((el) => el.classList.remove('gh-filter-item-focused'));
    } catch (e) {}
  }

  function toggleFocusKey(catKey, mapId) {
    if (!catKey) return;
    ensureFocusKeysLoaded(mapId);
    if (activeFocusKeys.has(catKey)) activeFocusKeys.delete(catKey);
    else if (activeFocusKeys.size < 256) activeFocusKeys.add(catKey);
    persistFocusKeys(mapId);
    const curCtx = getLiveContext();
    renderFocusStars(curCtx, mapId);
    if (curCtx) pushNearbyPins(curCtx, { force: true, userInitiated: true });
  }

  function clearAllFocusKeys(mapId) {
    ensureFocusKeysLoaded(mapId);
    if (activeFocusKeys.size === 0) return;
    activeFocusKeys.clear();
    persistFocusKeys(mapId);
    const curCtx = getLiveContext();
    renderFocusStars(curCtx, mapId);
    if (curCtx) pushNearbyPins(curCtx, { force: true, userInitiated: true });
  }

  function syncFocusClearBadge(inRoute) {
    try {
      let btn = document.getElementById('gh-focus-clear-btn');
      const dock = document.getElementById('gh-manual-loc-dock');
      if (!btn && dock) {
        btn = document.createElement('button');
        btn.id = 'gh-focus-clear-btn';
        btn.type = 'button';
        btn.addEventListener('click', (evt) => {
          evt.preventDefault();
          evt.stopPropagation();
          if (typeof evt.stopImmediatePropagation === 'function') evt.stopImmediatePropagation();
          clearAllFocusKeys(activeAdapter.getCurrentMapId(getLiveContext()));
        });
        dock.appendChild(btn);
      }
      if (!btn) return;
      const count = (!inRoute && activeFocusKeys) ? activeFocusKeys.size : 0;
      if (count > 0) {
        btn.textContent = `★ ${count} ×`;
        btn.title = tr('page.focus.clear_title', { count }, `Focusing ${count} categories — Click to clear all`);
        btn.style.display = 'inline-flex';
      } else {
        btn.style.display = 'none';
      }
    } catch (e) {}
  }

  function attachFocusSidebarObserver() {
    if (typeof MutationObserver !== 'function') return;
    const root = document.querySelector('aside, .item_selector, #q-app') || document.body;
    if (!root) return;
    if (focusSidebarObservedEl === root && focusSidebarObserver) return;
    if (focusSidebarObserver) {
      try { focusSidebarObserver.disconnect(); } catch (e) {}
      focusSidebarObserver = null;
    }
    focusSidebarObservedEl = root;
    const isStarOnlyNode = (node) => {
      if (!node) return false;
      if (node.nodeType === 1) {
        if (typeof node.matches === 'function' && node.matches('.gh-filter-star-btn')) return true;
        if (typeof node.closest === 'function' && node.closest('.gh-filter-star-btn')) return true;
      }
      if (node.nodeType === 3 && node.parentElement && typeof node.parentElement.closest === 'function') {
        return Boolean(node.parentElement.closest('.gh-filter-star-btn'));
      }
      return false;
    };
    const isStarOnlyMutation = (m) => {
      if (!m) return true;
      if (isStarOnlyNode(m.target)) return true;
      if (m.type === 'childList') {
        const added = m.addedNodes ? Array.from(m.addedNodes) : [];
        const removed = m.removedNodes ? Array.from(m.removedNodes) : [];
        if (added.length + removed.length > 0 && added.every(isStarOnlyNode) && removed.every(isStarOnlyNode)) {
          return true;
        }
      }
      return false;
    };
    const isFilterNode = (node) => {
      if (!node || node.nodeType !== 1) return false;
      if (isStarOnlyNode(node)) return false;
      if (node.matches && node.matches('.marker-btn-lg, .marker-btn-sm, .item_option')) return true;
      if (node.querySelector && node.querySelector('.marker-btn-lg, .marker-btn-sm, .item_option')) return true;
      if (node.closest && node.closest('.marker-btn-lg, .marker-btn-sm, .item_option')) return true;
      return false;
    };
    focusSidebarObserver = new MutationObserver((mutations) => {
      if (isSyncingFocusStars || document.hidden) return;
      let relevant = false;
      for (let i = 0; i < mutations.length; i++) {
        const m = mutations[i];
        if (!m || isStarOnlyMutation(m)) continue;
        if (m.type === 'attributes' && isFilterNode(m.target)) {
          relevant = true;
          break;
        }
        if (m.type === 'childList') {
          const added = m.addedNodes ? Array.from(m.addedNodes) : [];
          const removed = m.removedNodes ? Array.from(m.removedNodes) : [];
          if (
            added.some(isFilterNode) ||
            removed.some(isFilterNode) ||
            (isFilterNode(m.target) && (added.some((n) => !isStarOnlyNode(n)) || removed.some((n) => !isStarOnlyNode(n))))
          ) {
            relevant = true;
            break;
          }
        }
      }
      if (!relevant) return;
      if (focusSidebarObserverTimer) clearTimeout(focusSidebarObserverTimer);
      focusSidebarObserverTimer = setTimeout(() => {
        focusSidebarObserverTimer = null;
        if (document.hidden) return;
        const curCtx = getLiveContext();
        if (curCtx) renderFocusStars(curCtx, activeAdapter.getCurrentMapId(curCtx));
      }, 100);
    });
    focusSidebarObserver.observe(root, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ['aria-pressed', 'class'],
    });
  }

  function mountProviderFocusStar(hostEl, catKey, opts, mapId) {
    const useSpan = Boolean(opts && opts.useSpan);
    const compact = Boolean(opts && opts.compact);
    const isActive = activeFocusKeys.has(catKey);
    if (!hostEl.classList.contains('gh-filter-star-host')) {
      hostEl.classList.add('gh-filter-star-host');
    }
    let star = hostEl.querySelector(':scope > .gh-filter-star-btn');
    if (!star) {
      star = document.createElement(useSpan ? 'span' : 'button');
      if (useSpan) {
        star.setAttribute('role', 'button');
        star.setAttribute('tabindex', '0');
      } else {
        star.type = 'button';
      }
      star.className = 'gh-filter-star-btn' + (compact ? ' gh-filter-star-btn--compact' : '');
      const block = (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        if (typeof ev.stopImmediatePropagation === 'function') ev.stopImmediatePropagation();
      };
      star.addEventListener('pointerdown', block, true);
      star.addEventListener('mousedown', block, true);
      star.addEventListener('click', (ev) => {
        block(ev);
        toggleFocusKey(star.dataset.ghFocusKey, star.dataset.ghFocusMapId || mapId);
      });
      if (useSpan) {
        star.addEventListener('keydown', (ev) => {
          if (ev.key === 'Enter' || ev.key === ' ') {
            block(ev);
            toggleFocusKey(star.dataset.ghFocusKey, star.dataset.ghFocusMapId || mapId);
          }
        });
      }
      hostEl.appendChild(star);
    }
    const mapIdStr = String(mapId);
    if (star.dataset.ghFocusKey !== catKey) star.dataset.ghFocusKey = catKey;
    if (star.dataset.ghFocusMapId !== mapIdStr) star.dataset.ghFocusMapId = mapIdStr;
    if (star.classList.contains('is-active') !== isActive) {
      star.classList.toggle('is-active', isActive);
    }
    if (star.classList.contains('gh-filter-star-btn--compact') !== compact) {
      star.classList.toggle('gh-filter-star-btn--compact', compact);
    }
    const ariaPressed = isActive ? 'true' : 'false';
    if (star.getAttribute('aria-pressed') !== ariaPressed) {
      star.setAttribute('aria-pressed', ariaPressed);
    }
    const tip = isActive
      ? tr('page.focus.star_remove', null, 'Remove HUD focus from this category')
      : tr('page.focus.star_add', null, 'Star to focus HUD on this category (use Alt+V for others)');
    if (star.getAttribute('title') !== tip) star.setAttribute('title', tip);
    if (star.getAttribute('aria-label') !== tip) star.setAttribute('aria-label', tip);
    const starGlyph = isActive ? '★' : '☆';
    if (star.textContent !== starGlyph) star.textContent = starGlyph;
  }

  function renderFocusStars(ctx, mapId) {
    if (isSyncingFocusStars) return;
    isSyncingFocusStars = true;
    try {
      ensureFocusKeysLoaded(mapId);
      const inRoute = Boolean(activeWebRoute && activeWebRoute.active);
      const cats = (!inRoute && typeof activeAdapter.getActiveCategories === 'function')
        ? activeAdapter.getActiveCategories(ctx)
        : [];
      if (!inRoute && cats.length > 0 && activeFocusKeys.size > 0) {
        const valid = new Set(cats.map((c) => c.key));
        let pruned = false;
        for (const k of Array.from(activeFocusKeys)) {
          if (!valid.has(k)) {
            activeFocusKeys.delete(k);
            pruned = true;
          }
        }
        if (pruned) persistFocusKeys(mapId);
      }
      attachFocusSidebarObserver();

      if (inRoute || cats.length < 2) {
        clearInjectedFocusStars();
        syncFocusClearBadge(true);
        return;
      }

      if (activeAdapter.id === 'appsample') {
        const byType = new Map();
        const byName = new Map();
        for (const cat of cats) {
          if (cat.typeCode) byType.set(String(cat.typeCode).trim().toLowerCase(), cat);
          if (cat.name) byName.set(String(cat.name).trim().toLowerCase(), cat);
        }
        const btns = document.querySelectorAll('button.marker-btn-lg, button.marker-btn-sm');
        for (let i = 0; i < btns.length; i++) {
          const btn = btns[i];
          if (btn.getAttribute('aria-pressed') !== 'true') {
            const oldStar = btn.querySelector(':scope > .gh-filter-star-btn');
            if (oldStar) oldStar.remove();
            if (btn.classList.contains('gh-filter-star-host') || btn.classList.contains('gh-filter-item-focused')) {
              btn.classList.remove('gh-filter-star-host', 'gh-filter-item-focused');
            }
            continue;
          }
          const img = btn.querySelector('img');
          const m = img && img.src ? String(img.src).match(/\/markers\/([a-z0-9_-]+)\./i) : null;
          const typeCode = m ? m[1].toLowerCase() : '';
          const titleRaw = (btn.getAttribute('title') || '').replace(/\u00a0/g, ' ').replace(/\s*\(\d+\)\s*$/, '').trim().toLowerCase();
          const cat = (typeCode && byType.get(typeCode)) || (titleRaw && byName.get(titleRaw)) || null;
          if (!cat) {
            const oldStar = btn.querySelector(':scope > .gh-filter-star-btn');
            if (oldStar) oldStar.remove();
            if (btn.classList.contains('gh-filter-star-host') || btn.classList.contains('gh-filter-item-focused')) {
              btn.classList.remove('gh-filter-star-host', 'gh-filter-item-focused');
            }
            continue;
          }
          mountProviderFocusStar(
            btn,
            cat.key,
            { useSpan: true, compact: btn.classList.contains('marker-btn-sm') },
            mapId
          );
          const wantFocused = activeFocusKeys.has(cat.key);
          if (btn.classList.contains('gh-filter-item-focused') !== wantFocused) {
            btn.classList.toggle('gh-filter-item-focused', wantFocused);
          }
        }
      } else if (activeAdapter.id === 'kongying') {
        const byName = new Map();
        for (const cat of cats) {
          if (cat.name) byName.set(String(cat.name).trim().toLowerCase(), cat);
        }
        const opts = document.querySelectorAll('.item_option');
        for (let i = 0; i < opts.length; i++) {
          const el = opts[i];
          const avatar = el.querySelector('.item_option_avatar') || el;
          if (!el.classList.contains('on')) {
            const oldStar = avatar.querySelector(':scope > .gh-filter-star-btn');
            if (oldStar) oldStar.remove();
            if (avatar.classList.contains('gh-filter-star-host')) avatar.classList.remove('gh-filter-star-host');
            if (el.classList.contains('gh-filter-item-focused')) el.classList.remove('gh-filter-item-focused');
            continue;
          }
          const titleEl = el.querySelector('.item_option_title');
          const title = titleEl ? (titleEl.textContent || '').trim().toLowerCase() : '';
          const cat = title ? byName.get(title) || null : null;
          if (!cat) {
            const oldStar = avatar.querySelector(':scope > .gh-filter-star-btn');
            if (oldStar) oldStar.remove();
            if (avatar.classList.contains('gh-filter-star-host')) avatar.classList.remove('gh-filter-star-host');
            if (el.classList.contains('gh-filter-item-focused')) el.classList.remove('gh-filter-item-focused');
            continue;
          }
          mountProviderFocusStar(avatar, cat.key, { useSpan: false, compact: true }, mapId);
          const wantFocused = activeFocusKeys.has(cat.key);
          if (el.classList.contains('gh-filter-item-focused') !== wantFocused) {
            el.classList.toggle('gh-filter-item-focused', wantFocused);
          }
        }
      }

      syncFocusClearBadge(false);
    } catch (e) {
    } finally {
      if (focusSidebarObserver && typeof focusSidebarObserver.takeRecords === 'function') {
        try { focusSidebarObserver.takeRecords(); } catch (e) {}
      }
      isSyncingFocusStars = false;
    }
  }

  function pushNearbyPins(ctx, opts = {}) {
    if (!ctx || !activeAdapter.isAlive(ctx)) return false;
    const mapId = activeAdapter.getCurrentMapId(ctx);
    const tf = CT.getTransform(activeAdapter.id, mapId);
    if (!tf) return false;

    const now = Date.now();
    const force = Boolean(opts.force);
    const sig = activeAdapter.getFilterSignature(ctx);
    const markedSig = typeof activeAdapter.getMarkedSignature === 'function'
      ? activeAdapter.getMarkedSignature(ctx)
      : '';
    const filterChanged = Boolean(opts.filterChanged) || (lastFilterSig !== '' && sig !== lastFilterSig);
    const markedChanged = Boolean(opts.foundChanged) || (lastMarkedSig !== '' && markedSig !== lastMarkedSig);
    lastFilterSig = sig;
    lastMarkedSig = markedSig;
    renderFocusStars(ctx, mapId);

    let refLat = lastCanonicalPos && lastCanonicalPos.map_id === mapId ? lastCanonicalPos.lat : null;
    let refLng = lastCanonicalPos && lastCanonicalPos.map_id === mapId ? lastCanonicalPos.lng : null;
    if (refLat === null || refLng === null) {
      const c = ctx.map.getCenter();
      const canonC = CT.leafletToCanonical(tf, c.lat, c.lng);
      if (!canonC) return false;
      refLat = canonC.lat;
      refLng = canonC.lng;
    }

    if (!force && !filterChanged && !markedChanged) {
      const sameMap = Boolean(lastNearbyPos && lastNearbyPos.mapId === mapId);
      const moved = sameMap ? Math.hypot(refLat - lastNearbyPos.lat, refLng - lastNearbyPos.lng) : Infinity;
      if (moved <= 15 && lastNearbyPushTs > 0) return false;
      if (now - lastNearbyPushTs < 300) return false;
    }
    lastNearbyPushTs = now;
    lastNearbyPos = { mapId, lat: refLat, lng: refLng };

    const allVisible = activeAdapter.collectVisiblePins(ctx, tf);
    const radius = 260;
    const inRoute = Boolean(activeWebRoute && activeWebRoute.active);
    const hasFocus = !inRoute && activeFocusKeys.size > 0;
    let nearby = [];
    let coverageRadius = radius;
    if (hasFocus) {
      // Anti-starvation split: 20 nearest focused pins (r=1500) + 20 nearest secondary pins (r=260).
      const focused = [];
      const secondary = [];
      for (let i = 0; i < allVisible.length; i++) {
        const p = allVisible[i];
        if (p.marked) continue;
        const dLat = p.lat - refLat;
        const dLng = p.lng - refLng;
        const isFoc = pinMatchesFocusSet(p, activeFocusKeys);
        const maxR = isFoc ? 1500 : radius;
        if (Math.abs(dLat) > maxR || Math.abs(dLng) > maxR) continue;
        const d2 = dLat * dLat + dLng * dLng;
        if (d2 > maxR * maxR) continue;
        const entry = { ...p, distance: Math.sqrt(d2) };
        if (isFoc) focused.push(entry);
        else secondary.push(entry);
      }
      focused.sort((a, b) => a.distance - b.distance);
      secondary.sort((a, b) => a.distance - b.distance);
      if (focused.length > 20) focused.length = 20;
      if (secondary.length > 20) secondary.length = 20;
      if (secondary.length >= 20 && Number.isFinite(secondary[secondary.length - 1].distance)) {
        coverageRadius = Math.min(radius, secondary[secondary.length - 1].distance);
      }
      nearby = focused.concat(secondary);
    } else {
      const r2 = radius * radius;
      for (let i = 0; i < allVisible.length; i++) {
        const p = allVisible[i];
        if (p.marked) continue;
        const dLat = p.lat - refLat;
        const dLng = p.lng - refLng;
        if (Math.abs(dLat) > radius || Math.abs(dLng) > radius) continue;
        const d2 = dLat * dLat + dLng * dLng;
        if (d2 <= r2) {
          nearby.push({ ...p, distance: Math.sqrt(d2) });
        }
      }
      nearby.sort((a, b) => a.distance - b.distance);
      if (nearby.length > 40) {
        nearby.length = 40;
        if (Number.isFinite(nearby[nearby.length - 1].distance)) {
          coverageRadius = Math.min(radius, nearby[nearby.length - 1].distance);
        }
      }
    }

    const userInitiated = Boolean(opts.userInitiated);
    extRequest('/nearby_pins', {
      method: 'POST',
      body: {
        tab_id: GH_TAB_ID,
        provider_id: activeAdapter.id,
        tab_visible: !document.hidden,
        tab_focused: typeof document.hasFocus === 'function' ? Boolean(document.hasFocus()) : false,
        user_initiated: userInitiated,
        filter_changed: filterChanged,
        focus_keys: inRoute ? [] : Array.from(activeFocusKeys),
        lat: refLat,
        lng: refLng,
        map_id: mapId,
        coverage_radius: Number(coverageRadius.toFixed(2)),
        pins: nearby
      }
    }).then((resp) => {
      if (resp && resp.ok && resp.data && typeof resp.data.is_owner === 'boolean') {
        isActiveOwnerTab = resp.data.is_owner;
      }
    }).catch(() => {});

    pushLanPinsSnapshot(mapId, allVisible, force || filterChanged || markedChanged, userInitiated, refLat, refLng, sig);
    return true;
  }

  function selectLanPinsForSnapshot(visiblePins, refLat, refLng, maxPins = 2000) {
    if (!Array.isArray(visiblePins) || visiblePins.length <= maxPins) {
      return visiblePins || [];
    }
    const unmarked = [];
    const marked = [];
    for (const p of visiblePins) {
      const d2 = (Number.isFinite(p.lat) && Number.isFinite(p.lng))
        ? (p.lat - refLat) ** 2 + (p.lng - refLng) ** 2
        : Infinity;
      if (p.marked) marked.push({ pin: p, d2 });
      else unmarked.push({ pin: p, d2 });
    }
    unmarked.sort((a, b) => a.d2 - b.d2);
    marked.sort((a, b) => a.d2 - b.d2);
    // Reserve up to 600 slots for nearby marked pins (World Map / LAN Undo) without starving unmarked pins.
    const markedReserve = Math.min(marked.length, 600);
    const unmarkedTake = Math.min(unmarked.length, maxPins - markedReserve);
    const markedTake = Math.min(marked.length, maxPins - unmarkedTake);
    return unmarked.slice(0, unmarkedTake).concat(marked.slice(0, markedTake)).map((x) => x.pin);
  }

  function pushLanPinsSnapshot(mapId, visiblePins, force, userInitiated, refLat = null, refLng = null, filterSig = '') {
    const MAX_LAN_PINS = 2000;
    const now = Date.now();
    const hasRef = Number.isFinite(refLat) && Number.isFinite(refLng);
    const movedFar = visiblePins.length > MAX_LAN_PINS && hasRef && (
      !lastLanPinsPos ||
      lastLanPinsPos.mapId !== mapId ||
      Math.hypot(refLat - lastLanPinsPos.lat, refLng - lastLanPinsPos.lng) > 200
    );
    if (!force && !movedFar && now - lastLanPinsTs < 2500) return;

    const limited = hasRef
      ? selectLanPinsForSnapshot(visiblePins, refLat, refLng, MAX_LAN_PINS)
      : visiblePins.slice(0, MAX_LAN_PINS);
    let totalMarkedCount = 0;
    const catMap = new Map();
    const catIdxList = new Map();
    const catOrder = [];
    for (let i = 0; i < visiblePins.length; i++) {
      const p = visiblePins[i];
      if (p.marked) totalMarkedCount += 1;
      const nm = p.name || p.id;
      const lid = Number.isFinite(p.label_id) ? p.label_id : 0;
      const catKey = lid !== 0 ? String(lid) : `0:${p.category || nm}`;
      const cleanIconUrl = (typeof p.icon_url === 'string' && p.icon_url.trim().startsWith('https://'))
        ? p.icon_url.trim()
        : '';
      let catObj = catMap.get(catKey);
      if (!catObj) {
        catObj = { id: lid, name: p.category || nm, count: 0, marked_count: 0 };
        if (cleanIconUrl) catObj.icon_url = cleanIconUrl;
        catIdxList.set(catKey, catOrder.length);
        catOrder.push(catObj);
        catMap.set(catKey, catObj);
      } else if (cleanIconUrl && !catObj.icon_url) {
        catObj.icon_url = cleanIconUrl;
      }
      catObj.count += 1;
      if (p.marked) catObj.marked_count += 1;
    }
    let markedCount = 0;
    let contentHash = 0x811c9dc5;
    for (let i = 0; i < limited.length; i++) {
      const p = limited[i];
      if (p.marked) markedCount += 1;
      const pidStr = String(p.id);
      for (let j = 0; j < pidStr.length; j++) {
        contentHash ^= pidStr.charCodeAt(j);
        contentHash = Math.imul(contentHash, 0x01000193) >>> 0;
      }
      contentHash ^= p.marked ? 0x31 : 0x30;
      contentHash = Math.imul(contentHash, 0x01000193) >>> 0;
      contentHash ^= 0x2c;
      contentHash = Math.imul(contentHash, 0x01000193) >>> 0;
    }
    const firstId = limited.length > 0 ? limited[0].id : '';
    const lastId = limited.length > 0 ? limited[limited.length - 1].id : '';
    const fp = `${activeAdapter.id}:${mapId}:${filterSig}:${visiblePins.length}:${totalMarkedCount}:${limited.length}:${markedCount}:${firstId}:${lastId}:${contentHash.toString(16)}`;
    if (!force && fp === lastLanPinsFp) {
      lastLanPinsTs = now;
      if (hasRef) lastLanPinsPos = { mapId, lat: refLat, lng: refLng };
      return;
    }
    const names = [];
    const nameIdx = new Map();
    const iconUrls = [];
    const iconIdxMap = new Map();
    const packed = [];

    for (const p of limited) {
      const nm = p.name || p.id;
      let ni = nameIdx.get(nm);
      if (ni === undefined) {
        ni = names.length;
        names.push(nm);
        nameIdx.set(nm, ni);
      }
      const cleanIconUrl = (typeof p.icon_url === 'string' && p.icon_url.trim().startsWith('https://'))
        ? p.icon_url.trim()
        : '';
      let ii = -1;
      if (cleanIconUrl) {
        ii = iconIdxMap.get(cleanIconUrl);
        if (ii === undefined) {
          ii = iconUrls.length;
          iconUrls.push(cleanIconUrl);
          iconIdxMap.set(cleanIconUrl, ii);
        }
      }
      const lid = Number.isFinite(p.label_id) ? p.label_id : 0;
      const catKey = lid !== 0 ? String(lid) : `0:${p.category || nm}`;
      let ci = catIdxList.get(catKey);
      if (ci === undefined) {
        ci = -1;
      }
      const floorId = (p.floor_id !== null && p.floor_id !== undefined && String(p.floor_id).trim() !== '' && String(p.floor_id).trim() !== '0')
        ? String(p.floor_id).trim()
        : null;
      const isUg = p.is_underground ? 1 : 0;
      const iconSign = Number.isFinite(p.icon_sign) ? Number(p.icon_sign) : (isUg ? 1 : 0);
      const zLevel = Number.isFinite(p.z_level) ? Number(p.z_level) : 0;
      packed.push([
        p.id,
        Number(p.lat.toFixed(2)),
        Number(p.lng.toFixed(2)),
        lid,
        floorId,
        p.marked ? 1 : 0,
        ni,
        isUg,
        iconSign,
        zLevel,
        ii,
        ci
      ]);
    }
    const reqSeq = ++lanPinsReqSeq;
    lastLanPinsTs = now;
    const sentPos = hasRef ? { mapId, lat: refLat, lng: refLng } : null;

    extRequest('/lan_pins', {
      method: 'POST',
      body: {
        tab_id: GH_TAB_ID,
        provider_id: activeAdapter.id,
        tab_visible: !document.hidden,
        tab_focused: typeof document.hasFocus === 'function' ? Boolean(document.hasFocus()) : false,
        user_initiated: Boolean(userInitiated),
        map_id: mapId,
        filter_sig: String(filterSig || ''),
        total_visible: visiblePins.length,
        marked_visible: totalMarkedCount,
        names,
        icon_urls: iconUrls,
        categories: catOrder,
        pins: packed
      }
    }).then((resp) => {
      if (reqSeq !== lanPinsReqSeq) return;
      if (
        resp &&
        resp.ok &&
        !(resp.data && (resp.data.ignored_secondary_tab || resp.data.ignored_secondary_client))
      ) {
        lastLanPinsFp = fp;
        if (sentPos) lastLanPinsPos = sentPos;
      } else {
        lastLanPinsFp = '';
      }
    }).catch(() => {
      if (reqSeq === lanPinsReqSeq) {
        lastLanPinsFp = '';
      }
    });
  }

  function clearRouteOverlaySvg() {
    if (tspBoundMap && typeof tspBoundMap.off === 'function') {
      if (tspMoveHandler) {
        try { tspBoundMap.off('move zoom viewreset zoomend', tspMoveHandler); } catch (e) {}
      }
      try { tspBoundMap.off('click', onRouteOverviewMapClick); } catch (e) {}
    }
    tspBoundMap = null;
    tspMoveHandler = null;
    renderedOverviewHits = [];
    if (tspSvgEl && tspSvgEl.parentNode) tspSvgEl.parentNode.removeChild(tspSvgEl);
    tspSvgEl = null;
  }

  function pickOverviewBadgePoint(pts) {
    if (!Array.isArray(pts) || pts.length === 0) return null;
    if (pts.length === 1) return pts[0];
    let totalLen = 0;
    const segLens = [];
    for (let i = 0; i < pts.length - 1; i++) {
      const len = Math.hypot(pts[i + 1].x - pts[i].x, pts[i + 1].y - pts[i].y);
      segLens.push(len);
      totalLen += len;
    }
    if (totalLen < 16) return pts[0];
    const targetDist = Math.min(segLens[0] >= 16 ? segLens[0] * 0.5 : totalLen * 0.5, 28);
    let acc = 0;
    for (let i = 0; i < segLens.length; i++) {
      const len = segLens[i];
      if (len > 0 && acc + len >= targetDist) {
        const t = (targetDist - acc) / len;
        return {
          x: pts[i].x + (pts[i + 1].x - pts[i].x) * t,
          y: pts[i].y + (pts[i + 1].y - pts[i].y) * t
        };
      }
      acc += len;
    }
    return pts[0];
  }

  function pointToSegDistSq(px, py, ax, ay, bx, by) {
    const dx = bx - ax;
    const dy = by - ay;
    const lenSq = dx * dx + dy * dy;
    if (lenSq <= 0) {
      const ex = px - ax;
      const ey = py - ay;
      return ex * ex + ey * ey;
    }
    let t = ((px - ax) * dx + (py - ay) * dy) / lenSq;
    if (t < 0) t = 0;
    else if (t > 1) t = 1;
    const cx = ax + t * dx;
    const cy = ay + t * dy;
    const ex = px - cx;
    const ey = py - cy;
    return ex * ex + ey * ey;
  }

  function hitTestOverviewSection(layerPt, hitEntries) {
    if (!layerPt || !Array.isArray(hitEntries) || hitEntries.length === 0) return null;
    const BADGE_R_SQ = 11 * 11;
    const LINE_R_SQ = 8 * 8;
    let bestBadge = null;
    let bestBadgeDist = BADGE_R_SQ;
    for (let i = hitEntries.length - 1; i >= 0; i--) {
      const entry = hitEntries[i];
      if (!entry || !entry.badgePt) continue;
      const dx = layerPt.x - entry.badgePt.x;
      const dy = layerPt.y - entry.badgePt.y;
      const dSq = dx * dx + dy * dy;
      if (dSq <= bestBadgeDist) {
        bestBadgeDist = dSq;
        bestBadge = { secIdx: entry.secIdx, kind: 'badge', distSq: dSq };
      }
    }
    if (bestBadge) return bestBadge;
    let bestLine = null;
    let bestLineDist = LINE_R_SQ;
    for (let i = hitEntries.length - 1; i >= 0; i--) {
      const entry = hitEntries[i];
      const pts = entry && entry.pts;
      if (!Array.isArray(pts) || pts.length < 2) continue;
      for (let k = 0; k < pts.length - 1; k++) {
        const dSq = pointToSegDistSq(layerPt.x, layerPt.y, pts[k].x, pts[k].y, pts[k + 1].x, pts[k + 1].y);
        if (dSq <= bestLineDist) {
          bestLineDist = dSq;
          bestLine = { secIdx: entry.secIdx, kind: 'line', distSq: dSq };
        }
      }
    }
    return bestLine;
  }

  function hasProviderPinAtPoint(ctx, map, cPt) {
    if (!activeAdapter || activeAdapter.id !== 'appsample' || !map || !cPt) return false;
    try {
      let foundHitLayer = false;
      let hitPin = false;
      const checkLayer = (layer) => {
        if (hitPin || !layer || typeof layer.hitTest !== 'function') return;
        foundHitLayer = true;
        const hits = layer.hitTest(cPt);
        if (Array.isArray(hits) && hits.length > 0) hitPin = true;
      };
      if (typeof map.eachLayer === 'function') map.eachLayer(checkLayer);
      else if (map._layers && typeof map._layers === 'object') {
        for (const l of Object.values(map._layers)) checkLayer(l);
      }
      if (foundHitLayer) return hitPin;
      const st = ctx && ctx.store && typeof ctx.store.getState === 'function' ? ctx.store.getState() : null;
      return Boolean(st && st.popupOpen && st.selectedId !== undefined && st.selectedId !== null);
    } catch (e) {
      return false;
    }
  }

  function onRouteOverviewMapClick(ev) {
    try {
      if (!activeWebRoute || !activeWebRoute.active || renderedOverviewHits.length === 0 || manualPickMode || !tspBoundMap) return;
      const oe = ev && ev.originalEvent;
      if (oe) {
        if (oe.button !== undefined && oe.button !== 0) return;
        if (oe.defaultPrevented) return;
        const target = oe.target;
        if (target && typeof target.closest === 'function' && target.closest(
          '.leaflet-marker-icon, .marker-cluster, .leaflet-gm-clusters-pane, .leaflet-popup, #popup_window, #gh-route-bar, #gh-route-drawer, #gh-route-reset-menu, #gh-diag-modal-overlay, #gh-manual-loc-dock, #gh-manual-loc-banner, #gh-local-sync-banner, #gh-local-sync-toast, #gh-manual-loc-ctx, #gh-recenter-btn, #gh-focus-clear-btn'
        )) {
          return;
        }
      }
      const cPt = (ev && ev.containerPoint)
        ? ev.containerPoint
        : ((ev && ev.latlng && typeof tspBoundMap.latLngToContainerPoint === 'function')
          ? tspBoundMap.latLngToContainerPoint(ev.latlng)
          : null);
      const lPt = (ev && ev.layerPoint)
        ? ev.layerPoint
        : ((cPt && typeof tspBoundMap.containerPointToLayerPoint === 'function')
          ? tspBoundMap.containerPointToLayerPoint(cPt)
          : ((ev && ev.latlng && typeof tspBoundMap.latLngToLayerPoint === 'function')
            ? tspBoundMap.latLngToLayerPoint(ev.latlng)
            : null));
      const hit = hitTestOverviewSection(lPt, renderedOverviewHits);
      if (!hit) return;
      if (cPt && hasProviderPinAtPoint(getLiveContext(), tspBoundMap, cPt)) return;
      sendRouteSectionSelect(hit.secIdx, { focus: true });
    } catch (e) {}
  }

  function drawRouteOverlaySvg(ctx, routeData, kind = 'tsp') {
    clearRouteOverlaySvg();
    if (!ctx || !ctx.map || !routeData) return;

    const mapId = activeAdapter.getCurrentMapId(ctx);
    if (routeData.map_id !== undefined && routeData.map_id !== null && Number(routeData.map_id) !== mapId) {
      return;
    }
    const legs = Array.isArray(routeData.legs) ? routeData.legs : [];
    const stops = Array.isArray(routeData.ordered_pins) ? routeData.ordered_pins : [];
    const overviewSections = Array.isArray(routeData.overview_sections) ? routeData.overview_sections : [];
    if (legs.length === 0 && stops.length === 0 && overviewSections.length === 0) return;

    const tf = CT.getTransform(activeAdapter.id, mapId);
    if (!tf) return;
    const pane = typeof ctx.map.getPane === 'function' ? ctx.map.getPane('overlayPane') : null;
    if (!pane) return;

    const svgNS = 'http://www.w3.org/2000/svg';
    const svg = document.createElementNS(svgNS, 'svg');
    svg.id = 'gh-tsp-route-svg';
    svg.setAttribute('class', 'gh-tsp-route-svg');
    svg.setAttribute('data-route-kind', kind);
    svg.setAttribute('data-map-id', String(mapId));
    svg.style.position = 'absolute';
    svg.style.left = '0';
    svg.style.top = '0';
    svg.style.overflow = 'visible';
    svg.style.pointerEvents = 'none';
    pane.appendChild(svg);
    tspSvgEl = svg;

    const routeSpec = routeData;
    const redraw = () => {
      if (!tspSvgEl || !activeCtx || !activeCtx.map) return;
      const liveMapId = activeAdapter.getCurrentMapId(activeCtx);
      if (routeSpec.map_id !== undefined && routeSpec.map_id !== null && Number(routeSpec.map_id) !== liveMapId) {
        clearRouteOverlaySvg();
        return;
      }
      const curTf = CT.getTransform(activeAdapter.id, liveMapId);
      if (!curTf) return;

      let minX = Infinity;
      let minY = Infinity;
      let maxX = -Infinity;
      let maxY = -Infinity;
      const trackPt = (pt) => {
        if (!pt || !Number.isFinite(pt.x) || !Number.isFinite(pt.y)) return;
        if (pt.x < minX) minX = pt.x;
        if (pt.y < minY) minY = pt.y;
        if (pt.x > maxX) maxX = pt.x;
        if (pt.y > maxY) maxY = pt.y;
      };

      const legGeom = [];
      for (const leg of legs) {
        if (!leg) continue;
        const a = CT.canonicalToLeaflet(curTf, Number(leg.from_lat), Number(leg.from_lng));
        const b = CT.canonicalToLeaflet(curTf, Number(leg.to_lat), Number(leg.to_lng));
        if (!a || !b) continue;
        const p1 = activeCtx.map.latLngToLayerPoint(a);
        const p2 = activeCtx.map.latLngToLayerPoint(b);
        trackPt(p1);
        trackPt(p2);
        legGeom.push({ leg, a, b, p1, p2 });
      }

      const PAD_VP = 240;
      let vpRect = null;
      if (
        typeof activeCtx.map.getSize === 'function' &&
        typeof activeCtx.map.containerPointToLayerPoint === 'function'
      ) {
        const sz = activeCtx.map.getSize();
        if (sz && Number.isFinite(sz.x) && Number.isFinite(sz.y) && sz.x > 0 && sz.y > 0) {
          const tl = activeCtx.map.containerPointToLayerPoint([0, 0]);
          const br = activeCtx.map.containerPointToLayerPoint([sz.x, sz.y]);
          if (tl && br && Number.isFinite(tl.x) && Number.isFinite(br.x)) {
            vpRect = {
              minX: Math.min(tl.x, br.x) - PAD_VP,
              minY: Math.min(tl.y, br.y) - PAD_VP,
              maxX: Math.max(tl.x, br.x) + PAD_VP,
              maxY: Math.max(tl.y, br.y) + PAD_VP
            };
          }
        }
      }

      const overviewGeom = [];
      for (let i = 0; i < overviewSections.length; i++) {
        const sec = overviewSections[i];
        if (!sec || !Array.isArray(sec.points) || sec.points.length === 0) continue;
        const pts = [];
        let sMinX = Infinity, sMinY = Infinity, sMaxX = -Infinity, sMaxY = -Infinity;
        for (const rawPt of sec.points) {
          if (!Array.isArray(rawPt) || rawPt.length < 2) continue;
          const ll = CT.canonicalToLeaflet(curTf, Number(rawPt[0]), Number(rawPt[1]));
          if (!ll) continue;
          const p = activeCtx.map.latLngToLayerPoint(ll);
          if (!p || !Number.isFinite(p.x) || !Number.isFinite(p.y)) continue;
          pts.push(p);
          if (p.x < sMinX) sMinX = p.x;
          if (p.y < sMinY) sMinY = p.y;
          if (p.x > sMaxX) sMaxX = p.x;
          if (p.y > sMaxY) sMaxY = p.y;
        }
        if (pts.length === 0) continue;
        if (vpRect && (sMaxX < vpRect.minX || sMinX > vpRect.maxX || sMaxY < vpRect.minY || sMinY > vpRect.maxY)) {
          continue;
        }
        for (const p of pts) trackPt(p);
        overviewGeom.push({ sec, pts });
      }

      const stopGeom = [];
      for (let i = 0; i < stops.length; i++) {
        const s = stops[i];
        if (!s || typeof s.lat !== 'number' || typeof s.lng !== 'number') continue;
        const ll = CT.canonicalToLeaflet(curTf, Number(s.lat), Number(s.lng));
        if (!ll) continue;
        const pt = activeCtx.map.latLngToLayerPoint(ll);
        trackPt(pt);
        stopGeom.push({ idx: i, stop: s, ll, pt });
      }

      while (tspSvgEl.firstChild) tspSvgEl.removeChild(tspSvgEl.firstChild);
      renderedOverviewHits = [];
      if (!Number.isFinite(minX) || !Number.isFinite(minY)) return;

      const pad = 52;
      let vbLeft = Math.floor(minX - pad);
      let vbTop = Math.floor(minY - pad);
      let vbRight = Math.ceil(maxX + pad);
      let vbBottom = Math.ceil(maxY + pad);
      if (overviewGeom.length > 0 && vpRect) {
        vbLeft = Math.max(vbLeft, Math.floor(vpRect.minX));
        vbTop = Math.max(vbTop, Math.floor(vpRect.minY));
        vbRight = Math.min(vbRight, Math.ceil(vpRect.maxX));
        vbBottom = Math.min(vbBottom, Math.ceil(vpRect.maxY));
      }
      const vbX = vbLeft;
      const vbY = vbTop;
      const vbW = Math.max(2, vbRight - vbLeft);
      const vbH = Math.max(2, vbBottom - vbTop);
      tspSvgEl.setAttribute('width', String(vbW));
      tspSvgEl.setAttribute('height', String(vbH));
      tspSvgEl.setAttribute('viewBox', `${vbX} ${vbY} ${vbW} ${vbH}`);
      tspSvgEl.style.transform = `translate3d(${vbX}px, ${vbY}px, 0)`;

      const overviewGroup = document.createElementNS(svgNS, 'g');
      overviewGroup.setAttribute('class', 'gh-route-overview-layer');
      for (const { sec, pts } of overviewGeom) {
        const sIdx = Number(sec.index);
        const col = /^#[0-9a-fA-F]{3,8}$/.test(sec.color || '') ? sec.color : '#38bdf8';
        const stateCls = (sec.enabled === false ? ' is-disabled' : '')
          + (hoveredRouteSectionIdx === sIdx ? ' is-hovered' : '');
        if (pts.length >= 2) {
          const pathD = pts
            .map((p, k) => `${k === 0 ? 'M' : 'L'} ${p.x.toFixed(1)} ${p.y.toFixed(1)}`)
            .join(' ');
          const halo = document.createElementNS(svgNS, 'path');
          halo.setAttribute('class', 'gh-route-overview-leg' + stateCls);
          halo.setAttribute('d', pathD);
          halo.setAttribute('stroke', 'rgba(15, 23, 42, 0.55)');
          halo.setAttribute('stroke-width', '4.5');
          overviewGroup.appendChild(halo);

          const line = document.createElementNS(svgNS, 'path');
          line.setAttribute('class', 'gh-route-overview-leg' + stateCls);
          line.setAttribute('data-sec-idx', String(sIdx));
          line.setAttribute('d', pathD);
          line.setAttribute('stroke', col);
          line.setAttribute('stroke-width', '2.2');
          overviewGroup.appendChild(line);

          const hit = document.createElementNS(svgNS, 'path');
          hit.setAttribute('class', 'gh-route-overview-hit');
          hit.setAttribute('data-sec-idx', String(sIdx));
          hit.setAttribute('d', pathD);
          overviewGroup.appendChild(hit);
        }

        const bPt = pickOverviewBadgePoint(pts);
        renderedOverviewHits.push({ secIdx: sIdx, badgePt: bPt, pts });
        const badge = document.createElementNS(svgNS, 'g');
        badge.setAttribute('class', 'gh-route-sec-badge' + stateCls);
        badge.setAttribute('data-sec-idx', String(sIdx));
        const bc = document.createElementNS(svgNS, 'circle');
        bc.setAttribute('cx', bPt.x.toFixed(1));
        bc.setAttribute('cy', bPt.y.toFixed(1));
        bc.setAttribute('r', '9.5');
        bc.setAttribute('fill', '#141822');
        bc.setAttribute('stroke', col);
        bc.setAttribute('stroke-width', '2');
        const bt = document.createElementNS(svgNS, 'text');
        bt.setAttribute('x', bPt.x.toFixed(1));
        bt.setAttribute('y', bPt.y.toFixed(1));
        bt.setAttribute('fill', '#F2ECE0');
        bt.setAttribute('font-size', '8.5');
        bt.setAttribute('font-weight', '700');
        bt.setAttribute('text-anchor', 'middle');
        bt.setAttribute('dominant-baseline', 'central');
        bt.textContent = `S${sIdx + 1}`;
        badge.append(bc, bt);
        overviewGroup.appendChild(badge);
      }
      tspSvgEl.appendChild(overviewGroup);

      const walkColor =
        typeof routeSpec.color === 'string' && /^#[0-9a-fA-F]{3,8}$/.test(routeSpec.color)
          ? routeSpec.color
          : '#38bdf8';
      for (const { leg, a, b, p1, p2 } of legGeom) {
        const dx = p2.x - p1.x;
        const dy = p2.y - p1.y;
        const segLen = Math.hypot(dx, dy);
        if (segLen < 0.5) continue;

        const isTeleport = Boolean(leg.is_teleport);
        let pathD;
        if (isTeleport) {
          const midX = (p1.x + p2.x) * 0.5;
          const midY = (p1.y + p2.y) * 0.5;
          const bow = Math.min(36, segLen * 0.14);
          const cx = midX + (-dy / segLen) * bow;
          const cy = midY + (dx / segLen) * bow;
          pathD = `M ${p1.x.toFixed(1)} ${p1.y.toFixed(1)} Q ${cx.toFixed(1)} ${cy.toFixed(1)} ${p2.x.toFixed(1)} ${p2.y.toFixed(1)}`;
        } else {
          pathD = `M ${p1.x.toFixed(1)} ${p1.y.toFixed(1)} L ${p2.x.toFixed(1)} ${p2.y.toFixed(1)}`;
        }

        const halo = document.createElementNS(svgNS, 'path');
        halo.setAttribute('d', pathD);
        halo.setAttribute('fill', 'none');
        halo.setAttribute('stroke', 'rgba(15, 23, 42, 0.78)');
        halo.setAttribute('stroke-width', isTeleport ? '5.2' : '6.5');
        halo.setAttribute('stroke-linecap', 'round');
        if (isTeleport) halo.setAttribute('stroke-dasharray', '8 6');
        tspSvgEl.appendChild(halo);

        const line = document.createElementNS(svgNS, 'path');
        line.setAttribute('class', 'gh-route-leg');
        line.setAttribute('d', pathD);
        line.setAttribute('fill', 'none');
        line.setAttribute('stroke', isTeleport ? '#f59e0b' : walkColor);
        line.setAttribute('stroke-width', isTeleport ? '2.6' : '3.2');
        line.setAttribute('stroke-linecap', 'round');
        line.setAttribute('data-leaflet-from', `${a[0].toFixed(6)},${a[1].toFixed(6)}`);
        line.setAttribute('data-leaflet-to', `${b[0].toFixed(6)},${b[1].toFixed(6)}`);
        line.setAttribute('data-layer-p1', `${p1.x.toFixed(1)},${p1.y.toFixed(1)}`);
        line.setAttribute('data-layer-p2', `${p2.x.toFixed(1)},${p2.y.toFixed(1)}`);
        if (isTeleport) line.setAttribute('stroke-dasharray', '8 6');
        tspSvgEl.appendChild(line);
      }

      for (const { idx, stop, ll, pt } of stopGeom) {
        const stepNum = stop.step || (idx + 1);
        const isFirst = stepNum === 1;
        const g = document.createElementNS(svgNS, 'g');
        g.setAttribute('class', 'gh-tsp-stop');
        g.setAttribute('data-step', String(stepNum));
        g.setAttribute('data-leaflet-lat', ll[0].toFixed(6));
        g.setAttribute('data-leaflet-lng', ll[1].toFixed(6));
        g.setAttribute('data-layer-pt', `${pt.x.toFixed(1)},${pt.y.toFixed(1)}`);

        const circle = document.createElementNS(svgNS, 'circle');
        circle.setAttribute('cx', pt.x.toFixed(1));
        circle.setAttribute('cy', pt.y.toFixed(1));
        circle.setAttribute('r', isFirst ? '11.5' : '10');
        circle.setAttribute('fill', isFirst ? '#064e3b' : '#0f172a');
        circle.setAttribute('stroke', isFirst ? '#22c55e' : walkColor);
        circle.setAttribute('stroke-width', '2');
        g.appendChild(circle);

        const label = document.createElementNS(svgNS, 'text');
        label.setAttribute('class', 'gh-tsp-stop-label');
        label.setAttribute('x', pt.x.toFixed(1));
        label.setAttribute('y', pt.y.toFixed(1));
        label.setAttribute('text-anchor', 'middle');
        label.setAttribute('dominant-baseline', 'central');
        label.textContent = String(stepNum);
        g.appendChild(label);
        tspSvgEl.appendChild(g);
      }
    };
    redraw();
    tspMoveHandler = redraw;
    tspBoundMap = ctx.map;
    ctx.map.on('move zoom viewreset zoomend', tspMoveHandler);
    ctx.map.on('click', onRouteOverviewMapClick);
  }

  function drawTspOverlay(ctx, routeData) {
    activeTspRoute = routeData || null;
    if (!activeTspRoute) {
      if (activeWebRoute && activeWebRoute.active) {
        renderWebRouteOverlay(ctx, activeWebRoute);
      } else {
        clearRouteOverlaySvg();
      }
      return;
    }
    drawRouteOverlaySvg(ctx, activeTspRoute, 'tsp');
  }

  function renderWebRouteOverlay(ctx, routeStatus) {
    try {
      if (!routeStatus || !routeStatus.active) {
        if (activeTspRoute) drawRouteOverlaySvg(ctx, activeTspRoute, 'tsp');
        else clearRouteOverlaySvg();
        return;
      }
      const nativeActive = ctx && typeof activeAdapter.getActiveNativeRoute === 'function'
        ? activeAdapter.getActiveNativeRoute(ctx)
        : null;
      if (
        nativeActive &&
        routeStatus.provider === activeAdapter.id &&
        String(routeStatus.path_id || '') === String(nativeActive.routeId || '')
      ) {
        clearRouteOverlaySvg();
        return;
      }
      const stops = Array.isArray(routeStatus.active_stops) ? routeStatus.active_stops : [];
      const edges = Array.isArray(routeStatus.active_edges) ? routeStatus.active_edges : null;
      let legs = [];
      if (edges) {
        for (const edge of edges) {
          if (!Array.isArray(edge) || edge.length < 2) continue;
          const a = stops[edge[0]];
          const b = stops[edge[1]];
          if (!a || !b || typeof a.lat !== 'number' || typeof b.lat !== 'number') continue;
          legs.push({
            from_lat: a.lat,
            from_lng: a.lng,
            to_lat: b.lat,
            to_lng: b.lng,
            is_teleport: a.kind === 'teleport'
          });
        }
      } else if (stops.length >= 2) {
        for (let i = 0; i < stops.length - 1; i++) {
          const a = stops[i];
          const b = stops[i + 1];
          if (!a || !b || typeof a.lat !== 'number' || typeof b.lat !== 'number') continue;
          legs.push({
            from_lat: a.lat,
            from_lng: a.lng,
            to_lat: b.lat,
            to_lng: b.lng,
            is_teleport: a.kind === 'teleport'
          });
        }
      }
      if (legs.length === 0 && Array.isArray(routeStatus.legs)) {
        legs = routeStatus.legs;
      }
      const hasCollectible = stops.some((s) => s && s.kind === 'collectible');
      const orderedPins = stops
        .filter((s) => s && !s.collected && typeof s.lat === 'number' && typeof s.lng === 'number'
          && (!hasCollectible || (s.kind !== 'waypoint' && s.kind !== 'teleport')))
        .map((s, idx) => ({ step: idx + 1, lat: s.lat, lng: s.lng }));
      const activeIdx = Number(routeStatus.active_section || 0);
      const summaries = Array.isArray(routeStatus.sections_summary) ? routeStatus.sections_summary : [];
      const overviewSections = summaries
        .filter((sec) => sec && Number(sec.index) !== activeIdx && Array.isArray(sec.points) && sec.points.length > 0)
        .map((sec) => ({
          index: Number(sec.index),
          name: sec.name ? String(sec.name) : `Section ${Number(sec.index) + 1}`,
          color: /^#[0-9a-fA-F]{3,8}$/.test(sec.color || '') ? sec.color : '#38bdf8',
          enabled: sec.enabled !== false,
          done: Number(sec.done || 0),
          total: Number(sec.total || 0),
          points: sec.points
        }));
      if (legs.length === 0 && orderedPins.length === 0 && overviewSections.length === 0) {
        clearRouteOverlaySvg();
        return;
      }
      drawRouteOverlaySvg(
        ctx,
        {
          map_id: routeStatus.map_id || 2,
          color: routeStatus.section_color || '#38bdf8',
          legs,
          ordered_pins: orderedPins,
          overview_sections: overviewSections
        },
        'web-route'
      );
    } catch (e) {}
  }

  function syncRouteOverlayForMapChange(ctx) {
    if (!ctx || !activeAdapter.isAlive(ctx)) return;
    const curMapId = activeAdapter.getCurrentMapId(ctx);
    if (lastObservedMapId === curMapId) {
      if (activeNavTarget) syncTargetReticleOverlay(ctx);
      return;
    }
    lastObservedMapId = curMapId;
    if (activeWebRoute && activeWebRoute.active) {
      renderWebRouteOverlay(ctx, activeWebRoute);
    } else if (activeTspRoute) {
      drawRouteOverlaySvg(ctx, activeTspRoute, 'tsp');
    }
    ensureCalibrated(ctx);
    syncTargetReticleOverlay(ctx);
  }

  function createSvgIcon(name) {
    const svgNS = 'http://www.w3.org/2000/svg';
    const svg = document.createElementNS(svgNS, 'svg');
    svg.setAttribute('viewBox', '0 0 24 24');
    svg.setAttribute('fill', 'none');
    svg.setAttribute('stroke', 'currentColor');
    svg.setAttribute('stroke-width', '2');
    svg.setAttribute('stroke-linecap', 'round');
    svg.setAttribute('stroke-linejoin', 'round');
    svg.setAttribute('aria-hidden', 'true');
    const path = document.createElementNS(svgNS, 'path');
    path.setAttribute('d', name === 'chevron-left' ? 'M15 18l-6-6 6-6' : 'M9 6l6 6-6 6');
    svg.appendChild(path);
    return svg;
  }

  function triggerClientFileDownload(filename, contentStr, mimeType) {
    if (!filename || typeof contentStr !== 'string' || contentStr.length === 0) {
      return Promise.resolve({ ok: false, error: 'Empty download content' });
    }
    const safeMime = mimeType || 'application/json;charset=utf-8';
    if (
      typeof window !== 'undefined' &&
      typeof window.postMessage === 'function' &&
      typeof window.addEventListener === 'function'
    ) {
      const reqId = `dl_${Date.now()}_${Math.random().toString(36).slice(2, 9)}`;
      return new Promise((resolve) => {
        let settled = false;
        const finish = (result) => {
          if (settled) return;
          settled = true;
          clearTimeout(timer);
          try { window.removeEventListener('message', onMsg); } catch (err) { void err; }
          resolve(result);
        };
        const onMsg = (e) => {
          if (
            e.source !== window ||
            e.origin !== window.location.origin ||
            !e.data ||
            e.data.__gh_ext !== true ||
            e.data.dir !== 'to-page' ||
            e.data.kind !== 'TRIGGER_DOWNLOAD_RESULT' ||
            e.data.reqId !== reqId
          ) {
            return;
          }
          finish(e.data.ok
            ? { ok: true, filename: e.data.filename || filename }
            : { ok: false, error: e.data.error || 'Download failed' });
        };
        const timer = setTimeout(() => {
          finish({ ok: false, error: 'Download bridge unavailable' });
        }, 2500);
        window.addEventListener('message', onMsg);
        window.postMessage(
          {
            __gh_ext: true,
            dir: 'to-isolated',
            kind: 'TRIGGER_DOWNLOAD',
            reqId,
            filename,
            content: contentStr,
            mimeType: safeMime
          },
          window.location.origin
        );
      });
    }
    try {
      const blob = new Blob([contentStr], { type: safeMime });
      const url = URL.createObjectURL(blob);
      const link = document.createElement('a');
      link.href = url;
      link.download = filename;
      const notCanceled = link.dispatchEvent(new MouseEvent('click', {
        bubbles: false,
        cancelable: true,
        composed: false
      }));
      setTimeout(() => {
        try { URL.revokeObjectURL(url); } catch (err) { void err; }
      }, 10000);
      return Promise.resolve(notCanceled ? { ok: true, filename } : { ok: false, error: 'Download canceled' });
    } catch (err) {
      return Promise.resolve({ ok: false, error: (err && err.message) ? err.message : 'Download failed' });
    }
  }

  let routeSecPickerOpen = false;
  let routeResetMenuOpen = false;
  let routeDrawerEl = null;
  let routeDrawerQuery = '';
  let routeDrawerHideDone = false;
  let hoveredRouteSectionIdx = -1;
  let pendingRouteFitTimer = null;
  let pendingRouteFitTries = 0;
  let routeSecToggleBusy = false;
  let routeSecWantedDisabled = null;
  let routeSecToggleQueued = false;
  let routeSecToggleGen = 0;
  let routeActionSeq = 0;
  let routeExportInFlight = false;
  let pendingRouteSectionIdx = null;
  let routeSectionInFlight = false;
  let routeSectionQueued = null;
  let routeDrawerKeyHandler = null;
  let routeResetMenuKeyHandler = null;
  let routeResetMenuClickHandler = null;

  function syncRouteResetMenuListeners(open) {
    if (open) {
      if (!routeResetMenuKeyHandler) {
        routeResetMenuKeyHandler = (ev) => {
          if (ev.key !== 'Escape' || !routeResetMenuOpen) return;
          routeResetMenuOpen = false;
          syncRouteResetMenuListeners(false);
          renderRouteBar(activeWebRoute);
        };
        document.addEventListener('keydown', routeResetMenuKeyHandler, true);
      }
      if (!routeResetMenuClickHandler) {
        routeResetMenuClickHandler = (ev) => {
          if (!routeResetMenuOpen) return;
          const wrap = ev.target && ev.target.closest ? ev.target.closest('.gh-route-reset-wrap') : null;
          if (!wrap) {
            routeResetMenuOpen = false;
            syncRouteResetMenuListeners(false);
            renderRouteBar(activeWebRoute);
          }
        };
        document.addEventListener('click', routeResetMenuClickHandler, true);
      }
    } else {
      if (routeResetMenuKeyHandler) {
        document.removeEventListener('keydown', routeResetMenuKeyHandler, true);
        routeResetMenuKeyHandler = null;
      }
      if (routeResetMenuClickHandler) {
        document.removeEventListener('click', routeResetMenuClickHandler, true);
        routeResetMenuClickHandler = null;
      }
    }
  }

  function sendRouteReset(scope, sectionIndex = null) {
    if (!activeWebRoute || !activeWebRoute.active) return;
    routeResetMenuOpen = false;
    syncRouteResetMenuListeners(false);
    const seq = ++routeActionSeq;
    pendingRouteSectionIdx = null;
    routeSectionInFlight = false;
    routeSectionQueued = null;
    const body = scope === 'section'
      ? (Number.isInteger(sectionIndex) ? { action: 'reset_section', section_index: sectionIndex } : { action: 'reset_section' })
      : { action: 'reset' };
    extRequest('/route', { method: 'POST', body })
      .then((resp) => {
        if (seq !== routeActionSeq) return;
        const res = resp && resp.ok ? resp.data : null;
        if (res && res.active) {
          handleRouteUpdatedEvent(res);
          if (scope === 'section') {
            const resolvedIdx = Number.isInteger(sectionIndex)
              ? sectionIndex
              : Number(res.active_section || 0);
            showLocalizedToast('page.route.reset_section_done', { sec: resolvedIdx + 1 }, `↺ Reset section S${resolvedIdx + 1} progress!`);
          } else {
            showLocalizedToast('page.route.reset_done', null, 'Route progress reset to section 1!');
          }
        }
      }).catch(() => {});
  }

  function clearPendingRouteFit() {
    if (pendingRouteFitTimer) {
      clearTimeout(pendingRouteFitTimer);
      pendingRouteFitTimer = null;
    }
    pendingRouteFitTries = 0;
  }

  function routeFitBoundsOpts(ctx) {
    const opts = routeSecPickerOpen
      ? { paddingTopLeft: [60, 80], paddingBottomRight: [350, 60], animate: true }
      : { padding: [90, 90], animate: true };
    if (ctx && ctx.map && typeof ctx.map.getMaxZoom === 'function') {
      opts.maxZoom = ctx.map.getMaxZoom();
    }
    return opts;
  }

  function setHoveredRouteSection(idx) {
    const nextIdx = (typeof idx === 'number' && Number.isFinite(idx)) ? idx : -1;
    if (hoveredRouteSectionIdx === nextIdx) return;
    hoveredRouteSectionIdx = nextIdx;
    if (tspSvgEl) {
      const nodes = tspSvgEl.querySelectorAll('[data-sec-idx]');
      for (const el of nodes) {
        const match = Number(el.getAttribute('data-sec-idx')) === nextIdx;
        el.classList.toggle('is-hovered', match);
      }
    }
    if (routeDrawerEl) {
      const rows = routeDrawerEl.querySelectorAll('.gh-drawer-row[data-sec-idx]');
      for (const row of rows) {
        const match = Number(row.getAttribute('data-sec-idx')) === nextIdx;
        row.classList.toggle('is-hovered', match);
      }
    }
  }

  function syncRouteDrawerKeyListener(open) {
    if (open && !routeDrawerKeyHandler) {
      routeDrawerKeyHandler = (ev) => {
        if (ev.key !== 'Escape' || !routeSecPickerOpen) return;
        if (document.getElementById('gh-diag-note-modal')) return;
        routeSecPickerOpen = false;
        setHoveredRouteSection(-1);
        renderRouteBar(activeWebRoute);
      };
      document.addEventListener('keydown', routeDrawerKeyHandler, true);
    } else if (!open && routeDrawerKeyHandler) {
      document.removeEventListener('keydown', routeDrawerKeyHandler, true);
      routeDrawerKeyHandler = null;
    }
  }

  function stepRouteSection(delta, opts = {}) {
    if (!activeWebRoute || !activeWebRoute.active) return;
    const count = Math.max(1, Number(activeWebRoute.section_count || 1));
    const base = pendingRouteSectionIdx !== null
      ? pendingRouteSectionIdx
      : Number(activeWebRoute.active_section || 0);
    const targetIdx = (((base + delta) % count) + count) % count;
    sendRouteSectionSelect(targetIdx, opts);
  }

  function sendRouteSectionSelect(nextIdx, opts = {}) {
    if (!activeWebRoute || !activeWebRoute.active) return;
    const count = Math.max(1, Number(activeWebRoute.section_count || 1));
    const targetIdx = ((Number(nextIdx) % count) + count) % count;
    const shouldFocus = Boolean((opts && opts.focus) || routeInspecting);
    pendingRouteSectionIdx = targetIdx;
    if (routeSectionInFlight) {
      routeSectionQueued = { idx: targetIdx, focus: shouldFocus };
      return;
    }
    const seq = ++routeActionSeq;
    routeSectionInFlight = true;
    const drain = (curIdx, curFocus) => {
      extRequest('/route', {
        method: 'POST',
        body: { action: 'section', section_index: curIdx }
      }).then((resp) => {
        if (seq !== routeActionSeq) return;
        if (routeSectionQueued) {
          const next = routeSectionQueued;
          routeSectionQueued = null;
          drain(next.idx, next.focus);
          return;
        }
        routeSectionInFlight = false;
        pendingRouteSectionIdx = null;
        const res = resp && resp.ok ? resp.data : null;
        if (res && res.active) handleRouteUpdatedEvent(res, { fit: curFocus });
      }).catch(() => {
        if (seq !== routeActionSeq) return;
        if (routeSectionQueued) {
          const next = routeSectionQueued;
          routeSectionQueued = null;
          drain(next.idx, next.focus);
          return;
        }
        routeSectionInFlight = false;
        pendingRouteSectionIdx = null;
      });
    };
    drain(targetIdx, shouldFocus);
  }

  function normalizeDisabledSections(list) {
    if (!Array.isArray(list)) return [];
    return Array.from(new Set(list.map((v) => Number(v)).filter((v) => Number.isInteger(v) && v >= 0)))
      .sort((a, b) => a - b);
  }

  function currentDisabledSections(routeStatus) {
    if (routeSecWantedDisabled !== null) return routeSecWantedDisabled.slice();
    const sums = (routeStatus && Array.isArray(routeStatus.sections_summary)) ? routeStatus.sections_summary : [];
    return normalizeDisabledSections(
      sums.filter((sec) => sec && sec.enabled === false).map((sec) => sec.index)
    );
  }

  function syncRouteDrawerDisabledUi(disabledArr) {
    if (!routeDrawerEl || !routeDrawerEl._refs || !activeWebRoute || !activeWebRoute.active) return;
    const refs = routeDrawerEl._refs;
    const summaries = Array.isArray(activeWebRoute.sections_summary) ? activeWebRoute.sections_summary : [];
    const totalSec = Math.max(summaries.length, Number(activeWebRoute.section_count || 1));
    const disabledSet = new Set(disabledArr);
    const enabledCount = summaries.length > 0
      ? Math.max(0, summaries.length - disabledSet.size)
      : Number(activeWebRoute.enabled_section_count !== undefined ? activeWebRoute.enabled_section_count : totalSec);
    const secByIdx = new Map();
    summaries.forEach((sec, idx) => {
      const sIdx = Number(sec && sec.index !== undefined ? sec.index : idx);
      secByIdx.set(sIdx, sec);
    });
    refs.listEl.querySelectorAll('.gh-drawer-row').forEach((row) => {
      const sIdx = Number(row.getAttribute('data-sec-idx'));
      const sec = secByIdx.get(sIdx);
      const sDone = Number((sec && sec.done) || 0);
      const sTotal = Number((sec && sec.total) || 0);
      const isDone = sTotal > 0 && sDone >= sTotal;
      const isEnabled = !disabledSet.has(sIdx);
      row.classList.toggle('is-disabled', !isEnabled);
      const chk = row.querySelector('.gh-drawer-chk');
      if (chk) chk.checked = isEnabled;
      const progEl = row.querySelector('.gh-drawer-prog');
      if (progEl) {
        progEl.textContent = !isEnabled
          ? tr('page.route.drawer_disabled_tag', null, 'Off')
          : (isDone ? `${sDone}/${sTotal} ✓` : `${sDone}/${sTotal}`);
      }
    });
    refs.countEl.textContent = tr('page.route.drawer_count', { enabled: enabledCount, total: totalSec }, '{enabled}/{total} enabled');
    const disabledCount = disabledSet.size;
    refs.hintEl.hidden = disabledCount === 0;
    if (disabledCount > 0) {
      refs.hintEl.textContent = tr(
        'page.route.drawer_disabled_hint',
        { count: disabledCount },
        '{count} disabled (skipped on HUD & Radar)'
      );
    }
    refs.exportBtn.textContent = tr(
      'page.route.drawer_export_enabled',
      { count: enabledCount },
      'Export {count} selected'
    );
    refs.exportBtn.disabled = enabledCount === 0;
  }

  function routeIdentityKey(routeStatus) {
    if (!routeStatus || !routeStatus.active) return '';
    const sums = Array.isArray(routeStatus.sections_summary) ? routeStatus.sections_summary : [];
    const sig = sums
      .map((s, idx) => `${s && s.index !== undefined ? s.index : idx}:${(s && s.name) || ''}:${Number((s && s.total) || 0)}`)
      .join('|');
    return [
      String(routeStatus.provider || ''),
      String(routeStatus.path_id || ''),
      String(routeStatus.title || ''),
      String(Number(routeStatus.map_id || 0)),
      String(Number(routeStatus.section_count || sums.length || 0)),
      sig
    ].join('\x1f');
  }

  function flushRouteSectionsEnabled() {
    if (!activeWebRoute || !activeWebRoute.active || routeSecWantedDisabled === null) {
      routeSecToggleBusy = false;
      routeSecToggleQueued = false;
      routeSecWantedDisabled = null;
      return;
    }
    routeSecToggleBusy = true;
    routeSecToggleQueued = false;
    const gen = routeSecToggleGen;
    const payload = routeSecWantedDisabled.slice();
    extRequest('/route', {
      method: 'POST',
      body: { action: 'set_sections_enabled', disabled_indices: payload }
    }).then((resp) => {
      if (gen !== routeSecToggleGen) return;
      if (!activeWebRoute || !activeWebRoute.active) {
        routeSecToggleBusy = false;
        routeSecToggleQueued = false;
        routeSecWantedDisabled = null;
        return;
      }
      const res = resp && resp.ok ? resp.data : null;
      const ok = Boolean(res && res.active);
      if (ok && routeIdentityKey(res) !== routeIdentityKey(activeWebRoute)) {
        handleRouteUpdatedEvent(res, { fit: false });
        return;
      }
      if (ok) activeWebRoute = res;
      if (routeSecToggleQueued) {
        flushRouteSectionsEnabled();
        return;
      }
      routeSecToggleBusy = false;
      routeSecWantedDisabled = null;
      if (ok) handleRouteUpdatedEvent(res, { fit: false });
      else renderRouteDrawerBody(activeWebRoute);
    }).catch(() => {
      if (gen !== routeSecToggleGen) return;
      if (!activeWebRoute || !activeWebRoute.active) {
        routeSecToggleBusy = false;
        routeSecToggleQueued = false;
        routeSecWantedDisabled = null;
        return;
      }
      if (routeSecToggleQueued) {
        flushRouteSectionsEnabled();
        return;
      }
      routeSecToggleBusy = false;
      routeSecWantedDisabled = null;
      renderRouteDrawerBody(activeWebRoute);
    });
  }

  function sendRouteSectionsEnabled(disabledIndices) {
    if (!activeWebRoute || !activeWebRoute.active) return;
    routeSecWantedDisabled = normalizeDisabledSections(disabledIndices);
    syncRouteDrawerDisabledUi(routeSecWantedDisabled);
    if (routeSecToggleBusy) {
      routeSecToggleQueued = true;
      return;
    }
    flushRouteSectionsEnabled();
  }

  async function handleRouteExportCommand(opts = {}) {
    if (routeExportInFlight) return { ok: false, busy: true };
    routeExportInFlight = true;
    try {
      const body = { action: 'export' };
      if (opts && opts.onlyEnabled) {
        body.only_enabled = true;
      }
      const resp = await extRequest('/route', {
        method: 'POST',
        body
      });
      const res = resp && resp.ok ? resp.data : null;
      if (res && res.doc) {
        const fname = String(res.filename || 'route.ghroute.json');
        const dl = await triggerClientFileDownload(fname, JSON.stringify(res.doc, null, 2), 'application/json');
        if (!dl || !dl.ok) {
          return { ok: false, error: (dl && dl.error) || 'Download failed' };
        }
        return { ok: true, filename: fname };
      }
      return { ok: false, error: (res && res.error) || (resp && resp.error) || 'No active route' };
    } catch (err) {
      return { ok: false, error: (err && err.message) ? err.message : 'Export failed' };
    } finally {
      routeExportInFlight = false;
    }
  }

  function maybeSmartReattach(pos) {
    try {
      if (!routeInspecting || !activeWebRoute || !activeWebRoute.active || !pos) return false;
      const pLat = Number(pos.lat);
      const pLng = Number(pos.lng);
      if (!Number.isFinite(pLat) || !Number.isFinite(pLng)) return false;
      const rMid = Number(activeWebRoute.map_id || 2);
      const pMid = Number(pos.map_id || 2);
      if (rMid !== pMid) return false;

      const anchor = activeWebRoute.anchor_teleport;
      if (anchor && Number.isFinite(Number(anchor.lat)) && Number.isFinite(Number(anchor.lng))) {
        if (Math.hypot(pLat - Number(anchor.lat), pLng - Number(anchor.lng)) < 250) {
          showLocalizedToast('page.route.reattached', null, 'Arrived at route — auto-follow resumed!');
          return true;
        }
      }
      const stops = Array.isArray(activeWebRoute.active_stops) ? activeWebRoute.active_stops : [];
      const nextStop = stops.find((s) => s && !s.collected) || stops[0];
      if (nextStop && Number.isFinite(Number(nextStop.lat)) && Number.isFinite(Number(nextStop.lng))) {
        if (Math.hypot(pLat - Number(nextStop.lat), pLng - Number(nextStop.lng)) < 250) {
          showLocalizedToast('page.route.reattached', null, 'Arrived at route — auto-follow resumed!');
          return true;
        }
      }
    } catch (e) {}
    return false;
  }

  function focusActiveRouteOnMap(routeStatus) {
    try {
      if (!routeStatus || !routeStatus.active) return false;
      const ctx = getLiveContext();
      if (!ctx || !ctx.map) return false;
      const curMapId = activeAdapter.getCurrentMapId(ctx);
      if (Number(routeStatus.map_id || 2) !== curMapId) return false;
      const tf = CT.getTransform(activeAdapter.id, curMapId);
      if (!tf) return false;

      const pts = [];
      const pushCanon = (pt) => {
        if (!pt || !Number.isFinite(Number(pt.lat)) || !Number.isFinite(Number(pt.lng))) return;
        const ll = CT.canonicalToLeaflet(tf, Number(pt.lat), Number(pt.lng));
        if (ll && Number.isFinite(ll[0]) && Number.isFinite(ll[1])) pts.push(ll);
      };
      pushCanon(routeStatus.anchor_teleport);
      const stops = Array.isArray(routeStatus.active_stops) ? routeStatus.active_stops : [];
      for (const s of stops) pushCanon(s);
      if (pts.length === 0) return false;

      routeInspecting = true;
      autoPanPinned = false;
      ensureRecenterBtn();

      if (pts.length >= 2 && typeof ctx.map.fitBounds === 'function') {
        let minLat = Infinity;
        let maxLat = -Infinity;
        let minLng = Infinity;
        let maxLng = -Infinity;
        for (const [la, ln] of pts) {
          if (la < minLat) minLat = la;
          if (la > maxLat) maxLat = la;
          if (ln < minLng) minLng = ln;
          if (ln > maxLng) maxLng = ln;
        }
        if ((maxLat - minLat) > 1e-6 || (maxLng - minLng) > 1e-6) {
          ctx.map.fitBounds([[minLat, minLng], [maxLat, maxLng]], routeFitBoundsOpts(ctx));
          renderRouteBar(activeWebRoute);
          return true;
        }
      }

      const targetZoom = activeAdapter.ratioToZoom(ctx, 0.55);
      ctx.map.setView(pts[0], targetZoom, { animate: true });
      renderRouteBar(activeWebRoute);
      return true;
    } catch (e) {}
    return false;
  }

  function focusAllRouteSectionsOnMap(routeStatus) {
    try {
      if (!routeStatus || !routeStatus.active) {
        clearPendingRouteFit();
        return false;
      }
      const ctx = getLiveContext();
      if (!ctx || !ctx.map) {
        if (!pendingRouteFitTimer && pendingRouteFitTries < 12) {
          pendingRouteFitTries += 1;
          pendingRouteFitTimer = setTimeout(() => {
            pendingRouteFitTimer = null;
            if (activeWebRoute && activeWebRoute.active) {
              focusAllRouteSectionsOnMap(activeWebRoute);
            }
          }, 350);
        }
        return false;
      }
      clearPendingRouteFit();
      const curMapId = activeAdapter.getCurrentMapId(ctx);
      if (Number(routeStatus.map_id || 2) !== curMapId) return false;
      const tf = CT.getTransform(activeAdapter.id, curMapId);
      if (!tf) return false;

      const pts = [];
      const pushCanonPair = (laRaw, lnRaw) => {
        const la = Number(laRaw);
        const ln = Number(lnRaw);
        if (!Number.isFinite(la) || !Number.isFinite(ln)) return;
        const ll = CT.canonicalToLeaflet(tf, la, ln);
        if (ll && Number.isFinite(ll[0]) && Number.isFinite(ll[1])) pts.push(ll);
      };
      const summaries = Array.isArray(routeStatus.sections_summary) ? routeStatus.sections_summary : [];
      const pushSummaryList = (list) => {
        for (const sec of list) {
          if (!sec || !Array.isArray(sec.points)) continue;
          for (const rawPt of sec.points) {
            if (!Array.isArray(rawPt) || rawPt.length < 2) continue;
            pushCanonPair(rawPt[0], rawPt[1]);
          }
        }
      };
      pushSummaryList(summaries.filter((sec) => sec && sec.enabled !== false));
      if (pts.length === 0) pushSummaryList(summaries);
      if (pts.length === 0) {
        const anchor = routeStatus.anchor_teleport;
        if (anchor) pushCanonPair(anchor.lat, anchor.lng);
        const stops = Array.isArray(routeStatus.active_stops) ? routeStatus.active_stops : [];
        for (const s of stops) {
          if (s) pushCanonPair(s.lat, s.lng);
        }
      }
      if (pts.length === 0) return false;

      routeInspecting = true;
      autoPanPinned = false;
      ensureRecenterBtn();

      if (pts.length >= 2 && typeof ctx.map.fitBounds === 'function') {
        let minLat = Infinity, maxLat = -Infinity, minLng = Infinity, maxLng = -Infinity;
        for (const [la, ln] of pts) {
          if (la < minLat) minLat = la;
          if (la > maxLat) maxLat = la;
          if (ln < minLng) minLng = ln;
          if (ln > maxLng) maxLng = ln;
        }
        if ((maxLat - minLat) > 1e-6 || (maxLng - minLng) > 1e-6) {
          ctx.map.fitBounds([[minLat, minLng], [maxLat, maxLng]], routeFitBoundsOpts(ctx));
          renderRouteBar(activeWebRoute);
          return true;
        }
      }

      const targetZoom = activeAdapter.ratioToZoom(ctx, 0.55);
      ctx.map.setView(pts[0], targetZoom, { animate: true });
      renderRouteBar(activeWebRoute);
      return true;
    } catch (e) {}
    return false;
  }

  function renderRouteDrawerBody(routeStatus) {
    if (!routeDrawerEl || !routeDrawerEl._refs || !routeStatus || !routeStatus.active) return;
    const refs = routeDrawerEl._refs;
    const summaries = Array.isArray(routeStatus.sections_summary) ? routeStatus.sections_summary : [];
    const totalSec = Math.max(summaries.length, Number(routeStatus.section_count || 1));
    const activeIdx = Number(routeStatus.active_section || 0);
    const disabledList = currentDisabledSections(routeStatus);
    const disabledSet = new Set(disabledList);
    const enabledCount = summaries.length > 0
      ? Math.max(0, summaries.length - disabledSet.size)
      : Number(routeStatus.enabled_section_count !== undefined ? routeStatus.enabled_section_count : totalSec);

    refs.titleEl.textContent = tr('page.route.drawer_title', null, 'Route Sections');
    refs.countEl.textContent = tr('page.route.drawer_count', { enabled: enabledCount, total: totalSec }, '{enabled}/{total} enabled');
    refs.searchEl.placeholder = tr('page.route.drawer_search', null, 'Filter sections...');
    if (refs.searchEl.value !== routeDrawerQuery) {
      refs.searchEl.value = routeDrawerQuery;
    }
    refs.fitBtn.textContent = tr('page.route.drawer_fit_all', null, 'Fit All');
    refs.allBtn.textContent = tr('page.route.drawer_select_all', null, 'Enable All');
    refs.activeOnlyBtn.textContent = tr('page.route.drawer_only_active', null, 'Active Only');
    refs.hideDoneBtn.textContent = tr('page.route.drawer_hide_done', null, 'Hide Done');
    refs.hideDoneBtn.classList.toggle('is-on', routeDrawerHideDone);

    const q = routeDrawerQuery.trim().toLowerCase();
    const rows = [];
    summaries.forEach((sec, idx) => {
      const sIdx = Number(sec && sec.index !== undefined ? sec.index : idx);
      const sDone = Number((sec && sec.done) || 0);
      const sTotal = Number((sec && sec.total) || 0);
      const isDone = sTotal > 0 && sDone >= sTotal;
      const isEnabled = !disabledSet.has(sIdx);
      const secTitle = sec && sec.name ? String(sec.name) : `Section ${sIdx + 1}`;
      if (routeDrawerHideDone && isDone && sIdx !== activeIdx) return;
      if (q && !secTitle.toLowerCase().includes(q) && !`s${sIdx + 1}`.includes(q)) return;

      const row = document.createElement('div');
      row.className = 'gh-drawer-row'
        + (sIdx === activeIdx ? ' is-active' : '')
        + (!isEnabled ? ' is-disabled' : '')
        + (isDone ? ' is-done' : '')
        + (hoveredRouteSectionIdx === sIdx ? ' is-hovered' : '');
      row.setAttribute('role', 'option');
      row.setAttribute('aria-selected', sIdx === activeIdx ? 'true' : 'false');
      row.setAttribute('data-sec-idx', String(sIdx));

      const chk = document.createElement('input');
      chk.type = 'checkbox';
      chk.className = 'gh-drawer-chk';
      chk.checked = isEnabled;
      chk.setAttribute('aria-label', secTitle);
      chk.addEventListener('click', (ev) => { ev.stopPropagation(); });
      chk.addEventListener('change', (ev) => {
        ev.stopPropagation();
        const nextDisabled = new Set(currentDisabledSections(activeWebRoute));
        if (chk.checked) nextDisabled.delete(sIdx);
        else nextDisabled.add(sIdx);
        sendRouteSectionsEnabled(Array.from(nextDisabled));
      });

      const dot = document.createElement('span');
      dot.className = 'gh-drawer-dot';
      dot.style.background = (sec && typeof sec.color === 'string' && /^#[0-9a-fA-F]{3,8}$/.test(sec.color))
        ? sec.color
        : '#38bdf8';

      const badge = document.createElement('span');
      badge.className = 'gh-drawer-badge';
      badge.textContent = `S${sIdx + 1}`;

      const nameEl = document.createElement('span');
      nameEl.className = 'gh-drawer-name';
      nameEl.textContent = secTitle;
      nameEl.title = secTitle;

      const progEl = document.createElement('span');
      progEl.className = 'gh-drawer-prog';
      progEl.textContent = !isEnabled
        ? tr('page.route.drawer_disabled_tag', null, 'Off')
        : (isDone ? `${sDone}/${sTotal} ✓` : `${sDone}/${sTotal}`);

      const completedAt = Number((sec && sec.last_completed_at_ms) || 0);
      let ageEl = null;
      if (completedAt > 0 && Number.isFinite(completedAt)) {
        const ageMs = Math.max(0, Date.now() - completedAt);
        const label = ageMs < 3600000
          ? tr('page.route.age_min', { n: Math.max(1, Math.floor(ageMs / 60000)) }, '{n}m')
          : (ageMs < 72 * 3600000
            ? tr('page.route.age_hour', { n: Math.max(1, Math.floor(ageMs / 3600000)) }, '{n}h')
            : tr('page.route.age_day', { n: Math.max(1, Math.floor(ageMs / 86400000)) }, '{n}d'));
        ageEl = document.createElement('span');
        const respawnHrs = Number(routeStatus.respawn_hours) > 0
          ? Number(routeStatus.respawn_hours)
          : (/artifact|investigation|di vật|tdv|圣遗物|狗粮|聖遺物|артефакт/i.test(String(routeStatus.title || '')) ? 12
            : (/mora|elite|monster|quái|锄地|精英|摩拉|モラ|мора/i.test(String(routeStatus.title || '')) ? 24
              : (/mineral|crystal|ore|quặng|khoáng|矿|水晶|鉱石|руда/i.test(String(routeStatus.title || '')) ? 72 : 48)));
        ageEl.className = 'gh-drawer-age'
          + (routeStatus.is_repeatable_farm && ageMs >= respawnHrs * 3600000 ? ' is-respawned' : '');
        ageEl.textContent = label;
        try {
          ageEl.title = tr(
            'page.route.last_completed_title',
            { time: new Date(completedAt).toLocaleString() },
            'Last completed: {time}'
          );
        } catch (_) {
          ageEl.title = label;
        }
      }

      row.append(chk, dot, badge, nameEl);
      if (ageEl) row.append(ageEl);
      row.append(progEl);
      if (sDone > 0) {
        const secResetBtn = document.createElement('button');
        secResetBtn.type = 'button';
        secResetBtn.className = 'gh-drawer-reset';
        secResetBtn.textContent = '↺';
        const resetLabel = tr('page.route.drawer_reset_sec_title', { sec: sIdx + 1 }, `Reset section S${sIdx + 1}`);
        secResetBtn.title = resetLabel;
        secResetBtn.setAttribute('aria-label', resetLabel);
        secResetBtn.addEventListener('click', (ev) => {
          ev.stopPropagation();
          sendRouteReset('section', sIdx);
        });
        row.appendChild(secResetBtn);
      }
      row.addEventListener('mouseenter', () => setHoveredRouteSection(sIdx));
      row.addEventListener('mouseleave', () => {
        if (hoveredRouteSectionIdx === sIdx) setHoveredRouteSection(-1);
      });
      row.addEventListener('click', (ev) => {
        if (ev.target === chk || (ev.target && ev.target.closest && ev.target.closest('.gh-drawer-reset'))) return;
        ev.stopPropagation();
        sendRouteSectionSelect(sIdx, { focus: true });
      });
      rows.push(row);
    });

    if (rows.length === 0) {
      const empty = document.createElement('div');
      empty.className = 'gh-drawer-empty';
      empty.textContent = tr('page.route.drawer_empty', null, 'No sections match this filter.');
      refs.listEl.replaceChildren(empty);
    } else {
      refs.listEl.replaceChildren(...rows);
    }

    const disabledCount = disabledSet.size;
    refs.hintEl.hidden = disabledCount === 0;
    if (disabledCount > 0) {
      refs.hintEl.textContent = tr(
        'page.route.drawer_disabled_hint',
        { count: disabledCount },
        '{count} disabled (skipped on HUD & Radar)'
      );
    }
    refs.exportBtn.textContent = tr(
      'page.route.drawer_export_enabled',
      { count: enabledCount },
      'Export {count} selected'
    );
    refs.exportBtn.disabled = enabledCount === 0;
  }

  function renderRouteDrawer(routeStatus) {
    if (!routeSecPickerOpen || !routeStatus || !routeStatus.active) {
      if (routeDrawerEl) {
        try { routeDrawerEl.remove(); } catch (e) {}
        routeDrawerEl = null;
      }
      try { if (document.body) document.body.classList.remove('gh-has-route-drawer'); } catch (e) {}
      syncRouteDrawerKeyListener(false);
      return;
    }
    injectStyles();
    try { if (document.body) document.body.classList.add('gh-has-route-drawer'); } catch (e) {}
    syncRouteDrawerKeyListener(true);

    if (!routeDrawerEl || !routeDrawerEl.isConnected || !routeDrawerEl._shellBuilt) {
      const old = document.getElementById('gh-route-drawer');
      if (old) old.remove();
      const drawer = document.createElement('aside');
      drawer.id = 'gh-route-drawer';
      drawer.setAttribute('role', 'complementary');

      const head = document.createElement('div');
      head.className = 'gh-drawer-head';
      const titleCol = document.createElement('div');
      titleCol.className = 'gh-drawer-title-col';
      const titleEl = document.createElement('div');
      titleEl.className = 'gh-drawer-title';
      const countEl = document.createElement('span');
      countEl.className = 'gh-drawer-count';
      titleCol.append(titleEl, countEl);

      const closeBtn = document.createElement('button');
      closeBtn.type = 'button';
      closeBtn.className = 'gh-drawer-close';
      closeBtn.textContent = '×';
      closeBtn.title = tr('page.route.drawer_close', null, 'Close section drawer');
      closeBtn.setAttribute('aria-label', tr('page.route.drawer_close', null, 'Close section drawer'));
      closeBtn.addEventListener('click', () => {
        routeSecPickerOpen = false;
        setHoveredRouteSection(-1);
        renderRouteBar(activeWebRoute);
      });
      head.append(titleCol, closeBtn);

      const searchEl = document.createElement('input');
      searchEl.type = 'search';
      searchEl.className = 'gh-drawer-search';
      searchEl.addEventListener('input', () => {
        routeDrawerQuery = searchEl.value || '';
        if (activeWebRoute && activeWebRoute.active) {
          renderRouteDrawerBody(activeWebRoute);
        }
      });

      const chips = document.createElement('div');
      chips.className = 'gh-drawer-chips';
      const mkChip = (onClick) => {
        const b = document.createElement('button');
        b.type = 'button';
        b.className = 'gh-drawer-chip';
        b.addEventListener('click', onClick);
        return b;
      };
      const fitBtn = mkChip(() => {
        if (activeWebRoute && activeWebRoute.active) {
          focusAllRouteSectionsOnMap(activeWebRoute);
        }
      });
      const allBtn = mkChip(() => {
        sendRouteSectionsEnabled([]);
      });
      const activeOnlyBtn = mkChip(() => {
        if (!activeWebRoute || !activeWebRoute.active) return;
        const sums = Array.isArray(activeWebRoute.sections_summary) ? activeWebRoute.sections_summary : [];
        const actIdx = Number(activeWebRoute.active_section || 0);
        const disabled = sums
          .map((s, idx) => Number(s && s.index !== undefined ? s.index : idx))
          .filter((idx) => idx !== actIdx);
        sendRouteSectionsEnabled(disabled);
      });
      const hideDoneBtn = mkChip(() => {
        routeDrawerHideDone = !routeDrawerHideDone;
        if (activeWebRoute && activeWebRoute.active) {
          renderRouteDrawerBody(activeWebRoute);
        }
      });
      chips.append(fitBtn, allBtn, activeOnlyBtn, hideDoneBtn);

      const listEl = document.createElement('div');
      listEl.className = 'gh-drawer-list';
      listEl.setAttribute('role', 'listbox');

      const foot = document.createElement('div');
      foot.className = 'gh-drawer-foot';
      const hintEl = document.createElement('div');
      hintEl.className = 'gh-drawer-hint';
      const exportBtn = document.createElement('button');
      exportBtn.type = 'button';
      exportBtn.className = 'gh-drawer-export';
      exportBtn.addEventListener('click', () => {
        handleRouteExportCommand({ onlyEnabled: true });
      });
      foot.append(hintEl, exportBtn);

      drawer.append(head, searchEl, chips, listEl, foot);
      (document.body || document.documentElement).appendChild(drawer);
      drawer._shellBuilt = true;
      drawer._refs = { titleEl, countEl, searchEl, fitBtn, allBtn, activeOnlyBtn, hideDoneBtn, listEl, hintEl, exportBtn };
      routeDrawerEl = drawer;
    }
    renderRouteDrawerBody(routeStatus);
  }

  function renderRouteBar(routeStatus) {
    if (!routeStatus || !routeStatus.active) {
      routeSecPickerOpen = false;
      routeResetMenuOpen = false;
      syncRouteResetMenuListeners(false);
      hoveredRouteSectionIdx = -1;
      routeDrawerQuery = '';
      routeDrawerHideDone = false;
      renderRouteDrawer(null);
      if (routeBarEl) {
        try { routeBarEl.remove(); } catch (e) {}
        routeBarEl = null;
      }
      try { if (document.body) document.body.classList.remove('gh-has-route-bar'); } catch (e) {}
      return;
    }
    injectStyles();
    if (!document.body && !document.documentElement) return;
    if (document.body) document.body.classList.add('gh-has-route-bar');
    if (!routeBarEl || !routeBarEl.isConnected) {
      const existing = document.getElementById('gh-route-bar');
      if (existing) existing.remove();
      routeBarEl = document.createElement('div');
      routeBarEl.id = 'gh-route-bar';
      routeBarEl.setAttribute('role', 'toolbar');
      (document.body || document.documentElement).appendChild(routeBarEl);
    }
    while (routeBarEl.firstChild) {
      routeBarEl.removeChild(routeBarEl.firstChild);
    }

    const dot = document.createElement('span');
    dot.className = 'gh-route-dot';
    dot.style.background = /^#[0-9a-fA-F]{3,8}$/.test(routeStatus.section_color || '')
      ? routeStatus.section_color
      : '#38bdf8';

    const titleEl = document.createElement('span');
    titleEl.className = 'gh-route-title';
    titleEl.textContent = String(routeStatus.title || 'Route');
    titleEl.title = titleEl.textContent;

    const secIdx = Number(routeStatus.active_section || 0);
    const secCount = Math.max(1, Number(routeStatus.section_count || 1));
    const secDone = Number(routeStatus.section_done || 0);
    const secTotal = Number(routeStatus.section_total || 0);

    const iconBtn = (iconName, title) => {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'gh-route-btn is-icon';
      b.title = title;
      b.setAttribute('aria-label', title);
      b.appendChild(createSvgIcon(iconName));
      return b;
    };
    const group = (...children) => {
      const g = document.createElement('span');
      g.className = 'gh-route-group';
      g.append(...children);
      return g;
    };
    const sep = () => {
      const s = document.createElement('span');
      s.className = 'gh-route-sep';
      s.setAttribute('aria-hidden', 'true');
      return s;
    };

    const prevBtn = iconBtn('chevron-left', tr('page.route.prev_sec_title', null, 'Previous section'));
    prevBtn.disabled = secCount <= 1;
    prevBtn.addEventListener('click', () => {
      stepRouteSection(-1, { focus: true });
    });

    const secWrap = document.createElement('span');
    secWrap.className = 'gh-route-sec-wrap';
    const secBtn = document.createElement('button');
    secBtn.type = 'button';
    secBtn.className = 'gh-route-sec gh-route-sec-btn';
    secBtn.title = tr('page.route.drawer_open_hint', null, 'Toggle route section drawer');
    secBtn.setAttribute('aria-expanded', routeSecPickerOpen ? 'true' : 'false');
    const secMain = document.createElement('b');
    secMain.textContent = `S${secIdx + 1}/${secCount}`;
    const secProgress = document.createElement('span');
    secProgress.textContent = `· ${secDone}/${secTotal}`;
    const secCaret = document.createElement('span');
    secCaret.className = 'gh-route-sec-caret';
    secCaret.setAttribute('aria-hidden', 'true');
    secCaret.textContent = '▾';
    secBtn.append(secMain, secProgress, secCaret);

    const summaries = Array.isArray(routeStatus.sections_summary) ? routeStatus.sections_summary : [];
    secBtn.disabled = summaries.length === 0 && secCount <= 1;
    secBtn.addEventListener('click', (ev) => {
      ev.stopPropagation();
      routeSecPickerOpen = !routeSecPickerOpen;
      if (!routeSecPickerOpen) setHoveredRouteSection(-1);
      renderRouteBar(activeWebRoute);
    });
    secWrap.appendChild(secBtn);
    renderRouteDrawer(routeStatus);

    const nextBtn = iconBtn('chevron-right', tr('page.route.next_sec_title', null, 'Next section'));
    nextBtn.disabled = secCount <= 1;
    nextBtn.addEventListener('click', () => {
      stepRouteSection(1, { focus: true });
    });

    const viewRouteBtn = document.createElement('button');
    viewRouteBtn.type = 'button';
    viewRouteBtn.className = 'gh-route-btn is-primary';
    viewRouteBtn.textContent = tr('page.route.focus_btn', null, 'View Route');
    viewRouteBtn.addEventListener('click', () => {
      focusActiveRouteOnMap(activeWebRoute);
    });

    const followBtn = document.createElement('button');
    followBtn.type = 'button';
    followBtn.className = 'gh-route-btn' + ((routeInspecting || !autoPanPinned) ? ' is-follow' : '');
    followBtn.textContent = tr('page.route.reattach_btn', null, 'To Player');
    followBtn.addEventListener('click', () => {
      routeInspecting = false;
      autoPanPinned = true;
      ensureRecenterBtn();
      const ctx = getLiveContext();
      if (ctx && lastCanonicalPos) {
        const tf = CT.getTransform(activeAdapter.id, lastCanonicalPos.map_id);
        const ll = tf ? CT.canonicalToLeaflet(tf, lastCanonicalPos.lat, lastCanonicalPos.lng) : null;
        if (ll) ctx.map.panTo(ll, { animate: true, duration: 0.25 });
      }
      renderRouteBar(activeWebRoute);
    });

    const expBtn = document.createElement('button');
    expBtn.type = 'button';
    expBtn.className = 'gh-route-btn';
    expBtn.textContent = tr('page.route.export_btn', null, 'Export');
    expBtn.addEventListener('click', () => { handleRouteExportCommand(); });

    const resetWrap = document.createElement('span');
    resetWrap.className = 'gh-route-reset-wrap';
    const resetBtn = document.createElement('button');
    resetBtn.type = 'button';
    resetBtn.className = 'gh-route-btn';
    resetBtn.title = tr('page.route.reset_title', { site: activeAdapter.name }, 'Restart route from section 1');
    const resetLabel = document.createElement('span');
    resetLabel.textContent = tr('page.route.reset_btn', null, 'Reset');
    resetBtn.appendChild(resetLabel);
    if (secCount <= 1) {
      routeResetMenuOpen = false;
      syncRouteResetMenuListeners(false);
      resetBtn.addEventListener('click', () => {
        sendRouteReset('all');
      });
      resetWrap.appendChild(resetBtn);
    } else {
      const resetCaret = document.createElement('span');
      resetCaret.className = 'gh-route-reset-caret';
      resetCaret.setAttribute('aria-hidden', 'true');
      resetCaret.textContent = '▾';
      resetBtn.appendChild(resetCaret);
      resetBtn.setAttribute('aria-expanded', routeResetMenuOpen ? 'true' : 'false');
      resetBtn.addEventListener('click', (ev) => {
        ev.stopPropagation();
        routeResetMenuOpen = !routeResetMenuOpen;
        syncRouteResetMenuListeners(routeResetMenuOpen);
        renderRouteBar(activeWebRoute);
      });
      resetWrap.appendChild(resetBtn);
      if (routeResetMenuOpen) {
        const menu = document.createElement('div');
        menu.id = 'gh-route-reset-menu';
        menu.setAttribute('role', 'menu');

        const secOpt = document.createElement('button');
        secOpt.type = 'button';
        secOpt.className = 'gh-reset-opt';
        secOpt.setAttribute('role', 'menuitem');
        secOpt.textContent = tr('page.route.reset_section_opt', { sec: secIdx + 1 }, `Reset this section (S${secIdx + 1})`);
        secOpt.addEventListener('click', (ev) => {
          ev.stopPropagation();
          sendRouteReset('section', secIdx);
        });

        const allOpt = document.createElement('button');
        allOpt.type = 'button';
        allOpt.className = 'gh-reset-opt is-danger';
        allOpt.setAttribute('role', 'menuitem');
        allOpt.textContent = tr('page.route.reset_all_opt', { count: secCount }, `Reset entire route (${secCount} sections)`);
        allOpt.addEventListener('click', (ev) => {
          ev.stopPropagation();
          sendRouteReset('all');
        });

        menu.append(secOpt, allOpt);
        resetWrap.appendChild(menu);
      }
    }

    const stopBtn = document.createElement('button');
    stopBtn.type = 'button';
    stopBtn.className = 'gh-route-btn is-stop';
    stopBtn.textContent = tr('page.route.stop_btn', null, 'Stop');
    stopBtn.addEventListener('click', () => {
      const seq = ++routeActionSeq;
      pendingRouteSectionIdx = null;
      routeSectionInFlight = false;
      routeSectionQueued = null;
      if (lastObservedNativeRouteId) {
        userClearedNativeRouteId = lastObservedNativeRouteId;
      }
      closeProviderNativeRoute(getLiveContext());
      extRequest('/route', { method: 'POST', body: { action: 'clear' } })
        .then((resp) => {
          if (seq !== routeActionSeq) return;
          const res = resp && resp.ok ? resp.data : null;
          handleRouteUpdatedEvent(res || { active: false }, { closeNative: true });
          showLocalizedToast('page.route.cleared', null, 'Web route stopped.');
        }).catch(() => {});
    });

    routeBarEl.append(
      group(dot, titleEl),
      sep(),
      group(prevBtn, secWrap, nextBtn),
      sep(),
      group(viewRouteBtn, followBtn, expBtn, resetWrap, stopBtn)
    );
  }

  function closeProviderNativeRoute(ctx) {
    try {
      if (ctx && typeof activeAdapter.closeNativeRoute === 'function') {
        activeAdapter.closeNativeRoute(ctx);
      }
      if (document.body) {
        document.body.classList.remove('gh-appsample-native-route');
      }
    } catch (e) {}
    const stillActive = (ctx && typeof activeAdapter.getActiveNativeRoute === 'function')
      ? activeAdapter.getActiveNativeRoute(ctx)
      : null;
    if (!stillActive) {
      userClearedNativeRouteId = '';
    } else if (stillActive.routeId) {
      userClearedNativeRouteId = String(stillActive.routeId);
    }
    lastObservedNativeRouteId = '';
    lastSyncedNativeRouteSig = '';
    lastSyncedNativeFoundSig = '';
    nativeRouteStopRawIds = [];
  }

  function handleRouteUpdatedEvent(statusData, opts = {}) {
    const prevSecIdx = (activeWebRoute && activeWebRoute.active) ? Number(activeWebRoute.active_section || 0) : null;
    const prevRouteKey = routeIdentityKey(activeWebRoute);
    const hadActiveRoute = Boolean(activeWebRoute && activeWebRoute.active);
    const hadActiveThisProvider = Boolean(
      hadActiveRoute && (!activeWebRoute.provider || activeWebRoute.provider === activeAdapter.id)
    );
    activeWebRoute = (statusData && statusData.active) ? statusData : null;
    const nextRouteKey = routeIdentityKey(activeWebRoute);
    if (!activeWebRoute || prevRouteKey !== nextRouteKey) {
      routeActionSeq += 1;
      pendingRouteSectionIdx = null;
      routeSectionInFlight = false;
      routeSectionQueued = null;
    }
    if (prevRouteKey !== nextRouteKey) {
      routeSecToggleGen += 1;
      routeSecToggleBusy = false;
      routeSecToggleQueued = false;
      routeSecWantedDisabled = null;
    }
    if (!activeWebRoute) {
      clearPendingRouteFit();
      routeInspecting = false;
      lastSyncedNativeFoundSig = '';
      renderRouteBar(null);
      const liveCtx = getLiveContext();
      if (activeTspRoute) drawRouteOverlaySvg(liveCtx, activeTspRoute, 'tsp');
      else clearRouteOverlaySvg();
      if (hadActiveThisProvider || (opts && opts.closeNative)) {
        closeProviderNativeRoute(liveCtx);
      }
      if ((hadActiveRoute || (opts && opts.closeNative)) && liveCtx) {
        pushNearbyPins(liveCtx, { force: true, filterChanged: false, userInitiated: false });
      }
      return;
    }
    if (routeResetMenuOpen && prevSecIdx !== Number(activeWebRoute.active_section || 0)) {
      routeResetMenuOpen = false;
      syncRouteResetMenuListeners(false);
    }
    if (opts && opts.openDrawer === true) {
      routeSecPickerOpen = true;
    }
    renderRouteBar(activeWebRoute);
    renderWebRouteOverlay(getLiveContext(), activeWebRoute);
    if (opts && opts.fit === 'all') {
      focusAllRouteSectionsOnMap(activeWebRoute);
    } else if (opts && opts.fit) {
      focusActiveRouteOnMap(activeWebRoute);
    }
  }

  function syncInitialRouteState() {
    extRequest('/route', { method: 'GET' })
      .then((resp) => {
        const res = resp && resp.ok ? resp.data : null;
        if (res && res.active) {
          handleRouteUpdatedEvent(res, { fit: false });
        }
        const ctx = getLiveContext();
        if (ctx) {
          syncNativeProviderRoute(ctx);
          syncActiveRouteMarkedIds(ctx);
        }
      })
      .catch(() => {});
  }

  function syncActiveRouteMarkedIds(ctx) {
    if (!ctx || !activeAdapter.isAlive(ctx)) return;
    if (!activeWebRoute || !activeWebRoute.active || typeof activeAdapter.getMarkedRawIds !== 'function') return;

    const prefix = `${activeAdapter.id}:`;
    let rawStopIds = (activeWebRoute.provider === activeAdapter.id && Array.isArray(nativeRouteStopRawIds) && nativeRouteStopRawIds.length > 0)
      ? nativeRouteStopRawIds
      : null;
    if (!rawStopIds) {
      const stopSet = new Set();
      for (const s of (Array.isArray(activeWebRoute.active_stops) ? activeWebRoute.active_stops : [])) {
        if (!s || s.kind === 'teleport' || s.kind === 'waypoint') continue;
        const sid = String(s.id || '').trim();
        if (sid.startsWith(prefix)) {
          const raw = sid.slice(prefix.length).trim();
          if (raw) stopSet.add(raw);
        }
      }
      rawStopIds = Array.from(stopSet);
    }
    if (rawStopIds.length === 0) return;

    const markedRawSet = activeAdapter.getMarkedRawIds(ctx);
    const markedIds = [];
    for (const rawId of rawStopIds) {
      if (markedRawSet && markedRawSet.has(rawId)) markedIds.push(`${prefix}${rawId}`);
    }
    if (activeAdapter.id === 'appsample' && markedIds.length === 0) {
      const st = ctx.store && typeof ctx.store.getState === 'function' ? ctx.store.getState() : null;
      if (!st || !st.user) return;
    }
    markedIds.sort();
    const routeKey = `${activeWebRoute.path_id || activeWebRoute.title || ''}:${activeWebRoute.active_section || 0}`;
    const foundSig = `${routeKey}:${markedIds.join(',')}`;
    if (foundSig === lastSyncedNativeFoundSig) return;
    lastSyncedNativeFoundSig = foundSig;
    extRequest('/route', {
      method: 'POST',
      body: { action: 'sync_marked', marked_ids: markedIds }
    })
      .then((resp) => {
        const res = resp && resp.ok ? resp.data : null;
        if (res && res.active) {
          handleRouteUpdatedEvent(res, { fit: false });
        }
      })
      .catch(() => {});
  }

  async function syncNativeProviderRoute(ctx, opts = {}) {
    if (!ctx || !activeAdapter.isAlive(ctx) || typeof activeAdapter.getActiveNativeRoute !== 'function') {
      return false;
    }
    const activeInfo = activeAdapter.getActiveNativeRoute(ctx);
    try {
      if (document.body) {
        document.body.classList.toggle('gh-appsample-native-route', activeAdapter.id === 'appsample' && Boolean(activeInfo));
      }
    } catch (e) {}

    if (!activeInfo) {
      const hadNative = Boolean(lastObservedNativeRouteId || lastSyncedNativeRouteSig);
      lastObservedNativeRouteId = '';
      userClearedNativeRouteId = '';
      lastSyncedNativeRouteSig = '';
      lastSyncedNativeFoundSig = '';
      nativeRouteStopRawIds = [];
      if (hadNative && activeWebRoute && activeWebRoute.active && activeWebRoute.provider === activeAdapter.id) {
        try {
          const resp = await extRequest('/route', { method: 'POST', body: { action: 'clear' } });
          const res = resp && resp.ok ? resp.data : null;
          handleRouteUpdatedEvent(res || { active: false });
        } catch (e) {}
      }
      return false;
    }

    if (activeInfo.routeId !== lastObservedNativeRouteId) {
      userClearedNativeRouteId = '';
      lastObservedNativeRouteId = activeInfo.routeId;
    }
    if (!opts.ignoreStopSuppression && userClearedNativeRouteId === activeInfo.routeId) {
      return false;
    }
    if (!activeInfo.record) {
      return false;
    }

    const curMapId = activeAdapter.getCurrentMapId(ctx);
    if (activeInfo.record.mapId !== undefined && Number(activeInfo.record.mapId) !== curMapId) {
      return false;
    }
    const tf = CT.getTransform(activeAdapter.id, curMapId);
    if (!tf) return false;

    const built = buildAppSampleRouteDocument(ctx, activeInfo.record, tf, curMapId);
    if (!built || !built.doc || !Array.isArray(built.doc.sections) || built.doc.sections.length === 0) {
      return false;
    }

    const sig = `${activeAdapter.id}:${curMapId}:${activeInfo.routeId}:${built.doc.sections.length}:${tf.source || 'seed'}`;
    if (!opts.force && sig === lastSyncedNativeRouteSig && activeWebRoute && activeWebRoute.active && activeWebRoute.provider === activeAdapter.id) {
      syncActiveRouteMarkedIds(ctx);
      return true;
    }
    if (!opts.force && (document.hidden || !isActiveOwnerTab)) {
      return false;
    }
    if (nativeRouteSyncInFlight) return false;
    nativeRouteSyncInFlight = true;
    try {
      const resp = await extRequest('/route', {
        method: 'POST',
        body: {
          action: 'load',
          document: built.doc,
          marked_ids: built.markedIds,
          community_sources: built.communitySources,
          preserve_section: Boolean(opts.preserveSection),
          silent: Boolean(opts.silent),
          user_initiated: Boolean(opts.userInitiated)
        }
      });
      const res = resp && resp.ok ? resp.data : null;
      if (res && res.active) {
        lastSyncedNativeRouteSig = sig;
        nativeRouteStopRawIds = built.routeStopRawIds;
        const routeKey = `${res.path_id || res.title || ''}:${res.active_section || 0}`;
        lastSyncedNativeFoundSig = `${routeKey}:${[...built.markedIds].sort().join(',')}`;
        userClearedNativeRouteId = '';
        if (!opts.silent) {
          routeInspecting = true;
          autoPanPinned = false;
          ensureRecenterBtn();
        }
        handleRouteUpdatedEvent(res, { fit: false });
        if (!opts.silent) {
          const capturedTitle = String(res.title || built.doc.title || 'Route');
          const capturedSecs = Number(res.section_count || built.doc.sections.length || 1);
          showLocalizedToast(
            'page.route.captured_hint',
            { title: capturedTitle, sections: capturedSecs },
            `Synced route: ${capturedTitle} (${capturedSecs} sections) — Press M in-game for overlay`
          );
        }
        return true;
      }
    } catch (e) {
    } finally {
      nativeRouteSyncInFlight = false;
    }
    return false;
  }

  function showDiagnosticNoteModal(folderName, hasWorldCoords = true, reason = '', meta = {}) {
    try {
      const fname = String(folderName || 'diagnostics').trim() || 'diagnostics';
      const diagToken = (meta && typeof meta.diagToken === 'string') ? meta.diagToken.trim() : '';
      const zname = (meta && meta.zipName) ? String(meta.zipName).trim() : `${fname}.zip`;
      const summary = (meta && meta.summary && typeof meta.summary === 'object') ? meta.summary : {};
      const now = Date.now();
      if (lastNoteModalFolder === fname && (now - lastNoteModalTs) < 2000) {
        return;
      }
      lastNoteModalFolder = fname;
      lastNoteModalTs = now;

      injectStyles();
      if (typeof activeDiagModalClose === 'function') {
        activeDiagModalClose();
      }
      const existing = document.getElementById('gh-diag-note-modal');
      if (existing) existing.remove();

      const overlay = document.createElement('div');
      overlay.id = 'gh-diag-note-modal';
      overlay.className = 'gh-root';
      overlay.setAttribute('data-folder', fname);

      const badgeBg = hasWorldCoords ? 'rgba(82, 196, 160, 0.16)' : 'rgba(224, 171, 88, 0.16)';
      const badgeBorder = hasWorldCoords ? 'rgba(82, 196, 160, 0.45)' : 'rgba(224, 171, 88, 0.45)';
      const badgeColor = hasWorldCoords ? '#52C4A0' : '#E0AB58';
      let noteSavedOnce = false;

      const mkEl = (tag, styleText, props, children) => {
        const node = document.createElement(tag);
        if (styleText) node.style.cssText = styleText;
        if (props) Object.assign(node, props);
        if (children) {
          for (const ch of children) {
            if (ch) node.appendChild(ch);
          }
        }
        return node;
      };

      const modalCard = mkEl(
        'div',
        'background: rgba(26, 30, 40, 0.98); border: 1px solid rgba(211, 188, 142, 0.55); border-radius: 14px; padding: 20px 24px; max-width: 540px; width: 92%; color: #F2ECE0; box-shadow: 0 24px 60px rgba(0,0,0,0.85); display: flex; flex-direction: column; gap: 11px;',
        null,
        [
          mkEl('div', 'display: flex; justify-content: space-between; align-items: flex-start; gap: 10px; border-bottom: 1px solid rgba(211, 188, 142, 0.22); padding-bottom: 10px;', null, [
            mkEl('div', '', null, [
              mkEl('strong', 'color: #E4CF9F; font-size: 15px; font-weight: 700;', { id: 'gh-note-title' }),
              mkEl('div', "font-family: 'JetBrains Mono', Consolas, monospace; font-size: 11.5px; color: #7EE8FF; margin-top: 2px;", { id: 'gh-note-folder' }),
            ]),
            mkEl('span', `background: ${badgeBg}; border: 1px solid ${badgeBorder}; color: ${badgeColor}; font-size: 11px; font-weight: 600; padding: 3px 8px; border-radius: 999px; white-space: nowrap;`, { id: 'gh-note-badge' }),
          ]),
          mkEl('div', 'font-size: 11.5px; color: #C2BAAB; display: none;', { id: 'gh-note-reason' }),
          mkEl('div', 'font-size: 11.5px; line-height: 1.45; color: #A7F3D0; background: rgba(82, 196, 160, 0.1); border: 1px solid rgba(82, 196, 160, 0.32); border-radius: 9px; padding: 8px 10px;', { id: 'gh-note-discord-hint' }),
          mkEl('div', 'display: flex; flex-wrap: wrap; gap: 6px;', { id: 'gh-note-tags' }),
          mkEl('textarea', 'width: 100%; background: #151923; border: 1px solid rgba(211, 188, 142, 0.4); border-radius: 10px; padding: 10px 12px; color: #F2ECE0; font-size: 12.5px; line-height: 1.45; resize: vertical; outline: none; font-family: inherit;', { id: 'gh-diag-note-input', rows: 3 }),
          mkEl('div', 'display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: 8px;', null, [
            mkEl('div', 'display: flex; gap: 6px; flex-wrap: wrap;', null, [
              mkEl('button', 'background: rgba(126, 232, 255, 0.12); border: 1px solid rgba(126, 232, 255, 0.35); color: #7EE8FF; border-radius: 8px; padding: 6px 11px; font-size: 11.5px; font-weight: 600; cursor: pointer;', { id: 'gh-note-open-folder', type: 'button' }),
              mkEl('button', 'background: rgba(211, 188, 142, 0.14); border: 1px solid rgba(211, 188, 142, 0.38); color: #E4CF9F; border-radius: 8px; padding: 6px 11px; font-size: 11.5px; font-weight: 600; cursor: pointer;', { id: 'gh-note-copy-discord', type: 'button' }),
              mkEl('button', 'background: rgba(114, 137, 218, 0.16); border: 1px solid rgba(142, 161, 225, 0.45); color: #c7d2fe; border-radius: 8px; padding: 6px 11px; font-size: 11.5px; font-weight: 600; cursor: pointer;', { id: 'gh-note-open-discord', type: 'button' }),
            ]),
            mkEl('div', 'display: flex; gap: 8px; flex-wrap: wrap;', null, [
              mkEl('button', 'background: #2B3244; border: 1px solid rgba(211, 188, 142, 0.25); color: #C2BAAB; border-radius: 8px; padding: 6px 12px; font-size: 12px; cursor: pointer;', { id: 'gh-note-skip', type: 'button' }),
              mkEl('button', 'background: rgba(126, 232, 255, 0.18); border: 1px solid rgba(126, 232, 255, 0.5); color: #F2ECE0; font-weight: 600; border-radius: 8px; padding: 6px 13px; font-size: 12px; cursor: pointer;', { id: 'gh-note-save-only', type: 'button' }),
              mkEl('button', 'background: #D3BC8E; border: none; color: #1A1E28; font-weight: 700; border-radius: 8px; padding: 6px 14px; font-size: 12px; cursor: pointer;', { id: 'gh-note-save', type: 'button' }),
            ]),
          ]),
          mkEl('div', 'display: flex; justify-content: space-between; align-items: center; gap: 10px;', null, [
            mkEl('span', 'font-size: 11px; color: #B0A89A;', { id: 'gh-note-shortcut' }),
            mkEl('span', 'font-size: 11.5px; color: #52C4A0; text-align: right;', { id: 'gh-note-status' }),
          ]),
          mkEl('div', 'color: #EE827D; font-size: 11.5px; min-height: 14px;', { id: 'gh-note-error' }),
        ]
      );
      overlay.appendChild(modalCard);

      (document.body || document.documentElement).appendChild(overlay);
      const reasonEl = overlay.querySelector('#gh-note-reason');
      if (reason && reasonEl) {
        reasonEl.textContent = String(reason);
        reasonEl.style.display = 'block';
      }
      const textarea = overlay.querySelector('#gh-diag-note-input');
      const tagsWrap = overlay.querySelector('#gh-note-tags');
      const discordHintEl = overlay.querySelector('#gh-note-discord-hint');
      const openFolderBtn = overlay.querySelector('#gh-note-open-folder');
      const copyDiscordBtn = overlay.querySelector('#gh-note-copy-discord');
      const openDiscordBtn = overlay.querySelector('#gh-note-open-discord');
      const skipBtn = overlay.querySelector('#gh-note-skip');
      const saveOnlyBtn = overlay.querySelector('#gh-note-save-only');
      const saveBtn = overlay.querySelector('#gh-note-save');
      const statusEl = overlay.querySelector('#gh-note-status');
      const errEl = overlay.querySelector('#gh-note-error');

      const formatModalDiscordTemplate = () => {
        const appVer = summary.app_version || SCRIPT_VERSION;
        const osStr = summary.os_label || 'Windows';
        const resStr = summary.resolution_label || 'N/A';
        const dpiStr = summary.dpi_scale_pct ? `${summary.dpi_scale_pct}%` : 'N/A';
        const flags = [];
        if (summary.game_found === false) flags.push('no-game-window');
        if (summary.hdr_clipped) flags.push('HDR-clipped');
        if (summary.uipi_blocked) flags.push('UIPI-admin-game');
        if (summary.browser_captured) flags.push('map-viewport-ok');
        const envLine = `${osStr} | ${resStr} @ ${dpiStr}${flags.length ? ` (${flags.join(', ')})` : ''}`;
        const noteText = textarea.value.trim() || '-';
        return [
          `**[Beta Bug]** \`${zname}\``,
          `- **App:** \`v${appVer}\` (\`${SCRIPT_VERSION}\`)`,
          `- **Env:** ${envLine}`,
          `- **Details:** ${noteText}`,
          `_${tr('page.diag.modal.discord_footer', { zip: zname }, `Attach ${zname} (UID & personal data masked)`)}_`
        ].join('\n');
      };

      const copyTextCompat = async (text) => {
        try {
          if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
            await navigator.clipboard.writeText(text);
            return true;
          }
        } catch (e) {}
        try {
          const ta = document.createElement('textarea');
          ta.value = text;
          ta.style.cssText = 'position:fixed;opacity:0;left:-9999px;';
          document.body.appendChild(ta);
          ta.select();
          const ok = document.execCommand('copy');
          ta.remove();
          return Boolean(ok);
        } catch (e) {
          return false;
        }
      };

      const renderModalLabels = () => {
        const badgeEl = overlay.querySelector('#gh-note-badge');
        const titleEl = overlay.querySelector('#gh-note-title');
        const folderEl = overlay.querySelector('#gh-note-folder');
        const shortcutEl = overlay.querySelector('#gh-note-shortcut');
        if (titleEl) titleEl.textContent = tr('page.diag.modal.title', null, 'Diagnostic Capture Saved');
        if (badgeEl) {
          badgeEl.textContent = hasWorldCoords
            ? tr('page.diag.modal.badge_ok', null, 'World Coords Locked')
            : tr('page.diag.modal.badge_warn', null, 'Low Landmarks / Off-Screen');
        }
        if (folderEl) folderEl.textContent = tr('page.diag.modal.bundle_prefix', { folder: fname }, `Bundle: ${fname}`);
        if (discordHintEl) discordHintEl.textContent = tr('page.diag.modal.discord_hint', null, 'Screenshots & logs are saved to the folder.');
        if (shortcutEl) shortcutEl.textContent = tr('page.diag.modal.shortcut_hint', null, 'Ctrl + Enter: save note only • Esc: close');
        if (openFolderBtn) openFolderBtn.textContent = tr('page.diag.modal.open_folder', null, 'Open Folder');
        if (copyDiscordBtn) copyDiscordBtn.textContent = tr('page.diag.modal.copy_discord', null, 'Copy Discord Form');
        if (openDiscordBtn) openDiscordBtn.textContent = tr('page.diag.modal.open_discord', null, 'Open #report-a-bug');
        textarea.placeholder = tr('page.diag.modal.placeholder', null, 'Describe the issue here...');
        skipBtn.textContent = noteSavedOnce
          ? tr('page.diag.modal.close', null, 'Close')
          : tr('page.diag.modal.skip', null, 'Close (saved)');
        if (saveOnlyBtn && !saveOnlyBtn.disabled) {
          saveOnlyBtn.textContent = tr('page.diag.modal.save_only', null, 'Save Note');
        }
        if (!saveBtn.disabled) {
          saveBtn.textContent = tr('page.diag.modal.save', null, 'Save & Open .zip');
        }
        const tags = [
          tr('page.diag.tag.wrong_pos', null, '[Wrong Position]'),
          tr('page.diag.tag.wrong_floor', null, '[Wrong Floor]'),
          tr('page.diag.tag.no_cave_img', null, '[Cave Layer Missing]'),
          tr('page.diag.tag.panning_no_arrow', null, '[Dragging Map / No Arrow]'),
          tr('page.diag.tag.other', null, '[Other]')
        ];
        while (tagsWrap.firstChild) tagsWrap.removeChild(tagsWrap.firstChild);
        for (const tag of tags) {
          const btn = document.createElement('button');
          btn.type = 'button';
          btn.textContent = tag;
          btn.style.cssText = 'background: rgba(126, 232, 255, 0.12); border: 1px solid rgba(126, 232, 255, 0.35); color: #7EE8FF; border-radius: 999px; padding: 3px 9px; font-size: 11px; cursor: pointer;';
          btn.addEventListener('click', (e) => {
            e.stopPropagation();
            const cur = textarea.value;
            if (!cur.includes(tag)) {
              const sep = cur.trim().length > 0 && !cur.endsWith(' ') && !cur.endsWith('\n') ? ' ' : '';
              textarea.value = cur + sep + tag + ' ';
            }
            textarea.focus();
          });
          tagsWrap.appendChild(btn);
        }
      };

      activeDiagModalRefresh = renderModalLabels;
      renderModalLabels();

      const closeNoteModal = () => {
        document.removeEventListener('keydown', onModalKeyDown, true);
        if (activeDiagModalRefresh === renderModalLabels) activeDiagModalRefresh = null;
        if (activeDiagModalClose === closeNoteModal) activeDiagModalClose = null;
        overlay.remove();
      };
      activeDiagModalClose = closeNoteModal;

      if (openFolderBtn) {
        openFolderBtn.addEventListener('click', async () => {
          errEl.textContent = '';
          await copyTextCompat(formatModalDiscordTemplate());
          const openBody = diagToken ? { folder_name: fname, diag_token: diagToken } : { folder_name: fname };
          const resp = await extRequest('/open_diagnostics', {
            method: 'POST',
            body: openBody
          });
          const ok = Boolean(resp && resp.ok && (!resp.data || resp.data.ok !== false));
          if (ok) {
            statusEl.textContent = tr('page.diag.modal.folder_opened', null, 'Opened Diagnostics folder in Explorer.');
          } else {
            errEl.textContent = tr('page.diag.modal.folder_error', null, 'Could not open folder.');
          }
        });
      }

      if (copyDiscordBtn) {
        copyDiscordBtn.addEventListener('click', async () => {
          errEl.textContent = '';
          const ok = await copyTextCompat(formatModalDiscordTemplate());
          if (ok) {
            const msg = tr('page.diag.modal.copied_discord', null, 'Discord template copied.');
            statusEl.textContent = msg;
            showLocalizedToast('page.diag.modal.copied_discord', null, msg);
          }
        });
      }

      if (openDiscordBtn) {
        openDiscordBtn.addEventListener('click', () => {
          window.open('https://discord.gg/FSG2untYs5', '_blank', 'noopener,noreferrer');
        });
      }

      const submitNoteOnly = async () => {
        const noteText = textarea.value.trim();
        if (saveOnlyBtn) {
          saveOnlyBtn.disabled = true;
          saveOnlyBtn.textContent = tr('page.diag.modal.saving', null, 'Saving...');
        }
        saveBtn.disabled = true;
        errEl.textContent = '';
        try {
          const saveOnlyBody = diagToken
            ? { folder_name: fname, note: noteText, create_zip: false, diag_token: diagToken }
            : { folder_name: fname, note: noteText, create_zip: false };
          const resp = await extRequest('/save_diagnostic_note', {
            method: 'POST',
            body: saveOnlyBody
          });
          if (saveOnlyBtn) {
            saveOnlyBtn.disabled = false;
            saveOnlyBtn.textContent = tr('page.diag.modal.save_only', null, 'Save Note');
          }
          saveBtn.disabled = false;
          const ok = Boolean(resp && resp.ok && (!resp.data || resp.data.ok !== false));
          if (ok) {
            noteSavedOnce = true;
            statusEl.textContent = tr('page.diag.modal.saved_only_inline', { folder: fname }, `Saved note to ${fname}/05_user_note.txt.`);
            showLocalizedToast('page.diag.modal.saved_toast', { folder: fname }, `Saved diagnostic note to [${fname}]/05_user_note.txt`);
            closeNoteModal();
          } else {
            errEl.textContent = (resp && resp.data && resp.data.error) || tr('page.diag.modal.save_error', null, 'Could not save note.');
          }
        } catch (err) {
          if (saveOnlyBtn) {
            saveOnlyBtn.disabled = false;
            saveOnlyBtn.textContent = tr('page.diag.modal.save_only', null, 'Save Note');
          }
          saveBtn.disabled = false;
          errEl.textContent = tr('page.diag.modal.offline_error', null, 'Cannot connect to desktop server.');
        }
      };

      const submitNoteAndZip = async () => {
        const noteText = textarea.value.trim();
        saveBtn.disabled = true;
        saveBtn.textContent = tr('page.diag.modal.saving', null, 'Saving...');
        if (saveOnlyBtn) saveOnlyBtn.disabled = true;
        errEl.textContent = '';
        try {
          const saveZipBody = diagToken
            ? { folder_name: fname, note: noteText, create_zip: true, diag_token: diagToken }
            : { folder_name: fname, note: noteText, create_zip: true };
          const resp = await extRequest('/save_diagnostic_note', {
            method: 'POST',
            body: saveZipBody
          });
          saveBtn.disabled = false;
          saveBtn.textContent = tr('page.diag.modal.save', null, 'Save & Open .zip');
          if (saveOnlyBtn) saveOnlyBtn.disabled = false;
          const ok = Boolean(resp && resp.ok && (!resp.data || resp.data.ok !== false));
          if (ok) {
            noteSavedOnce = true;
            skipBtn.textContent = tr('page.diag.modal.close', null, 'Close');
            await copyTextCompat(formatModalDiscordTemplate());
            try {
              const openZipBody = diagToken
                ? { folder_name: fname, ensure_zip: true, diag_token: diagToken }
                : { folder_name: fname, ensure_zip: true };
              await extRequest('/open_diagnostics', {
                method: 'POST',
                body: openZipBody
              });
            } catch (openErr) {}
            statusEl.textContent = tr('page.diag.modal.saved_inline', { zip: zname }, `Packaged ${zname}!`);
            showLocalizedToast('page.diag.modal.saved_toast', { folder: fname }, `Saved diagnostic note to [${fname}]/05_user_note.txt`);
          } else {
            errEl.textContent = (resp && resp.data && resp.data.error) || tr('page.diag.modal.save_error', null, 'Could not save note.');
          }
        } catch (err) {
          saveBtn.disabled = false;
          saveBtn.textContent = tr('page.diag.modal.save', null, 'Save & Open .zip');
          if (saveOnlyBtn) saveOnlyBtn.disabled = false;
          errEl.textContent = tr('page.diag.modal.offline_error', null, 'Cannot connect to desktop server.');
        }
      };

      const onModalKeyDown = (e) => {
        if (!document.body.contains(overlay)) {
          document.removeEventListener('keydown', onModalKeyDown, true);
          return;
        }
        if (e.key === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          closeNoteModal();
        } else if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
          e.preventDefault();
          e.stopPropagation();
          submitNoteOnly();
        }
      };

      document.addEventListener('keydown', onModalKeyDown, true);
      skipBtn.addEventListener('click', closeNoteModal);
      if (saveOnlyBtn) saveOnlyBtn.addEventListener('click', submitNoteOnly);
      saveBtn.addEventListener('click', submitNoteAndZip);
      overlay.addEventListener('click', (e) => { if (e.target === overlay) closeNoteModal(); });
      setTimeout(() => textarea.focus(), 40);
    } catch (err) {}
  }

  // =========================================================================
  // 5. Inbound Desktop Event Handling
  // =========================================================================

  let pendingPositionEvent = null;
  let pendingPositionTimer = null;
  let pendingPositionTries = 0;

  function clearPendingPositionEvent() {
    pendingPositionEvent = null;
    pendingPositionTries = 0;
    if (pendingPositionTimer) {
      clearTimeout(pendingPositionTimer);
      pendingPositionTimer = null;
    }
  }

  function schedulePendingPositionEvent(data, opts) {
    pendingPositionEvent = { data, opts };
    if (pendingPositionTimer) return;
    const retry = () => {
      pendingPositionTimer = null;
      const latest = pendingPositionEvent;
      if (!latest) return;
      if (getLiveContext()) {
        pendingPositionEvent = null;
        pendingPositionTries = 0;
        handlePositionEvent(latest.data, latest.opts);
        return;
      }
      pendingPositionTries += 1;
      if (pendingPositionTries < 75) {
        pendingPositionTimer = setTimeout(retry, 200);
      } else {
        pendingPositionEvent = null;
        pendingPositionTries = 0;
      }
    };
    pendingPositionTimer = setTimeout(retry, 200);
  }

  function handlePositionEvent(data, { isManualSync = false, keepZoom = false } = {}) {
    if (!data || !engineActive) return;
    if (!isManualSync && !autoSyncEnabled) return;
    const lat = Number(data.lat);
    const lng = Number(data.lng);
    if (!Number.isFinite(lat) || !Number.isFinite(lng)) return;
    const targetMapId = Number(data.map_id || 2);
    lastCanonicalPos = { lat, lng, map_id: targetMapId };

    const ctx = getLiveContext();
    if (!ctx) {
      schedulePendingPositionEvent(data, { isManualSync, keepZoom });
      return;
    }
    clearPendingPositionEvent();

    syncRouteOverlayForMapChange(ctx);
    const curMapId = activeAdapter.getCurrentMapId(ctx);
    const inspectingActive = Boolean(routeInspecting && activeWebRoute && activeWebRoute.active);
    if (inspectingActive) {
      if (maybeSmartReattach(lastCanonicalPos)) {
        routeInspecting = false;
        autoPanPinned = true;
        ensureRecenterBtn();
        renderRouteBar(activeWebRoute);
      } else {
        if (curMapId === targetMapId) {
          ensureCalibrated(ctx);
          const tf = CT.getTransform(activeAdapter.id, targetMapId);
          const ll = tf ? CT.canonicalToLeaflet(tf, lat, lng) : null;
          if (ll) {
            const heading = Number.isFinite(Number(data.heading)) ? Number(data.heading) : null;
            const camHeading = Number.isFinite(Number(data.camera_heading)) ? Number(data.camera_heading) : null;
            updatePlayerMarker(ctx, ll, heading, camHeading);
          }
          ensureRecenterBtn();
          pushNearbyPins(ctx, { force: false, userInitiated: false });
        }
        return;
      }
    }

    if (curMapId !== targetMapId) {
      // Never force full-page reload on a hidden secondary tab when another map tab is driving.
      const now = Date.now();
      const canSwitch = !document.hidden && (isManualSync || isActiveOwnerTab) && (now - lastMapSwitchTs > 6000);
      if (canSwitch) {
        pendingVisibleMapSwitch = null;
        lastMapSwitchTs = now;
        activeAdapter.switchMap(ctx, targetMapId);
        syncRouteOverlayForMapChange(ctx);
      } else if (document.hidden && (isManualSync || isActiveOwnerTab)) {
        pendingVisibleMapSwitch = { mapId: targetMapId, isManual: Boolean(isManualSync) };
      }
      return;
    }
    pendingVisibleMapSwitch = null;

    ensureCalibrated(ctx);
    const tf = CT.getTransform(activeAdapter.id, targetMapId);
    if (!tf) return;
    const ll = CT.canonicalToLeaflet(tf, lat, lng);
    if (!ll) return;

    const heading = Number.isFinite(Number(data.heading)) ? Number(data.heading) : null;
    const camHeading = Number.isFinite(Number(data.camera_heading)) ? Number(data.camera_heading) : null;
    const bigJump = Boolean(lastCanonicalPos && lastCanonicalPos.map_id === targetMapId && Math.hypot(lat - lastCanonicalPos.lat, lng - lastCanonicalPos.lng) > 250);
    if (typeof data.is_underground === 'boolean' && typeof activeAdapter.syncUnderground === 'function') {
      const fwdPt = CT.forward(tf, lng, lat);
      activeAdapter.syncUnderground(ctx, data.is_underground, {
        providerPoint: fwdPt ? { x: fwdPt[0], y: fwdPt[1] } : null,
        floorId: data.floor_id !== undefined ? data.floor_id : null,
        groupId: data.group_id !== undefined ? data.group_id : null,
        floorName: typeof data.floor_name === 'string' ? data.floor_name : ''
      });
    }

    if (isManualSync) {
      autoPanPinned = true;
      smoothAnim.wantPan = false;
      smoothAnim.panLat = ll[0];
      smoothAnim.panLng = ll[1];
      ensureRecenterBtn();
      if (keepZoom) {
        ctx.map.panTo(ll, { animate: true, duration: 0.22 });
      } else {
        const targetZoom = activeAdapter.ratioToZoom(ctx, Number(data.zoom_ratio_t));
        ctx.map.setView(ll, targetZoom, { animate: true, duration: 0.25 });
      }
    } else if (autoPanPinned) {
      if (document.hidden) {
        // Background Tab Idle: skip tile pans/redraws while tab is hidden.
        smoothAnim.wantPan = false;
        cancelSmoothAnim();
        pendingVisiblePanLl = ll;
      } else if (bigJump) {
        smoothAnim.wantPan = false;
        smoothAnim.panLat = ll[0];
        smoothAnim.panLng = ll[1];
        pendingVisiblePanLl = null;
        ctx.map.panTo(ll, { animate: false });
      } else {
        const curC = typeof ctx.map.getCenter === 'function' ? ctx.map.getCenter() : null;
        pendingVisiblePanLl = null;
        smoothAnim.ctx = ctx;
        smoothAnim.wantPan = true;
        if (smoothAnim.panLat === null || smoothAnim.panLng === null) {
          smoothAnim.panLat = curC ? curC.lat : ll[0];
          smoothAnim.panLng = curC ? curC.lng : ll[1];
        }
      }
    } else {
      smoothAnim.wantPan = false;
    }

    updatePlayerMarker(ctx, ll, heading, camHeading, { animate: !isManualSync && !bigJump });
    if (activeNavTarget) {
      syncTargetReticleOverlay(ctx);
    }

    pushNearbyPins(ctx, { force: isManualSync, userInitiated: isManualSync });
  }

  function handleNavMarkPin(data) {
    const fullId = String((data && data.pin_id) || '').trim();
    const action = (data && data.action === 'unmark') ? 'unmark' : 'mark';
    const seq = (data && typeof data._seq === 'number') ? data._seq : 0;
    const prefix = `${activeAdapter.id}:`;
    // Strictly require this provider's namespace prefix AND active owner/provider routing so
    // pure-digit HoYoLAB pins or another provider's pins are NEVER touched or rolled back.
    if (!fullId.startsWith(prefix) || !isEventForThisProviderTab(data)) {
      return;
    }
    const rawId = fullId.slice(prefix.length);
    const isRouteStop = Boolean(data && data.is_route_stop);
    const pinName = (data && data.name) ? String(data.name) : '';

    navMarkChain = navMarkChain.then(async () => {
      const ctx = getLiveContext();
      if (!ctx) {
        extRequest('/action_feedback', {
          method: 'POST',
          body: isRouteStop
            ? { event_type: 'NAV_MARK', status: 'local_only', reason: 'map_not_ready', action, title: pinName, pin_id: fullId, seq, detail: '' }
            : { event_type: 'NAV_MARK', status: 'error', action, title: pinName, pin_id: fullId, seq, detail: 'Map not ready' }
        });
        return;
      }
      try {
        const res = await activeAdapter.markPin(ctx, rawId, action);
        if (res && res.ok) {
          extRequest('/action_feedback', {
            method: 'POST',
            body: { event_type: 'NAV_MARK', status: 'ok', action, title: pinName, pin_id: fullId, seq }
          });
          syncActiveRouteMarkedIds(ctx);
          pushNearbyPins(ctx, { force: true, userInitiated: true });
        } else if (res && res.unmarkable) {
          extRequest('/action_feedback', {
            method: 'POST',
            body: { event_type: 'NAV_MARK', status: 'local_only', reason: 'unmarkable', action, title: pinName, pin_id: fullId, seq, detail: '' }
          });
        } else if (isRouteStop) {
          const reason = (res && res.authRequired) ? 'not_logged_in' : 'web_sync_skipped';
          extRequest('/action_feedback', {
            method: 'POST',
            body: { event_type: 'NAV_MARK', status: 'local_only', reason, action, title: pinName, pin_id: fullId, seq, detail: '' }
          });
        } else {
          const msg = (res && res.error) || 'Failed to mark pin';
          showMiniToast(msg, 3200);
          extRequest('/action_feedback', {
            method: 'POST',
            body: { event_type: 'NAV_MARK', status: 'error', action, title: pinName, pin_id: fullId, seq, detail: msg }
          });
        }
      } catch (err) {
        if (isRouteStop) {
          extRequest('/action_feedback', {
            method: 'POST',
            body: { event_type: 'NAV_MARK', status: 'local_only', reason: 'web_sync_skipped', action, title: pinName, pin_id: fullId, seq, detail: '' }
          });
        } else {
          const msg = (err && err.message) ? err.message : 'Mark error';
          extRequest('/action_feedback', {
            method: 'POST',
            body: { event_type: 'NAV_MARK', status: 'error', action, title: pinName, pin_id: fullId, seq, detail: msg }
          });
        }
      }
    });
  }

  function handleLanSetFloor(data) {
    if (!isEventForThisProviderTab(data)) return;
    const ctx = getLiveContext();
    if (!ctx || !ctx.map) return;
    const mapId = activeAdapter.getCurrentMapId(ctx);
    if (data && data.map_id !== undefined && data.map_id !== null && Number(data.map_id) !== mapId) return;

    const fidRaw = (data && data.floor_id !== undefined && data.floor_id !== null)
      ? String(data.floor_id).trim()
      : '';
    const isSurface = !fidRaw || fidRaw === '0' || fidRaw.toLowerCase() === 'surface';

    let providerPoint = null;
    const lat = data && data.lat !== undefined && data.lat !== null ? Number(data.lat) : NaN;
    const lng = data && data.lng !== undefined && data.lng !== null ? Number(data.lng) : NaN;
    if (Number.isFinite(lat) && Number.isFinite(lng)) {
      const tf = CT.getTransform(activeAdapter.id, mapId);
      const fwd = tf ? CT.forward(tf, lng, lat) : null;
      if (fwd) providerPoint = { x: fwd[0], y: fwd[1] };
    }

    const prefix = `${activeAdapter.id}:`;
    const fullPinId = (data && data.pin_id !== undefined && data.pin_id !== null) ? String(data.pin_id).trim() : '';
    const rawPinId = fullPinId.startsWith(prefix) ? fullPinId.slice(prefix.length) : '';

    if (typeof activeAdapter.setFloor === 'function') {
      activeAdapter.setFloor(ctx, {
        floorId: fidRaw,
        floorName: (data && data.floor_name) ? String(data.floor_name) : '',
        groupId: data && data.group_id !== undefined ? data.group_id : null,
        rawPinId,
        isSurface,
        providerPoint
      });
    } else if (typeof activeAdapter.syncUnderground === 'function') {
      activeAdapter.syncUnderground(ctx, !isSurface, { providerPoint });
    }
  }

  function handleLanFocusPin(data) {
    if (!data || typeof data !== 'object') return;
    if (!isEventForThisProviderTab(data)) return;

    const fullId = (data.pin_id !== undefined && data.pin_id !== null) ? String(data.pin_id).trim() : '';
    const prefix = `${activeAdapter.id}:`;
    if (fullId !== '' && !fullId.startsWith(prefix)) return;
    const rawId = fullId ? fullId.slice(prefix.length) : '';

    const ctx = getLiveContext();
    if (!ctx || !ctx.map) return;
    const mapId = activeAdapter.getCurrentMapId(ctx);
    if (data.map_id !== undefined && data.map_id !== null && Number(data.map_id) !== mapId) return;

    const fidStr = (data.floor_id !== undefined && data.floor_id !== null) ? String(data.floor_id).trim() : '';
    const hasFloor = Boolean(fidStr && fidStr !== '0' && fidStr.toLowerCase() !== 'surface');
    if (hasFloor) {
      handleLanSetFloor(data);
    }

    const tf = CT.getTransform(activeAdapter.id, mapId);
    const lat = data.lat !== undefined && data.lat !== null ? Number(data.lat) : NaN;
    const lng = data.lng !== undefined && data.lng !== null ? Number(data.lng) : NaN;
    const hasCoords = Number.isFinite(lat) && Number.isFinite(lng);
    const ll = (hasCoords && tf) ? CT.canonicalToLeaflet(tf, lat, lng) : null;
    if (ll) {
      autoPanPinned = false;
      ensureRecenterBtn();
      const targetZoom = Math.max(ctx.map.getZoom(), activeAdapter.ratioToZoom(ctx, 0.7));
      ctx.map.setView(ll, targetZoom, { animate: false });
    }

    if (rawId && typeof activeAdapter.focusPin === 'function') {
      setTimeout(() => {
        const curCtx = getLiveContext() || ctx;
        if (!curCtx || activeAdapter.getCurrentMapId(curCtx) !== mapId) return;
        activeAdapter.focusPin(curCtx, rawId, ll, data);
      }, hasFloor ? 80 : 25);
    }
  }

  function handleServerEvent(data) {
    if (!data || typeof data !== 'object') return;
    switch (data.type) {
      case 'ENGINE_STATE_UPDATED':
        if (typeof data.engine_active === 'boolean') engineActive = data.engine_active;
        break;
      case 'AUTO_SYNC_UPDATED':
        if (typeof data.auto_sync === 'boolean') autoSyncEnabled = data.auto_sync;
        break;
      case 'LANGUAGE_UPDATED': {
        if (data.language && window.GHI18n && typeof window.GHI18n.setLang === 'function') {
          window.GHI18n.setLang(data.language);
        }
        refreshLocalizedUi();
        break;
      }
      case 'DIAGNOSTIC_CAPTURED': {
        const folderName = data.folder_name || 'diagnostics';
        const zipName = data.zip_name || `${folderName}.zip`;
        if (data.has_world_coords) {
          showLocalizedToast(
            'page.diag.captured_ok',
            { folder: zipName },
            `Diagnostic captured: [${zipName}]! Enter a bug note in the dialog.`
          );
        } else {
          showLocalizedToast(
            'page.diag.captured_warn',
            { folder: zipName, reason: data.reason || '' },
            `Diagnostic captured: [${zipName}]! ${data.reason || ''}`
          );
        }
        showDiagnosticNoteModal(folderName, Boolean(data.has_world_coords), data.reason || '', {
          zipName,
          diagToken: typeof data.diag_token === 'string' ? data.diag_token : '',
          zipSizeBytes: data.zip_size_bytes || 0,
          summary: (data.summary && typeof data.summary === 'object') ? data.summary : {}
        });
        break;
      }
      case 'MINIMAP_POSITION':
      case 'LIVE_POSITION':
        handlePositionEvent(data, { isManualSync: false });
        break;
      case 'VIDEO_FOLLOW_STREAMER':
        handleVideoFollowStreamer(data);
        break;
      case 'MANUAL_FLOOR_LOCK_UPDATED': {
        manualFloorLockState = {
          locked: Boolean(data.locked),
          floorName: data.locked ? String(data.floor_name || manualFloorLockState.floorName || '') : ''
        };
        renderManualLocDock();
        break;
      }
      case 'SYNC_POSITION_ONLY': {
        if (data.detected !== false) {
          if (data.source === 'manual') {
            manualFloorLockState = {
              locked: Boolean(data.manual_floor_locked),
              floorName: data.manual_floor_locked
                ? String(data.floor_name || data.floor_short || tr('page.layer.surface_label', null, 'Surface'))
                : ''
            };
          } else {
            manualFloorLockState = { locked: false, floorName: '' };
          }
          renderManualLocDock();
        }
        handlePositionEvent(data, { isManualSync: true, keepZoom: data.source === 'manual' });
        break;
      }
      case 'NAV_MARK_PIN':
        handleNavMarkPin(data);
        break;
      case 'LAN_FOCUS_PIN':
        handleLanFocusPin(data);
        break;
      case 'LAN_SET_FLOOR':
        handleLanSetFloor(data);
        break;
      case 'TARGET_LOCK_UPDATED': {
        const nextLock = data.locked_target || null;
        const lockId = nextLock && nextLock.id !== undefined && nextLock.id !== null ? String(nextLock.id) : '';
        if (nextLock && lockId.startsWith(`${activeAdapter.id}:`)) {
          lockedTarget = nextLock;
          setActiveNavTarget({
            ...nextLock,
            is_locked: true,
            is_route_stop: false,
            mode: 'locked',
            accent: null
          });
        } else {
          lockedTarget = null;
          if (activeNavTarget && activeNavTarget.is_locked) {
            setActiveNavTarget(null);
          }
        }
        renderTargetLockPill();
        syncPopupNavigateButtonState();
        break;
      }
      case 'NAV_TARGET_UPDATED': {
        if (isTargetForThisProvider(data.target, data.target_provider)) {
          setActiveNavTarget(data.target);
        } else {
          setActiveNavTarget(null);
        }
        break;
      }
      case 'ROUTE_UPDATED':
        handleRouteUpdatedEvent(data);
        break;
      case 'GH_CMD_ROUTE_IMPORT':
        extRequest('/route', { method: 'GET' }).then((resp) => {
          const res = resp && resp.ok ? resp.data : null;
          if (res && res.active) {
            routeInspecting = true;
            autoPanPinned = false;
            ensureRecenterBtn();
            handleRouteUpdatedEvent(res, {
              fit: data.fit === 'all' ? 'all' : Boolean(data.fit),
              openDrawer: Boolean(data.openDrawer)
            });
          }
        }).catch(() => {});
        break;
      case 'GH_CMD_ROUTE_EXPORT':
        handleRouteExportCommand();
        break;
      case 'GH_CMD_ROUTE_CLEAR':
        closeProviderNativeRoute(getLiveContext());
        handleRouteUpdatedEvent({ active: false }, { closeNative: true });
        break;
      case 'TSP_ROUTE_UPDATED': {
        const ctx = getLiveContext();
        if (data.target_provider && String(data.target_provider).toLowerCase() !== activeAdapter.id) {
          drawTspOverlay(ctx, null);
        } else {
          drawTspOverlay(ctx, data.route || data);
        }
        break;
      }
      case 'GH_CMD_REFRESH_PINS': {
        const ctx = getLiveContext();
        if (ctx) pushNearbyPins(ctx, { force: true, filterChanged: true, userInitiated: true });
        break;
      }
      case 'GH_CMD_PLAN_TSP': {
        const ctx = getLiveContext();
        if (!ctx) break;
        const mapId = activeAdapter.getCurrentMapId(ctx);
        const tf = CT.getTransform(activeAdapter.id, mapId);
        if (!tf) break;
        const bounds = ctx.map.getBounds();
        const pins = activeAdapter.collectVisiblePins(ctx, tf)
          .filter((p) => !p.marked)
          .filter((p) => {
            const ll = CT.canonicalToLeaflet(tf, p.lat, p.lng);
            return ll && bounds.contains(ll);
          })
          .slice(0, 60);
        if (pins.length === 0) {
          showLocalizedToast('page.tsp.no_pins', null, 'No visible pins in view');
          break;
        }
        extRequest('/plan_tsp_route', {
          method: 'POST',
          body: { map_id: mapId, pins }
        }).then((resp) => {
          if (resp && resp.ok && resp.data) drawTspOverlay(ctx, resp.data.route || resp.data);
        });
        break;
      }
      case 'GH_CMD_CLEAR_TSP':
        drawTspOverlay(getLiveContext(), null);
        break;
      default:
        break;
    }
  }

  // =========================================================================
  // 6. Popup "Navigate" Button Observer & Tab Visibility / State Heartbeat
  // =========================================================================

  function isPinCurrentlyLocked(pinId) {
    if (!lockedTarget || lockedTarget.id === undefined || lockedTarget.id === null) return false;
    if (pinId === undefined || pinId === null) return false;
    return String(lockedTarget.id) === String(pinId);
  }

  function syncPopupNavigateButtonState(btn = null) {
    const targetBtn = btn || document.getElementById('gh-popup-navigate-btn');
    if (!targetBtn) return;
    const locked = isPinCurrentlyLocked(targetBtn.dataset.ghPinId);
    if (targetBtn.classList.contains('is-locked') !== locked) {
      targetBtn.classList.toggle('is-locked', locked);
    }
    const nextText = locked
      ? `✕ ${tr('page.nav.unlock_btn', null, 'Cancel Nav')}`
      : `🧭 ${tr('page.nav.navigate_btn', null, 'Navigate')}`;
    if (targetBtn.textContent !== nextText) {
      targetBtn.textContent = nextText;
    }
    const nextTitle = tr(locked ? 'page.nav.unlock_title' : 'page.nav.navigate_title', null, locked ? 'Clear target lock' : 'Navigate to this pin');
    if (targetBtn.title !== nextTitle) {
      targetBtn.title = nextTitle;
    }
  }

  function syncPopupNavigateButton() {
    const ctx = getLiveContext();
    if (!ctx || typeof activeAdapter.getOpenPopupPin !== 'function') return;
    const mapId = activeAdapter.getCurrentMapId(ctx);
    const tf = CT.getTransform(activeAdapter.id, mapId);
    if (!tf) return;
    const info = activeAdapter.getOpenPopupPin(ctx, tf);
    if (!info || !info.anchorEl || !info.pin) {
      const staleBtn = document.getElementById('gh-popup-navigate-btn');
      if (staleBtn && staleBtn.parentNode) {
        staleBtn.parentNode.removeChild(staleBtn);
      }
      return;
    }
    const existing = info.container.querySelector('#gh-popup-navigate-btn');
    if (existing) {
      existing.dataset.ghPinId = String(info.pin.id);
      existing._ghPin = info.pin;
      syncPopupNavigateButtonState(existing);
      return;
    }

    const btn = document.createElement('button');
    btn.id = 'gh-popup-navigate-btn';
    btn.type = 'button';
    btn.dataset.ghPinId = String(info.pin.id);
    btn._ghPin = info.pin;
    syncPopupNavigateButtonState(btn);
    btn.addEventListener('click', (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      const curPin = btn._ghPin || info.pin;
      if (isPinCurrentlyLocked(btn.dataset.ghPinId)) {
        lockedTarget = null;
        if (activeNavTarget && activeNavTarget.is_locked) {
          setActiveNavTarget(null);
        }
        renderTargetLockPill();
        syncPopupNavigateButtonState(btn);
        extRequest('/nav_command', {
          method: 'POST',
          body: { action: 'unlock_target', tab_id: GH_TAB_ID, provider_id: activeAdapter.id, user_initiated: true }
        });
        return;
      }
      lockedTarget = curPin;
      setActiveNavTarget({
        ...curPin,
        is_locked: true,
        is_route_stop: false,
        mode: 'locked',
        accent: null
      });
      renderTargetLockPill();
      syncPopupNavigateButtonState(btn);
      extRequest('/nav_command', {
        method: 'POST',
        body: {
          action: 'lock_target',
          auto_switch: true,
          tab_id: GH_TAB_ID,
          provider_id: activeAdapter.id,
          user_initiated: true,
          pin: curPin
        }
      });
    });
    info.anchorEl.appendChild(btn);
  }

  function reportTabVisibility(interacted = false, closing = false) {
    extRequest('/tab_visibility', {
      method: 'POST',
      body: {
        tab_id: GH_TAB_ID,
        provider_id: activeAdapter.id,
        visible: !document.hidden,
        focused: typeof document.hasFocus === 'function' ? Boolean(document.hasFocus()) : false,
        interacted: Boolean(interacted),
        closing: Boolean(closing)
      }
    }).then((resp) => {
      if (resp && resp.ok && resp.data && typeof resp.data.is_owner === 'boolean') {
        isActiveOwnerTab = resp.data.is_owner;
      }
    }).catch(() => {});
  }

  let lastReportStateFp = '';
  let lastReportStateTs = 0;
  function reportState() {
    const ctx = getLiveContext();
    if (!ctx) return;
    syncRouteOverlayForMapChange(ctx);
    const mapId = activeAdapter.getCurrentMapId(ctx);
    const center = ctx.map.getCenter();
    const tf = CT.getTransform(activeAdapter.id, mapId);
    const canonC = tf ? CT.leafletToCanonical(tf, center.lat, center.lng) : null;
    const tabVisible = !document.hidden;
    const tabFocused = typeof document.hasFocus === 'function' ? Boolean(document.hasFocus()) : false;
    const zoom = ctx.map.getZoom();
    const calibrated = Boolean(tf && tf.source === 'auto_calibrated');
    const cLat = canonC ? canonC.lat : center.lat;
    const cLng = canonC ? canonC.lng : center.lng;
    const fp = `${tabVisible ? 1 : 0}|${tabFocused ? 1 : 0}|${mapId}|${Number(cLat).toFixed(1)}|${Number(cLng).toFixed(1)}|${zoom}|${calibrated ? 1 : 0}`;
    const nowTs = Date.now();
    if (document.hidden && fp === lastReportStateFp && (nowTs - lastReportStateTs) < 15000) {
      return;
    }
    lastReportStateFp = fp;
    lastReportStateTs = nowTs;
    extRequest('/report_state', {
      method: 'POST',
      body: {
        tab_id: GH_TAB_ID,
        provider_id: activeAdapter.id,
        tab_visible: !document.hidden,
        tab_focused: tabFocused,
        map_id: mapId,
        center: canonC ? [canonC.lat, canonC.lng] : [center.lat, center.lng],
        zoom,
        calibrated,
        scriptVersion: SCRIPT_VERSION,
        scriptBuild: SCRIPT_BUILD,
        runtimeMode: 'extension'
      }
    }).then((resp) => {
      if (resp && resp.ok && resp.data && typeof resp.data.is_owner === 'boolean') {
        isActiveOwnerTab = resp.data.is_owner;
      }
    }).catch(() => {});
  }

  function onWindowMessage(e) {
    if (e.source !== window || e.origin !== window.location.origin || !e.data || e.data.__gh_ext !== true || e.data.dir !== 'to-page') return;
    if (e.data.kind === 'API_RESPONSE' && e.data.reqId) {
      const entry = pendingExtRequests.get(e.data.reqId);
      if (entry) {
        clearTimeout(entry.timer);
        pendingExtRequests.delete(e.data.reqId);
        entry.resolve(e.data.response);
      }
      return;
    }
    if (
      e.data.kind === 'GH_CMD_PLAN_TSP' ||
      e.data.kind === 'GH_CMD_CLEAR_TSP' ||
      e.data.kind === 'GH_CMD_ROUTE_EXPORT' ||
      e.data.kind === 'GH_CMD_ROUTE_IMPORT' ||
      e.data.kind === 'GH_CMD_ROUTE_CLEAR' ||
      e.data.kind === 'GH_CMD_REFRESH_PINS'
    ) {
      handleServerEvent({ ...e.data, type: e.data.kind });
      return;
    }
    if (e.data.kind === 'SERVER_EVENT' && e.data.data) {
      handleServerEvent(e.data.data);
      return;
    }
    if (e.data.kind === 'COMPACT_UI_SYNC' && typeof e.data.enabled === 'boolean') {
      applyCompactUi(e.data.enabled);
      return;
    }
    if (e.data.kind === 'CONNECTION_STATUS' && e.data.connected) {
      if (typeof e.data.engineActive === 'boolean') engineActive = e.data.engineActive;
      const ctx = getLiveContext();
      if (ctx) {
        ensureCalibrated(ctx, true);
        pushNearbyPins(ctx, { force: true, userInitiated: false });
      }
      syncInitialRouteState();
      if (localSyncCtrl) localSyncCtrl.onReconnect();
    }
  }

  // =========================================================================
  // 7. Boot & Teardown
  // =========================================================================

  injectStyles();
  installManualLocUi();
  window.addEventListener('message', onWindowMessage);
  try {
    window.postMessage({ __gh_ext: true, dir: 'to-isolated', kind: 'PAGE_READY' }, window.location.origin);
  } catch (err) {
    void err;
  }

  if (window.GHI18n && typeof window.GHI18n.onChange === 'function') {
    i18nUnsub = window.GHI18n.onChange(() => refreshLocalizedUi());
  }

  const onVis = () => {
    const nowVisible = !document.hidden;
    const focused = typeof document.hasFocus === 'function' ? Boolean(document.hasFocus()) : false;
    reportTabVisibility(nowVisible && focused, false);
    if (!nowVisible) {
      cancelSmoothAnim();
      return;
    }
    const ctx = getLiveContext();
    if (ctx && pendingVisibleMapSwitch) {
      const deferred = pendingVisibleMapSwitch;
      pendingVisibleMapSwitch = null;
      const now = Date.now();
      if (
        engineActive &&
        (deferred.isManual || autoSyncEnabled) &&
        !routeInspecting &&
        (deferred.isManual || isActiveOwnerTab || focused) &&
        activeAdapter.getCurrentMapId(ctx) !== deferred.mapId &&
        (now - lastMapSwitchTs > 6000)
      ) {
        lastMapSwitchTs = now;
        activeAdapter.switchMap(ctx, deferred.mapId);
        syncRouteOverlayForMapChange(ctx);
        return;
      }
    }
    if (pendingVisiblePanLl && autoPanPinned && !routeInspecting) {
      const llSnap = pendingVisiblePanLl;
      pendingVisiblePanLl = null;
      smoothAnim.panLat = llSnap[0];
      smoothAnim.panLng = llSnap[1];
      if (ctx && ctx.map && typeof ctx.map.panTo === 'function') {
        ctx.map.panTo(llSnap, { animate: false });
      }
    }
    if (ctx && lastHiddenHeadingState) {
      const hs = lastHiddenHeadingState;
      updatePlayerMarker(ctx, hs.ll, hs.heading, hs.cameraHeading, { animate: false });
    }
    if (ctx) {
      renderFocusStars(ctx, activeAdapter.getCurrentMapId(ctx));
    }
  };
  const onFocus = () => {
    reportTabVisibility(true, false);
    const ctx = getLiveContext();
    if (ctx) {
      syncRouteOverlayForMapChange(ctx);
      pushNearbyPins(ctx, { force: true, userInitiated: true });
    }
  };
  const onHide = () => reportTabVisibility(false, true);
  const onRouteNavChange = () => {
    const ctx = getLiveContext();
    if (ctx) syncRouteOverlayForMapChange(ctx);
  };
  const onClick = (ev) => {
    if (ev && ev.target && ev.target.closest && ev.target.closest('.gh-filter-star-btn, #gh-focus-clear-btn')) {
      return;
    }
    setTimeout(() => {
      syncPopupNavigateButton();
      const ctx = getLiveContext();
      if (ctx) {
        syncRouteOverlayForMapChange(ctx);
        syncActiveRouteMarkedIds(ctx);
        pushNearbyPins(ctx, { force: false, userInitiated: true });
      }
    }, 180);
  };

  document.addEventListener('visibilitychange', onVis);
  window.addEventListener('focus', onFocus);
  window.addEventListener('pagehide', onHide);
  window.addEventListener('hashchange', onRouteNavChange);
  window.addEventListener('popstate', onRouteNavChange);
  document.addEventListener('click', onClick, true);

  let popupSyncTimer = null;
  function isIgnoredPopupElement(el) {
    if (!el || el.nodeType !== 1) return true;
    const id = typeof el.id === 'string' ? el.id : '';
    if (
      id === 'gh-popup-navigate-btn' ||
      id === 'gh-mini-toast' ||
      id === 'gh-local-sync-banner' ||
      id === 'gh-local-sync-toast' ||
      id === 'gh-player-marker-dom' ||
      id === 'gh-target-reticle-dom' ||
      id === 'gh-tsp-route-svg' ||
      id === 'gh-focus-clear-btn'
    ) {
      return true;
    }
    if (typeof el.matches === 'function' && el.matches(
      '.gh-player-marker-wrap, .gh-player-leaflet-icon, .gh-target-reticle-wrap, .gh-target-reticle-leaflet-icon, .gh-filter-star-btn, .leaflet-tile, .leaflet-tile-pane, .leaflet-map-pane, .leaflet-proxy, .leaflet-marker-icon, .leaflet-marker-pane, .leaflet-overlay-pane, .leaflet-zoom-animated'
    )) {
      return true;
    }
    if (typeof el.closest === 'function' && el.closest(
      '#gh-player-marker-dom, .gh-player-marker-wrap, .gh-player-leaflet-icon, #gh-target-reticle-dom, .gh-target-reticle-wrap, #gh-tsp-route-svg, #gh-focus-clear-btn, .gh-filter-star-btn, .leaflet-tile, .leaflet-tile-pane, .leaflet-marker-icon, .leaflet-marker-pane, .leaflet-overlay-pane, .leaflet-zoom-animated'
    )) {
      return true;
    }
    return false;
  }
  function isPopupRelevantMutation(mutations) {
    if (!Array.isArray(mutations)) return true;
    for (let i = 0; i < mutations.length; i++) {
      const m = mutations[i];
      if (!m) continue;
      if (m.type === 'attributes') {
        if (m.attributeName === 'data-marker-id') return true;
        if (m.attributeName === 'style' && m.target && m.target.id === 'popup_window') return true;
        continue;
      }
      if (m.type === 'childList') {
        const lists = [m.addedNodes, m.removedNodes];
        for (let l = 0; l < lists.length; l++) {
          const nodes = lists[l];
          if (!nodes) continue;
          for (let j = 0; j < nodes.length; j++) {
            const node = nodes[j];
            if (node && node.nodeType === 1 && !isIgnoredPopupElement(node)) {
              return true;
            }
          }
        }
      }
    }
    return false;
  }
  const popupObserver = new MutationObserver((mutations) => {
    if (!isPopupRelevantMutation(mutations)) return;
    if (popupSyncTimer) clearTimeout(popupSyncTimer);
    popupSyncTimer = setTimeout(() => {
      popupSyncTimer = null;
      syncPopupNavigateButton();
    }, 25);
  });
  if (document.body) {
    popupObserver.observe(document.body, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: activeAdapter.id === 'kongying' ? ['style'] : ['data-marker-id']
    });
  }

  if (window.__GHLocalSync && typeof window.__GHLocalSync.createController === 'function') {
    const ls = window.__GHLocalSync;
    const resolveAppsampleCloud = async (ctx) => {
      try {
        if (ctx && ctx.cloud && typeof ctx.cloud === 'object') return ctx.cloud;
        if (ctx && ctx.appCtx && ctx.appCtx.cloud && typeof ctx.appCtx.cloud === 'object') return ctx.appCtx.cloud;
        if (ctx && ctx.progress && ctx.progress.deps && typeof ctx.progress.deps.ensureCloud === 'function') {
          const cloud = await Promise.race([
            ctx.progress.deps.ensureCloud(),
            new Promise((resolve) => setTimeout(() => resolve(null), 2500))
          ]);
          if (cloud && typeof cloud === 'object') return cloud;
        }
      } catch (e) {}
      return null;
    };
    const resolveAppsampleUid = async (ctx) => {
      try {
        const st = ctx && ctx.store && typeof ctx.store.getState === 'function' ? ctx.store.getState() : null;
        if (st && st.user && st.user.uid) return String(st.user.uid).trim();
        const cloud = await resolveAppsampleCloud(ctx);
        if (cloud) {
          if (typeof cloud.currentUser === 'function') {
            const u = cloud.currentUser();
            if (u && u.uid) return String(u.uid).trim();
          }
          if (cloud.auth && 'currentUser' in cloud.auth) {
            if (!cloud.auth.currentUser && typeof cloud.auth.authStateReady === 'function') {
              await Promise.race([
                cloud.auth.authStateReady(),
                new Promise((resolve) => setTimeout(resolve, 2500))
              ]);
            }
            if (cloud.auth.currentUser && cloud.auth.currentUser.uid) {
              return String(cloud.auth.currentUser.uid).trim();
            }
          }
        }
      } catch (e) {}
      return '';
    };
    localSyncCtrl = ls.createController({
      provider: activeAdapter.id,
      displayName: activeAdapter.name || activeAdapter.id,
      requestLocalSync: (method, body) => extRequest('/local_sync', { method, body }),
      getAuthContext: async () => {
        if (activeAdapter.id === 'kongying') {
          return { loggedIn: true, accountHash: 'local' };
        }
        if (activeAdapter.id === 'appsample') {
          const uid = await resolveAppsampleUid(getLiveContext());
          if (!uid) return { loggedIn: false, accountHash: null };
          const accountHash = await ls.hashAccountId('appsample', uid);
          return { loggedIn: Boolean(accountHash), accountHash };
        }
        return { loggedIn: false, accountHash: null };
      },
      getSnapshot: async () => {
        const ctx = getLiveContext();
        if (!ctx) return null;
        const mapId = Number(activeAdapter.getCurrentMapId(ctx)) || 2;
        if (activeAdapter.id === 'kongying') {
          kongyingRecordObservedLayers(ctx, mapId);
          const catalogMapById = kongyingResolveStoreCatalogMapIds(ctx);
          const markedIds = [];
          for (const rawId of kongyingReadMarkedSet()) {
            const knownMapId = (catalogMapById && catalogMapById.has(rawId))
              ? catalogMapById.get(rawId)
              : kongyingObservedMapById.get(rawId);
            if (knownMapId !== undefined && knownMapId !== mapId) continue;
            const norm = ls.normalizeProviderPinId('kongying', rawId);
            if (norm) markedIds.push(norm);
          }
          return { mapId, markedIds, loggedIn: true };
        }
        if (activeAdapter.id === 'appsample') {
          const getSt = () => (ctx.store && typeof ctx.store.getState === 'function' ? ctx.store.getState() : null);
          let st = getSt();
          if (!st || !st.user) return null;
          if (st.foundPending) {
            const deadline = Date.now() + 1500;
            while (st && st.foundPending && Date.now() < deadline) {
              await new Promise((r) => setTimeout(r, 60));
              st = getSt();
            }
            if (!st || !st.user) return null;
          }
          let rawFound = st.found instanceof Set
            ? Array.from(st.found)
            : (Array.isArray(st.found) ? st.found.slice() : []);
          if (st.foundPending && rawFound.length === 0) {
            return null;
          }
          const uid = (st.user && st.user.uid) ? String(st.user.uid).trim() : '';
          if (ctx._ghFoundHydratedUid && ctx._ghFoundHydratedUid !== uid) {
            ctx._ghFoundHydratedOnce = false;
          }
          if (rawFound.length === 0 && uid && !ctx._ghFoundHydratedOnce) {
            const cloud = await resolveAppsampleCloud(ctx);
            if (cloud && typeof cloud.loadFound === 'function') {
              ctx._ghFoundHydratedOnce = true;
              ctx._ghFoundHydratedUid = uid;
              try {
                const cloudFound = await Promise.race([
                  cloud.loadFound(uid),
                  new Promise((resolve) => setTimeout(() => resolve(null), 2500))
                ]);
                if (cloudFound instanceof Set) {
                  rawFound = Array.from(cloudFound);
                } else if (Array.isArray(cloudFound)) {
                  rawFound = cloudFound.slice();
                } else {
                  ctx._ghFoundHydratedOnce = false;
                  return null;
                }
                if (rawFound.length > 0 && ctx.progress && typeof ctx.progress.applyFound === 'function') {
                  try { ctx.progress.applyFound(rawFound.map(String), true); } catch (e) {}
                }
              } catch (e) {
                ctx._ghFoundHydratedOnce = false;
                return null;
              }
            }
          }
          let markerMapById = null;
          const allMarkers = ctx.catalog && Array.isArray(ctx.catalog.allMarkers) ? ctx.catalog.allMarkers : null;
          if (allMarkers && allMarkers.length > 0) {
            if (
              ctx._ghMarkerMapCacheSrc === allMarkers &&
              ctx._ghMarkerMapCacheLen === allMarkers.length &&
              ctx._ghMarkerMapCache instanceof Map
            ) {
              markerMapById = ctx._ghMarkerMapCache;
            } else {
              const byId = new Map();
              for (let i = 0; i < allMarkers.length; i++) {
                const m = allMarkers[i];
                if (!m || m.id === undefined || m.id === null) continue;
                const mMapId = Number(m.mapId);
                if (Number.isInteger(mMapId) && mMapId > 0) {
                  byId.set(String(m.id), mMapId);
                }
              }
              ctx._ghMarkerMapCacheSrc = allMarkers;
              ctx._ghMarkerMapCacheLen = allMarkers.length;
              ctx._ghMarkerMapCache = byId;
              markerMapById = byId;
            }
          }
          const markedIds = [];
          for (let i = 0; i < rawFound.length; i++) {
            const rawKey = ls.stripProviderPrefix('appsample', rawFound[i]);
            if (!rawKey) continue;
            if (markerMapById && markerMapById.size > 0 && markerMapById.get(rawKey) !== mapId) {
              continue;
            }
            const norm = ls.normalizeProviderPinId('appsample', rawKey);
            if (norm) markedIds.push(norm);
          }
          return { mapId, markedIds, loggedIn: true };
        }
        return null;
      },
      applyFlushBatch: async (batch) => {
        const ctx = getLiveContext();
        if (!ctx) {
          return {
            ackedOpIds: [],
            failedOps: batch.op_ids.map((op_id) => ({ op_id, error_code: 'context_unavailable' }))
          };
        }
        if (activeAdapter.id === 'kongying') {
          const markedSet = kongyingReadMarkedSet();
          const wantMarked = batch.action !== 'unmark';
          for (const pid of batch.pin_ids) {
            if (typeof pid !== 'string' || !pid.startsWith('kongying:')) continue;
            const raw = ls.stripProviderPrefix('kongying', pid);
            if (!raw) continue;
            if (wantMarked) markedSet.add(raw);
            else markedSet.delete(raw);
          }
          if (!kongyingWriteMarkedSet(markedSet)) {
            return {
              ackedOpIds: [],
              failedOps: batch.op_ids.map((op_id) => ({ op_id, error_code: 'storage_write_failed' }))
            };
          }
          try {
            if (ctx.vm && typeof ctx.vm.refresh_layergroup === 'function') ctx.vm.refresh_layergroup();
          } catch (e) {}
          if (typeof ctx._ghKongyingCheckDiff === 'function') {
            try { ctx._ghKongyingCheckDiff(); } catch (e) {}
          }
          return { ackedOpIds: batch.op_ids.slice(), failedOps: [] };
        }
        if (activeAdapter.id === 'appsample') {
          const cloud = await resolveAppsampleCloud(ctx);
          if (
            cloud &&
            typeof cloud.replaceFound === 'function' &&
            ctx.progress &&
            typeof ctx.progress.applyFound === 'function'
          ) {
            const getSt = () => (ctx.store && typeof ctx.store.getState === 'function' ? ctx.store.getState() : {});
            let st = getSt();
            const uid = (st.user && st.user.uid) ? String(st.user.uid).trim() : await resolveAppsampleUid(ctx);
            if (!uid) {
              return {
                ackedOpIds: [],
                failedOps: batch.op_ids.map((op_id) => ({ op_id, error_code: 'not_logged_in' })),
                notLoggedIn: true
              };
            }
            if (st.foundPending) {
              const deadline = Date.now() + 2000;
              while (st.foundPending && Date.now() < deadline) {
                await new Promise((r) => setTimeout(r, 60));
                st = getSt();
              }
            }
            let baseFound = null;
            if (typeof cloud.loadFound === 'function') {
              try {
                const loaded = await Promise.race([
                  cloud.loadFound(uid),
                  new Promise((resolve) => setTimeout(() => resolve(null), 3000))
                ]);
                if (loaded instanceof Set || Array.isArray(loaded)) {
                  baseFound = new Set(Array.from(loaded, String));
                }
              } catch (e) {}
              if (!baseFound) {
                return {
                  ackedOpIds: [],
                  failedOps: batch.op_ids.map((op_id) => ({ op_id, error_code: 'appsample_sync_error' }))
                };
              }
            } else {
              baseFound = st.found instanceof Set
                ? new Set(Array.from(st.found, String))
                : new Set(Array.isArray(st.found) ? st.found.map(String) : []);
            }
            const wantMarked = batch.action !== 'unmark';
            const nextSet = new Set(baseFound);
            const failedOps = [];
            const validOps = [];
            const changedIds = [];
            const localFound = st.found instanceof Set
              ? st.found
              : new Set(Array.isArray(st.found) ? st.found.map(String) : []);
            const localDesyncedIds = [];
            for (let i = 0; i < batch.op_ids.length; i++) {
              const opId = batch.op_ids[i];
              const pid = batch.pin_ids[i];
              if (typeof pid !== 'string' || !pid.startsWith('appsample:')) {
                failedOps.push({ op_id: opId, error_code: 'invalid_pin_id' });
                continue;
              }
              const raw = ls.stripProviderPrefix('appsample', pid);
              if (!raw) {
                failedOps.push({ op_id: opId, error_code: 'invalid_pin_id' });
                continue;
              }
              const marker = appsampleFindMarkerById(ctx, raw);
              const canMark = Boolean(marker && appsampleCanMarkFound(ctx, marker));
              if (!canMark && (wantMarked || !nextSet.has(raw))) {
                failedOps.push({ op_id: opId, error_code: 'unmarkable_pin' });
                continue;
              }
              validOps.push({ opId, raw });
              if (wantMarked) {
                if (!nextSet.has(raw)) {
                  nextSet.add(raw);
                  changedIds.push(raw);
                } else if (!localFound.has(raw)) {
                  localDesyncedIds.push(raw);
                }
              } else {
                if (nextSet.has(raw)) {
                  nextSet.delete(raw);
                  changedIds.push(raw);
                } else if (localFound.has(raw)) {
                  localDesyncedIds.push(raw);
                }
              }
            }
            if (changedIds.length > 0) {
              try {
                await cloud.replaceFound(uid, Array.from(nextSet));
              } catch (e) {
                const afterSt = getSt();
                const lostAuth = !afterSt.user;
                const errCode = lostAuth ? 'not_logged_in' : 'appsample_sync_error';
                for (const item of validOps) {
                  failedOps.push({ op_id: item.opId, error_code: errCode });
                }
                return { ackedOpIds: [], failedOps, notLoggedIn: lostAuth };
              }
            }
            const applyIds = changedIds.concat(localDesyncedIds);
            if (applyIds.length > 0) {
              try { ctx.progress.applyFound(applyIds, wantMarked); } catch (e) {}
            }
            return {
              ackedOpIds: validOps.map((item) => item.opId),
              failedOps
            };
          }
          const ackedOpIds = [];
          const failedOps = [];
          for (let i = 0; i < batch.op_ids.length; i++) {
            const opId = batch.op_ids[i];
            const pid = batch.pin_ids[i];
            if (typeof pid !== 'string' || !pid.startsWith('appsample:')) {
              failedOps.push({ op_id: opId, error_code: 'invalid_pin_id' });
              continue;
            }
            const raw = ls.stripProviderPrefix('appsample', pid);
            if (!raw) {
              failedOps.push({ op_id: opId, error_code: 'invalid_pin_id' });
              continue;
            }
            const res = await activeAdapter.markPin(ctx, raw, batch.action);
            if (res && res.ok) {
              ackedOpIds.push(opId);
            } else if (res && res.unmarkable) {
              failedOps.push({ op_id: opId, error_code: 'unmarkable_pin' });
            } else if (res && res.authRequired) {
              for (let j = i; j < batch.op_ids.length; j++) {
                failedOps.push({ op_id: batch.op_ids[j], error_code: 'not_logged_in' });
              }
              return { ackedOpIds, failedOps, notLoggedIn: true };
            } else {
              for (let j = i; j < batch.op_ids.length; j++) {
                failedOps.push({ op_id: batch.op_ids[j], error_code: 'appsample_sync_error' });
              }
              return { ackedOpIds, failedOps };
            }
          }
          return { ackedOpIds, failedOps };
        }
        return {
          ackedOpIds: [],
          failedOps: batch.op_ids.map((op_id) => ({ op_id, error_code: 'unsupported_provider' }))
        };
      },
      revertBatch: async (entry) => {
        const ctx = getLiveContext();
        if (!ctx) return false;
        const inverseAction = entry.action === 'mark' ? 'unmark' : 'mark';
        if (activeAdapter.id === 'kongying') {
          const markedSet = kongyingReadMarkedSet();
          for (const pid of entry.pinIds) {
            const raw = ls.stripProviderPrefix('kongying', pid);
            if (!raw) continue;
            if (inverseAction === 'mark') markedSet.add(raw);
            else markedSet.delete(raw);
          }
          const ok = kongyingWriteMarkedSet(markedSet);
          if (ok) {
            try {
              if (ctx.vm && typeof ctx.vm.refresh_layergroup === 'function') ctx.vm.refresh_layergroup();
            } catch (e) {}
            if (typeof ctx._ghKongyingCheckDiff === 'function') {
              try { ctx._ghKongyingCheckDiff(); } catch (e) {}
            }
          }
          return Boolean(ok);
        }
        if (activeAdapter.id === 'appsample') {
          let allOk = true;
          for (const pid of entry.pinIds) {
            const raw = ls.stripProviderPrefix('appsample', pid);
            if (!raw) continue;
            const res = await activeAdapter.markPin(ctx, raw, inverseAction);
            if (!res || !res.ok) allOk = false;
          }
          return allOk;
        }
        return false;
      },
      onAfterCloudWrite: async () => {
        const ctx = getLiveContext();
        if (ctx) {
          pushNearbyPins(ctx, { force: true, userInitiated: false });
          syncActiveRouteMarkedIds(ctx);
        }
      }
    });
  }

  const visTimer = setInterval(() => reportTabVisibility(false, false), 5000);
  const stateTimer = setInterval(() => {
    const ctx = getLiveContext();
    if (ctx) {
      syncRouteOverlayForMapChange(ctx);
      ensureCalibrated(ctx);
      syncNativeProviderRoute(ctx);
      syncActiveRouteMarkedIds(ctx);
      reportState();
      pushNearbyPins(ctx, { force: false, userInitiated: false });
      if (localSyncCtrl && isActiveOwnerTab && !document.hidden) localSyncCtrl.scheduleSnapshot();
    }
  }, 4000);

  // Hydrate initial desktop status
  extRequest('/status').then((resp) => {
    if (resp && resp.ok && resp.data) {
      if (typeof resp.data.engine_active === 'boolean') engineActive = resp.data.engine_active;
      if (typeof resp.data.auto_sync === 'boolean') autoSyncEnabled = resp.data.auto_sync;
      if (
        resp.data.language &&
        window.GHI18n &&
        typeof window.GHI18n.setLang === 'function' &&
        (typeof window.GHI18n.hasExplicitPreference !== 'function' || !window.GHI18n.hasExplicitPreference())
      ) {
        window.GHI18n.setLang(resp.data.language, { explicit: false });
      }
      if (resp.data.locked_target && String(resp.data.locked_target.id || '').startsWith(`${activeAdapter.id}:`)) {
        lockedTarget = resp.data.locked_target;
        renderTargetLockPill();
      }
      if (resp.data.active_target && isTargetForThisProvider(resp.data.active_target, resp.data.active_map_provider)) {
        setActiveNavTarget(resp.data.active_target);
      } else if (lockedTarget) {
        setActiveNavTarget({
          ...lockedTarget,
          is_locked: true,
          is_route_stop: false,
          mode: 'locked',
          accent: null
        });
      }
    }
    reportTabVisibility(false, false);
    const ctx = getLiveContext();
    if (ctx) {
      ensureCalibrated(ctx, true);
      pushNearbyPins(ctx, { force: true, userInitiated: false });
      syncTargetReticleOverlay(ctx);
    }
    syncInitialRouteState();
    if (localSyncCtrl) localSyncCtrl.onReconnect();
  });

  // Pins shown on the map. The player's own pins are read by custom_pins.js (injected on demand).
  function readProviderPinsForRoute(maxPins = 5000) {
    const ctx = getLiveContext();
    if (!ctx) return { ok: false, provider: activeAdapter.id, error: 'Map context not ready', pins: [] };
    ensureCalibrated(ctx, false);
    const mapId = activeAdapter.getCurrentMapId(ctx);
    const tf = CT.getTransform(activeAdapter.id, mapId);
    if (!tf) return { ok: false, provider: activeAdapter.id, map_id: mapId, error: 'Map transform not calibrated', pins: [] };
    const all = activeAdapter.collectVisiblePins(ctx, tf).filter((p) => !p.marked);
    const pins = all.slice(0, maxPins).map((p) => ({
      id: p.id,
      lat: p.lat,
      lng: p.lng,
      name: p.name,
      note: p.description || '',
      label_id: Number(p.label_id || 0),
      floor_id: p.floor_id || null,
      floor_name: p.floor_name || '',
      is_underground: Boolean(p.is_underground),
      img_url: p.image_url || '',
      icon_url: p.icon_url || '',
      is_custom: false
    }));
    return { ok: true, provider: activeAdapter.id, map_id: mapId, mode: 'visible', pins, truncated: all.length > maxPins };
  }

  // Expose diagnostic & E2E verification bridge (mirrors HoYoLAB window.__GH_BRIDGE__)
  window.__GH_BRIDGE__ = {
    tabId: GH_TAB_ID,
    providerId: activeAdapter.id,
    providerName: activeAdapter.name,
    capabilities: activeAdapter.capabilities,
    isActiveOwner: () => isActiveOwnerTab,
    getContext: () => getLiveContext(),
    getCurrentMapId: () => {
      const ctx = getLiveContext();
      return ctx ? activeAdapter.getCurrentMapId(ctx) : null;
    },
    getTransform: () => {
      const ctx = getLiveContext();
      return ctx ? CT.getTransform(activeAdapter.id, activeAdapter.getCurrentMapId(ctx)) : null;
    },
    calibrateNow: () => ensureCalibrated(getLiveContext(), true),
    queryNearbyUncollectedPins: () => {
      const ctx = getLiveContext();
      if (!ctx) return [];
      const tf = CT.getTransform(activeAdapter.id, activeAdapter.getCurrentMapId(ctx));
      return tf ? activeAdapter.collectVisiblePins(ctx, tf).filter((p) => !p.marked) : [];
    },
    readRoutePins: (maxPins) => readProviderPinsForRoute(maxPins),
    getActiveRoute: () => activeWebRoute,
    getActiveTarget: () => (activeNavTarget ? { ...activeNavTarget } : null),
    isRouteInspecting: () => routeInspecting,
    setRouteInspecting: (v) => {
      routeInspecting = Boolean(v);
      if (routeInspecting) autoPanPinned = false;
      ensureRecenterBtn();
      if (activeWebRoute) renderRouteBar(activeWebRoute);
    },
    syncRouteOverlay: () => syncRouteOverlayForMapChange(getLiveContext()),
    syncNativeRoute: () => syncNativeProviderRoute(getLiveContext(), { force: true }),
    getLanguage: () => (window.GHI18n ? window.GHI18n.getLang() : 'en'),
    setLanguage: (lang) => {
      if (window.GHI18n && typeof window.GHI18n.setLang === 'function') {
        return window.GHI18n.setLang(lang);
      }
      return Promise.resolve(lang);
    },
    handleServerEvent,
    setCompactUI: applyCompactUi,
    toggleCompactUI: () => applyCompactUi(!compactUiEnabled),
    recenter: () => {
      routeInspecting = false;
      autoPanPinned = true;
      ensureRecenterBtn();
      if (activeWebRoute && activeWebRoute.active) renderRouteBar(activeWebRoute);
      const ctx = getLiveContext();
      if (ctx && lastCanonicalPos) {
        const tf = CT.getTransform(activeAdapter.id, lastCanonicalPos.map_id);
        const ll = tf ? CT.canonicalToLeaflet(tf, lastCanonicalPos.lat, lastCanonicalPos.lng) : null;
        if (ll) ctx.map.panTo(ll, { animate: true });
      }
    },
    unwrapAngle,
    getLocalSyncState: () => (localSyncCtrl ? localSyncCtrl.getState() : null)
  };

  window.__gh_provider_teardown = () => {
    if (localSyncCtrl) {
      try { localSyncCtrl.destroy(); } catch (e) {}
      localSyncCtrl = null;
    }
    clearInterval(visTimer);
    clearInterval(stateTimer);
    clearPendingPositionEvent();
    if (popupSyncTimer) {
      clearTimeout(popupSyncTimer);
      popupSyncTimer = null;
    }
    popupObserver.disconnect();
    window.removeEventListener('message', onWindowMessage);
    document.removeEventListener('visibilitychange', onVis);
    window.removeEventListener('focus', onFocus);
    window.removeEventListener('pagehide', onHide);
    window.removeEventListener('hashchange', onRouteNavChange);
    window.removeEventListener('popstate', onRouteNavChange);
    document.removeEventListener('click', onClick, true);
    if (typeof storeUnsub === 'function') {
      try { storeUnsub(); } catch (e) {}
    }
    if (typeof manualLocCleanup === 'function') {
      try { manualLocCleanup(); } catch (e) {}
      manualLocCleanup = null;
    }
    manualPickMode = false;
    manualPickLockFloor = false;
    manualFloorLockState = { locked: false, floorName: '' };
    if (manualLocDockEl && manualLocDockEl.parentNode) manualLocDockEl.parentNode.removeChild(manualLocDockEl);
    manualLocDockEl = null;
    if (manualLocBannerEl && manualLocBannerEl.parentNode) manualLocBannerEl.parentNode.removeChild(manualLocBannerEl);
    manualLocBannerEl = null;
    if (manualLocCtxEl && manualLocCtxEl.parentNode) manualLocCtxEl.parentNode.removeChild(manualLocCtxEl);
    manualLocCtxEl = null;
    if (focusSidebarObserver) {
      focusSidebarObserver.disconnect();
      focusSidebarObserver = null;
      focusSidebarObservedEl = null;
    }
    if (focusSidebarObserverTimer) {
      clearTimeout(focusSidebarObserverTimer);
      focusSidebarObserverTimer = null;
    }
    clearInjectedFocusStars();
    const focusClearEl = document.getElementById('gh-focus-clear-btn');
    if (focusClearEl && focusClearEl.parentNode) focusClearEl.parentNode.removeChild(focusClearEl);
    try {
      if (document.body) {
        document.body.classList.remove('gh-manual-pick-active');
      }
    } catch (e) {}
    if (typeof i18nUnsub === 'function') {
      try { i18nUnsub(); } catch (e) {}
      i18nUnsub = null;
    }
    if (typeof activeDiagModalClose === 'function') {
      try { activeDiagModalClose(); } catch (e) {}
    }
    clearPendingRouteFit();
    syncRouteDrawerKeyListener(false);
    syncRouteResetMenuListeners(false);
    routeResetMenuOpen = false;
    if (routeDrawerEl && routeDrawerEl.parentNode) {
      routeDrawerEl.parentNode.removeChild(routeDrawerEl);
    }
    routeDrawerEl = null;
    if (routeBarEl && routeBarEl.parentNode) {
      routeBarEl.parentNode.removeChild(routeBarEl);
    }
    routeBarEl = null;
    try {
      if (document.body) {
        document.body.classList.remove('gh-has-route-bar');
        document.body.classList.remove('gh-has-route-drawer');
        document.body.classList.remove('gh-appsample-native-route');
      }
    } catch (e) {}
    activeNavTarget = null;
    cleanupMapOverlays();
  };
})();
