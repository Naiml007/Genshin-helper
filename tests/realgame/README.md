# Real game

Runs the built app beside the real game while [BetterGI](https://github.com/babalae/better-genshin-impact) plays
farm routes, and compares the two. BetterGI is a separate program that finds the player on its own, so its log is
an independent answer sheet. Nothing here sends a key or a click, and only BetterGI's own Windows session is used:
the user's screen, mouse and running app are not touched.

```
node tests/realgame/run.mjs [--seconds 300] [--exe <GenshinHelper.exe>] [--no-fps]
node tests/realgame/run.mjs --rescore <run folder>
```

Exit code: 0 pass, 1 fail, 3 skipped (BetterGI is not playing in a session of its own).

| Checked | Against |
|---|---|
| Position when BetterGI arrives at a point: none missing, no pull to one side, within 5 m at the closest | `到达路径点附近` and the point before it in BetterGI's log |
| The route BetterGI starts is imported into the app; farm spots the app passes by itself | shown for each route |
| Game FPS and 1% low with and without the app | `gh-sim game-fps`, which only counts the window's new pictures |
| The app stays up; CPU seconds and memory | its process |

BetterGI says it has arrived about 2 m before the point, so single distances of 2-4 m are normal. The score takes that
part out along the walking direction; what is left, a pull to one side, is a real error. `score.mjs` reads the coordinate conversion from `route_doc.rs`, so a wrong number there fails the test.

Every run is kept in `%LOCALAPPDATA%\GenshinHelperDev\realgame\<time>\run.json`.

What it cannot see: how things look, sound, controllers, HDR, and FPS above what that session draws (about 32).
BetterGI is GPL: it is only run and its log read, no code of it is copied here.
