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

## Writing a journey

1. Check outcomes a player notices: a HUD that appears, its text, a beep, the web map moving, a pin
   changing state. Reading internal state is fine to wait for a moment, not as the proof.
2. Act as the player does: press the key, click the real button (`Input.dispatchMouseEvent`), not the
   function behind it.
3. Wait for conditions, never for fixed time. Give each wait the longest delay a player would accept.
4. List in `covers` only surfaces the journey really drives and checks.
5. Prove it can fail: break the feature once (a wrong key, a patched copy of the extension) and see
   the journey go red.
6. A product fault is a finding, not a reason to soften the check.

At most 4 worlds play at once on a 24-thread PC, over all runs and worktrees (`GH_PLAYER_SLOTS`).

Sessions worth using (frames are 1-based, about 10 per second of play): `sess_20261127_011306` Snezhnaya walk 97-350,
menu 352-390, walk 391-444, `M` 451-487, teleport and arrival by 510; `011805` map 40 to Teyvat at 268;
`011544`/`081807` map 40; `081956` maps 34, 36, 9; `082307` map 7 to Teyvat at 463; `082854` long
Teyvat walks. `meta.jsonl` (`mode`, `state`) and `blessed_poses.jsonl` (`world_x` = lng, `world_y` = lat)
in each session give the exact timeline and the correct positions.
