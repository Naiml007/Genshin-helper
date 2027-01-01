#!/usr/bin/env python3
"""Build a Firefox-clean unsigned extension archive ready for AMO submission (`web-ext sign` / Developer Hub).

Leaves `extension/` Chromium-clean (with `key` and `background.service_worker` only, avoiding
Chromium's `'background.scripts' requires manifest version of 2 or lower` warning), strips
Chromium-only manifest fields (`key`, `offscreen`, `background.service_worker`), injects
Firefox's `background.scripts` (`providers_registry.js`, `background.js`), ensures required
`browser_specific_settings.gecko` metadata (`strict_min_version >= 140.0`, `data_collection_permissions`,
and optional `update_url` for self-hosted auto-updates), and packages a deterministic `.zip` archive.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import hmac
import io
import json
import os
import secrets
import shutil
import subprocess
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import zipfile
from pathlib import Path

ROOT_DIR = Path(__file__).resolve().parent.parent
DEFAULT_EXT_DIR = ROOT_DIR / "extension"
DEFAULT_UPDATE_URL = "https://raw.githubusercontent.com/tuanminh26596/Genshin-helper/main/installer/firefox_updates.json"
DEFAULT_AMO_API_BASE = "https://addons.mozilla.org"
EXCLUDED_FILENAMES = {".DS_Store", "Thumbs.db", "desktop.ini"}
EXCLUDED_SUFFIXES = {".bak", ".orig", ".tmp", ".xpi", ".zip"}
FIXED_ZIP_TIME = (2026, 1, 1, 0, 0, 0)
FIREFOX_BACKGROUND_SCRIPTS = ("providers_registry.js", "background.js")
_LOCAL_HTTP_HOSTS = frozenset({"127.0.0.1", "localhost", "::1"})


def build_firefox_manifest(
    raw_manifest: dict,
    *,
    include_update_url: bool = True,
    update_url: str = DEFAULT_UPDATE_URL,
) -> dict:
    """Return a copy of `extension/manifest.json` cleaned for Firefox AMO validation."""
    mf = json.loads(json.dumps(raw_manifest))
    mf.pop("key", None)

    bg = mf.get("background")
    if not isinstance(bg, dict):
        raise ValueError("Firefox manifest requires a background object")
    sw = bg.pop("service_worker", None)
    scripts = bg.get("scripts")
    if isinstance(scripts, list) and scripts:
        pass
    elif isinstance(sw, str) and sw.strip():
        sw_clean = sw.strip()
        bg["scripts"] = (
            list(FIREFOX_BACKGROUND_SCRIPTS) if sw_clean == "background.js" else [sw_clean]
        )
    else:
        raise ValueError(
            "Firefox manifest requires non-empty background.scripts or background.service_worker"
        )

    # Firefox has no offscreen documents or Chrome tabCapture: strip both Chromium-only permissions.
    mf["permissions"] = [
        p for p in mf.get("permissions", []) if p not in ("offscreen", "tabCapture")
    ]

    bss = mf.setdefault("browser_specific_settings", {})
    gecko = bss.setdefault("gecko", {})
    if not gecko.get("id"):
        raise ValueError("browser_specific_settings.gecko.id is required")

    # data_collection_permissions requires Firefox 140+ (Desktop) and 142+ (Android).
    gecko["strict_min_version"] = _max_firefox_min_version(
        str(gecko.get("strict_min_version", "")), "140.0"
    )
    gecko.setdefault("data_collection_permissions", {"required": ["none"]})

    if include_update_url and update_url:
        gecko["update_url"] = update_url
    else:
        gecko.pop("update_url", None)

    gecko_android = bss.setdefault("gecko_android", {})
    gecko_android["strict_min_version"] = _max_firefox_min_version(
        str(gecko_android.get("strict_min_version", "")), "142.0"
    )
    return mf


def _parse_ver_tuple(ver: str) -> tuple[int, ...]:
    parts: list[int] = []
    for piece in ver.strip().split("."):
        digits = "".join(ch for ch in piece if ch.isdigit())
        if digits:
            parts.append(int(digits))
        else:
            break
    return tuple(parts)


def _max_firefox_min_version(current: str, floor: str) -> str:
    if not current:
        return floor
    return floor if _parse_ver_tuple(current) < _parse_ver_tuple(floor) else current


def iter_extension_files(ext_dir: Path) -> list[Path]:
    files: list[Path] = []
    for root, dirs, names in os.walk(ext_dir):
        dirs[:] = sorted(d for d in dirs if not d.startswith("."))
        for name in sorted(names):
            if name in EXCLUDED_FILENAMES or name.startswith("."):
                continue
            p = Path(root) / name
            if p.suffix.lower() in EXCLUDED_SUFFIXES:
                continue
            files.append(p)
    return sorted(files, key=lambda p: p.relative_to(ext_dir).as_posix())


def package_firefox_bundle(
    ext_dir: Path,
    out_zip: Path | None,
    *,
    stage_dir: Path | None = None,
    include_update_url: bool = True,
    update_url: str = DEFAULT_UPDATE_URL,
) -> tuple[Path, str, str]:
    """Write a Firefox-clean staged directory and deterministic `.zip` for AMO upload."""
    manifest_path = ext_dir / "manifest.json"
    raw_manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    version = str(raw_manifest.get("version", "")).strip()
    if not version:
        raise ValueError("Missing version in extension/manifest.json")

    ff_manifest = build_firefox_manifest(
        raw_manifest,
        include_update_url=include_update_url,
        update_url=update_url,
    )
    ff_manifest_bytes = (json.dumps(ff_manifest, indent=2, ensure_ascii=False) + "\n").encode("utf-8")

    target_zip = out_zip or (
        ROOT_DIR / "dist" / "installer" / f"GenshinHelper-Firefox-v{version}-amo-upload.zip"
    )
    target_zip.parent.mkdir(parents=True, exist_ok=True)

    if stage_dir is not None:
        if stage_dir.exists():
            shutil.rmtree(stage_dir)
        stage_dir.mkdir(parents=True, exist_ok=True)

    with zipfile.ZipFile(target_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        for src in iter_extension_files(ext_dir):
            rel = src.relative_to(ext_dir).as_posix()
            data = ff_manifest_bytes if rel == "manifest.json" else src.read_bytes()
            if stage_dir is not None:
                dest = stage_dir / rel
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_bytes(data)
            zi = zipfile.ZipInfo(rel, date_time=FIXED_ZIP_TIME)
            zi.compress_type = zipfile.ZIP_DEFLATED
            zi.external_attr = 0o644 << 16
            zf.writestr(zi, data)

    digest = hashlib.sha256(target_zip.read_bytes()).hexdigest().lower()
    return target_zip, digest, version


MAX_XPI_ENTRY_BYTES = 32 * 1024 * 1024
MAX_XPI_TOTAL_UNCOMPRESSED_BYTES = 64 * 1024 * 1024
REQUIRED_SIGNATURE_META_ENTRIES = (
    "META-INF/mozilla.rsa",
    "META-INF/mozilla.sf",
    "META-INF/manifest.mf",
)


def verify_xpi_source_parity(
    xpi_source: bytes | Path,
    ext_dir: Path,
    *,
    include_update_url: bool = True,
    update_url: str = DEFAULT_UPDATE_URL,
    require_signature_meta: bool = True,
) -> str:
    """Fail-closed check that a signed `.xpi` matches expected `ext_dir` files & manifest."""
    manifest_path = ext_dir / "manifest.json"
    if not manifest_path.is_file():
        raise FileNotFoundError(f"Missing manifest: {manifest_path}")
    raw_manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    expected_manifest = build_firefox_manifest(
        raw_manifest,
        include_update_url=include_update_url,
        update_url=update_url,
    )
    expected_files: dict[str, bytes] = {}
    for src in iter_extension_files(ext_dir):
        rel = src.relative_to(ext_dir).as_posix()
        expected_files[rel] = b"" if rel == "manifest.json" else src.read_bytes()

    if isinstance(xpi_source, (bytes, bytearray, memoryview)):
        raw_bytes = bytes(xpi_source)
        opener_src: io.BytesIO | Path = io.BytesIO(raw_bytes)
    else:
        raw_path = Path(xpi_source)
        raw_bytes = raw_path.read_bytes()
        opener_src = raw_path

    if not raw_bytes:
        raise RuntimeError("XPI archive is empty")

    actual_sha = hashlib.sha256(raw_bytes).hexdigest().lower()
    seen_non_meta: set[str] = set()
    seen_all: set[str] = set()
    meta_sizes: dict[str, int] = {}
    total_uncompressed = 0

    with zipfile.ZipFile(opener_src, "r") as zf:
        bad = zf.testzip()
        if bad is not None:
            raise RuntimeError(f"XPI has corrupt entry: {bad}")

        for info in zf.infolist():
            name = info.filename
            if "\\" in name or name.startswith("/") or "\x00" in name:
                raise RuntimeError(f"Unsafe ZIP entry path in XPI: {name!r}")
            parts = name.split("/")
            if ".." in parts:
                raise RuntimeError(f"Path traversal entry in XPI: {name!r}")
            if info.is_dir():
                continue
            if name in seen_all:
                raise RuntimeError(f"Duplicate ZIP entry in XPI: {name}")
            seen_all.add(name)

            if info.file_size < 0 or info.file_size > MAX_XPI_ENTRY_BYTES:
                raise RuntimeError(f"XPI entry exceeds per-file limit: {name} ({info.file_size})")
            total_uncompressed += info.file_size
            if total_uncompressed > MAX_XPI_TOTAL_UNCOMPRESSED_BYTES:
                raise RuntimeError("XPI total uncompressed size exceeds 64 MiB limit")

            if name.startswith("META-INF/"):
                meta_sizes[name] = len(zf.read(info))
                continue

            if name not in expected_files:
                raise RuntimeError(f"XPI contains unexpected entry outside META-INF/: {name}")

            seen_non_meta.add(name)
            entry_bytes = zf.read(info)
            if name == "manifest.json":
                try:
                    actual_manifest = json.loads(entry_bytes.decode("utf-8"))
                except (UnicodeDecodeError, json.JSONDecodeError) as exc:
                    raise RuntimeError("XPI manifest.json is not valid UTF-8 JSON") from exc
                if actual_manifest != expected_manifest:
                    raise RuntimeError("XPI manifest.json does not match expected Firefox manifest")
            elif entry_bytes != expected_files[name]:
                raise RuntimeError(f"XPI entry content mismatch: {name}")

    missing = sorted(set(expected_files) - seen_non_meta)
    if missing:
        raise RuntimeError(f"XPI missing expected extension file(s): {', '.join(missing[:8])}")

    if require_signature_meta:
        missing_sig = [
            req_name for req_name in REQUIRED_SIGNATURE_META_ENTRIES if meta_sizes.get(req_name, 0) <= 0
        ]
        if missing_sig:
            raise RuntimeError(
                f"XPI missing non-empty AMO signature metadata: {', '.join(missing_sig)}"
            )

    return actual_sha


def run_addons_linter(target: Path, *, self_hosted: bool) -> dict:
    npx_bin = shutil.which("npx.cmd") or shutil.which("npx") or shutil.which("npx.ps1")
    if not npx_bin:
        raise RuntimeError("npx was not found on PATH; Node.js is required to run addons-linter")
    cmd = [npx_bin, "--yes", "addons-linter@10.17.0", str(target), "--output", "json"]
    if self_hosted:
        cmd.append("--self-hosted")
    env = {**os.environ, "npm_config_ignore_scripts": "true"}
    res = subprocess.run(cmd, env=env, capture_output=True, text=True, encoding="utf-8", check=False)
    try:
        report = json.loads(res.stdout)
    except json.JSONDecodeError as exc:
        raise RuntimeError(
            f"addons-linter failed to produce JSON (exit={res.returncode}):\nSTDOUT:\n{res.stdout}\nSTDERR:\n{res.stderr}"
        ) from exc
    return report


def _b64url(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def make_amo_jwt(issuer: str, secret: str, *, now: int | None = None, ttl: int = 120) -> str:
    """Create a short-lived HS256 JWT matching Mozilla AMO API v5 authentication."""
    if not issuer or not secret:
        raise ValueError("Both AMO issuer and secret are required")
    issued_at = int(time.time()) if now is None else int(now)
    header = _b64url(json.dumps({"alg": "HS256", "typ": "JWT"}, separators=(",", ":")).encode("utf-8"))
    payload = _b64url(
        json.dumps(
            {
                "iss": issuer,
                "jti": secrets.token_hex(16),
                "iat": issued_at,
                "exp": issued_at + ttl,
            },
            separators=(",", ":"),
        ).encode("utf-8")
    )
    signing_input = f"{header}.{payload}".encode("ascii")
    sig = hmac.new(secret.encode("utf-8"), signing_input, hashlib.sha256).digest()
    return f"{header}.{payload}.{_b64url(sig)}"


def _validate_amo_url(url: str, *, allow_local_http: bool) -> urllib.parse.SplitResult:
    parsed = urllib.parse.urlsplit(url)
    scheme = parsed.scheme.lower()
    host = (parsed.hostname or "").lower()
    if scheme == "https" and parsed.netloc:
        return parsed
    if allow_local_http and scheme == "http" and host in _LOCAL_HTTP_HOSTS and parsed.netloc:
        return parsed
    raise ValueError(f"Refusing insecure or invalid AMO URL: {url}")


class _SameOriginAuthRedirectHandler(urllib.request.HTTPRedirectHandler):
    """Strip Authorization when following a redirect off the exact API origin."""

    def __init__(self, expected_scheme: str, expected_netloc: str, allow_local_http: bool) -> None:
        super().__init__()
        self._expected_scheme = expected_scheme.lower()
        self._expected_netloc = expected_netloc.lower()
        self._allow_local_http = allow_local_http

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        parsed_new = _validate_amo_url(newurl, allow_local_http=self._allow_local_http)
        new_req = super().redirect_request(req, fp, code, msg, headers, newurl)
        if new_req is None:
            return None
        same_origin = (
            parsed_new.scheme.lower() == self._expected_scheme
            and parsed_new.netloc.lower() == self._expected_netloc
        )
        if not same_origin:
            for hdr_map in (new_req.headers, new_req.unredirected_hdrs):
                for k in [key for key in hdr_map if key.lower() == "authorization"]:
                    hdr_map.pop(k, None)
        return new_req


def fetch_amo_signed_xpi(
    addon_id: str,
    version: str,
    out_path: Path,
    issuer: str,
    secret: str,
    *,
    api_base: str = DEFAULT_AMO_API_BASE,
    ext_dir: Path = DEFAULT_EXT_DIR,
    include_update_url: bool = True,
    update_url: str = DEFAULT_UPDATE_URL,
    timeout: int = 30,
) -> tuple[str, str | None]:
    """Query AMO API v5 for an already-submitted unlisted version and download if approved.

    Returns ``("downloaded", sha256_hex)``, ``("pending", file_status)``, or ``("not_found", None)``.
    Raises ``RuntimeError`` on unexpected HTTP/API errors or digest/ZIP validation failure.
    """
    base_clean = api_base.rstrip("/")
    parsed_base = urllib.parse.urlsplit(base_clean)
    allow_local_http = (
        parsed_base.scheme.lower() == "http"
        and (parsed_base.hostname or "").lower() in _LOCAL_HTTP_HOSTS
    )
    _validate_amo_url(base_clean, allow_local_http=allow_local_http)

    opener = urllib.request.build_opener(
        _SameOriginAuthRedirectHandler(
            parsed_base.scheme, parsed_base.netloc, allow_local_http=allow_local_http
        )
    )
    encoded_id = urllib.parse.quote(addon_id, safe="")
    next_url: str | None = f"{base_clean}/api/v5/addons/addon/{encoded_id}/versions/?filter=all_with_unlisted"

    matched: dict | None = None
    for _ in range(10):
        if not next_url:
            break
        parsed_page = _validate_amo_url(next_url, allow_local_http=allow_local_http)
        if (
            parsed_page.scheme.lower() != parsed_base.scheme.lower()
            or parsed_page.netloc.lower() != parsed_base.netloc.lower()
        ):
            raise RuntimeError(f"AMO pagination URL left API origin: {next_url}")

        req = urllib.request.Request(
            next_url,
            headers={
                "Authorization": f"JWT {make_amo_jwt(issuer, secret)}",
                "Accept": "application/json",
            },
        )
        try:
            with opener.open(req, timeout=timeout) as resp:
                data = json.loads(resp.read().decode("utf-8"))
        except urllib.error.HTTPError as exc:
            if exc.code == 404:
                return ("not_found", None)
            raise RuntimeError(f"AMO API HTTP {exc.code} querying versions") from exc
        except urllib.error.URLError as exc:
            raise RuntimeError(f"AMO API request failed: {exc.reason}") from exc

        for item in data.get("results") or []:
            if str(item.get("version", "")).strip() == version:
                matched = item
                break
        if matched is not None:
            break
        next_raw = data.get("next")
        next_url = str(next_raw).strip() if next_raw else None

    if matched is None:
        return ("not_found", None)

    file_obj = matched.get("file")
    if not isinstance(file_obj, dict):
        return ("pending", "missing_file")

    file_status = str(file_obj.get("status", "")).strip().lower()
    if file_status != "public":
        return ("pending", file_status or "unknown")

    download_url = str(file_obj.get("url", "")).strip()
    if not download_url:
        raise RuntimeError(f"AMO version {version} is public but missing file.url")
    parsed_dl = _validate_amo_url(download_url, allow_local_http=allow_local_http)

    dl_headers = {"Accept": "*/*"}
    if (
        parsed_dl.scheme.lower() == parsed_base.scheme.lower()
        and parsed_dl.netloc.lower() == parsed_base.netloc.lower()
    ):
        dl_headers["Authorization"] = f"JWT {make_amo_jwt(issuer, secret)}"
    dl_req = urllib.request.Request(download_url, headers=dl_headers)
    try:
        with opener.open(dl_req, timeout=max(timeout, 60)) as resp:
            xpi_bytes = resp.read()
    except urllib.error.HTTPError as exc:
        raise RuntimeError(f"AMO XPI download HTTP {exc.code}") from exc
    except urllib.error.URLError as exc:
        raise RuntimeError(f"AMO XPI download failed: {exc.reason}") from exc

    if not xpi_bytes:
        raise RuntimeError("Downloaded AMO XPI is empty")

    actual_sha = hashlib.sha256(xpi_bytes).hexdigest().lower()
    expected_hash = str(file_obj.get("hash", "")).strip().lower()
    if expected_hash:
        if not expected_hash.startswith("sha256:"):
            raise RuntimeError(f"Unsupported AMO XPI hash format: {expected_hash!r}")
        want_sha = expected_hash.split(":", 1)[1]
        if actual_sha != want_sha:
            raise RuntimeError(
                f"AMO XPI SHA-256 mismatch: expected {want_sha}, got {actual_sha}"
            )

    verify_xpi_source_parity(
        xpi_bytes,
        ext_dir,
        include_update_url=include_update_url,
        update_url=update_url,
        require_signature_meta=True,
    )

    out_path.parent.mkdir(parents=True, exist_ok=True)
    tmp_fd, tmp_name = tempfile.mkstemp(
        prefix=f".{out_path.name}.", suffix=".tmp", dir=str(out_path.parent)
    )
    try:
        with os.fdopen(tmp_fd, "wb") as fh:
            fh.write(xpi_bytes)
        os.replace(tmp_name, out_path)
    except BaseException:
        Path(tmp_name).unlink(missing_ok=True)
        raise

    return ("downloaded", actual_sha)


def main() -> int:
    parser = argparse.ArgumentParser(description="Build Firefox-clean extension archive for AMO.")
    parser.add_argument("--ext-dir", type=Path, default=DEFAULT_EXT_DIR)
    parser.add_argument("--out", type=Path, default=None, help="Output .zip path (defaults under dist/installer/)")
    parser.add_argument("--stage-dir", type=Path, default=None, help="Optional directory to write unpacked Firefox files")
    parser.add_argument("--no-update-url", action="store_true", help="Omit gecko.update_url from packaged manifest")
    parser.add_argument("--update-url", default=DEFAULT_UPDATE_URL)
    parser.add_argument("--lint", action="store_true", help="Run Mozilla addons-linter against the staged bundle")
    parser.add_argument(
        "--fetch-amo-signed",
        type=Path,
        default=None,
        help="Check AMO API v5 for current version and download signed .xpi if already approved",
    )
    parser.add_argument(
        "--verify-xpi",
        type=Path,
        default=None,
        help="Verify a signed .xpi archive matches --ext-dir and contains AMO META-INF signature files",
    )
    parser.add_argument("--amo-api-base", default=DEFAULT_AMO_API_BASE)
    args = parser.parse_args()

    if args.verify_xpi is not None:
        try:
            sha = verify_xpi_source_parity(
                args.verify_xpi,
                args.ext_dir,
                include_update_url=not args.no_update_url,
                update_url=args.update_url,
                require_signature_meta=True,
            )
        except (ValueError, RuntimeError, FileNotFoundError, zipfile.BadZipFile) as exc:
            print(f"XPI verification failed: {exc}")
            return 1
        print(f"Verified Firefox .xpi source parity: {args.verify_xpi}")
        print(f"SHA-256: {sha}")
        return 0

    if args.fetch_amo_signed is not None:
        raw_manifest = json.loads((args.ext_dir / "manifest.json").read_text(encoding="utf-8"))
        version = str(raw_manifest.get("version", "")).strip()
        addon_id = str(
            raw_manifest.get("browser_specific_settings", {}).get("gecko", {}).get("id", "")
        ).strip()
        if not version or not addon_id:
            print("Missing extension version or gecko.id in manifest.json")
            return 1
        issuer = os.environ.get("WEB_EXT_API_KEY", "").strip()
        secret = os.environ.get("WEB_EXT_API_SECRET", "").strip()
        if not issuer or not secret:
            print("Missing WEB_EXT_API_KEY / WEB_EXT_API_SECRET environment variables")
            return 1
        state, detail = fetch_amo_signed_xpi(
            addon_id,
            version,
            args.fetch_amo_signed,
            issuer,
            secret,
            api_base=args.amo_api_base,
            ext_dir=args.ext_dir,
            include_update_url=not args.no_update_url,
            update_url=args.update_url,
        )
        if state == "downloaded":
            print(f"Downloaded signed Firefox .xpi v{version}: {args.fetch_amo_signed}")
            print(f"SHA-256: {detail}")
            return 0
        if state == "pending":
            print(f"Firefox v{version} is already submitted on AMO (status={detail}); awaiting Mozilla review.")
            return 2
        print(f"Firefox v{version} not found on AMO; ready for web-ext sign.")
        return 3

    out_zip, digest, version = package_firefox_bundle(
        args.ext_dir,
        args.out,
        stage_dir=args.stage_dir,
        include_update_url=not args.no_update_url,
        update_url=args.update_url,
    )
    print(f"Firefox AMO upload package v{version}: {out_zip}")
    print(f"SHA-256: {digest}")

    if args.lint:
        report = run_addons_linter(out_zip, self_hosted=not args.no_update_url)
        summary = report.get("summary", {})
        print(
            f"addons-linter summary: errors={summary.get('errors', '?')}, "
            f"notices={summary.get('notices', '?')}, warnings={summary.get('warnings', '?')}"
        )
        if summary.get("errors", 0) or summary.get("notices", 0) or summary.get("warnings", 0):
            print(json.dumps(report, indent=2, ensure_ascii=False))
            return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
