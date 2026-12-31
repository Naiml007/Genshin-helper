#!/usr/bin/env python3
"""Guard: every user-facing surface is listed in `tests/feature_coverage.json`, with honest tests.

The surfaces are read from the code, so a new feature cannot be forgotten: `hotkey:`, `callback:`,
`route:`, `lan:`, `tray:`, `popup:`, `routes:`, `importer:`, `web:`, `phone:`, `extcmd:`, `event:`
and `overlay:` (the windows drawn over the game). Only `play:`, the things the app follows in the
game, is a fixed list.

Each surface is `{"tests": [...], "level": "e2e"|"part"|"none", "hand_checks": [...]}` (with optional
`"unreachable": {"kind": "no_sender"|"dev_flag_only", "reason": "...", ...}` for surfaces a player
cannot reach at all, checked against the code so real buttons cannot be hidden behind it):

* `e2e`  a test drives it through the running app or the real extension page as a user would and
  checks what the user would see.
* `part` only logic, unit or route-level tests.
* `none` nothing; such an entry needs a hand check.

A test is `journey:<id>`, `blackbox:<test_function>`, `rust:<crate>::<test_fn>`,
`node:<tests/file.mjs>` or `scenario:<tests/scenarios/file.json>`. Journeys (`tests/player/journeys/
*.mjs`, exporting `id` and `covers`) raise the surfaces they cover to `e2e` without editing the JSON.

`hand_checks` names what only a person can see. Each is described once, in Vietnamese, at the top of
the file: `{"do": <what to try>, "when_changed": [<glob>, ...]}`. One with `"until_tested": true`
stands for a missing test and goes away for a surface as soon as a journey covers it.

Usage: python scripts/check_feature_coverage.py [--repo <root>]     check (exit 0 pass, 1 fail)
       ... --report                                                 everything below e2e
       ... --hand-list --base <ref>                                 hand checks for this change
       ... --self-test                                              prove each failure is caught
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from html.parser import HTMLParser
from pathlib import Path

COVERAGE_FILE = "tests/feature_coverage.json"
JOURNEY_DIR = "tests/player/journeys"
LEVELS = ("e2e", "part", "none")
TYPES = ("hotkey", "callback", "route", "lan", "tray", "popup", "routes", "importer", "web", "phone",
         "extcmd", "event", "overlay", "worldmap", "play")
HTML_PAGES = ("popup", "routes", "importer")
UNREACHABLE_TYPES = {
    "no_sender": {"extcmd", "event"},
    "dev_flag_only": {"tray"},
}
APP_MAIN = "rust/crates/gh-app/src/app_main.rs"
_JS_TOKEN_RE = re.compile(r""""(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`|//[^\n]*|/\*[\s\S]*?\*/""")
CONTROL_ROLES = {"button", "switch", "tab", "slider"}
TRANSPORT_EVENTS = {"HEARTBEAT", "BATCH"}  # poll envelopes, not something a user sees

PLAY = ["play:walk", "play:teleport", "play:cave", "play:submap", "play:open_map"]

SYNC_SERVER = "rust/crates/gh-net/src/sync_server.rs"
LAN_SERVER = "rust/crates/gh-net/src/lan_companion.rs"
LAN_UI = "rust/crates/gh-net/src/lan_companion_ui.html"
TRAITS = "rust/crates/gh-core/src/traits.rs"
TRAY = "rust/crates/gh-win32/src/tray.rs"
HOTKEY = "rust/crates/gh-win32/src/hotkey.rs"
BACKGROUND = "extension/background.js"
PAGE_MAIN = "extension/page_main.js"
PROVIDER_RUNTIME = "extension/provider_runtime.js"
HUD_DIR = "rust/crates/gh-hud/src"
WORLD_MAP_LAYOUT = "rust/crates/gh-hud/src/world_map/layout.rs"
WORLD_MAP_DECORATION_TARGETS = {"CanvasEmpty", "PanelBlocker"}


class ExtractError(Exception):
    """A source pattern no longer matches, so the surface list cannot be trusted."""


def read(root: Path, rel: str) -> str:
    try:
        return (root / rel).read_text(encoding="utf-8", errors="replace")
    except OSError as exc:
        raise ExtractError(f"cannot read {rel}: {exc}") from None


def block(text: str, pattern: str, where: str) -> str:
    """Body of the `{...}` or `[...]` block that `pattern` (ending on the bracket) opens."""
    match = re.search(pattern, text)
    if not match:
        raise ExtractError(f"{where}: pattern /{pattern}/ no longer matches")
    start = match.end() - 1
    opening, closing = text[start], {"{": "}", "[": "]"}[text[start]]
    depth = 0
    for i in range(start, len(text)):
        if text[i] == opening:
            depth += 1
        elif text[i] == closing:
            depth -= 1
            if depth == 0:
                return text[start + 1:i]
    raise ExtractError(f"{where}: unterminated block after /{pattern}/")


def found(names: list[str], what: str, where: str) -> list[str]:
    if not names:
        raise ExtractError(f"{where}: no {what} found; the source pattern no longer matches")
    return names


# --- surface extraction ----------------------------------------------------------------------

def hotkeys(root: Path) -> list[str]:
    text = read(root, SYNC_SERVER)
    head = re.search(r"const HOTKEY_ACTIONS: \[&str; (\d+)\] = \[", text)
    if not head:
        raise ExtractError(f"{SYNC_SERVER}: HOTKEY_ACTIONS array no longer matches")
    names = re.findall(r'"([a-z0-9_]+)"', block(text, r"const HOTKEY_ACTIONS: \[&str; \d+\] = \[", SYNC_SERVER))
    if len(names) != int(head.group(1)) or not names:
        raise ExtractError(f"{SYNC_SERVER}: HOTKEY_ACTIONS declares {head.group(1)} actions, read {len(names)}")
    if '"edit_mode_cancel"' not in read(root, HOTKEY):
        raise ExtractError(f"{HOTKEY}: edit_mode_cancel no longer exists")
    return [f"hotkey:{n}" for n in names + ["edit_mode_cancel"]]


def callbacks(root: Path) -> list[str]:
    body = block(read(root, TRAITS), r"trait ServerCallbacks[^{]*\{", TRAITS)
    names = re.findall(r"^\s*(?:async\s+)?fn\s+(\w+)", body, re.M)
    return [f"callback:{n}" for n in found(names, "callbacks", TRAITS)]


def route_methods(text: str) -> dict[str, list[str]]:
    """Path -> HTTP methods, from the three route classes of the sync server."""
    methods: dict[str, list[str]] = {}
    for fn, verbs in (("is_mutating_route", ["POST"]), ("is_read_only_route", ["GET"]),
                      ("is_dual_method_route", ["GET", "POST"])):
        body = block(text, rf"fn {fn}\(path: &str\) -> bool \{{", SYNC_SERVER)
        for path in found(re.findall(r'"(/[^"]*)"', body), "paths", f"{SYNC_SERVER} {fn}"):
            methods[path] = verbs
    return methods


