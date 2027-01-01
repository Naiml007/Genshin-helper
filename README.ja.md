<div align="center">
  <img src="docs/media/logo.png" alt="Genshin-Helper アイコン" width="92" height="92" />
  <h1>Genshin-Helper</h1>
  <p><strong>HoYoLAB・Miyoushe・AppSample・Kongying Tavern 対応 — 100%受動型コンピュータビジョン マップ同期・60fps ライブレーダー・360° ナビゲーションオーバーレイ</strong></p>
  <p>
    <a href="README.md">English</a> | <a href="README.vi.md">Tiếng Việt</a> | <strong>日本語</strong> | <a href="README.ru.md">Русский</a> | <a href="README.zh-Hans.md">简体中文</a>
  </p>
  <p>
    <a href="https://github.com/tuanminh26596/Genshin-helper/releases"><img src="https://img.shields.io/badge/release-v5.17.1-38bdf8?style=flat-square" alt="リリース v5.17.1"></a>
    <a href="https://github.com/tuanminh26596/Genshin-helper/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/tuanminh26596/Genshin-helper/ci.yml?branch=main&label=CI&style=flat-square" alt="CI"></a>
    <img src="https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0ea5e9?style=flat-square" alt="Windows 10/11 x64">
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-22c55e?style=flat-square" alt="MIT License"></a>
    <a href="https://ko-fi.com/minmories"><img src="https://img.shields.io/badge/Ko--fi-minmories-FF5E5B?style=flat-square&logo=kofi&logoColor=white" alt="Ko-fi"></a>
  </p>
  <p>
    <a href="https://github.com/tuanminh26596/Genshin-helper/releases/latest"><img src="https://img.shields.io/badge/%E3%83%80%E3%82%A6%E3%83%B3%E3%83%AD%E3%83%BC%E3%83%89-%E3%82%BB%E3%83%83%E3%83%88%E3%82%A2%E3%83%83%E3%83%97%20(%E2%89%8810%20MB)-0284c7?style=for-the-badge&logo=github&logoColor=white" alt="セットアップ v5.17.1 (~10.3 MB)" /></a>
    &nbsp;
    <a href="https://tuanminh26596.github.io/Genshin-helper/?lang=ja"><img src="https://img.shields.io/badge/%E5%9B%B3%E8%A7%A3%E3%82%AC%E3%82%A4%E3%83%89%E3%83%96%E3%83%83%E3%82%AF-%E5%8B%95%E7%94%BB14%E6%9C%AC-d97706?style=for-the-badge&logo=readthedocs&logoColor=white" alt="図解ガイドブック — 動画14本" /></a>
    &nbsp;
    <a href="https://discord.gg/DdA4qyvqH3"><img src="https://img.shields.io/badge/Discord-%E3%82%B3%E3%83%9F%E3%83%A5%E3%83%8B%E3%83%86%E3%82%A3-5865F2?style=for-the-badge&logo=discord&logoColor=white" alt="Discord コミュニティ" /></a>
  </p>
  <p>
    <img src="docs/media/demo-v57-en.gif" alt="Genshin-Helper v5.17.1 デモ: 60Hz Webマップ同期、Mマップルート重ね合わせ、ライブレーダー＆ガイドカード、スマホLANコンパニオン、100%受動CVの実証" width="800" />
    <br/>
    <sub><em>60 Hz Webマップ同期 · Mマップ ルート重畳表示 · ライブレーダー＆ガイドカード · スマホ LANコンパニオン · CPU約2% 100%受動CV</em></sub>
  </p>
  <p>
    <a href="#supported-interactive-maps">対応マップ</a>
    &nbsp;·&nbsp;
    <a href="#quick-start">導入手順</a>
    &nbsp;·&nbsp;
    <a href="#hotkeys">ショートカットキー</a>
    &nbsp;·&nbsp;
    <a href="#quick-troubleshooting">トラブルシューティング</a>
    &nbsp;·&nbsp;
    <a href="https://discord.gg/DdA4qyvqH3">Discord</a>
    &nbsp;·&nbsp;
    <a href="#support-the-project">☕ 開発支援</a>
  </p>
