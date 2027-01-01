"""
Verification suite for Track 1C (Genshin Helper v5):
1. Desktop bilingual VI/EN locale bundles (assets/locales/{vi,en}.json)
2. Extension bilingual VI/EN i18n (extension/i18n.js, extension/locales/{vi,en}.json)
   + static key coverage audit across popup.html, popup.js, page_main.js
3. Extension manifest pinned RSA key/ID & popup VI|EN toggle invariants
4. page_main.js in-place dual-rotation player marker (--gh-dir, --gh-rot, unwrapAngle),
   drag/touch auto-unpin, Safe Compact HoYoLAB Web UI + SPA safety guard, and window.__GH_BRIDGE__
5. JavaScript syntax + runtime behavior checks via Node.js (when available)
"""
from __future__ import annotations

import base64
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys

PROJECT_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

EXPECTED_EXT_ID = "nfkijdoblmphmdljfogooajhbldkeojh"
PLACEHOLDER_RE = re.compile(r"\{([A-Za-z_][A-Za-z0-9_]*)(?::[^}]*)?\}")


def _read_text(rel_path: str) -> str:
    full = os.path.join(PROJECT_ROOT, rel_path)
    with open(full, "r", encoding="utf-8") as fh:
        return fh.read()


def _read_json(rel_path: str) -> dict:
    return json.loads(_read_text(rel_path))


def _assert_locale_bundles(label: str, base_dir: str, langs: tuple[str, ...] = ("vi", "en", "ja", "ru", "zh-hans")) -> dict[str, dict]:
    bundles: dict[str, dict] = {}
    for lang in langs:
        data = _read_json(f"{base_dir}/{lang}.json")
        assert isinstance(data, dict) and len(data) > 0, f"{label}: {lang}.json must be a non-empty JSON object"
        bundles[lang] = data

    base_keys = set(bundles["en"].keys())
    for lang, data in bundles.items():
        if lang == "en":
            continue
        k = set(data.keys())
        missing_in_lang = sorted(base_keys - k)
        extra_in_lang = sorted(k - base_keys)
        assert not missing_in_lang, f"{label}: keys missing in {lang}.json: {missing_in_lang}"
        assert not extra_in_lang, f"{label}: keys in {lang}.json missing from en.json: {extra_in_lang}"

    for key in sorted(base_keys):
        en_ph = set(PLACEHOLDER_RE.findall(bundles["en"][key]))
        for lang, data in bundles.items():
            val = data[key]
            assert isinstance(val, str) and val.strip() != "", f"{label}: empty {lang} value for '{key}'"
            ph = set(PLACEHOLDER_RE.findall(val))
            assert ph == en_ph, f"{label}: placeholder mismatch on '{key}': {lang}={ph} vs en={en_ph}"

    print(f"  [OK] {label} parity & non-empty check passed ({len(base_keys)} keys x {len(langs)} langs)")
    return bundles


def verify_desktop_i18n() -> None:
    bundles = _assert_locale_bundles("Desktop locales", "assets/locales", ("vi", "en", "ja", "ru", "zh-hans"))
    vi = bundles["vi"]
    en = bundles["en"]
    ja = bundles["ja"]
    ru = bundles["ru"]
    zh = bundles["zh-hans"]

    # Domain coverage verification
    required_prefixes = (
        "tray.",
        "hud.state.arrived",
        "hud.state.floor_mismatch",
        "hud.state.lost",
        "toast.",
        "uipi.",
        "borderless.",
        "hdr.",
    )
    for prefix in required_prefixes:
        assert any(k == prefix or k.startswith(prefix) for k in vi), f"Missing desktop i18n coverage for '{prefix}'"

    assert vi["hud.state.floor_mismatch"].format(player_floor="G", target_floor="B1") == "Khác tầng! (G → B1)"
    assert en["hud.state.floor_mismatch"].format(player_floor="G", target_floor="B1") == "Floor mismatch! (G → B1)"
    assert ja["hud.state.floor_mismatch"].format(player_floor="G", target_floor="B1") == "階層が異なります！ (G → B1)"
    assert ru["hud.state.floor_mismatch"].format(player_floor="G", target_floor="B1") == "Другой этаж! (G → B1)"
    assert zh["hud.state.floor_mismatch"].format(player_floor="G", target_floor="B1") == "楼层不符！（G → B1）"
    assert en["toast.route.loaded_detail"].format(sections=7) == "Open M-Map in-game to see route guidance (7 sections)"
    assert vi["toast.map_update.updated_detail"].format(count=42) == "Đã tải xong 42 bản đồ mới — có hiệu lực từ lần mở app kế tiếp"
    assert ja["toast.map_update.updated_detail"].format(count=42) == "42 件の最新マップデータを取得しました — 次回起動時から有効"
    assert ru["toast.map_update.updated_detail"].format(count=42) == "Загружено карт: 42 — применятся при следующем запуске"

    print("  [OK] assets/locales/{vi,en,ja,ru,zh-hans}.json domain coverage & interpolation passed")