def routes(root: Path) -> list[str]:
    text = read(root, SYNC_SERVER)
    router = block(text, r"fn build_router\([^{]*\{", SYNC_SERVER)
    paths = found(re.findall(r'\.route\(\s*"([^"]+)"', router), "routes", SYNC_SERVER)
    methods = route_methods(text)
    missing = [p for p in paths if p not in methods]
    if missing:
        raise ExtractError(f"{SYNC_SERVER}: routes in no is_*_route list, method unknown: {', '.join(missing)}")
    return [f"route:{m} {p}" for p in paths for m in methods[p]]


def lan_routes(root: Path) -> list[str]:
    router = block(read(root, LAN_SERVER), r"fn build_router\([^{]*\{", LAN_SERVER)
    total = len(re.findall(r"\.route\(", router))
    pairs = re.findall(r'\.route\(\s*"([^"]+)",\s*(get|post|put|delete)\(', router)
    if not pairs or len(pairs) != total:
        raise ExtractError(f"{LAN_SERVER}: read {len(pairs)} of {total} routes; the pattern no longer matches")
    return [f"lan:{verb.upper()} {path}" for path, verb in pairs]


def tray(root: Path) -> list[str]:
    body = block(read(root, TRAY), r"pub struct TrayCallbacks \{", TRAY)
    return [f"tray:{n}" for n in found(re.findall(r"^\s*pub (\w+):", body, re.M), "fields", TRAY)]


class Controls(HTMLParser):
    def __init__(self) -> None:
        super().__init__()
        self.ids: list[str] = []

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        a = dict(attrs)
        if a.get("id") and (tag in ("button", "input", "select", "textarea") or a.get("role") in CONTROL_ROLES):
            self.ids.append(a["id"])


def controls(root: Path, page: str) -> list[str]:
    rel = f"extension/{page}.html"
    parser = Controls()
    parser.feed(read(root, rel))
    return [f"{page}:{i}" for i in found(parser.ids, "controls with an id", rel)]


def phone_controls(root: Path) -> list[str]:
    parser = Controls()
    parser.feed(read(root, LAN_UI))
    return [f"phone:{i}" for i in found(parser.ids, "controls with an id", LAN_UI)]


def web_controls(root: Path) -> list[str]:
    create = re.compile(r"\b(\w+)\s*=\s*document\.createElement(?:NS)?\(\s*([^)]*)\)")
    control = re.compile(r"""['"](?:button|input|select|textarea)['"]""")
    attr = r"""['"]([\w -]+)['"]"""
    mk = re.compile(r"""mkEl\(\s*['"](?:button|input|select|textarea)['"]\s*,[^{}]*\{([^}]+)\}""")
    names: set[str] = set()
    for rel in (PAGE_MAIN, PROVIDER_RUNTIME):
        text = read(root, rel)
        for props in found(mk.findall(text), "mkEl controls", rel):
            key = re.search(r"\bid:\s*" + attr, props) or re.search(r"\bclassName:\s*" + attr, props)
            if not key:
                raise ExtractError(f"{rel}: unrecognized mkEl control properties {props}")
            names.add(key[1].split()[0])

        # Include clickable labels, section rows and SVG hit targets as well as native controls.
        svg_targets = set()
        for bind in re.finditer(r"bindOverviewEvents\((\w+),", text):
            decl = rf"\b{bind[1]}\s*=\s*document\.createElementNS\("
            matches = list(re.finditer(decl, text[:bind.start()]))
            if not matches:
                raise ExtractError(f"{rel}: missing SVG control for {bind[1]}")
            svg_targets.add(matches[-1].start())
        has_overview_map_hit = bool(re.search(r"\brenderedOverviewHits\.push\(", text))
        elements = list(create.finditer(text))
        created = []
        for i, m in enumerate(elements):
            var = re.escape(m[1])
            end = elements[i + 1].start() if i + 1 < len(elements) else len(text)
            setup = text[m.end():end]
            is_map_svg_hit = has_overview_map_hit and bool(
                re.search(r"""['"]gh-route-(?:overview-hit|sec-badge)""", setup)
            )
            if not control.search(m[2]) and m.start() not in svg_targets and not is_map_svg_hit:
                click = rf"""\b{var}\.addEventListener\(['"]click['"]"""
                # A section row has role=option and installs its click listener after its children.
                if not re.search(click, setup) and not re.search(rf"""{var}\.setAttribute\(['"]role['"],\s*['"]option['"]""", setup):
                    continue
            key = re.search(rf"\b{var}\.id\s*=\s*" + attr, setup)
            if key:
                created.append(key[1])
                continue
            cls = re.search(rf"""\b{var}\.(?:className\s*=|setAttribute\(['"]class['"],)\s*""" + attr, setup)
            if cls:
                stable = [c for c in cls[1].split() if c.startswith("gh-") and c != "gh-root"]
                if stable:
                    created.append(stable[-1])
        names.update(found(created, "createElement controls", rel))
    return [f"web:{n}" for n in sorted(names)]


def extension_commands(root: Path) -> list[str]:
    names: set[str] = set()
    for path in (root / "extension").glob("*.js"):
        names |= set(re.findall(r"\bGH_CMD_[A-Z_]*[A-Z]\b", path.read_text(encoding="utf-8", errors="replace")))
    return [f"extcmd:{n}" for n in found(sorted(names), "GH_CMD_* messages", "extension/*.js")]


def server_events(root: Path) -> list[str]:
    text = read(root, BACKGROUND)
    forwarded = found(
        re.findall(r"'([A-Z_]+)'", block(text, r"MAP_TAB_FORWARDED_EVENTS = new Set\(\[", BACKGROUND)),
        "forwarded events", BACKGROUND)
    handled = found(re.findall(r"\bdata\.type === '([A-Z_]+)'", text), "data.type handlers", BACKGROUND)
    names = {n for n in forwarded + handled if not n.startswith("GH_CMD_")} - TRANSPORT_EVENTS
    return [f"event:{n}" for n in sorted(names)]


def overlays(root: Path) -> list[str]:
    names: list[str] = []
    for path in sorted((root / HUD_DIR).rglob("*.rs")):
        if path.stem in ("layered", "layered_linux"):  # the shared window host and its own tests
            continue
        text = path.read_text(encoding="utf-8", errors="replace")
        names += re.findall(r'class_prefix: "(\w+)"', text)
        names += re.findall(r'const VIRTUAL_WM_NAME:\s*&str\s*=\s*"(\w+)"', text)
    return [f"overlay:{n}" for n in found(names, "overlay windows", HUD_DIR)]