</div>

> [!TIP]
> **長い文章を読む手間なし — [図解ガイドブック（解説動画14本 · VI / EN / JA / RU / 简）](https://tuanminh26596.github.io/Genshin-helper/?lang=ja) を開いてください！**
> 各機能10〜20秒の短い動画＋日本語ステップバー・高速検索・1クリックコピーボタン付きです。

| 項目 | 動画ガイドをすぐ開く |
| --- | --- |
| **A–Z導入＆ `extension` フォルダ** | [▶ 完全A–Z導入動画＆拡張読込 (`Chrome / Edge / Brave / Firefox`)](https://tuanminh26596.github.io/Genshin-helper/?lang=ja#sec-install) |
| **`M` 同期 vs `Alt+F` 標記の違い** | [▶ `M` は位置同期のみ + AppSample 自動スキップ＆360°追従](https://tuanminh26596.github.io/Genshin-helper/?lang=ja#sec-sync) |
| **ミニHUD・攻略カード＆ライブレーダー** | [▶ `Alt+H` ガイド画像・レーダー (+2.8倍拡大)・ボーダレス設定](https://tuanminh26596.github.io/Genshin-helper/?lang=ja#sec-hud-radar) |
| **回収ルート＆全体マップ (`M`) 表示** | [▶ 4タブ ルートセンター・`#gh-route-drawer`・フィルターOFF `Alt+F`・`Alt+V`](https://tuanminh26596.github.io/Genshin-helper/?lang=ja#sec-routes) · [個人ルート作成＆書出し `.ghroute.json`](https://tuanminh26596.github.io/Genshin-helper/?lang=ja#sec-route-export) |
| **12方向マップ同期＆ Paimon.moe 取込** | [▶ 進捗移行 (`HoYoLAB ↔ Miyoushe ↔ AppSample ↔ Kongying`) + 祈願履歴ワンタップ](https://tuanminh26596.github.io/Genshin-helper/?lang=ja#sec-crossmap) |
| **17ホットキー・パッド＆不具合報告** | [▶ キー変更 / 安全パッドプリセット + UID保護 `Alt+F12` `.zip`](https://tuanminh26596.github.io/Genshin-helper/?lang=ja#sec-hotkeys) |

---

<a id="supported-interactive-maps"></a>

## 対応インタラクティブマップ

**Genshin-Helper** は **4つの主要マップすべて** でそのまま動作し、さらに **拡張機能ポップアップ → Tab 2（ツール）** 内に **1クリック元に戻す（Undo）対応の12方向マップ間進捗同期ツール** (`HoYoLAB ↔ Miyoushe ↔ AppSample ↔ Kongying`) を内蔵しています：

| インタラクティブマップ | 60Hz同期＆レーダー | 内蔵ルート連携 | 標記＆攻略ガイド (`Alt+F` / `Alt+H` / `Alt+N`) | 12方向進捗インポート |
| --- | :---: | :---: | :---: | :---: |
| [**HoYoLAB テイワットマップ**](https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2) | ✅ 完全対応 | ✅ 完全対応 | ✅ 公式＋コミュニティ投稿 | ✅ 同期元＆同期先 |
| [**Miyoushe マップ (米游社)**](https://act.mihoyo.com/ys/app/interactive-map/index.html#/map/2) *(中国版)* | ✅ 完全対応 | ✅ 完全対応 | ✅ 公式（中国語）＋コミュニティ投稿 | ✅ 同期元＆同期先 |
| [**AppSample Genshin Map**](https://genshin-impact-map.appsample.com/#/) | ✅ 完全対応 | ✅ 内蔵ルート対応 | ✅ 自動同期＋コメント | ✅ 同期元＆同期先 |
| [**Kongying Tavern v3**](https://v3.yuanshen.site/#/) *(yuanshen.site)* | ✅ 完全対応 | ➖ Webマップ経由 | ✅ 自動同期＋攻略画像 | ✅ 同期元＆同期先 |

> **ヒント (Overwolf Travel Guide からの移行):** 同期ツールの **Appsample** パネルで、`%LOCALAPPDATA%\Overwolf\CefBrowserCache\Default\Local Storage\leveldb` 内の `.ldb` / `.log` ファイル（画面内に手順あり）または `{ collected: { "<id>": <timestamp> } }` 形式の `.json` をドロップします（**AppSample** タブを開いていればゲスト利用可）。拡張機能がブラウザ内でローカルに `genshin-collected` を読み取り、AppSample で座標を引いて **HoYoLAB** または **Kongying** へ同期します（AppSample へ移す場合は `HoYoLAB → AppSample` を利用）。

---

## 主な特徴 (`v5.17.1`)

**Genshin-Helper** は、**原神 (Windows 10/11 64-bit)** 向けのローカル完結・**100%受動型コンピュータビジョン (CV)** コンパニオンです。Pure Rust 製（外部DLL `0` 個、CPU負荷約 `2%`、待機時 `0%`）で画面ピクセルのみを参照し、ゲームメモリの読み書き、DLLインジェクション、偽装キー送信 (`SendInput`) を一切行いません。

- **マルチマップ 60Hz 同期 (`VI / EN / JA / RU / 简`)・空間の神殿 & 手動階層ロック:** HoYoLAB・Miyoushe・AppSample・Kongying に対応（空間の神殿 / Map 37 含む）、滑らかな 60fps 追従＆HDR・自動データ復旧、`M` で選んだワープ先の認識（ロード中に Web マップも切替）、`Alt + B` / `Shift + 右クリック` で階層を即固定。
- **フォーカスモード (`★` 星印) & 4K ライブレーダー (``Alt + ` ``):** マップのフィルター内で `★` を付けた種類のみミニHUD＆レーダーが案内（他は `Alt + V` で即寄り道）。既定 OFF の 60fps レーダーは 4K/HiDPI スケーリング・雪地高コントラスト縁取り・公式アイコン・`▲/▼/↕` 階層バッジ・全体マップ (`M`) ルート重畳に対応。
- **ゲーム内ピン動画（`Alt + H`・任意で有効化）:** 宝箱の取り方や仕掛けの解き方をミニHUD上で視聴。向かっているピンの部分だけを繰り返し再生し、`Alt` を押しながら一時停止・シーク・音声を操作できます（動画は AppSample のコメントと Kongying から）。
- **攻略動画と一緒に進む（動画フォロー再生・試験版・任意で有効化）:** YouTube や Bilibili の宝箱全回収動画を開くと、動画内のミニマップから配信者の位置をレーダーとマップに表示。離れると一時停止し、追いつくと再開します。クリックが素通りする動画ウィンドウをゲーム上に表示することもできます（`Alt` で操作）。戦闘中はミニHUD・レーダー・動画が自動で薄くなります。
- **ルートセンター（神の瞳16種＆キャラ名検索）・12方向同期 & Paimon.moe:** 既取得除外・地上/地下プレビュー付きの瞳・奉納16種自動TSPパック、BetterGI 拡張（食材・木材・釣り＋厳選6パック）、キャラ名検索（フリーナ・マーヴィカ等）、ページング、地点に着くと自動で完了・復活した区間は自動で最初から（`12h`/`24h`/`48h`/`72h`）、12方向同期（Overwolf Travel Guide 対応）、HoYoLAB / Miyoushe / AppSample の自作ピン一括書き出し（`.ghpins.json`）、PowerShell 不要の祈願取込。
- **内蔵ワールドマップ（`Alt + M` — ブラウザ不要モード）:** ブラウザを開かずにアプリ内で直接インタラクティブマップを表示。ピンフィルター、ガイド、ルート、設定、滑らかな 144Hz スクロール、ワープ即移動に対応し、後で HoYoLAB・Miyoushe・Kongying・AppSample を開くとログイン不要で双方向同期されます。
- **新Popup・シンプル5項目トレイ・Windows自動起動・OBS配慮通知 & パッド:** 言語選択ドロップダウン＆キーボード／パッド自動保存、5項目の簡潔なタスクトレイ（状態・ワールドマップ・原神を起動・一時停止/再開・終了、ダブルクリックでワールドマップ表示）、Popup（ツールタブ）とワールドマップ設定の両方で連動する **Windows起動時に自動起動** スイッチ、OBS非表示連動トースト＆`Esc` で `Alt + F3` 配置編集終了、ホイールでミニHUDのサイズ変更（80～200%）、不具合報告のミニマップ切抜プレビュー、`XInput`＋HID (`DualSense` / `Switch Pro`)。
- **モバイル LAN (`:8766`)・署名済み `.xpi` & SHA-256 自動更新:** 6桁PIN自動送信・ボトムシート階層選択・下部操作バー付きスマホマップ、Mozilla 署名済み `.xpi`、`SHA256SUMS.txt`＋GitHub来歴検証、UACなし昇格タスクを搭載。

> 各機能の詳しい操作例・画像は **[図解ガイドブック](https://tuanminh26596.github.io/Genshin-helper/?lang=ja#sec-popup)** をご覧ください。

| ゲーム内ミニHUD・ガイドカード・ライブレーダー | 100%受動型CVの実証 (CPU約2% · RAM 181MB) |
| :---: | :---: |
| <img src="docs/media/v57-radar-guide-en.jpg" alt="ゲーム内ミニHUD・ガイドカード・ルート付きライブレーダー" width="100%" /><br/><sub>360°ミニHUD・ガイドカード (<code>Alt + H</code>)・ライブレーダー上の色分けルート</sub> | <img src="docs/media/v57-cv-proof-en.jpg" alt="CPU約2%・RAM 181MBおよび録画動画再生でも動作する100%受動CVの証明" width="100%" /><br/><sub>ゲームメモリへ一切アクセスせず、録画動画の再生画面上でもそのまま追跡可能</sub> |

<details>
<summary><strong>📸 追加スクリーンショット: Mマップ ルート重畳表示・スマホ LANコンパニオン・拡張機能コントロールセンター</strong></summary>
<br/>

| 全体マップ (`M`) 上へのルート直接表示 | スマホ LAN コンパニオン (ルート＋攻略カード) |
| :---: | :---: |
| <img src="docs/media/v57-mmap-route-en.jpg" alt="ゲーム内全体マップMの上に重ねて表示される回収ルート" width="100%" /><br/><sub>ゲーム内マップ (<code>M</code>) に回収ルートと最寄りワープポイントを直接表示</sub> | <img src="docs/media/v57-lan-mobile-en.jpg" alt="同期済みルートマップと攻略シートを表示するスマホLANコンパニオン" width="100%" /><br/><sub>同じWi-Fi内のスマホ/タブレットでQRを読み取り、等倍リアルタイムマップ＆標記</sub> |

<p align="center">
  <img src="docs/media/extension-popup.jpg" alt="整理されたHoYoLABマップ上の拡張機能コントロールセンター" width="88%" />
  <br/>
  <sub><em>すっきりしたインタラクティブマップ上で動作する MV3 拡張機能コントロールセンター</em></sub>
</p>
</details>

---

<a id="quick-start"></a>

## クイックスタート

> ▶ **動画で見るほうが早い方へ:** **[A–Z導入解説動画ガイド](https://tuanminh26596.github.io/Genshin-helper/?lang=ja#sec-install)**（`chrome://extensions` 1クリックコピー付き）をご覧ください。

1. **アプリを導入:** [**GitHub Releases**](https://github.com/tuanminh26596/Genshin-helper/releases/latest) から **`GenshinHelper-Setup-v5.17.1.exe`** (`~10.3 MB`) を落とし **管理者として実行** *(メイン画面はなくタスクトレイ `^` で常駐し、初回起動時のみ公開マップデータ ~15 MB を保存)*。
2. **拡張機能を追加 (初回のみ):** 完了後にセットアップガイドが自動で開きます:
   - **Chrome / Edge / Brave:** `chrome://extensions` → **デベロッパーモード** ON → **パッケージ化されていない拡張機能を読み込む** → インストール先内の **`extension` フォルダ自体** (`C:\Program Files\Genshin Helper\extension`、中の `manifest.json` は選ばない) → ツールバーへピン留め。
   - **Firefox 140+:** Releases の Mozilla 署名済み **`GenshinHelper-Firefox-v5.17.1.xpi`** を Firefox / `about:addons` へドロップ。
3. **対応マップを開いて `ON` を確認:** **HoYoLAB**・**Miyoushe (中国版)**・**AppSample**・**Kongying v3** を開き (`F5` 更新)、Popup の緑の **`ON`** を確認。
4. **ボーダレス + `M` キー:** 原神を **ボーダレス** *(または Popup Tab 2 の **ボーダレス起動**)* にしてゲーム内で **`M`** を約1秒押せば同期完了です！ *(更新時は Setup 上書き後に `chrome://extensions` で **再読み込み ↻**)*

<details>
<summary><strong>🛠️ ソースからビルド (Rust 1.92+ / Edition 2024)・CLI フラグ・設定ファイル</strong></summary>
<br/>

前提環境: [Rustup (`msvc` stable)](https://rustup.rs/) および Visual Studio Build Tools (C++ ワークロード)。

```powershell
git clone https://github.com/tuanminh26596/Genshin-helper.git
cd Genshin-helper

Copy-Item config.example.json config.json
cargo build --manifest-path rust/Cargo.toml --release -p gh-app -p gh-host
# 任意の前処理取得 (初回起動時にも自動実行されます):
cargo run --manifest-path rust/Cargo.toml --release -p gh-app -- --sync-data
# 開発用 Native Messaging ホスト登録 (extension/ 用):
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/register_dev_native_host.ps1
```

`GenshinHelper.exe` を直接起動（UAC確認、スキップ時は `--no-elevate` または `GH_NO_ELEVATE=1`；Inno Setup 6 環境で `installer/build_release.ps1` を実行すると `dist/installer/GenshinHelper-Setup-v5.17.1.exe` を生成します）。

- **CLI フラグ:** `--sync-data`, `--no-tray`, `--standby`, `--minimized`, `--record-minimap <SECONDS>`, `--port <PORT>`, `--lan-port <LAN_PORT>`, `--config <PATH>`, `--no-mutex`, `--no-elevate`.
- **`hoyolab_sync` (`config.json`):** 起動時に HoYoLAB `map_version` を自動確認 (`"auto_check_on_startup": true`, `"auto_update_mode": "notify_only"` | `"auto_download"` | `"off"`).

> 🐧 **Linux（実験的・コミュニティ保守・ベストエフォート。作者の動作確認は Windows のみ）:** Proton/Wine (XWayland) と layer-shell 対応 Wayland コンポジタ（Hyprland＋Firefox で確認）でデスクトップアプリも動作します。`scripts/install_linux.sh` でビルド・導入し、設定と制限は [**docs/linux.md**](docs/linux.md)（英語）を参照してください。

</details>

---

<a id="hotkeys"></a>

## 既定のホットキー (`v5.17.1`)

Shift/Ctrl 不要・左手中心の `Alt` コンボ（**拡張機能ポップアップ → Tab 4 (ホットキー)** でキーボード＆コントローラーともに自由に変更可能）：

| 操作 | 既定キー | 用途 |
| --- | --- | --- |
| **内蔵ワールドマップ（ブラウザ不要）** | `Alt + M` | アプリ内蔵のワールドマップを開閉（ブラウザ不要・Webマップと双方向自動同期）。 |
| **ターゲット標記 / 取消** | `Alt + F` / `Alt + T` | HUD・ルート上のピンを即標記 (25m超は2回押し確認) / 直前の標記を取り消し。 |
| **ガイドカード / 別ヒント** | `Alt + H` / `Alt + N` | ヒント・画像・ピン動画のガイドカードを表示切替 / 次の画像・ヒントへ切り替え。 |
| **ターゲット固定 / 解除** | `Alt + E` / `Alt + F2` | 表示中ピンに誘導を固定（標記するまで維持）。再押下でカメラ正面→周囲のピンへ順番にロック移動（カメラ向きで狙い指定、1周重複なし）／ロック解除して最寄りピンへ復帰。 |
| **前 / 次のルート区間** | `Alt + F5` / `Alt + F6` | 進行中ルートの前の区間・次の区間へ即切り替え（端でループ）。 |
| **近くのピンへ寄り道 / ルート停止** | `Alt + V` / `Alt + F7` | ルート進捗を保ったまま周辺のルート外ピンへ一時誘導 / 進行中ルートを即座に終了・クリア。 |
| **ライブレーダー / ミニHUD** | ``Alt + ` `` / `Alt + X` | 60fps ライブレーダー表示切替 (既定OFF) / ミニHUDの表示/非表示。 |
| **HUD配置変更 / 画面切替** | `Alt + F3` / `Alt + Q` | ミニHUD＆レーダーをドラッグ移動。ミニHUD上でホイールを回すとサイズ変更（80～200%）、レーダーは端をドラッグ / 原神 ↔ Webマップのフォーカス切替。 |
| **地下階層切替 / 不具合報告 (`.zip`)** | `Alt + B` / `Alt + F12` | Alt-Tab なしで重なった地下階層 → 地上 (`G`) → 自動判定を循環切替 / UIDぼかし済み診断 `.zip` を作成して Discord `#report-a-bug` へ送信。（マップ `M` を開くと位置と階層を自動同期します。） |

- **全17ホットキー・パッド安全プリセット＆競合アドバイザ:** 詳細は **[ガイドブック §9](https://tuanminh26596.github.io/Genshin-helper/?lang=ja#sec-hotkeys)** へ（`M` は位置同期のみ — ピン標記は `Alt + F`）。

<details>
<summary><strong>⚙️ JIS配列/IME対策・ゲーム内メニュー防止・手動階層ロック・録画Tips</strong></summary>
<br/>

- **日本語 (JIS) キーボードをご利用の方へ:** MS-IME 等を使用中でもホットキー記録枠は物理キー（`[` / `]`・英数字等）をそのまま認識し、`変換`/`無変換`/`半角/全角` 等の IME 制御キー誤入力を無視します。既定の ``Alt + ` `` が日本語配列上で押しにくい場合や IME の `Alt+半角/全角` と干渉する場合は、**Tab 4 (ホットキー)** 内のアドバイザ確認のうえ押しやすいキー（例: `Alt + G` やマウスサイドボタン等）へ変更してください。
- **ゲーム内メニュー誤爆を自動防止:** `Alt + F2` / `Alt + F3` / `Alt + F5` / `Alt + F6` は原神のマルチ (`F2`)・祈願 (`F3`)・イベント (`F5`)・星々の幻境 (`F6`) と同じキーですが、ゲームが前面にある間はトリガーキーを自動抑制するため、メニューが開かずダッシュ (`Shift` 押下中) でもそのまま使えます。NVIDIA / AMD / Discord / Steam 等と競合する場合は警告と代替キーを提案し、アプリ更新後も自分のキー設定はそのまま残ります。
- **手動位置＆階層ロック:** ゲーム内で **`Alt + B`** を押して重なった地下階層 → 地上 (`G`) → 自動判定を循環切替するか、Webマップ上の任意地点で **`Shift + 右クリック`**（またはツールバーの **位置設定**）すると位置と地下階層 (`B1/B2`) を即座に固定できます。
- **録画・配信Tips:** OBS / `Win+Shift+S` / 画面共有にHUDを映したい場合はポップアップの **配信・録画に映す** をONにしてください（Alt+Tab時は自動で隠れます）。NVIDIA `Alt + F9` 録画時は `Alt + Z` → 設定 → プライバシー管理 → デスクトップキャプチャも有効にしてください。

</details>

---

<a id="quick-troubleshooting"></a>

## よくある質問・トラブルシューティング

<details>
<summary><strong>❓ セットアップ・拡張機能フォルダ・HUD未表示・地下階層・クラウドゲーミング</strong></summary>
<br/>

1. **「Chrome でどの拡張機能を読み込めばいいですか？」**
   Chrome ウェブストアから別途ダウンロードする必要はありません。インストーラーがすでに `C:\Program Files\Genshin Helper\extension` へ配置しています。`chrome://extensions` で **デベロッパーモード** ON → **パッケージ化されていない拡張機能を読み込む** → **`extension` フォルダ自体**（中のファイルではありません）を選択してください。パスは **スタートメニュー → Genshin Helper → ブラウザ拡張機能セットアップガイド** からいつでも確認できます。
2. **「GenshinHelper.exe を開いても画面が出ません！」**
   仕様により起動時のメインウィンドウはありません。画面右下の **Windows タスクトレイ**（時計横の `^` 内にある Genshin Helper の猫アイコン）を確認し、**`Alt + M`** またはトレイアイコンのダブルクリックで内蔵ワールドマップ（ブラウザ不要）を開けます。Webマップ同期はブラウザの **拡張機能ポップアップ** から操作します。
3. **「原神の上にミニHUDやライブレーダーが表示されない」**
   - 原神の画面モードを **ボーダレス** に設定してください（排他フルスクリーンは Windows の透過オーバーレイを遮断します。ポップアップの **ボーダレス起動** も利用可能）。
   - **ライブレーダー** は既定で **OFF** です。``Alt + ` ``（またはポップアップのスイッチ）でONにし、`Alt + X` でミニHUDが非表示になっていないか確認してください。
   - `GenshinHelper.exe` が **管理者権限** で起動しているかご確認ください（Windows UIPI要件）。
4. **「地下階層や現在地がずれた」**
   ゲーム内で一度 **`M`** を約1秒開くか、Webマップ上で **`Shift + 右クリック`** して正確な位置と階層をロックしてください。
5. **「GeForce NOW や動画上でも使えますか？／不具合報告の方法」**
   はい — 画面ピクセルだけを読むため、ミニマップが明瞭に映っていれば **GeForce NOW**・配信・録画動画上でも動作します。不具合時は **`Alt + F12`**（またはポップアップの **不具合報告**）で UID ぼかし済み `.zip` を作成し、Discord の [#report-a-bug](https://discord.gg/FSG2untYs5) で非公開チケットを開いてお送りください。

</details>

---

## 仕組み・プライバシー・リスク

- **100%受動設計 — 正直なリスク説明:** 作者自身が日常利用するために、**ゲームメモリの読み書きゼロ**・**DLLインジェクションゼロ**・**DirectXフックゼロ**・**`SendInput` ゼロ** で構築しています。ただし HoYoverse 非公式のサードパーティ製ツールであるため「BANリスク0%」を保証するものではありません — **ご自身の判断と責任においてご利用ください。**
- **ログイン不要・テレメトリーなし:** ユーザー操作によるマップ同期時以外に HoYoLAB/AppSample/Kongying のアカウントやCookieへ一切触れず、`127.0.0.1:8765` のローカル通信のみで動作します。診断用 `.zip` (`Alt + F12`) はUID領域を自動ぼかし・個人情報除去します。
- **オープンソースビルド＆SmartScreenについて:** 署名なしのオープンソースEXE（グローバルホットキー `WH_KEYBOARD_LL` 利用）のため、初回ダウンロード時に Windows SmartScreen 警告が出る場合があります。公式リリースには `SHA256SUMS.txt` および GitHub Build Provenance Attestation が付属しており、ソースから直接確認・ビルドすることも可能です。

<details>
<summary><strong>📋 互換性一覧・免責詳細・システム構成</strong></summary>
<br/>

| 設定 / 環境 | 対応状況 | 動作および推奨設定 |
| --- | --- | --- |
| **ボーダレス / ウィンドウ** | 完全対応 | ミニHUD・ライブレーダー・Mマップルート表示およびシングルモニタープレイに推奨。 |
| **排他フルスクリーン** *(OS仕様)* | 表示不可 | Windows DWM が透過HUDを遮断します。内蔵の **ボーダレス起動** (`-popupwindow -screen-fullscreen 0`) をご利用ください。 |
| **管理者権限 / UIPI** *(Windows仕様)* | 要一致 | インストーラーが UAC不要で起動できる `GenshinHelper_Elevated` タスクを作成します（アンインストール時に自動削除）。 |
| **Windows HDR / Auto-HDR** | 完全対応 *(WGC自動)* | DXGI (`IDXGIOutput6`) でHDRを自動検出し、16bit WGCトーンマッピングで処理。SDR時は GDI `SRCCOPY` にフォールバック。 |
| **アスペクト比 / DPI / 入力 / 回転** | 完全対応 | `16:9`, `16:10`, `21:9`, `4:3`, DPI `100%〜200%`, KB+M & ゲームパッド (XInput + HID), ミニマップ固定/カメラ追従に対応。 |

- **NVIDIA オーバーレイ再割当:** ポップアップで明示的に許可した場合のみ実行し、自動バックアップ＋1クリック復元に対応しています。
- **対象環境＆ライセンス:** Windows 10/11 64-bit PC版専用。[MIT License](LICENSE) のもと無保証 (**AS IS**) で提供されます。

```text
+----------------------------------+          localhost:8765 (HTTP)         +-----------------------------------------+
| Genshin-Helper Pure-Rust (Win64) | <====================================> | Chrome / Edge / Brave / Firefox (140+)  |
|  GenshinHelper.exe (0 ext DLLs)  |   Lossless /poll?since=<seq> ring buf  |  Extension (MV3 + Signed Firefox .xpi)  |
|  - Passive WGC HDR / GDI SRCCOPY |                                        |  - HoYoLAB/Miyoushe/AppSample/Kongying  |
|  - Pure-Rust Map M + Minimap CV  |        Native Messaging (stdio)        |  - 12-Way Cross-Map Sync & Undo Rollback|
|  - Mini-HUD, Live Radar & M-Map  | <------------------------------------> |  - Zero-Throttle Sync & Pin Exporter    |
|  - Local Cache (%LOCALAPPDATA%)  |    GenshinHelperHost.exe (pinned ID)   +-----------------------------------------+
+----------------------------------+
```

- **コミュニティ (Discord):** [Discordサーバーに参加](https://discord.gg/DdA4qyvqH3)
- **開発ドキュメント:** [extension/README.md](extension/README.md) · [CONTRIBUTING.md](CONTRIBUTING.md) · [SECURITY.md](SECURITY.md) · [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)

</details>

---

<a id="support-the-project"></a>

## プロジェクトを支援する

**Genshin-Helper** は **100%無料・オープンソース・広告なし** です。支援の有無にかかわらず、すべての機能を誰でも利用できます。役に立ったと感じたら、開発と保守の作業への支援としてコーヒー1杯分をご検討ください。支援は完全に任意で、ソフトウェアや Genshin Impact のコンテンツの対価ではありません：

| 海外サポーター向け (Ko-fi) | ベトナム国内サポーター向け (MoMo / VietQR) |
| :---: | :---: |
| <a href="https://ko-fi.com/minmories"><img src="https://img.shields.io/badge/Support%20on%20Ko--fi-minmories-FF5E5B?style=for-the-badge&logo=kofi&logoColor=white" alt="Support on Ko-fi" /></a><br/><br/><strong>Ko-fi:</strong> <https://ko-fi.com/minmories><br/><strong>GitHub Sponsors:</strong> <code>@tuanminh26596</code> <em>(審査中)</em><br/><strong>Discord:</strong> <https://discord.gg/DdA4qyvqH3><br/><br/><sub>100%任意のご支援です — ご利用と応援ありがとうございます！</sub> | <img src="assets/donate/momo_qr.jpg" alt="MoMo VietQR サポート" width="180" /><br/><sub>MoMoまたはベトナム国内銀行アプリで読み取り</sub> |