def verify_extension_i18n_and_manifest() -> None:
    ext_bundles = _assert_locale_bundles("Extension locales", "extension/locales", ("vi", "en", "ja", "ru", "zh-hans"))
    ext_vi, ext_en = ext_bundles["vi"], ext_bundles["en"]

    manifest = _read_json("extension/manifest.json")
    assert manifest["manifest_version"] == 3
    ext_ver = str(manifest.get("version", "")).strip()
    assert re.fullmatch(r"\d+\.\d+\.\d+", ext_ver), f"Invalid semver in manifest.json: {ext_ver!r}"
    cargo_txt = _read_text("rust/Cargo.toml")
    cargo_m = re.search(r'(?ms)^\[workspace\.package\]\s.*?^version\s*=\s*"([^"]+)"', cargo_txt)
    assert cargo_m and cargo_m.group(1) == ext_ver, (
        f"rust/Cargo.toml version {cargo_m.group(1) if cargo_m else None!r} != manifest.json {ext_ver!r}"
    )
    assert "nativeMessaging" in manifest.get("permissions", [])
    assert "scripting" in manifest.get("permissions", [])
    assert manifest.get("key"), "Missing pinned RSA key in extension/manifest.json"
    der = base64.b64decode(manifest["key"])
    ext_id = "".join(chr(97 + (b >> 4)) + chr(97 + (b & 15)) for b in hashlib.sha256(der).digest()[:16])
    assert ext_id == EXPECTED_EXT_ID, f"Pinned extension ID changed: got {ext_id}, expected {EXPECTED_EXT_ID}"

    # Firefox port: one directory, both background models, stable Gecko add-on ID + AMO consent key.
    gecko = manifest.get("browser_specific_settings", {}).get("gecko", {})
    assert gecko.get("id") == "genshin-helper@tuanminh26596.github.io", (
        f"Unexpected Firefox add-on ID: {gecko.get('id')!r}"
    )
    assert gecko.get("strict_min_version"), "Firefox strict_min_version is missing"
    dcp = gecko.get("data_collection_permissions", {})
    assert dcp.get("required") == ["none"], (
        f"Firefox data_collection_permissions.required must be ['none'], got {dcp!r}"
    )
    ff_nh = _read_json("installer/native_host_manifest.firefox.json")
    assert gecko.get("id") in ff_nh.get("allowed_extensions", []), (
        "installer/native_host_manifest.firefox.json missing pinned gecko.id"
    )
    assert "activeTab" in manifest.get("permissions", []), (
        "activeTab is required for Firefox captureVisibleTab diagnostics"
    )
    background = manifest.get("background", {})
    assert background.get("service_worker") == "background.js"
    assert "scripts" not in background, (
        "extension/manifest.json must stay Chromium-clean without background.scripts "
        "(Chromium MV3 warns on it); scripts/build_firefox_xpi.py injects it for Firefox"
    )
    scripts_dir = os.path.join(PROJECT_ROOT, "scripts")
    if scripts_dir not in sys.path:
        sys.path.insert(0, scripts_dir)
    from build_firefox_xpi import build_firefox_manifest

    ff_manifest = build_firefox_manifest(manifest)
    ff_bg = ff_manifest.get("background", {})
    assert "service_worker" not in ff_bg, "Firefox manifest must strip background.service_worker"
    ff_scripts = ff_bg.get("scripts", [])
    assert "background.js" in ff_scripts, "Firefox manifest must include background.js"
    assert "providers_registry.js" in ff_scripts, (
        "Firefox background.scripts must load providers_registry.js before background.js"
    )
    assert ff_scripts.index("providers_registry.js") < ff_scripts.index("background.js")
    assert "key" not in ff_manifest, "Firefox manifest must strip Chromium-only key"
    assert "offscreen" not in ff_manifest.get("permissions", []), (
        "Firefox manifest must strip Chromium-only offscreen permission"
    )
    assert "tabCapture" not in ff_manifest.get("permissions", []), (
        "Firefox manifest must strip Chromium-only tabCapture permission"
    )

    # Verify i18n wiring: bridge in the isolated world, i18n.js before page_main.js in MAIN.
    cs = manifest.get("content_scripts", [])
    assert any("i18n_bridge.js" in entry.get("js", []) and entry.get("world") != "MAIN" for entry in cs), (
        "i18n_bridge.js missing from isolated content_script"
    )
    assert any(
        entry.get("world") == "MAIN"
        and "i18n.js" in entry.get("js", [])
        and "page_main.js" in entry.get("js", [])
        and entry["js"].index("i18n.js") < entry["js"].index("page_main.js")
        for entry in cs
    ), "i18n.js must precede page_main.js in the MAIN world content_script"
    assert any(
        entry.get("world") == "MAIN"
        and "i18n.js" in entry.get("js", [])
        and "local_sync_bridge.js" in entry.get("js", [])
        and "coord_transform.js" in entry.get("js", [])
        and "page_main.js" in entry.get("js", [])
        and entry["js"].index("i18n.js") < entry["js"].index("local_sync_bridge.js") < entry["js"].index("coord_transform.js") < entry["js"].index("page_main.js")
        for entry in cs
    ), "local_sync_bridge.js must load after i18n.js and before coord_transform.js/page_main.js in MAIN world"
    local_sync_js = _read_text("extension/local_sync_bridge.js")
    local_sync_keys = set(re.findall(r"\btr\(\s*'([a-z0-9_.]+)'", local_sync_js))
    assert len(local_sync_keys) >= 10, "Expected localized tr() calls in local_sync_bridge.js"
    missing_local_sync_js = sorted(local_sync_keys - set(ext_en.keys()))
    assert not missing_local_sync_js, f"Undefined i18n keys referenced in local_sync_bridge.js: {missing_local_sync_js}"
    # Chromium injects each content-script file at most once per frame across ALL entries and
    # worlds: a file listed twice silently runs in only one world (this left window.GHI18n
    # undefined in the page and every page.* label showing its raw key).
    cs_files = [f for entry in cs for f in entry.get("js", [])]
    dup_files = sorted({f for f in cs_files if cs_files.count(f) > 1})
    assert not dup_files, f"content_scripts list the same file more than once: {dup_files}"
    war = manifest.get("web_accessible_resources", [])
    war_files = {r for entry in war for r in entry.get("resources", [])}
    assert (
        "locales/vi.json" in war_files
        and "locales/en.json" in war_files
        and "locales/ja.json" in war_files
        and "locales/ru.json" in war_files
        and "locales/zh-hans.json" in war_files
    )

    # Verify popup.html structure & key coverage
    popup_html = _read_text("extension/popup.html")
    assert 'src="i18n.js"' in popup_html
    assert popup_html.index('src="i18n.js"') < popup_html.index('src="popup.js"'), "i18n.js must load before popup.js"
    for required_id in (
        "btn-lang-toggle",
        "btn-power-toggle",
        "btn-trigger-diag",
        "tab-btn-control",
        "tab-btn-tools",
        "tab-btn-wish",
        "tab-btn-settings",
        "btn-wish-import",
        "btn-wish-copy-url",
        "toggle-auto-sync",
        "toggle-compact-ui",
        "btn-open-map",
        "btn-switch-game",
        "btn-save-hotkeys",
        "btn-hard-quit",
        "btn-donate-toggle",
        "donate-drawer",
    ):
        assert f'id="{required_id}"' in popup_html, f"Missing required element id='{required_id}' in popup.html"
    assert os.path.isfile(os.path.join(PROJECT_ROOT, "extension", "icons", "momo_qr.jpg")), "Missing extension/icons/momo_qr.jpg"

    html_keys = set(re.findall(r'data-(?:i18n(?:-[a-z]+)?|label-i18n)="([^"]+)"', popup_html))
    assert len(html_keys) >= 20, "Expected data-i18n attributes across popup.html"
    missing_html = sorted(html_keys - set(ext_en.keys()))
    assert not missing_html, f"Undefined i18n keys referenced in popup.html: {missing_html}"

    popup_js = _read_text("extension/popup.js")
    assert "GHI18n" in popup_js and "btn-lang-toggle" in popup_js
    assert "/set_language" in popup_js
    js_keys = set(re.findall(r"\bt\(\s*'([a-z0-9_.]+)'", popup_js))
    missing_popup_js = sorted(js_keys - set(ext_en.keys()))
    assert not missing_popup_js, f"Undefined i18n keys referenced in popup.js: {missing_popup_js}"

    page_main = _read_text("extension/page_main.js")
    page_keys = set(re.findall(r"\btr\(\s*'([a-z0-9_.]+)'", page_main))
    assert len(page_keys) >= 20, "Expected localized tr() calls in page_main.js"
    missing_page_js = sorted(page_keys - set(ext_en.keys()))
    assert not missing_page_js, f"Undefined i18n keys referenced in page_main.js: {missing_page_js}"

    provider_rt = _read_text("extension/provider_runtime.js")
    provider_rt_keys = set(re.findall(r"\btr\(\s*'([a-z0-9_.]+)'", provider_rt))
    missing_provider_rt = sorted(provider_rt_keys - set(ext_en.keys()))
    assert not missing_provider_rt, f"Undefined i18n keys referenced in provider_runtime.js: {missing_provider_rt}"
    assert "__GH_REGISTER_MAP_PROVIDER__" in provider_rt, "Missing Open Provider SDK hook in provider_runtime.js"
    # Multi-tab / multi-browser safety invariants
    assert "if (!fullId.startsWith(prefix) || !isEventForThisProviderTab(data))" in provider_rt, (
        "provider_runtime.js must strictly require provider prefix & owner match on NAV_MARK_PIN"
    )
    assert "tab_visible: !document.hidden" in provider_rt and "tab_focused:" in provider_rt, (
        "provider_runtime.js must report tab_visible/tab_focused in reportState()"
    )
    assert "!document.hidden && (isManualSync || isActiveOwnerTab)" in provider_rt, (
        "provider_runtime.js must guard switchMap against background tab reload storms"
    )
    assert "rawPinId.includes(':')" in page_main and "isEventForThisHoyolabTab" in page_main, (
        "page_main.js must ignore foreign namespaced pin_ids and non-owner events"
    )
    assert "stalePopupBlocked" in page_main and "_handleDirectHoyolabApiMark" in page_main, (
        "page_main.js handleNavMarkPin must guard stale popups and fall back to direct HoYoLAB API"
    )
    bg_txt = _read_text("extension/background.js")
    assert "{ requiredProviders: GHMapProviders.OFFICIAL_PROVIDERS }" in bg_txt, (
        "background.js must route GH_CMD_EXPORT_PINS strictly to an official map tab (HoYoLAB / Miyoushe)"
    )
    assert "const OFFICIAL_PROVIDERS = ['hoyolab', 'miyoushe'];" in _read_text("extension/providers_registry.js"), (
        "only the two maps that share HoYoLAB pin ids may count as official"
    )
    assert "if (!hasMatchingProvider) return;" in bg_txt, (
        "background.js focusBestMapTab must not steal window focus in a browser lacking target_provider"
    )
    assert "markPostUpdateInstallTimedOut" in bg_txt and "reconcileUpdateStateFromStatus" in bg_txt, (
        "background.js must bound installing state with timeout and status reconciliation"
    )
    assert "install_timeout" in popup_js and "popup.update.start_app_btn" in popup_js, (
        "popup.js must expose install_timeout recovery UI"
    )
    iss_txt = _read_text("installer/GenshinHelper.iss")
    assert "/sd 01/01/2000" not in iss_txt, "installer/GenshinHelper.iss must not use locale-dependent /sd 01/01/2000"
    assert ".RegisterTaskDefinition(" not in iss_txt, "installer/GenshinHelper.iss must not pass a COM object to a COM method: older Inno Setup releases it twice and Setup crashes now and then"
    for required_iss in (
        "Schedule.Service",
        "DisallowStartIfOnBatteries := False",
        "StopIfGoingOnBatteries := False",
        "ExecutionTimeLimit := 'PT0S'",
        "MultipleInstances := 0",
        "RelaunchAppAfterSilentUpdate",
    ):
        assert required_iss in iss_txt, f"Missing '{required_iss}' in installer/GenshinHelper.iss"

    # Verify Tier 1 multi-provider permissions & content scripts in manifest.json
    host_perms = set(manifest.get("host_permissions", []))
    for required_origin in (
        "https://act.hoyolab.com/*",
        "https://act.mihoyo.com/*",
        "https://v3.yuanshen.site/*",
        "https://genshin-impact-map.appsample.com/*",
        "https://paimon.moe/*",
    ):
        assert required_origin in host_perms, f"Missing Tier 1 host_permission '{required_origin}' in manifest.json"
    assert any(
        entry.get("matches") == ["https://paimon.moe/*"]
        and "paimon_bridge.js" in entry.get("js", [])
        and entry.get("world") != "MAIN"
        for entry in cs
    ), "paimon_bridge.js must run in ISOLATED world on https://paimon.moe/*"
    assert '"/wish_url"' not in bg_txt.split("MAP_TAB_ALLOWED_ROUTES")[1].split("});")[0], (
        "/wish_url must NEVER be in MAP_TAB_ALLOWED_ROUTES"
    )
    assert any(
        entry.get("world") == "MAIN"
        and "coord_transform.js" in entry.get("js", [])
        and "provider_runtime.js" in entry.get("js", [])
        and entry["js"].index("coord_transform.js") < entry["js"].index("provider_runtime.js")
        for entry in cs
    ), "coord_transform.js must precede provider_runtime.js in MAIN content_scripts"

    importer_html = _read_text("extension/importer.html")
    importer_html_keys = set(re.findall(r'data-(?:i18n(?:-[a-z]+)?|label-i18n)="([^"]+)"', importer_html))
    missing_imp_html = sorted(importer_html_keys - set(ext_en.keys()))
    assert not missing_imp_html, f"Undefined i18n keys referenced in importer.html: {missing_imp_html}"
    importer_js = _read_text("extension/importer.js")
    importer_js_keys = set(re.findall(r"\bt\(\s*'([a-z0-9_.]+)'", importer_js))
    missing_imp_js = sorted(importer_js_keys - set(ext_en.keys()))
    assert not missing_imp_js, f"Undefined i18n keys referenced in importer.js: {missing_imp_js}"

    routes_html = _read_text("extension/routes.html")
    assert 'src="i18n.js"' in routes_html and routes_html.index('src="i18n.js"') < routes_html.index('src="routes.js"')
    routes_html_keys = set(re.findall(r'data-(?:i18n(?:-[a-z]+)?|label-i18n)="([^"]+)"', routes_html))
    missing_routes_html = sorted(routes_html_keys - set(ext_en.keys()))
    assert not missing_routes_html, f"Undefined i18n keys referenced in routes.html: {missing_routes_html}"
    routes_js = _read_text("extension/routes.js")
    assert ".innerHTML" not in routes_js, "routes.js MUST remain zero-innerHTML"
    routes_js_keys = set(re.findall(r"\bt\(\s*'([a-z0-9_.]+)'", routes_js))
    missing_routes_js = sorted(routes_js_keys - set(ext_en.keys()))
    assert not missing_routes_js, f"Undefined i18n keys referenced in routes.js: {missing_routes_js}"

    paimon_js = _read_text("extension/paimon_bridge.js")
    assert ".innerHTML" not in paimon_js, "paimon_bridge.js MUST remain zero-innerHTML"
    assert "attachShadow({ mode: 'closed' })" in paimon_js, "paimon_bridge.js MUST mount a closed Shadow DOM"
    assert "e.isTrusted" in paimon_js, "paimon_bridge.js MUST enforce event.isTrusted on user triggers"
    paimon_js_keys = set(re.findall(r"\bt\(\s*'([a-z0-9_.]+)'", paimon_js))
    missing_paimon_js = sorted(paimon_js_keys - set(ext_en.keys()))
    assert not missing_paimon_js, f"Undefined i18n keys referenced in paimon_bridge.js: {missing_paimon_js}"

    # Verify zero eval() and zero dynamic innerHTML/outerHTML/insertAdjacentHTML sinks (AMO lint safety)
    ext_dir = os.path.join(PROJECT_ROOT, "extension")
    for fn in os.listdir(ext_dir):
        if fn.endswith(".js"):
            txt = _read_text(f"extension/{fn}")
            assert "eval(" not in txt, f"Disallowed eval() in extension/{fn}"
            assert ".outerHTML" not in txt, f"Disallowed outerHTML in extension/{fn}"
            assert "insertAdjacentHTML(" not in txt, f"Disallowed insertAdjacentHTML in extension/{fn}"
            for line_no, line in enumerate(txt.splitlines(), 1):
                if ".innerHTML" in line and not re.search(r"\.innerHTML\s*=\s*(['\"]).*\1\s*;?\s*$", line):
                    raise AssertionError(
                        f"Unsafe dynamic innerHTML assignment at extension/{fn}:{line_no}: {line.strip()}"
                    )

    print(
        f"  [OK] Extension manifest ({ext_id}), popup.html/popup.js/page_main.js key coverage "
        f"({len(html_keys | js_keys | page_keys)} unique keys verified)"
    )