def worldmap_controls(root: Path) -> list[str]:
    body = block(read(root, WORLD_MAP_LAYOUT), r"pub enum WorldMapHitTarget\s*\{", WORLD_MAP_LAYOUT)
    names: list[str] = []
    depth = 0
    for raw_line in body.splitlines():
        line = re.sub(r"//.*", "", raw_line).strip()
        if not line:
            continue
        if depth == 0:
            m = re.match(r"^([A-Z][A-Za-z0-9_]*)\b", line)
            if m and m.group(1) not in WORLD_MAP_DECORATION_TARGETS:
                names.append(m.group(1))
        depth += line.count("{") + line.count("(") - line.count("}") - line.count(")")
    return [f"worldmap:{n}" for n in found(names, "WorldMapHitTarget variants", WORLD_MAP_LAYOUT)]


def extract_surfaces(root: Path) -> list[str]:
    out = hotkeys(root) + callbacks(root) + routes(root) + lan_routes(root) + tray(root)
    for page in HTML_PAGES:
        out += controls(root, page)
    return (out + web_controls(root) + phone_controls(root) + extension_commands(root)
            + server_events(root) + overlays(root) + worldmap_controls(root) + PLAY)


# --- tests in the tree -----------------------------------------------------------------------

def journeys(root: Path) -> dict[str, tuple[str, list[str]]]:
    """Journey id -> (file, covered surfaces). No directory or no file is fine."""
    out: dict[str, tuple[str, list[str]]] = {}
    for path in sorted((root / JOURNEY_DIR).glob("*.mjs")):
        rel = path.relative_to(root).as_posix()
        text = path.read_text(encoding="utf-8")
        jid = re.search(r"""^export const id\s*=\s*(['"`])([^'"`]+)\1""", text, re.M)
        covers = re.search(r"^export const covers\s*=\s*\[", text, re.M)
        if not jid or not covers:
            raise ExtractError(f"{rel}: needs `export const id = '...'` and `export const covers = [...]`")
        body = block(text, r"(?m)^export const covers\s*=\s*\[", rel)
        body = re.sub(r"//[^\n]*|/\*.*?\*/", "", body, flags=re.S)
        items = [m.group(2) for m in re.finditer(r"""(['"`])(.*?)\1""", body)]
        if re.sub(r"""(['"`]).*?\1|[\s,]""", "", body) or not items:
            raise ExtractError(f"{rel}: `covers` must be a plain, non-empty list of surface ids")
        if jid.group(2) in out:
            raise ExtractError(f"{rel}: journey id {jid.group(2)!r} is already used by {out[jid.group(2)][0]}")
        out[jid.group(2)] = (rel, items)
    return out


def test_index(root: Path) -> set[str]:
    """Every `blackbox:`, `rust:`, `node:` and `scenario:` reference that exists."""
    refs: set[str] = set()
    for path in [root / "tests" / "test_blackbox_contracts.py", *(root / "tests" / "blackbox_contracts").glob("*.py")]:
        if path.exists():
            refs |= {f"blackbox:{n}" for n in re.findall(r"^\s*def (test_\w+)\(", path.read_text(encoding="utf-8"), re.M)}
    rust_test = re.compile(
        r"#\[(?:tokio::)?test\b[^\]]*\](?:\s*(?:#\[[^\]]*\]|//[^\n]*))*\s*(?:pub\s+)?(?:async\s+)?fn\s+(\w+)")
    crates = root / "rust" / "crates"
    for path in crates.rglob("*.rs"):
        parts = path.relative_to(crates).parts
        if "target" not in parts:
            refs |= {f"rust:{parts[0]}::{n}" for n in rust_test.findall(path.read_text(encoding="utf-8", errors="replace"))}
    refs |= {f"node:{p.relative_to(root).as_posix()}" for p in (root / "tests").rglob("*.mjs")}
    refs |= {f"scenario:{p.relative_to(root).as_posix()}" for p in (root / "tests" / "scenarios").glob("*.json")}
    return refs


def git_lines(root: Path, *args: str) -> list[str]:
    proc = subprocess.run(["git", "-C", str(root), *args], capture_output=True)
    if proc.returncode != 0:
        raise ExtractError(f"git {' '.join(args)} failed: {proc.stderr.decode('utf-8', 'replace').strip()}")
    return [p for p in proc.stdout.decode("utf-8", "replace").split("\0") if p]


def glob_regex(glob: str) -> re.Pattern[str]:
    """`**` crosses directories, `*` and `?` do not."""
    tokens = {"**/": "(?:.*/)?", "**": ".*", "*": "[^/]*", "?": "[^/]"}
    parts = re.split(r"(\*\*/|\*\*|\*|\?)", glob)
    return re.compile("".join(tokens.get(p, re.escape(p)) for p in parts) + r"\Z")


# --- the check -------------------------------------------------------------------------------

@dataclass
class Entry:
    surface: str
    level: str  # effective level, journeys included
    tests: list[str]
    hand_checks: list[str]
    unreachable: dict | None = None


def _strip_js_comments(text: str) -> str:
    return _JS_TOKEN_RE.sub(lambda m: " " if m.group(0).startswith("//") or m.group(0).startswith("/*") else m.group(0), text)


def _strip_html_script_comments(text: str) -> str:
    return re.sub(
        r"(<script\b[^>]*>)([\s\S]*?)(</script>)",
        lambda m: m.group(1) + _strip_js_comments(m.group(2)) + m.group(3),
        text,
        flags=re.I,
    )


def _skip_rust_literal_or_comment(text: str, i: int) -> int:
    n = len(text)
    ch = text[i]
    if ch == "/" and i + 1 < n and text[i + 1] == "/":
        end = text.find("\n", i + 2)
        return n if end == -1 else end + 1
    if ch == "/" and i + 1 < n and text[i + 1] == "*":
        end = text.find("*/", i + 2)
        return n if end == -1 else end + 2
    if ch == '"':
        i += 1
        while i < n:
            if text[i] == "\\":
                i += 2
                continue
            if text[i] == '"':
                return i + 1
            i += 1
        return n
    if ch == "'" and i + 2 < n:
        if text[i + 1] == "\\" and i + 3 < n and text[i + 3] == "'":
            return i + 4
        if text[i + 2] == "'":
            return i + 3
    return i


_RUST_TEST_ATTR_RE = re.compile(r"#\[\s*cfg\s*\(\s*test\s*\)\s*\]")
# `virtual_desktop::active()` is a constant `None` in every shipped build.
_RUST_VIRTUAL_DESKTOP_RE = re.compile(
    r"^[ \t]*(?:#\[cfg\(windows\)\]\s*)?if let Some\(\w+\) = (?:crate::|gh_win32::)?virtual_desktop::active\(\) (?=\{)", re.M)


