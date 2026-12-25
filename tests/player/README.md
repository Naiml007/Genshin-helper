# Virtual player

Plays Genshin-Helper the way a person does and checks what that person would see. It replaces the
"build, open the game, try everything by hand" round.

```
node tests/player/run.mjs [--only id,id] [--jobs N] [--photos --out DIR] [--list]
```

| Real | Replaced |
|---|---|
| The whole desktop app (`gh_app::app_main`, the code `GenshinHelper.exe` runs): start-up, tracking loop, HUD windows, sound queue, config, HTTP server | The game: its window shows a recorded session in real time (`scratch/qa_sessions`) |
| The hotkey handler behind the global hook, including swallowing keys | The physical key press |
| The extension, headless Chromium, the live HoYoLAB page | The HoYoLAB account (`lib/fake_hoyolab.mjs`, in memory) |
| Pictures of every overlay, read back with Windows OCR | Speakers and the monitor (overlays render off-screen, sound is logged) |

What it cannot see: real screen capture of the real game, the real global hook next to the game's
anti-cheat, focus between real windows, controllers, speakers. `scripts/check_feature_coverage.py
--hand-list` says when a change touches those.

## Pieces

- `rust/crates/gh-sim/src/play.rs`: `gh-sim play-host`, the app on a virtual desktop
  (`gh_win32::virtual_desktop`, compiled only into gh-sim). One JSON command per line.
- `lib/app.mjs` `App`: `play(from, to, speed)`, `press('alt+e')`, `mouse(x, y, action)`,
  `desktop({ focus, game_open, game_minimized, game_covered, browser_open, monitors })`, `tray(action)`,
  `state()`, `until(pred, ms, what)`, `waitEvent(match, ms, what, since)` with `mark()`, `read(surface)`
  (OCR), `screenshot(path, surface)`, `config()`, `http(method, path, body)`. Overlay names: `nav_hud`,
  `toast`, `radar`, `mmap_guide`. Events: `sound`, `shown`, `hidden`, `focus`, `opened`, `play_done`.
- `lib/world.mjs` `World`: app + browser. `web()`, `untilWeb()`, `page` (CDP session of the map),
  `openExtensionPage('popup.html')`, `account` (fake HoYoLAB), `link.requests(path)` (everything the
  extension sent to the app), `photograph(dir, name)`.
- `journeys/*.mjs`: one file per story. See the header of `run.mjs` for the format.
  - `bad-network-tabs`: HoYoLAB offline/recovery while walking, slow mid-mark reload, two map tabs
    (single mark/undo handover), close & reopen both tabs, rapid map switch, and Importer wrong-account guard.
  - `hurry-actions`: rapid `M` open/close, all 16 hotkeys pressed 3× quickly, double/triple clicks on
    route bar, drawer, popup and importer controls, and switching/stopping while a reply is in flight.
- `long_session.mjs`: pre-release soak playing all 18 recordings back-to-back in one app and one
  headless browser without restart (sub-maps warm up in CP 01..09, Map 2 steady state in CP 09..19,
  comparing memory, handles, threads, GDI/USER, disk, heap/DOM/listeners, tick time and delays).
  Kept outside `journeys/` and `-Tier full` so everyday and pre-merge gates stay fast; run directly
  with `node tests/player/long_session.mjs` or via `pwsh -NoProfile -File scripts/check.ps1 -LongSession`.

## Writing a journey

Add one for a new feature, or for a fault that reached a player although the set was green. Do not add
one only to raise the coverage count: every journey costs time in each run.

1. Check outcomes a player notices: a HUD that appears, its text, a beep, the web map moving, a pin
   changing state. Reading internal state is fine to wait for a moment, not as the proof.
2. Act as the player does: press the key, click the real button (`Input.dispatchMouseEvent`), not the
   function behind it.
3. Wait for conditions, never for fixed time. Give each wait the longest delay a player would accept.
4. List in `covers` only surfaces the journey really drives and checks.
5. Prove it can fail: break the feature once (a wrong key, a patched copy of the extension) and see
   the journey go red.
6. A product fault is a finding, not a reason to soften the check.

At most 4 worlds play at once on a 24-thread PC (`cores / 6`), over all runs and worktrees
(`GH_PLAYER_SLOTS`). Each world runs its app, browser and driver at `AboveNormal` priority so
parallel builds do not starve real time, reads decoded frames from `gh-sim qa`'s `.ghfc` cache
paired with a real-pixel `.play_chat_v1` chat-strip sidecar when available (falling back to
`ffmpeg`), and reports `[LATE]` / `[BUSY]` if a recording frame is shown more than 150 ms late or
the host is starved (still failing the run whenever a check fails).

If the live app ever asks a `.ghfc` `MultiRoi` frame for a region not stored in the cache (for
example a full-frame diagnostic screenshot or a new CV probe), `play-host` emits `roi_cache_miss`
and `run.mjs` aborts the cached run, replays the journey from real `ffmpeg` frames, and counts only
the full-frame result. World options:
- `frames: 'full'` — skip `.ghfc` and decode full frames with `ffmpeg` from the start (used by
  `popup-diagnostics` so `01_game.png` captures the full game screen).
- `reducedMotion: false` — launch Chromium without `--force-prefers-reduced-motion` (used by
  `walk-follow` to exercise normal motion).
- `fresh: true` — start with no pre-cached global/submap indices, tiles, underground overlays, or
  Paimon template, and shipped default config (used by `first-install`).

What is not animated by default in tests (for speed):
- Chromium launches with `--force-prefers-reduced-motion` unless `reducedMotion: false` is set,
  which stops the infinite `.gh-player-pulse-ring` and `.gh-target-reticle-svg` pulses on the map
  page (`extension/page_main.js`, `extension/provider_runtime.js`) and collapses CSS
  animations/transitions to `0.01ms` in `popup.html`, `importer.html`, and `paimon_bridge.js`.
- On `act.hoyolab.com`, HoYoLAB's invisible 0×0 `opacity: 0` `.reflow-hacker` animation is stopped.
- `--enable-features=ThrottleMainFrameTo60Hz` caps Chromium's `BeginMainFrame` cadence to 60 Hz on
  high-refresh-rate monitors while keeping hardware ANGLE/D3D11 rendering active.

Sessions worth using (frames are 1-based, about 10 per second of play): `sess_20261127_011306` Snezhnaya walk 97-350,
menu 352-390, walk 391-444, `M` 451-487, teleport and arrival by 510; `011805` map 40 to Teyvat at 268;
`011544`/`081807` map 40; `081956` maps 34, 36, 9; `082307` map 7 to Teyvat at 463; `082854` long
Teyvat walks. `meta.jsonl` (`mode`, `state`) and `blessed_poses.jsonl` (`world_x` = lng, `world_y` = lat)
in each session give the exact timeline and the correct positions.