def verify_page_main_v5_upgrades() -> None:
    src = _read_text("extension/page_main.js")

    # 1. Preserve v4.5.0 clean-surface invariants
    for banned in ('id="gh-card"', 'id="gh-pill"', "id='gh-card'", "id='gh-pill'", "gh-settings-modal"):
        assert banned not in src, f"Banned legacy overlay identifier '{banned}' found in page_main.js"
    for required in ("gh-mini-toast", "updatePlayerMarker", "showDiagnosticNoteModal", "ENGINE_STATE_UPDATED"):
        assert required in src, f"Missing required v4.5 symbol '{required}' in page_main.js"

    # 2. In-place dual-rotation player marker (--gh-dir, --gh-rot, unwrapAngle, no setIcon/innerHTML thrashing)
    for token in (
        "--gh-dir",
        "--gh-rot",
        "function unwrapAngle(",
        "gh-player-fov-svg",
        "gh-has-fov",
        "camera_heading",
        "M16 3 L25.5 25 L16 20 L6.5 25 Z",
        "translate3d(${(pt.x - 22).toFixed(2)}px, ${(pt.y - 22).toFixed(2)}px, 0)",
        "setLatLng(",
    ):
        assert token in src, f"Missing dual-rotation marker feature '{token}' in page_main.js"

    assert "setIcon(" not in src, "page_main.js MUST NOT call setIcon() on player marker updates"
    assert "playerDomMarkerEl.innerHTML" not in src, "page_main.js MUST NOT overwrite playerDomMarkerEl.innerHTML"

    # 3. Drag / Touch auto-unpin (> 100ms AND > 20px) + re-center button
    for token in (
        "bindDragUnpinListeners",
        "'mousedown'",
        "'touchstart'",
        "'mousemove'",
        "'touchmove'",
        "heldMs > 100",
        "distPx > 20",
        "gh-recenter-btn",
        "recenterToPlayer",
    ):
        assert token in src, f"Missing drag auto-unpin feature '{token}' in page_main.js"

    # 4. Safe Compact HoYoLAB Web UI & CRITICAL SPA SAFETY GUARD
    for selector in (
        "body.gh-compact-ui .mhy-header",
        "body.gh-compact-ui .hoyolab-header",
        "body.gh-compact-ui .mhy-hoyolab-app-header",
        "body.gh-compact-ui .map-notice-bar",
        "body.gh-compact-ui .bbs-qr",
        'body.gh-compact-ui [class*="bbs-qr"]',
        "body.gh-compact-ui .strong-tip-closable",
        "body.gh-compact-ui .driver-popover",
        "body.gh-compact-ui .filter-panel",
        "body.gh-compact-ui .gh-compact-sidebar",
        "body.gh-compact-ui .gh-compact-hide",
        "function applyCompactDomTags(",
        "function isProtectedSpaNode(",
        '.gt-modal[data-modal-visible-count="0"]',
        ".map-loading-mask",
    ):
        assert selector in src, f"Missing Compact UI / safety guard selector '{selector}' in page_main.js"
    for name in ("page_main.js", "provider_runtime.js"):
        ext_src = _read_text(f"extension/{name}")
        for hidden in ("cookie-tips", "nitro-ad", "ad-container", '[id*="ad-"]'):
            assert hidden not in ext_src, f"Compact UI must not hide site ads or cookie notices ('{hidden}' in {name})"

    bg_src = _read_text("extension/background.js")
    assert "function reinjectOpenMapTabs(" in bg_src, "Missing reinjectOpenMapTabs in background.js"
    assert "RECONNECT_MAP_TABS" in bg_src, "Missing RECONNECT_MAP_TABS handler in background.js"
    assert "GET_I18N_BUNDLES" in bg_src, "Missing Service Worker GET_I18N_BUNDLES handler in background.js"
    bridge_src = _read_text("extension/i18n_bridge.js")
    assert "GET_I18N_BUNDLES" in bridge_src, "i18n_bridge.js must request bundles via Service Worker for Brave Shields resilience"
    assert "files: ['content_bridge.js', 'i18n_bridge.js']" in bg_src, "SW re-injection must use the isolated bridge file"
    assert "_refreshMarkedPinIds" in src and "mark_map_point_list" in src, "page_main.js must sync authoritative marked pins"

    # Extract style.textContent CSS and verify NO display:none on protected SPA selectors
    css_match = re.search(r"style\.textContent\s*=\s*`([\s\S]*?)`;", src)
    assert css_match, "Could not locate injectThemeStyles CSS block in page_main.js"
    css_body = re.sub(r"/\*[\s\S]*?\*/", "", css_match.group(1))
    css_rules = re.findall(r"([^{}]+)\{([^{}]*)\}", css_body)
    protected_selectors = (".gt-modal", ".gt-popup-root", ".map-loading-mask")
    found_gt_modal_guard = False
    found_loading_mask_guard = False

    for sel_raw, decls in css_rules:
        sel = " ".join(sel_raw.split())
        decls_norm = re.sub(r"\s+", "", decls.lower())
        for prot in protected_selectors:
            if prot in sel:
                assert "display:none" not in decls_norm, (
                    f"CRITICAL SPA SAFETY VIOLATION: '{prot}' must NEVER have display:none (rule: {sel})"
                )
        if '.gt-modal[data-modal-visible-count="0"]' in sel and "pointer-events:none!important" in decls_norm:
            found_gt_modal_guard = True
        if ".map-loading-mask" in sel and "pointer-events:none!important" in decls_norm:
            found_loading_mask_guard = True

    assert found_gt_modal_guard, "Missing pointer-events:none !important guard on .gt-modal[data-modal-visible-count=\"0\"]"
    assert found_loading_mask_guard, "Missing pointer-events:none !important guard on .map-loading-mask"

    # Ensure JS never calls .remove() on protected SPA elements
    for prot in protected_selectors:
        pattern = re.compile(re.escape(prot) + r"[^\n;]{0,120}\.remove\s*\(")
        assert not pattern.search(src), f"CRITICAL SPA SAFETY VIOLATION: JS must never .remove() '{prot}'"

    # 5. Wave 4 integration bridge on window.__GH_BRIDGE__
    for bridge_prop in (
        "window.__GH_BRIDGE__",
        "queryNearbyUncollectedPins",
        "setLanguage:",
        "setCompactUI:",
        "toggleCompactUI:",
        "recenter:",
        "unwrapAngle",
    ):
        assert bridge_prop in src, f"Missing '{bridge_prop}' on window.__GH_BRIDGE__ in page_main.js"

    print("  [OK] page_main.js dual-rotation marker, drag auto-unpin, safe Compact UI & __GH_BRIDGE__ passed")