def _strip_rust_tests(text: str) -> str:
    return _strip_rust_blocks(text, _RUST_TEST_ATTR_RE)


def _shipped_rust(text: str) -> str:
    """The part of a Rust file that reaches the shipped program, without comment lines and whitespace."""
    text = re.sub(r"^[ \t]*//.*$", "", text, flags=re.M)
    return "".join(_strip_rust_blocks(_strip_rust_tests(text), _RUST_VIRTUAL_DESKTOP_RE).split())


def _strip_rust_blocks(text: str, start_re: re.Pattern[str]) -> str:
    out: list[str] = []
    pos = 0
    n = len(text)
    while True:
        m = start_re.search(text, pos)
        if not m:
            out.append(text[pos:])
            break
        out.append(text[pos:m.start()])
        i = m.end()
        depth = 0
        seen_brace = False
        while i < n:
            nxt = _skip_rust_literal_or_comment(text, i)
            if nxt != i:
                i = nxt
                continue
            ch = text[i]
            if not seen_brace and ch == ";":
                i += 1
                break
            if ch == "{":
                seen_brace = True
                depth += 1
            elif ch == "}" and seen_brace:
                depth -= 1
                if depth == 0:
                    i += 1
                    break
            i += 1
        pos = i
    return "".join(out)


def _arg_attr_is_hidden(text: str, field: str) -> bool:
    for m in re.finditer(rf"\bpub\s+{re.escape(field)}\s*:", text):
        prefix = text[:m.start()].rstrip()
        if not prefix.endswith(")]"):
            continue
        depth = 0
        start = -1
        for i in range(len(prefix) - 1, -1, -1):
            ch = prefix[i]
            if ch == ")":
                depth += 1
            elif ch == "(":
                depth -= 1
                if depth == 0:
                    start = i
                    break
        if start == -1:
            continue
        head = prefix[:start].rstrip()
        if re.search(r"#\[\s*arg\s*$", head):
            body = prefix[start + 1:-1]
            if re.search(r"\bhide\s*=\s*true\b", body):
                return True
    return False


def verify_unreachable(root: Path, entries: list[Entry]) -> list[str]:
    targets = [e for e in entries if e.unreachable]
    if not targets:
        return []
    errors: list[str] = []
    rust_files: list[tuple[str, str]] = []
    crates_dir = root / "rust" / "crates"
    if crates_dir.exists():
        for path in sorted(crates_dir.glob("*/src/**/*.rs")):
            rel = path.relative_to(root).as_posix()
            if rel.startswith("rust/crates/gh-sim/"):
                continue
            rust_files.append((rel, _strip_rust_tests(path.read_text(encoding="utf-8", errors="replace"))))
    js_files: list[tuple[str, str]] = []
    ext_dir = root / "extension"
    if ext_dir.exists():
        for path in sorted(ext_dir.glob("*.js")):
            rel = path.relative_to(root).as_posix()
            js_files.append((rel, _strip_js_comments(path.read_text(encoding="utf-8", errors="replace"))))
    ui_files: list[tuple[str, str]] = list(js_files)
    lan_ui_path = root / LAN_UI
    if lan_ui_path.exists():
        ui_files.append((LAN_UI, _strip_html_script_comments(lan_ui_path.read_text(encoding="utf-8", errors="replace"))))

    for e in targets:
        info = e.unreachable
        assert info is not None
        kind = info["kind"]
        prefix, name = e.surface.split(":", 1)
        if kind == "no_sender":
            via = info.get("via")
            direct_rx = re.compile(rf"""\b(?:kind|type)\s*:\s*['"]{re.escape(name)}['"]""")
            send_rx = re.compile(rf"""\bsend(?:Bg|ToPage|Command|MapCmd)\w*\s*\([^;)]*['"]{re.escape(name)}['"]""") if prefix == "extcmd" else None
            for rel, txt in ui_files:
                if direct_rx.search(txt) or (send_rx and send_rx.search(txt)):
                    errors.append(f"{e.surface}: marked unreachable (no_sender), but {rel} sends `{name}`")
            quoted_name = f'"{name}"'
            if via is None:
                for rel, txt in rust_files:
                    if quoted_name in txt:
                        errors.append(f'{e.surface}: marked unreachable (no_sender), but production Rust references "{name}" in {rel}')
            else:
                quoted_via = f'"{via}"'
                for rel, txt in rust_files:
                    if quoted_name in txt and quoted_via not in txt:
                        errors.append(f'{e.surface}: marked unreachable (no_sender via `{via}`), but production Rust references "{name}" outside `{via}` in {rel}')
                via_lit_rx = re.compile(rf"""['"]{re.escape(via)}['"]""")
                via_bg_call_rx = re.compile(
                    rf"""\b(?:fetch|apiRequest|sendMessage|postMessage|send)\w*\s*\([^;)]*['"]{re.escape(via)}['"]|\b(?:kind|type)\s*:\s*['"]{re.escape(via)}['"]"""
                )
                for rel, txt in ui_files:
                    if rel == BACKGROUND:
                        if via_bg_call_rx.search(txt):
                            errors.append(f"{e.surface}: marked unreachable (no_sender via `{via}`), but {rel} actively calls `{via}`")
                    elif via_lit_rx.search(txt):
                        errors.append(f"{e.surface}: marked unreachable (no_sender via `{via}`), but {rel} references `{via}`")
        elif kind == "dev_flag_only":
            flag = info["flag"]
            field = flag.lstrip("-").replace("-", "_")
            app_main_txt = next((txt for rel, txt in rust_files if rel == APP_MAIN), None)
            if app_main_txt is None or not _arg_attr_is_hidden(app_main_txt, field):
                errors.append(f"{e.surface}: marked dev_flag_only (`{flag}`), but `{field}` is not a hidden CLI arg in {APP_MAIN}")
            flag_rx = re.compile(rf"""['"]{re.escape(flag)}['"]""")
            for rel, txt in js_files:
                if flag_rx.search(txt):
                    errors.append(f"{e.surface}: marked dev_flag_only (`{flag}`), but {rel} references `{flag}`")
            for rel, txt in rust_files:
                if rel != APP_MAIN and flag_rx.search(txt):
                    errors.append(f"{e.surface}: marked dev_flag_only (`{flag}`), but {rel} references `{flag}`")
    return errors


def evaluate(surfaces: list[str], data: dict, refs: set[str],
             journey_map: dict[str, tuple[str, list[str]]], tracked: list[str]) -> tuple[list[str], list[Entry]]:
    errors: list[str] = []
    entries: list[Entry] = []
    coverage, checks = data["surfaces"], data["hand_checks"]
    known = set(surfaces)
    refs = refs | {f"journey:{j}" for j in journey_map}
    covered: dict[str, list[str]] = {}
    for jid, (rel, items) in journey_map.items():
        for surface in items:
            if surface not in known:
                errors.append(f"{surface}: listed in `covers` of {rel} but is not a surface; fix that journey")
            covered.setdefault(surface, []).append(f"journey:{jid}")
    for surface in sorted(known - set(coverage)):
        errors.append(f"{surface}: no entry; add one to {COVERAGE_FILE}")
    for surface in sorted(set(coverage) - known):
        errors.append(f"{surface}: no longer exists in the code; remove it from {COVERAGE_FILE}")
    for name, check in checks.items():
        where = f"hand check `{name}` in {COVERAGE_FILE}"
        if not str(check.get("do", "")).strip():
            errors.append(f"{where}, `do` is empty")
        if not check.get("when_changed"):
            errors.append(f"{where}, `when_changed` needs at least one glob")
        for glob in check.get("when_changed", []):
            rx = glob_regex(glob)
            if not any(rx.match(f) for f in tracked):
                errors.append(f"{where}, glob `{glob}` matches no tracked file")

    for surface in surfaces:
        entry = coverage.get(surface)
        if entry is None:
            continue
        where = f"{surface}: in {COVERAGE_FILE}"
        base_keys = {"tests", "level", "hand_checks"}
        if not isinstance(entry, dict) or not (base_keys <= set(entry) <= base_keys | {"unreachable"}) \
                or entry["level"] not in LEVELS or not isinstance(entry["tests"], list) \
                or not isinstance(entry["hand_checks"], list):
            errors.append(f"{where}, needs `tests` (list), `level` ({'|'.join(LEVELS)}), `hand_checks` (list), and optional `unreachable` (object)")
            continue
        level, tests, hand = entry["level"], entry["tests"], entry["hand_checks"]
        unreachable = entry.get("unreachable")
        if unreachable is not None:
            if not isinstance(unreachable, dict) \
                    or not ({"kind", "reason"} <= set(unreachable) <= {"kind", "reason", "via", "flag"}):
                errors.append(f"{where}, `unreachable` needs `kind` and `reason` (optional `via` or `flag`)")
                unreachable = None
            else:
                ukind = unreachable.get("kind")
                reason = unreachable.get("reason")
                prefix = surface.split(":", 1)[0]
                if ukind not in UNREACHABLE_TYPES:
                    errors.append(f"{where}, unknown unreachable kind `{ukind}`")
                elif prefix not in UNREACHABLE_TYPES[ukind]:
                    errors.append(f"{where}, `unreachable` kind `{ukind}` is not allowed on `{prefix}:` surfaces")
                if not isinstance(reason, str) or len(reason.strip()) < 12:
                    errors.append(f"{where}, `unreachable.reason` must be at least 12 characters")
                if ukind == "no_sender":
                    if "flag" in unreachable:
                        errors.append(f"{where}, `no_sender` cannot use `flag`")
                    if "via" in unreachable and (not isinstance(unreachable["via"], str) or not unreachable["via"].strip()):
                        errors.append(f"{where}, `unreachable.via` must be a non-empty string")
                elif ukind == "dev_flag_only":
                    if "via" in unreachable:
                        errors.append(f"{where}, `dev_flag_only` cannot use `via`")
                    flag = unreachable.get("flag")
                    if not isinstance(flag, str) or not re.match(r"^--[a-z0-9][a-z0-9-]*$", flag):
                        errors.append(f"{where}, `dev_flag_only` requires `flag` matching `--<name>`")
                if level == "e2e" or surface in covered:
                    errors.append(f"{where}, cannot be both `unreachable` and `e2e`/covered by a journey")
                if hand:
                    errors.append(f"{where}, `unreachable` surfaces cannot list `hand_checks`")
        for ref in tests:
            if ref not in refs:
                errors.append(f"{where}, test `{ref}` does not exist in the tree")
        for name in hand:
            if name not in checks:
                errors.append(f"{where}, hand check `{name}` is not described")
        if level == "none":
            if tests:
                errors.append(f"{where}, `level: none` cannot list tests")
            if not hand and unreachable is None:
                errors.append(f"{where}, `level: none` needs a hand check or `unreachable`")
        elif not tests and surface not in covered:
            errors.append(f"{where}, `level: {level}` needs at least one test")
        if surface in covered:
            level = "e2e"
            tests = sorted(set(tests) | set(covered[surface]))
            hand = [n for n in hand if not checks.get(n, {}).get("until_tested")]
        entries.append(Entry(surface, level, tests, hand, unreachable))
    return errors, entries


def no_duplicates(pairs: list[tuple[str, object]]) -> dict:
    keys = [k for k, _ in pairs]
    twice = sorted({k for k in keys if keys.count(k) > 1})
    if twice:
        raise ExtractError(f"{COVERAGE_FILE}: duplicate key(s): {', '.join(twice)}")
    return dict(pairs)


def load(root: Path) -> tuple[list[str], list[Entry], dict]:
    try:
        data = json.loads(read(root, COVERAGE_FILE), object_pairs_hook=no_duplicates)
    except json.JSONDecodeError as exc:
        raise ExtractError(f"{COVERAGE_FILE}: invalid JSON: {exc}") from None
    errors, entries = evaluate(extract_surfaces(root), data, test_index(root), journeys(root),
                               git_lines(root, "ls-files", "--cached", "--others", "--exclude-standard", "-z"))
    errors.extend(verify_unreachable(root, entries))
    return errors, entries, data["hand_checks"]


# --- output ----------------------------------------------------------------------------------

def summary(entries: list[Entry]) -> str:
    counts = {lv: sum(e.level == lv for e in entries) for lv in LEVELS}
    hand = sum(bool(e.hand_checks) for e in entries)
    unreach = sum(bool(e.unreachable) for e in entries)
    parts = [f"{len(entries)} surfaces: e2e {counts['e2e']}", f"part {counts['part']}", f"none {counts['none']}"]
    if unreach:
        parts.append(f"unreachable {unreach}")
    parts.append(f"with a hand check {hand}")
    return " | ".join(parts)


def report(entries: list[Entry]) -> str:
    lines = []
    for kind in TYPES:
        group = [e for e in entries if e.surface.split(":", 1)[0] == kind]
        below = [e for e in group if e.level != "e2e"]
        lines.append(f"\n== {kind}: {len(below)} below e2e of {len(group)}")
        for e in sorted(below, key=lambda x: (x.level, x.surface)):
            tests = ", ".join(e.tests[:2]) + (f" (+{len(e.tests) - 2})" if len(e.tests) > 2 else "")
            note = f"[unreachable: {e.unreachable['kind']}] {e.unreachable['reason']}" if e.unreachable else ""
            extra = f"{tests}  {note}" if (tests and note) else (tests or note)
            lines.append(f"  {e.level:4}  {e.surface:52}  {'hand  ' if e.hand_checks else '      '}{extra}")
    lines.append("\n" + summary(entries))
    return "\n".join(lines)