def verify_js_with_node() -> None:
    node_bin = shutil.which("node")
    if not node_bin:
        print("  [SKIP] node not found on PATH; skipping JS syntax & runtime check")
        return

    js_files = [
        "extension/i18n.js",
        "extension/i18n_bridge.js",
        "extension/local_sync_bridge.js",
        "extension/providers_registry.js",
        "extension/coord_transform.js",
        "extension/custom_pins.js",
        "extension/provider_runtime.js",
        "extension/popup.js",
        "extension/importer.js",
        "extension/travel_guide_reader.js",
        "extension/routes.js",
        "extension/page_main.js",
        "extension/content_bridge.js",
        "extension/paimon_bridge.js",
        "extension/background.js",
        "extension/route_hook.js",
        "extension/guide_video_player.js",
        "extension/guide_video_host.js",
        "extension/guide_video_youtube.js",
        "extension/video_follow.js",
    ]
    for rel in js_files:
        full = os.path.join(PROJECT_ROOT, rel)
        res = subprocess.run([node_bin, "--check", full], capture_output=True, text=True, check=False)
        assert res.returncode == 0, f"node --check failed on {rel}:\n{res.stderr}"

    # Runtime verification of extension/i18n.js & unwrapAngle continuous wrapping via Node
    node_script = r"""
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const root = process.argv[1] === '-' ? process.argv[2] : process.argv[1];
const { resolveLanguage, normalizeLang, createI18n, EMBEDDED_PAGE_BUNDLES } = require(path.join(root, 'extension', 'i18n.js'));

assert.strictEqual(resolveLanguage('vi'), 'vi');
assert.strictEqual(resolveLanguage('en-US'), 'en');
assert.strictEqual(resolveLanguage('ja-JP'), 'ja');
assert.strictEqual(resolveLanguage('ja'), 'ja');
assert.strictEqual(resolveLanguage('ru-RU'), 'ru');
assert.strictEqual(resolveLanguage('ru'), 'ru');
for (const tag of ['zh', 'zh-CN', 'zh_CN', 'zh-SG', 'zh-Hans', 'zh-Hans-CN']) {
  assert.strictEqual(normalizeLang(tag), 'zh-hans', tag);
}
for (const tag of ['zh-TW', 'zh-HK', 'zh-MO', 'zh-Hant', 'zh-Hant-TW']) {
  assert.strictEqual(normalizeLang(tag), null, tag);
}

const viJson = JSON.parse(fs.readFileSync(path.join(root, 'extension', 'locales', 'vi.json'), 'utf8'));
const enJson = JSON.parse(fs.readFileSync(path.join(root, 'extension', 'locales', 'en.json'), 'utf8'));
const jaJson = JSON.parse(fs.readFileSync(path.join(root, 'extension', 'locales', 'ja.json'), 'utf8'));
const ruJson = JSON.parse(fs.readFileSync(path.join(root, 'extension', 'locales', 'ru.json'), 'utf8'));
const zhJson = JSON.parse(fs.readFileSync(path.join(root, 'extension', 'locales', 'zh-hans.json'), 'utf8'));

assert(
  EMBEDDED_PAGE_BUNDLES && EMBEDDED_PAGE_BUNDLES.vi && EMBEDDED_PAGE_BUNDLES.en && EMBEDDED_PAGE_BUNDLES.ja && EMBEDDED_PAGE_BUNDLES.ru && EMBEDDED_PAGE_BUNDLES['zh-hans'],
  'Missing EMBEDDED_PAGE_BUNDLES'
);
const pageSrc = fs.readFileSync(path.join(root, 'extension', 'page_main.js'), 'utf8');
const usedPageKeys = Array.from(new Set(Array.from(pageSrc.matchAll(/\btr\(\s*['"]([a-z0-9_.]+)['"]/g), (m) => m[1])));
assert(usedPageKeys.length >= 20, 'Expected page tr() keys');
for (const k of usedPageKeys) {
  assert.strictEqual(EMBEDDED_PAGE_BUNDLES.vi[k], viJson[k], `EMBEDDED_PAGE_BUNDLES.vi mismatch for ${k}`);
  assert.strictEqual(EMBEDDED_PAGE_BUNDLES.en[k], enJson[k], `EMBEDDED_PAGE_BUNDLES.en mismatch for ${k}`);
  assert.strictEqual(EMBEDDED_PAGE_BUNDLES.ja[k], jaJson[k], `EMBEDDED_PAGE_BUNDLES.ja mismatch for ${k}`);
  assert.strictEqual(EMBEDDED_PAGE_BUNDLES.ru[k], ruJson[k], `EMBEDDED_PAGE_BUNDLES.ru mismatch for ${k}`);
  assert.strictEqual(EMBEDDED_PAGE_BUNDLES['zh-hans'][k], zhJson[k], `EMBEDDED_PAGE_BUNDLES.zh-hans mismatch for ${k}`);
}
const inst = createI18n({
  vi: { ...viJson, 'test.empty': '', 'test.blank': '   ' },
  en: { ...enJson, 'test.empty': 'EN fallback', 'test.blank': 'EN blank fallback' },
  ja: { ...jaJson, 'test.empty': '', 'test.blank': '  ' },
  ru: { ...ruJson, 'test.empty': '', 'test.blank': '  ' },
  'zh-hans': { ...zhJson, 'test.empty': '', 'test.blank': '  ' }
}, 'vi');

assert.strictEqual(inst.t('test.empty'), 'EN fallback');
assert.strictEqual(inst.t('test.blank'), 'EN blank fallback');
assert.strictEqual(inst.t('test.unknown.key'), 'test.unknown.key');
assert.strictEqual(inst.t('popup.footer.map_tabs', { count: 2 }), 'Tab Map đang kết nối: 2');
inst.setLangSync('en');
assert.strictEqual(inst.t('popup.footer.map_tabs', { count: 2 }), 'Connected Map tabs: 2');
inst.setLangSync('ja');
assert.strictEqual(inst.t('popup.footer.map_tabs', { count: 2 }), '接続マップタブ: 2');
inst.setLangSync('ru');
assert.strictEqual(inst.t('popup.footer.map_tabs', { count: 2 }), 'Вкладки карты: 2');
inst.setLangSync('zh-CN');
assert.strictEqual(inst.t('popup.footer.map_tabs', { count: 2 }), '已连接的地图标签页：2');

// Extract unwrapAngle from page_main.js and test 0/360 continuity
const m = pageSrc.match(/function unwrapAngle\([\s\S]*?\n    \}/);
assert(m, 'unwrapAngle function not found');
const unwrapAngle = new Function(m[0] + '; return unwrapAngle;')();

assert.strictEqual(unwrapAngle(null, 359), 359);
assert.strictEqual(unwrapAngle(359, 1), 361);
assert.strictEqual(unwrapAngle(361, 2), 362);
assert.strictEqual(unwrapAngle(1, 359), -1);
assert.strictEqual(unwrapAngle(-1, 358), -2);
assert.strictEqual(unwrapAngle(-719, 359), -721);

// Runtime verification of continuous minimap area & layer switching in page_main.js
const extractFn = (name) => {
  const re = new RegExp(`function ${name}\\([\\s\\S]*?\\n    \\}`);
  const hit = pageSrc.match(re);
  assert(hit, `Missing function ${name} in page_main.js`);
  return hit[0];
};
const harnessSrc = [
  'let autoPanEnabled = true;',
  'let autoSwitchLayerEnabled = true;',
  'let routeInspecting = false;',
  'let activeWebRoute = null;',
  'let pendingVisibleRefresh = false;',
  'let lastSyncedView = null;',
  'let playerLastState = null;',
  'let minimapAuxTimers = [];',
  'let lastMinimapAreaSwitchId = null;',
  'let lastMinimapAreaSwitchTs = 0;',
  'let lastMinimapLayerSig = null;',
  'let lastMinimapLayerSyncTs = 0;',
  'let pendingMinimapPos = null;',
  'let pendingMinimapPosTimer = null;',
  'let pendingMinimapPosTries = 0;',
  'const smoothAnim = { rafId: null, lastTs: 0, activeCtx: null, curLat: null, curLng: null, tgtLat: null, tgtLng: null, curDir: null, tgtDir: null, curRot: null, tgtRot: null, hasCam: false, wantPan: false, panZoom: null, panLat: null, panLng: null };',
  'function _cancelSmoothAnim() { smoothAnim.rafId = null; smoothAnim.lastTs = 0; }',
  extractFn('clearMinimapAuxTimers'),
  extractFn('scheduleMinimapAuxTimer'),
  extractFn('ensureAreaSwitch'),
  extractFn('getWebLayerState'),
  extractFn('buildLayerSyncSig'),
  extractFn('schedulePostAreaOrLayerRefresh'),
  extractFn('clearPendingMinimapPos'),
  extractFn('schedulePendingMinimapPos'),
  extractFn('handleContinuousMinimapUpdate'),
  'return { handleContinuousMinimapUpdate, setFlags: (f) => { if ("autoPanEnabled" in f) autoPanEnabled = f.autoPanEnabled; if ("routeInspecting" in f) routeInspecting = f.routeInspecting; }, getAuxCount: () => minimapAuxTimers.length };'
].join('\n');

const scheduled = [];
let nextTid = 1;
const mockSetTimeout = (fn, delay) => {
  const id = nextTid++;
  scheduled.push({ id, delay, fn, cleared: false });
  return id;
};
const mockClearTimeout = (id) => {
  const t = scheduled.find((x) => x.id === id);
  if (t) t.cleared = true;
};
const runTimers = (maxDelay) => {
  for (const t of scheduled.slice()) {
    if (!t.cleared && t.delay <= maxDelay) {
      t.cleared = true;
      t.fn();
    }
  }
};

const areas = [
  { id: 1, map_id: 2, name: 'Mondstadt' },
  { id: 11, map_id: 2, name: 'Natlan' },
  { id: 8, map_id: 2, name: 'Fontaine' }
];
const storeState = { areaList: areas, areaInfo: areas[0], layeredExplorationInfo: null };
let toggleCount = 0;
let mapCenter = { lat: 100, lng: 100 };
let mapZoom = 0;
const setViewCalls = [];
const nearbyCalls = [];
const layeredCalls = [];
const gisVm = {
  $store: {
    state: storeState,
    commit(mut, val) {
      if (mut === 'updateAreaInfo') storeState.areaInfo = val;
    }
  },
  toggleAreaLayer() {
    toggleCount += 1;
    // Simulate HoYoLAB asynchronously panning away to region default center
    mapCenter = { lat: 9999, lng: 9999 };
    mapZoom = -3;
  }
};
const mapObj = {
  getCenter: () => mapCenter,
  getZoom: () => mapZoom,
  setView(pos, z) {
    mapCenter = { lat: pos[0], lng: pos[1] };
    mapZoom = z;
    setViewCalls.push({ lat: pos[0], lng: pos[1], zoom: z });
  },
  panTo(pos) {
    mapCenter = { lat: pos[0], lng: pos[1] };
  },
  setMaxBounds() {},
  off() {}
};
const ctxObj = { map: mapObj, vm: gisVm };
const mockDoc = { hidden: false, querySelector: () => null, querySelectorAll: () => [] };
const harness = new Function(
  'document', 'setTimeout', 'clearTimeout', 'findMapContext', 'resolveGisVm',
  '_ensureMarkRedrawHooks', 'bindDragUnpinListeners', 'getCurrentWebMapId',
  'maybeSmartReattach', 'setAutoPanPinned', 'renderRouteBar', 'updatePlayerMarker',
  'pushNearbyPinsToServer', 'handleLayeredExploration', 'setLog', 'tr',
  harnessSrc
)(
  mockDoc, mockSetTimeout, mockClearTimeout,
  () => ctxObj, () => gisVm, () => {}, () => {}, () => 2,
  () => false, () => {}, () => {},
  (_ctx, d) => { playerLastState = { ...d, map_id: d.map_id || 2 }; },
  (lat, lng, mid, fid, opts) => { nearbyCalls.push({ lat, lng, mid, fid, force: Boolean(opts && opts.force) }); },
  (_ctx, d, z, ac) => { layeredCalls.push({ is_underground: Boolean(d.is_underground), z, ac }); },
  () => {}, (k) => k
);

// 1. Teleport Mondstadt -> Natlan on Map 2 switches areaInfo + calls toggleAreaLayer + guards drift + refreshes nearby pins
harness.handleContinuousMinimapUpdate({ map_id: 2, area_id: 11, area_name: 'Natlan', lat: 2500, lng: -4000, is_underground: false });
assert.strictEqual(storeState.areaInfo.id, 11, 'Area should switch to Natlan');
assert.strictEqual(toggleCount, 1, 'toggleAreaLayer should run once');
assert.strictEqual(mapCenter.lat, 2500, 'Immediate setView should restore player position after toggleAreaLayer');
assert.strictEqual(mapZoom, 0, 'Immediate setView should preserve pre-switch zoom');
assert.strictEqual(nearbyCalls.length, 1);
assert.strictEqual(nearbyCalls[0].force, true, 'Area switch should force immediate nearby push');

// Simulate async toggleAreaLayer drift after setView, and verify 220ms guardDrift restores player position + zoom
mapCenter = { lat: 8888, lng: 8888 };
mapZoom = -2;
runTimers(600);
assert.strictEqual(mapCenter.lat, 2500, 'guardDrift should snap camera back to player');
assert.strictEqual(mapZoom, 0, 'guardDrift should restore pre-switch zoom');

// Verify delayed forced nearby pin refreshes fire at 750ms and 1600ms
runTimers(1700);
assert.strictEqual(nearbyCalls.filter((c) => c.force).length, 3, 'Should force nearby push immediately + 750ms + 1600ms');

// 2. When user dragged map away (autoPanEnabled=false), minimap ticks MUST NOT hijack selected region
harness.setFlags({ autoPanEnabled: false });
harness.handleContinuousMinimapUpdate({ map_id: 2, area_id: 8, area_name: 'Fontaine', lat: -1000, lng: -1000, is_underground: false });
assert.strictEqual(storeState.areaInfo.id, 11, 'Unpinned map must not hijack user-selected region');
assert.strictEqual(toggleCount, 1);

// 3. Exiting stale cave mode when minimap reports surface triggers handleLayeredExploration ONCE (cooldown blocks 20 Hz spam)
harness.setFlags({ autoPanEnabled: true });
storeState.layeredExplorationInfo = { id: 99, activeFloorId: 501 };
harness.handleContinuousMinimapUpdate({ map_id: 2, area_id: 11, area_name: 'Natlan', lat: 2510, lng: -4000, is_underground: false });
harness.handleContinuousMinimapUpdate({ map_id: 2, area_id: 11, area_name: 'Natlan', lat: 2512, lng: -4000, is_underground: false });
assert.strictEqual(layeredCalls.length, 1, 'Cave->Surface exit should fire once while async quit settles');
assert.strictEqual(layeredCalls[0].is_underground, false);

// 3b. Background Tab Idle: when document.hidden is true, minimap updates do NOT pan/setView tiles
const setViewCountBeforeHidden = setViewCalls.length;
mockDoc.hidden = true;
harness.handleContinuousMinimapUpdate({ map_id: 2, area_id: 11, area_name: 'Natlan', lat: 2530, lng: -4010, is_underground: false });
assert.strictEqual(setViewCalls.length, setViewCountBeforeHidden, 'Hidden tab must skip setView tile redraws');
mockDoc.hidden = false;

// 4. Route hook v3 (URL objects, routesById cache) + page_main.js live Vue/cache route switching & retry
const routeHookSrc = fs.readFileSync(path.join(root, 'extension', 'route_hook.js'), 'utf8');
const hookCalls = [];
class MockXHR {
  constructor() { this._listeners = {}; this.status = 200; this.responseType = ''; this.responseText = ''; }
  addEventListener(ev, fn) { (this._listeners[ev] ||= []).push(fn); }
  open() {}
  send() { for (const fn of (this._listeners.load || [])) fn.call(this); }
}
const mockHookWin = {
  location: { hostname: 'act.hoyolab.com', pathname: '/ys/app/interactive-map/index.html', href: 'https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2' },
  fetch: () => Promise.resolve({ ok: false }),
  XMLHttpRequest: MockXHR,
  __ghOnHoyolabRouteApi: (u, j) => hookCalls.push({ u, j })
};
new Function('window', 'TextDecoder', routeHookSrc)(mockHookWin, TextDecoder);
assert.strictEqual(mockHookWin.__ghRouteHookVer, 3, 'route_hook.js should install hook v3');
const xhrObj = new mockHookWin.XMLHttpRequest();
xhrObj.responseText = JSON.stringify({
  retcode: 0,
  data: { path: { obj_id: 'route_alpha', name: 'Alpha Route', sections: [{ system_points: [{ id: 1, x_pos: 10, y_pos: 20 }] }] } }
});
xhrObj.open('GET', new URL('https://sg-public-api.hoyolab.com/common/map_user/ys_obc/v1/map/get_share_map_spots?share_id=alpha_share'));
xhrObj.send();
assert.strictEqual(hookCalls.length, 1, 'route_hook.js must capture XHR opened with URL object');
assert(mockHookWin.__ghRouteHookBuffer.routesById.route_alpha, 'route_hook.js must cache route by obj_id');
assert(mockHookWin.__ghRouteHookBuffer.routesById.alpha_share, 'route_hook.js must cache route by share_id');

const routeHarnessSrc = [
  'const hoyolabRouteMetaCache = new Map();',
  'const hoyolabRoutePayloadCache = new Map();',
  'const hoyolabRouteByTitleCache = new Map();',
  'const cachedMarkedIdsByMap = new Map();',
  'let activeWebRoute = null;',
  'let routeInspecting = false;',
  'let lastSyncedRouteSig = "";',
  'let userClearedRouteSig = "";',
  'let pendingRouteLoad = null;',
  'let routeLoadRetryTimer = null;',
  'let routeLoadSeq = 0;',
  extractFn('_normalizeRouteTitleKey'),
  extractFn('_extractShareIdFromUrl'),
  extractFn('_isValidHoyolabPathObj'),
  extractFn('_extractHoyolabPathObj'),
  extractFn('_computeRouteSig'),
  extractFn('_setBoundedCache'),
  extractFn('_clearPendingRouteLoad'),
  extractFn('_readRouteDetailDomHeader'),
  extractFn('_dispatchRouteLoadAttempt'),
  extractFn('handleHoyolabApiResponse'),
  extractFn('_extractOpenRouteFromVue'),
  extractFn('_lookupCachedRouteForOpenDom'),
  extractFn('tryCaptureOpenRouteFromVue'),
  extractFn('syncInitialRouteState'),
  'return { handleHoyolabApiResponse, tryCaptureOpenRouteFromVue, syncInitialRouteState, setCleared: (v) => { userClearedRouteSig = v; }, getActive: () => activeWebRoute, getPending: () => pendingRouteLoad, setActive: (r) => { activeWebRoute = r; } };'
].join('\n');

const routeReqLog = [];
let routeFailNext = false;
let currentRouteResp = { active: false };
let mockDetailEl = null;
const routeTimers = [];
let rTid = 1;
const routeSetTimeout = (fn, delay) => { const id = rTid++; routeTimers.push({ id, delay, fn, cleared: false }); return id; };
const routeClearTimeout = (id) => { const t = routeTimers.find((x) => x.id === id); if (t) t.cleared = true; };
const flushRouteTimers = async () => {
  for (const t of routeTimers.slice()) {
    if (!t.cleared) { t.cleared = true; t.fn(); }
  }
  await Promise.resolve();
  await Promise.resolve();
};
const routeDoc = {
  querySelector: (sel) => (sel === '.route-detail' ? mockDetailEl : null),
  querySelectorAll: () => []
};
const routeWin = {
  location: { href: 'https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2' }
};
let routeActiveRef = null;
const routeHarness = new Function(
  'window', 'document', 'setTimeout', 'clearTimeout', 'getCurrentWebMapId', 'findMapContext',
  '_collectMarkedPinIds', 'setAutoPanPinned', 'extRequest', 'handleRouteUpdatedEvent',
  'setLog', 'showMiniToast', 'tr',
  routeHarnessSrc
)(
  routeWin, routeDoc, routeSetTimeout, routeClearTimeout,
  () => 2, () => null, () => new Set(), () => {},
  (pathArg, opts) => {
    routeReqLog.push({ path: pathArg, method: opts.method, body: opts.body });
    if (pathArg === '/route' && opts.method === 'GET') {
      return Promise.resolve(currentRouteResp);
    }
    if (routeFailNext) {
      routeFailNext = false;
      return Promise.reject(new Error('App offline'));
    }
    const resp = { active: true, title: opts.body.title || 'Route', section_count: 1 };
    currentRouteResp = resp;
    return Promise.resolve(resp);
  },
  (res) => { routeActiveRef = res && res.active ? res : null; routeHarness.setActive(routeActiveRef); },
  () => {}, () => {}, (k) => k
);

(async () => {
  const routeA = { obj_id: 'rA', name: 'Route A', sections: [{ system_points: [{ id: 101, x_pos: 1, y_pos: 2 }] }] };
  const routeB = { obj_id: 'rB', name: 'Route B', sections: [{ system_points: [{ id: 202, x_pos: 3, y_pos: 4 }] }] };

  // 4a. First API capture succeeds and caches Route A
  assert.strictEqual(routeHarness.handleHoyolabApiResponse('https://sg-public-api.hoyolab.com/common/map_user/ys_obc/v1/map/get_share_map_spots', { data: { path: routeA } }), true);
  await Promise.resolve();
  await Promise.resolve();
  assert.strictEqual(routeActiveRef && routeActiveRef.title, 'Route A', 'Route A should load');

  // 4b. Switching to cached Route B via Vue MUST work even while activeWebRoute is active!
  mockDetailEl = {
    __vue__: { $data: { activeRouteState: { currentPath: routeB } } },
    parentElement: null,
    querySelector: () => ({ textContent: 'Route B' }),
    querySelectorAll: () => []
  };
  assert.strictEqual(routeHarness.tryCaptureOpenRouteFromVue({ silent: true }), true);
  await Promise.resolve();
  await Promise.resolve();
  assert.strictEqual(routeActiveRef && routeActiveRef.title, 'Route B', 'Vue fallback must switch active Route A -> cached Route B');

  // 4c. Manual Stop suppresses passive auto-re-sync of the same route, but force click re-loads from payload cache
  routeHarness.setCleared('m:2|id:rA|n:1|s0[101:1,2]');
  mockDetailEl = {
    __vue__: null,
    parentElement: null,
    querySelector: () => ({ textContent: 'Route A' }),
    querySelectorAll: () => []
  };
  assert.strictEqual(routeHarness.tryCaptureOpenRouteFromVue({ silent: true }), false, 'Passive scan must respect manual Stop');
  assert.strictEqual(routeHarness.tryCaptureOpenRouteFromVue({ force: true, silent: true }), true, 'Explicit click must replay cached Route A without XHR');
  await Promise.resolve();
  await Promise.resolve();
  assert.strictEqual(routeActiveRef && routeActiveRef.title, 'Route A', 'Cached Route A should reload on explicit click');

  // 4d. Transient POST /route failure retries automatically and succeeds on retry
  routeFailNext = true;
  const routeC = { obj_id: 'rC', name: 'Route C', sections: [{ system_points: [{ id: 303, x_pos: 5, y_pos: 6 }] }] };
  routeHarness.handleHoyolabApiResponse('https://sg-public-api.hoyolab.com/common/map_user/ys_obc/v1/map/get_share_map_spots', { data: { path: routeC } });
  await Promise.resolve();
  await Promise.resolve();
  assert(routeHarness.getPending(), 'Failed route POST must stay queued for retry');
  await flushRouteTimers();
  assert.strictEqual(routeActiveRef && routeActiveRef.title, 'Route C', 'Queued route POST must succeed on retry');
  assert.strictEqual(routeHarness.getPending(), null, 'Pending route queue clears after retry succeeds');

  // 4e. Recommend-list dual id/path_id + name/path_name indexing & header substring fallback
  routeHarness.handleHoyolabApiResponse('https://sg-public-api.hoyolab.com/common/map_user/ys_obc/v2/map/get_recommend_path', {
    data: {
      list: [{ id: 'rec_id_9', path_id: 'share_9', name: 'Pillar of Embla Farm', path_name: 'Embla Short', map_id: 2 }]
    }
  });
  const routeD = { obj_id: 'share_9', sections: [{ system_points: [{ id: 404, x_pos: 7, y_pos: 8 }] }] };
  routeHarness.handleHoyolabApiResponse('https://sg-public-api.hoyolab.com/common/map_user/ys_obc/v2/map/spot_kind/get_share_map_spots', { data: { path: routeD } });
  await Promise.resolve();
  await Promise.resolve();
  mockDetailEl = {
    __vue__: null,
    parentElement: null,
    querySelector: () => ({ textContent: 'Pillar of Embla Farm  (12 pins)' }),
    querySelectorAll: () => []
  };
  assert.strictEqual(routeHarness.tryCaptureOpenRouteFromVue({ force: true, silent: true }), true, 'Substring title fallback must match cached route');

  // 4f. Vue 3 RefImpl (`_value`) and JS Map state extraction
  const routeE = { obj_id: 'rE', name: 'Vue3 Ref Route', sections: [{ system_points: [{ id: 505, x_pos: 9, y_pos: 10 }] }] };
  const routeMap = new Map([['active', routeE]]);
  mockDetailEl = {
    __vueParentComponent: {
      setupState: { activeRouteRef: { __v_isRef: true, _value: routeMap } }
    },
    parentElement: null,
    querySelector: () => ({ textContent: 'Vue3 Ref Route' }),
    querySelectorAll: () => []
  };
  assert.strictEqual(routeHarness.tryCaptureOpenRouteFromVue({ silent: true }), true, 'Vue 3 RefImpl + Map extraction must capture open route');
  await Promise.resolve();
  await Promise.resolve();
  assert.strictEqual(routeActiveRef && routeActiveRef.title, 'Vue3 Ref Route', 'Vue 3 RefImpl route should load');

  // 5. Multi-provider registry + piecewise coordinate transform round-trips
  const Reg = require(path.join(root, 'extension', 'providers_registry.js'));
  assert.strictEqual(Reg.detectProviderFromUrl('https://act.hoyolab.com/ys/app/interactive-map/index.html'), 'hoyolab');
  assert.strictEqual(Reg.detectProviderFromUrl('https://act.mihoyo.com/ys/app/interactive-map/index.html'), 'miyoushe');
  assert.strictEqual(Reg.detectProviderFromUrl('https://v3.yuanshen.site/#/'), 'kongying');
  assert.strictEqual(Reg.detectProviderFromUrl('https://genshin-impact-map.appsample.com/enkanomiya/'), 'appsample');
  assert.strictEqual(Reg.detectProviderFromUrl('https://example.com/'), null);
  assert(Reg.getPrivacyMaskCss('miyoushe').includes('.mhy-user'), 'diagnostic screenshots must hide the Miyoushe account');
  assert(Reg.getPrivacyMaskCss('appsample').includes('opacity: 0'));
  assert(Reg.getPrivacyMaskCss('kongying').includes('opacity: 0'));

  const CT = require(path.join(root, 'extension', 'coord_transform.js'));
  assert(CT, 'Missing GHCoordTransform');
  // Kongying swapped lat/lng axes round-trip
  const kyTf = CT.getTransform('kongying', 2);
  assert.strictEqual(kyTf.swap_lat_lng, true);
  const kyLl = CT.canonicalToLeaflet(kyTf, -1200, 900);
  const kyBack = CT.leafletToCanonical(kyTf, kyLl[0], kyLl[1]);
  assert(Math.hypot(kyBack.lat - (-1200), kyBack.lng - 900) < 1e-4, 'Kongying round-trip failed');
  // AppSample piecewise Map 2 (Mainland + shifted Inazuma + shifted Easybreeze) & all 6 sub-maps
  const appMap2 = CT.getTransform('appsample', 2);
  assert.strictEqual(appMap2.zones.length, 2, 'AppSample Map 2 must declare 2 shifted zones');
  // Verify shifted Inazuma (lat=5500, lng=1500) uses zone_0 (not base)
  const inazumaLl = CT.canonicalToLeaflet(appMap2, 5500, 1500);
  const inazumaBaseX = appMap2.base.ax * 1500 + appMap2.base.bx;
  assert(Math.abs(inazumaLl[1] - inazumaBaseX) > 0.15, 'Inazuma must apply shifted zone affine');
  // Verify shifted Easybreeze (lat=1500, lng=-15000) uses zone_1 (not base)
  const easyLl = CT.canonicalToLeaflet(appMap2, 1500, -15000);
  const easyBaseX = appMap2.base.ax * -15000 + appMap2.base.bx;
  assert(Math.abs(easyLl[1] - easyBaseX) > 0.15, 'Easybreeze must apply shifted zone affine');
  for (const [lat, lng] of [[-1200, 900], [5500, 1500], [1500, -15000]]) {
    const ll = CT.canonicalToLeaflet(appMap2, lat, lng);
    const back = CT.leafletToCanonical(appMap2, ll[0], ll[1]);
    assert(Math.hypot(back.lat - lat, back.lng - lng) < 1e-3, `AppSample Map 2 round-trip failed for (${lat},${lng})`);
  }
  for (const subId of [7, 9, 34, 36, 37, 40]) {
    const stf = CT.getTransform('appsample', subId);
    assert(stf, `Missing AppSample sub-map transform for ${subId}`);
    const ll = CT.canonicalToLeaflet(stf, -200, 300);
    const back = CT.leafletToCanonical(stf, ll[0], ll[1]);
    assert(Math.hypot(back.lat - (-200), back.lng - 300) < 1e-3, `AppSample sub-map ${subId} round-trip failed`);
  }

  // 6. Weak-PC HoYoLAB mark-override TTL preservation + coalesced force-refresh queue
  const markSyncSrc = [
    "const MAP_API_BASE = 'https://sg-public-api.hoyolab.com/common/map_user/ys_obc';",
    'const cachedMarkedIdsByMap = new Map();',
    'const lastMarkedFetchOkByMap = new Map();',
    'let localSyncCtrl = null;',
    'const cachedMarkedFetchedAt = new Map();',
    'const markedFetchInFlight = new Map();',
    'const markedRefreshQueued = new Set();',
    'const recentMarkOverrideByMap = new Map();',
    'let playerLastState = null;',
    extractFn('_setLocalMarkOverride'),
    extractFn('_getLocalMarkOverride'),
    extractFn('_applyLocalOverridesToSet'),
    extractFn('_extractMarkedIdsFromEnvelope'),
    extractFn('_isSuccessfulMarkedEnvelope'),
    extractFn('_refreshMarkedPinIds'),
    'return { _setLocalMarkOverride, _getLocalMarkOverride, _applyLocalOverridesToSet, _refreshMarkedPinIds, recentMarkOverrideByMap, cachedMarkedIdsByMap };'
  ].join('\n');

  let fetchCallCount = 0;
  let releaseFirstFetch = null;
  const mockResponses = [
    new Promise((res) => { releaseFirstFetch = res; }),
    Promise.resolve({ retcode: 0, data: { list: [{ point_id: 72253 }] } })
  ];
  const markHarness = new Function(
    'getCurrentWebMapId', '_ghHoyolabApiLang', '_fetchHoyolabOriginJson', 'pushNearbyPinsToServer',
    markSyncSrc
  )(
    () => 2,
    () => 'en-us',
    () => {
      const idx = fetchCallCount++;
      return mockResponses[idx] || Promise.resolve({ retcode: 0, data: { list: [{ point_id: 72253 }] } });
    },
    () => {}
  );

  // 6a. Shorter same-direction override (4000ms) must NOT shorten an active 15000ms override,
  // while flipping to unmarked (false) must override immediately.
  markHarness._setLocalMarkOverride(2, '9001', true, 15000);
  const longUntil = markHarness.recentMarkOverrideByMap.get(2).get('9001').until;
  markHarness._setLocalMarkOverride(2, '9001', true, 4000);
  assert.strictEqual(markHarness.recentMarkOverrideByMap.get(2).get('9001').until, longUntil, 'Shorter same-direction TTL must preserve longer Alt+F override');
  assert.strictEqual(markHarness._getLocalMarkOverride(2, '9001'), true);
  markHarness._setLocalMarkOverride(2, '9001', false, 4000);
  assert.strictEqual(markHarness._getLocalMarkOverride(2, '9001'), false, 'Explicit unmark override must flip immediately');

  // 6b. Forced _refreshMarkedPinIds(2, true) while an older fetch is in flight must queue a follow-up fetch
  const staleFetch = markHarness._refreshMarkedPinIds(2, false);
  const passiveDup = markHarness._refreshMarkedPinIds(2, false);
  assert.strictEqual(passiveDup, staleFetch, 'Non-forced refresh should coalesce onto inflight fetch');
  const queuedForce = markHarness._refreshMarkedPinIds(2, true);
  assert.notStrictEqual(queuedForce, staleFetch, 'Forced refresh must return queued follow-up promise when fetch is inflight');
  releaseFirstFetch({ retcode: 0, data: { list: [] } });
  const finalSet = await queuedForce;
  assert.strictEqual(fetchCallCount, 2, 'Queued forced refresh must perform second fetch after inflight completes');
  assert(finalSet.has('72253'), 'Queued forced refresh must yield post-mark pin ID from fresh server fetch');

  // 6c. Static contract: stalePopupBlocked & direct API fallback present inside handleNavMarkPin
  const handleStart = pageSrc.indexOf('async function handleNavMarkPin(');
  assert(handleStart >= 0, 'Missing handleNavMarkPin in page_main.js');
  const handleSlice = pageSrc.slice(handleStart, handleStart + 9000);
  assert(handleSlice.includes('stalePopupBlocked') && handleSlice.includes('_handleDirectHoyolabApiMark'), 'handleNavMarkPin must guard stale popups and fall back to _handleDirectHoyolabApiMark');

  // 7. Post-update reconnect timeout & /status reconciliation in background.js
  const bgSrc = fs.readFileSync(path.join(root, 'extension', 'background.js'), 'utf8');
  const extractTopFn = (src, name) => {
    const re = new RegExp(`function ${name}\\([\\s\\S]*?\\n\\}`);
    const hit = src.match(re);
    assert(hit, `Missing top-level function ${name} in background.js`);
    return hit[0];
  };
  const updHarnessSrc = [
    'const POST_UPDATE_RECONNECT_TIMEOUT_MS = 65000;',
    'let connected = false;',
    'let lastStatus = null;',
    'let lastUpdateState = null;',
    'let postUpdateReconnectTimer = null;',
    'let postUpdateReconnectUntil = 0;',
    extractTopFn(bgSrc, 'stopPostUpdateReconnectWatch'),
    extractTopFn(bgSrc, 'markPostUpdateInstallTimedOut'),
    extractTopFn(bgSrc, 'reconcileUpdateStateFromStatus'),
    extractTopFn(bgSrc, 'startPostUpdateReconnectWatch'),
    extractTopFn(bgSrc, 'applyAppUpdateSnapshot'),
    'return { applyAppUpdateSnapshot, reconcileUpdateStateFromStatus, getState: () => ({ lastUpdateState, lastStatus, hasTimer: Boolean(postUpdateReconnectTimer) }) };'
  ].join('\n');

  let mockNow = 1000;
  let intervalCb = null;
  let nextIntervalId = 1;
  let refreshCalls = 0;
  const updHarness = new Function(
    'Date', 'setInterval', 'clearInterval', 'refreshStatusQuietly', 'maybeAutoReloadForAppUpgrade',
    updHarnessSrc
  )(
    { now: () => mockNow },
    (fn) => { intervalCb = fn; return nextIntervalId++; },
    () => { intervalCb = null; },
    async () => { refreshCalls += 1; return { ok: false }; },
    () => {}
  );

  // 7a. Timeout transitions installing -> install_timeout when offline
  updHarness.applyAppUpdateSnapshot({ phase: 'installing', latest_version: '1.2.0' });
  assert.strictEqual(updHarness.getState().lastUpdateState.phase, 'installing');
  assert.strictEqual(updHarness.getState().hasTimer, true);
  assert(typeof intervalCb === 'function', 'Reconnect interval must be registered');
  await intervalCb();
  assert.strictEqual(refreshCalls, 1);
  assert.strictEqual(updHarness.getState().lastUpdateState.phase, 'installing', 'Before deadline must remain installing');
  mockNow += 66000;
  await intervalCb();
  assert.strictEqual(updHarness.getState().lastUpdateState.phase, 'install_timeout', 'After deadline offline must transition to install_timeout');
  assert.strictEqual(updHarness.getState().hasTimer, false, 'Reconnect timer must stop on install_timeout');

  // 7b. Coming back online via /status reconciles install_timeout & installing cleanly
  updHarness.reconcileUpdateStateFromStatus({
    version: '1.2.0',
    app_update: { phase: 'idle', just_updated_from: '1.0.0', has_update: false }
  });
  assert.strictEqual(updHarness.getState().lastUpdateState.phase, 'idle');
  assert.strictEqual(updHarness.getState().lastUpdateState.just_updated_from, '1.0.0');

  updHarness.applyAppUpdateSnapshot({ phase: 'installing', latest_version: '1.2.0' });
  assert.strictEqual(updHarness.getState().lastUpdateState.phase, 'installing');
  updHarness.reconcileUpdateStateFromStatus({ version: '1.0.0', app_update: { phase: 'ready_to_install', has_update: true, latest_version: '1.2.0' } });
  assert.strictEqual(updHarness.getState().lastUpdateState.phase, 'ready_to_install');
  assert.strictEqual(updHarness.getState().hasTimer, false);

  // 8. local_sync_bridge.js pure helpers + background.js /local_sync route guard checks
  const LS = require(path.join(root, 'extension', 'local_sync_bridge.js'));
  const h1 = await LS.hashAccountId('hoyolab', '123456789');
  const h2 = await LS.hashAccountId('hoyolab', '123456789');
  const h3 = await LS.hashAccountId('appsample', '123456789');
  assert(/^hoyolab:[0-9a-f]{16}$/.test(h1), `Bad hoyolab hash: ${h1}`);
  assert.strictEqual(h1, h2);
  assert.notStrictEqual(h1, h3);
  assert(/^appsample:[0-9a-f]{16}$/.test(h3), `Bad appsample hash: ${h3}`);
  assert.strictEqual(await LS.hashAccountId('kongying', 'anything'), 'local');
  assert.strictEqual(await LS.hashAccountId('hoyolab', ''), null);
  assert.strictEqual(LS.extractHoyolabRawAccountCookie('foo=1; ltuid_v2=998877; bar=2'), '998877');
  assert.strictEqual(LS.extractHoyolabRawAccountCookie('foo=1; account_id=5566; bar=2'), '5566');
  assert.strictEqual(LS.extractHoyolabRawAccountCookie('foo=1; bar=2'), '');
  assert.strictEqual(await LS.readHoyolabAccountHash('ltuid_v2=998877'), await LS.hashAccountId('hoyolab', '998877'));
  const mhyHash = await LS.readHoyolabAccountHash('ltuid_v2=998877', 'miyoushe');
  assert(/^miyoushe:[0-9a-f]{16}$/.test(mhyHash), `Bad miyoushe hash: ${mhyHash}`);
  assert.notStrictEqual(mhyHash, await LS.readHoyolabAccountHash('ltuid_v2=998877', 'hoyolab'));
  assert.strictEqual(LS.normalizeProviderPinId('hoyolab', '12345'), '12345');
  assert.strictEqual(LS.normalizeProviderPinId('miyoushe', '107596'), '107596');
  assert.strictEqual(LS.normalizeProviderPinId('miyoushe', 'hoyolab:107596'), null);
  assert.strictEqual(LS.normalizeProviderPinId('hoyolab', 'appsample:12345'), null);
  assert.strictEqual(LS.normalizeProviderPinId('hoyolab', '-5'), null);
  assert.strictEqual(LS.normalizeProviderPinId('kongying', '777'), 'kongying:777');
  assert.strictEqual(LS.normalizeProviderPinId('kongying', 'kongying:777'), 'kongying:777');
  assert.strictEqual(LS.normalizeProviderPinId('appsample', 'abc123'), 'appsample:abc123');
  assert.strictEqual(LS.stripProviderPrefix('kongying', 'kongying:777'), '777');
  assert.strictEqual(LS.stripProviderPrefix('appsample', 'appsample:abc123'), 'abc123');
  const sigA = LS.computeSnapshotSignature('hoyolab', h1, 2, ['10', '20'], [5, 17]);
  const sigB = LS.computeSnapshotSignature('hoyolab', h1, 2, ['20', '10'], [17, 5]);
  const sigC = LS.computeSnapshotSignature('hoyolab', h1, 2, ['10', '20'], [5]);
  assert.strictEqual(sigA, sigB, 'Snapshot signature must be order-independent');
  assert.notStrictEqual(sigA, sigC, 'Snapshot signature must reflect active label changes');
  const bgLocalSyncSrc = fs.readFileSync(path.join(root, 'extension', 'background.js'), 'utf8');
  assert(bgLocalSyncSrc.includes("'/local_sync': Object.freeze(['GET', 'POST'])"), 'background.js must allow GET/POST /local_sync');
  assert(bgLocalSyncSrc.includes('MAP_TAB_ALLOWED_LOCAL_SYNC_ACTIONS'), 'background.js must restrict /local_sync actions for map tabs');
  assert(bgLocalSyncSrc.includes("if (path === '/local_sync') cloned.provider = authProvider;"), 'background.js must stamp authoritative provider on /local_sync');
  assert(bgLocalSyncSrc.includes("'local_sync_bridge.js'"), 'background.js reinjectOpenMapTabs must include local_sync_bridge.js');
  const cbLocalSyncSrc = fs.readFileSync(path.join(root, 'extension', 'content_bridge.js'), 'utf8');
  assert(cbLocalSyncSrc.includes("'/local_sync': Object.freeze(['GET', 'POST'])"), 'content_bridge.js must allow GET/POST /local_sync');
  assert(cbLocalSyncSrc.includes('MAP_TAB_ALLOWED_LOCAL_SYNC_ACTIONS'), 'content_bridge.js must restrict /local_sync actions for map tabs');
  const unwrapCtrl = LS.createController({
    provider: 'hoyolab',
    displayName: 'HoYoLAB',
    requestLocalSync: async () => ({ ok: true, flush_decision: { kind: 'nothing_to_flush' } }),
    getAuthContext: async () => ({ loggedIn: true, accountHash: h1 }),
    getSnapshot: async () => ({ mapId: 2, markedIds: ['10'], loggedIn: true }),
    applyFlushBatch: async () => ({ ackedOpIds: [], failedOps: [] }),
    revertBatch: async () => true,
    onAfterCloudWrite: async () => {}
  });
  await unwrapCtrl.syncSnapshot({ force: true });
  assert.strictEqual(
    unwrapCtrl.getState().lastDecision && unwrapCtrl.getState().lastDecision.kind,
    'nothing_to_flush',
    'callLocalSync must wrap unwrapped { ok: true, ... } bodies lacking status/data envelope'
  );
  unwrapCtrl.destroy();

  console.log('NODE_RUNTIME_OK');
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
"""
    res = subprocess.run(
        [node_bin, "-", PROJECT_ROOT],
        input=node_script,
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=False,
    )
    assert res.returncode == 0 and "NODE_RUNTIME_OK" in res.stdout, (
        f"Node runtime verification failed:\nSTDOUT:\n{res.stdout}\nSTDERR:\n{res.stderr}"
    )

    print(f"  [OK] node --check ({len(js_files)} JS files) + Node runtime checks (i18n.js & unwrapAngle) passed")


def main() -> None:
    print("[Track 1C Verification] Running bilingual i18n + Extension v5 checks...")
    verify_desktop_i18n()
    verify_extension_i18n_and_manifest()
    verify_page_main_v5_upgrades()
    verify_js_with_node()
    print("ALL TRACK 1C I18N & EXTENSION V5 CHECKS PASSED!")


if __name__ == "__main__":
    main()