def hand_list(entries: list[Entry], checks: dict, changed: list[str]) -> str:
    lines = []
    for name, check in checks.items():
        surfaces = [e.surface for e in entries if name in e.hand_checks and not e.unreachable]
        rxs = [glob_regex(g) for g in check["when_changed"]]
        files = [f for f in changed if any(rx.match(f) for rx in rxs)]
        if not surfaces or not files:
            continue
        lines.append(f"{len(lines) + 1}. {check['do']}")
        if check.get("until_tested"):
            lines[-1] += "\n     " + ", ".join(surfaces)
    return f"Cần thử tay trong game ({len(lines)} việc):\n" + "\n".join(f"  {x}" for x in lines) if lines \
        else "Không có gì cần thử tay."


def changed_files(root: Path, base: str) -> list[str]:
    if base.startswith("-"):
        raise ExtractError(f"not a git ref: {base}")
    tracked = git_lines(root, "diff", "--name-only", "--no-renames", "-z", base, "--")
    untracked = git_lines(root, "ls-files", "--others", "--exclude-standard", "-z")
    return sorted({p for p in tracked if not _only_test_code_changed(root, base, p)} | set(untracked))


def _only_test_code_changed(root: Path, base: str, path: str) -> bool:
    if not path.endswith(".rs") or not (root / path).is_file():
        return False
    old = subprocess.run(["git", "-C", str(root), "show", f"{base}:{path}"], capture_output=True)
    return old.returncode == 0 and _shipped_rust(old.stdout.decode("utf-8", "replace")) \
        == _shipped_rust((root / path).read_text(encoding="utf-8", errors="replace"))


# --- self-test -------------------------------------------------------------------------------

def self_test() -> int:
    failed: list[str] = []

    def expect(name: str, ok: bool, detail: object = "") -> None:
        print(f"  [{'OK' if ok else 'FAIL'}] {name}" + ("" if ok else f"  -> {detail}"))
        if not ok:
            failed.append(name)

    good = {
        "hand_checks": {
            "real": {"do": "Cần game thật.", "when_changed": ["src/*.rs"]},
            "gap": {"do": "Bấm thử.", "until_tested": True, "when_changed": ["src/**"]},
        },
        "surfaces": {
            "popup:a": {"tests": ["node:tests/t.mjs"], "level": "part", "hand_checks": []},
            "popup:b": {"tests": [], "level": "none", "hand_checks": ["gap"]},
            "hotkey:c": {"tests": ["rust:x::t"], "level": "part", "hand_checks": ["real"]},
        },
    }
    surfaces = list(good["surfaces"])
    refs = {"node:tests/t.mjs", "rust:x::t"}
    tracked = ["src/a.rs", "extension/popup.js"]

    def run(data: dict, extra: list[str] | None = None, jm: dict | None = None):
        return evaluate(surfaces + (extra or []), data, refs, jm or {}, tracked)

    errors, entries = run(good)
    expect("a correct file passes", not errors, errors)

    def caught(name: str, needle: str, *args, **kwargs) -> None:
        errs, _ = run(*args, **kwargs)
        expect(name, len(errs) == 1 and needle in errs[0], errs)

    def with_(part: str, key: str, **change) -> dict:
        return {**good, part: {**good[part], key: {**good[part].get(key, {}), **change}}}

    caught("surface with no entry", "popup:new: no entry", good, extra=["popup:new"])
    caught("entry whose surface is gone", "popup:gone: no longer exists",
           with_("surfaces", "popup:gone", **good["surfaces"]["popup:a"]))
    caught("missing referenced test", "`rust:x::nope` does not exist", with_("surfaces", "popup:a", tests=["rust:x::nope"]))
    caught("unknown journey reference", "`journey:nope` does not exist", with_("surfaces", "popup:a", tests=["journey:nope"]))
    caught("none without a hand check", "needs a hand check or `unreachable`", with_("surfaces", "popup:b", hand_checks=[]))
    caught("part without a test", "needs at least one test", with_("surfaces", "popup:a", tests=[]))
    caught("popup cannot be marked unreachable", "not allowed on `popup:`",
           with_("surfaces", "popup:b", hand_checks=[], unreachable={"kind": "no_sender", "reason": "No sender anywhere in the code."}))
    caught("unreachable needs non-trivial reason", "at least 12 characters",
           {**good, "surfaces": {**good["surfaces"], "extcmd:GH_CMD_FAKE": {"tests": [], "level": "none", "hand_checks": [], "unreachable": {"kind": "no_sender", "reason": "dead"}}}},
           extra=["extcmd:GH_CMD_FAKE"])
    caught("unreachable cannot list hand_checks", "cannot list `hand_checks`",
           {**good, "surfaces": {**good["surfaces"], "extcmd:GH_CMD_FAKE": {"tests": [], "level": "none", "hand_checks": ["gap"], "unreachable": {"kind": "no_sender", "reason": "Legacy command with no sender."}}}},
           extra=["extcmd:GH_CMD_FAKE"])
    caught("unreachable cannot be e2e", "cannot be both `unreachable` and `e2e`",
           {**good, "surfaces": {**good["surfaces"], "event:FAKE_EVT": {"tests": ["node:tests/t.mjs"], "level": "e2e", "hand_checks": [], "unreachable": {"kind": "no_sender", "reason": "Legacy event with no sender."}}}},
           extra=["event:FAKE_EVT"])
    caught("unreachable cannot be covered by journey", "cannot be both `unreachable` and `e2e`",
           {**good, "surfaces": {**good["surfaces"], "event:FAKE_EVT": {"tests": [], "level": "none", "hand_checks": [], "unreachable": {"kind": "no_sender", "reason": "Legacy event with no sender."}}}},
           extra=["event:FAKE_EVT"], jm={"j": ("j.mjs", ["event:FAKE_EVT"])})
    caught("unknown hand check", "`zzz` is not described", with_("surfaces", "popup:a", hand_checks=["zzz"]))
    caught("hand check that says nothing", "`do` is empty", with_("hand_checks", "real", do="  "))
    caught("glob matching nothing", "matches no tracked file", with_("hand_checks", "real", when_changed=["gone/*.rs"]))
    caught("journey covering an unknown surface", "is not a surface", good,
           jm={"j": ("tests/player/journeys/j.mjs", ["popup:zzz"])})

    errors, entries = run(good, jm={"j": ("j.mjs", ["popup:b", "hotkey:c"])})
    by = {e.surface: e for e in entries}
    expect("a journey gives e2e and closes the gap", not errors and by["popup:b"].level == "e2e"
           and not by["popup:b"].hand_checks, errors)
    expect("a journey keeps the real-hardware hand check",
           by["hotkey:c"].level == "e2e" and by["hotkey:c"].hand_checks == ["real"], by["hotkey:c"])

    _, entries = run(good)
    checks = good["hand_checks"]
    hl = hand_list(entries, checks, ["src/a.rs"])
    expect("hand list: only what changed and no filename suffix",
           "Cần game thật" in hl and ".rs" not in hl
           and "popup:b" in hand_list(entries, checks, ["src/deep/z.js"])
           and "Cần game thật" not in hand_list(entries, checks, ["src/deep/z.rs"]), hl)
    expect("hand list: excludes unreachable entries",
           "extcmd:GH_CMD_FAKE" not in hand_list(
               entries + [Entry("extcmd:GH_CMD_FAKE", "none", [], ["gap"], {"kind": "no_sender", "reason": "No sender anywhere."})],
               checks, ["src/deep/z.js"],
           ))
    expect("hand list: nothing to do", hand_list(entries, checks, ["docs/x.md"]) == "Không có gì cần thử tay.")

    shipped = "fn focus() -> isize {\n    real()\n}\n"
    virtual = shipped.replace("{\n", "{\n    if let Some(desk) = crate::virtual_desktop::active() {\n"
                              "        return desk.at(\"}\");\n    }\n", 1)
    expect("hand list: test-only code is not a change", _shipped_rust(virtual) == _shipped_rust(shipped)
           and _shipped_rust(virtual.replace("    if let", "    // Why.\n    #[cfg(windows)]\n    if let", 1)) == _shipped_rust(shipped)
           and _shipped_rust(shipped + "#[cfg(test)]\nmod tests { fn t() {} }\n") == _shipped_rust(shipped))
    expect("hand list: shipped code is a change", _shipped_rust(virtual.replace("real()", "other()")) != _shipped_rust(shipped)
           and _shipped_rust(shipped.replace("    real()", "    if let Some(d) = real() { return d; }\n    real()"))
           != _shipped_rust(shipped))

    def raises(name: str, needle: str, fn) -> None:
        try:
            fn()
        except ExtractError as exc:
            expect(name, needle in str(exc), exc)
        else:
            expect(name, False, "no error raised")

    raises("duplicate JSON key", "duplicate key",
           lambda: json.loads('{"a": 1, "a": 2}', object_pairs_hook=no_duplicates))

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)

        def write(rel: str, text: str) -> None:
            (root / rel).parent.mkdir(parents=True, exist_ok=True)
            (root / rel).write_text(text, encoding="utf-8", newline="\n")

        write(SYNC_SERVER, "const HOTKEY_ACTIONS: [&str; 1] = [];")
        write(HOTKEY, '"edit_mode_cancel"')
        raises("zero hotkeys fails loudly", "declares 1 actions, read 0", lambda: hotkeys(root))
        write(SYNC_SERVER, "const KEYS: [&str; 1] = [\"a\"];")
        raises("renamed hotkey array fails loudly", "no longer matches", lambda: hotkeys(root))
        write(TRAITS, "pub trait ServerCallbacks: Send {\n}\n")
        raises("empty callback trait fails loudly", "no callbacks found", lambda: callbacks(root))
        write(TRAY, "pub struct Other {}")
        raises("missing tray struct fails loudly", "no longer matches", lambda: tray(root))
        write(f"{HUD_DIR}/nav_hud.rs", "struct Hud;")
        raises("HUD crate without windows fails loudly", "no overlay windows", lambda: overlays(root))
        write(f"{HUD_DIR}/nav_hud.rs", 'let _ = class_prefix: "NavHud";')
        write(f"{HUD_DIR}/world_map/win32_host.rs", 'const VIRTUAL_WM_NAME: &str = "GenshinHelperWorldMap_1";\n')
        expect("overlays recurses subdirs and reads VIRTUAL_WM_NAME",
               overlays(root) == ["overlay:NavHud", "overlay:GenshinHelperWorldMap_1"],
               overlays(root))
        write(WORLD_MAP_LAYOUT, "pub enum Other { A }\n")
        raises("missing WorldMapHitTarget fails loudly", "no longer matches", lambda: worldmap_controls(root))
        write(WORLD_MAP_LAYOUT, "pub enum WorldMapHitTarget {\n    CanvasEmpty,\n    PanelBlocker,\n}\n")
        raises("decoration-only WorldMapHitTarget fails loudly", "no WorldMapHitTarget variants",
               lambda: worldmap_controls(root))
        write(WORLD_MAP_LAYOUT, (
            "pub enum WorldMapHitTarget {\n"
            "    // comment\n"
            "    ToggleSidebar,\n"
            "    SelectMap(i32),\n"
            "    CtxSetManual { lock_floor: bool },\n"
            "    CanvasEmpty,\n"
            "    PanelBlocker,\n"
            "}\n"
        ))
        expect("worldmap controls extracts variants and skips decorations",
               worldmap_controls(root) == [
                   "worldmap:ToggleSidebar",
                   "worldmap:SelectMap",
                   "worldmap:CtxSetManual",
               ],
               worldmap_controls(root))
        write("extension/popup.html", "<div id='x'></div>")
        raises("page without controls fails loudly", "no controls", lambda: controls(root, "popup"))
        write(LAN_UI, "<div id='x'></div>")
        raises("phone page without controls fails loudly", "no controls", lambda: phone_controls(root))
        write(LAN_UI, "<button id='btnA'></button><input id='inB'/><select id='selC'></select><a id='lnk'></a>")
        expect("phone controls extraction", phone_controls(root) == ["phone:btnA", "phone:inB", "phone:selC"],
               phone_controls(root))
        sample_web = (
            "const a = document.createElement('button');\na.id = 'gh-one';\na.className = 'gh-root';\n"
            "const b = document.createElement('button');\nb.className = 'gh-route-sec gh-route-sec-btn';\n"
            "const c = document.createElement('textarea');\nc.value = 'tmp';\n"
            "mkEl('button', '', { id: 'gh-two', type: 'button' });\n"
        )
        write(PAGE_MAIN, "mkEl('button', '', { id: 'gh-two', type: 'button' });\n")
        write(PROVIDER_RUNTIME, sample_web)
        raises("web page_main without createElement controls fails loudly", "no createElement controls",
               lambda: web_controls(root))
        write(PAGE_MAIN, "const a = document.createElement('button');\na.id = 'gh-one';\n")
        raises("web page_main without mkEl controls fails loudly", "no mkEl controls", lambda: web_controls(root))
        write(PAGE_MAIN, sample_web)
        write(PROVIDER_RUNTIME, "// empty\n")
        raises("web provider_runtime without controls fails loudly", "no mkEl controls", lambda: web_controls(root))
        write(PROVIDER_RUNTIME, sample_web)
        expect("web controls extraction", web_controls(root) == ["web:gh-one", "web:gh-route-sec-btn", "web:gh-two"],
               web_controls(root))
        write(PROVIDER_RUNTIME, sample_web + """
            const label = document.createElement("span"); label.className = 'gh-click';
            label.addEventListener('click', go);
            const hit = document.createElementNS(SVG_NS, 'path');
            hit.setAttribute('class', 'gh-hit');
            bindOverviewEvents(hit, idx);
            const plain = document.createElement('div'); plain.id = 'gh-static';
        """)
        expect("clickable labels and SVG, no decorations",
               set(web_controls(root)) == {"web:gh-click", "web:gh-hit", "web:gh-one", "web:gh-route-sec-btn", "web:gh-two"},
               web_controls(root))
        write(SYNC_SERVER, 'fn is_mutating_route(path: &str) -> bool { "/a" }\n'
                           'fn is_read_only_route(path: &str) -> bool { "/b" }\n'
                           'fn is_dual_method_route(path: &str) -> bool { "/c" }\n'
                           'fn build_router(x: u8) -> Router { Router::new().route("/new", any(h)) }')
        raises("route with no method class fails loudly", "method unknown: /new", lambda: routes(root))
        write(f"{JOURNEY_DIR}/j.mjs", "export const id = 'j';\nexport const covers = [...OTHER];\n")
        raises("journey with computed covers fails loudly", "plain, non-empty list", lambda: journeys(root))
        write(f"{JOURNEY_DIR}/j.mjs", "export const id = 'j';\nexport const covers = [\n  'popup:a', // [x]\n];\n")
        expect("journey parsing", journeys(root) == {"j": (f"{JOURNEY_DIR}/j.mjs", ["popup:a"])}, journeys(root))
        write("rust/crates/x/src/lib.rs", "#[tokio::test(flavor = \"current_thread\")]\nasync fn yes() {}\nfn no() {}\n")
        index = test_index(root)
        expect("test index finds only real tests", "rust:x::yes" in index and "rust:x::no" not in index, index)

        # verify_unreachable guards
        u_entries = [
            Entry("extcmd:GH_CMD_FAKE", "none", [], [], {"kind": "no_sender", "reason": "Legacy command with no sender."}),
            Entry("extcmd:GH_CMD_VIA", "none", [], [], {"kind": "no_sender", "via": "PLAN_TSP", "reason": "Only emitted on unused PLAN_TSP."}),
            Entry("event:FAKE_MON", "none", [], [], {"kind": "no_sender", "via": "/set_single_monitor", "reason": "Only emitted by legacy route."}),
            Entry("tray:on_stop_session_rec", "none", [], [], {"kind": "dev_flag_only", "flag": "--record-session", "reason": "Hidden dev CLI flag only."}),
        ]
        write(APP_MAIN, '#[arg(long, default_missing_value = "0", hide = true)]\npub record_session: Option<f64>,\n')
        write("rust/crates/gh-app/src/state.rs", 'if k == "PLAN_TSP" { send("GH_CMD_VIA"); }\n#[cfg(test)]\nmod t { fn x() { let _ = "GH_CMD_FAKE"; } }\n')
        write("rust/crates/gh-net/src/sync_server.rs", 'route("/set_single_monitor", || "FAKE_MON");\n')
        write(BACKGROUND, "if (path.startsWith('/set_single_monitor')) { ok(); }\n// { kind: 'GH_CMD_FAKE' }\n")
        write("extension/popup.js", "// no callers\n")
        write(LAN_UI, "<script>// 'PLAN_TSP'</script>\n")
        expect("verify_unreachable passes clean dead/dev surfaces", not verify_unreachable(root, u_entries), verify_unreachable(root, u_entries))

        write("rust/crates/gh-app/src/state.rs", 'fn live() { emit("GH_CMD_FAKE"); }\n')
        expect("verify_unreachable catches Rust sender for no_sender",
               any("GH_CMD_FAKE" in err for err in verify_unreachable(root, u_entries)), verify_unreachable(root, u_entries))
        write("rust/crates/gh-app/src/state.rs", 'if k == "PLAN_TSP" { send("GH_CMD_VIA"); }\n')
        write("extension/popup.js", "send({ kind: 'GH_CMD_FAKE' });\n")
        expect("verify_unreachable catches extension sender for no_sender",
               any("extension/popup.js sends `GH_CMD_FAKE`" in err for err in verify_unreachable(root, u_entries)), verify_unreachable(root, u_entries))
        write("extension/popup.js", "// no callers\n")
        write(LAN_UI, "<script>ws.send(JSON.stringify({ type: 'PLAN_TSP' }));</script>\n")
        expect("verify_unreachable catches LAN UI caller for via",
               any("references `PLAN_TSP`" in err for err in verify_unreachable(root, u_entries)), verify_unreachable(root, u_entries))
        write(LAN_UI, "<script>// clean</script>\n")
        write("extension/popup.js", "apiRequest('/set_single_monitor', 'POST', {});\n")
        expect("verify_unreachable catches popup caller for event via",
               any("references `/set_single_monitor`" in err for err in verify_unreachable(root, u_entries)), verify_unreachable(root, u_entries))
        write("extension/popup.js", "// clean\n")
        write(APP_MAIN, "#[arg(long)]\npub record_session: Option<f64>,\n")
        expect("verify_unreachable catches unhidden dev_flag_only arg",
               any("not a hidden CLI arg" in err for err in verify_unreachable(root, u_entries)), verify_unreachable(root, u_entries))

    print("SELFTEST PASS" if not failed else f"SELFTEST FAIL ({len(failed)})")
    return 1 if failed else 0


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--repo", default=str(Path(__file__).resolve().parent.parent))
    mode = ap.add_mutually_exclusive_group()
    mode.add_argument("--report", action="store_true")
    mode.add_argument("--hand-list", action="store_true")
    mode.add_argument("--self-test", action="store_true")
    ap.add_argument("--base", help="git ref to compare the working tree with (--hand-list)")
    args = ap.parse_args(argv)
    if args.hand_list != bool(args.base):
        ap.error("--hand-list and --base go together")
    sys.stdout.reconfigure(encoding="utf-8")
    if args.self_test:
        return self_test()
    root = Path(args.repo)
    try:
        errors, entries, checks = load(root)
        changed = changed_files(root, args.base) if args.hand_list else []
    except ExtractError as exc:
        print(f"[feature-coverage] FAIL: {exc}")
        return 1
    for err in errors:
        print(f"[feature-coverage] FAIL: {err}")
    if args.report:
        print(report(entries))
    elif args.hand_list:
        print(hand_list(entries, checks, changed))
    else:
        print(f"[feature-coverage] {summary(entries)}")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
