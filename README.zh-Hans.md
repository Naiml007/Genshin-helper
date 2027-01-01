<div align="center">
  <img src="docs/media/logo.png" alt="Genshin-Helper 图标" width="92" height="92" />
  <h1>Genshin-Helper</h1>
  <p><strong>100% 被动计算机视觉地图同步、60 fps 实时雷达与 360° 导航浮窗，支持 HoYoLAB、米游社、AppSample 与空荧酒馆</strong></p>
  <p>
    <a href="README.md">English</a> | <a href="README.vi.md">Tiếng Việt</a> | <a href="README.ja.md">日本語</a> | <a href="README.ru.md">Русский</a> | <strong>简体中文</strong>
  </p>
  <p>
    <a href="https://github.com/tuanminh26596/Genshin-helper/releases"><img src="https://img.shields.io/badge/release-v5.17.1-38bdf8?style=flat-square" alt="版本 v5.17.1"></a>
    <a href="https://github.com/tuanminh26596/Genshin-helper/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/tuanminh26596/Genshin-helper/ci.yml?branch=main&label=CI&style=flat-square" alt="CI"></a>
    <img src="https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0ea5e9?style=flat-square" alt="Windows 10/11 x64">
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-22c55e?style=flat-square" alt="MIT 许可证"></a>
    <a href="https://ko-fi.com/minmories"><img src="https://img.shields.io/badge/Ko--fi-minmories-FF5E5B?style=flat-square&logo=kofi&logoColor=white" alt="Ko-fi"></a>
  </p>
  <p>
    <a href="https://github.com/tuanminh26596/Genshin-helper/releases/latest"><img src="https://img.shields.io/badge/Download-Setup%20(%E2%89%8810%20MB)-0284c7?style=for-the-badge&logo=github&logoColor=white" alt="下载安装包 v5.17.1（约 10.3 MB）" /></a>
    &nbsp;
    <a href="https://tuanminh26596.github.io/Genshin-helper/?lang=zh-hans"><img src="https://img.shields.io/badge/Illustrated%20Encyclopedia-14%20Video%20Guides-d97706?style=for-the-badge&logo=readthedocs&logoColor=white" alt="图鉴 — 14 个互动视频指南" /></a>
    &nbsp;
    <a href="https://discord.gg/DdA4qyvqH3"><img src="https://img.shields.io/badge/Discord-Community-5865F2?style=for-the-badge&logo=discord&logoColor=white" alt="Discord 社区" /></a>
  </p>
  <p>
    <img src="docs/media/demo-v57-en.gif" alt="Genshin-Helper v5.17.1 演示：60 Hz 网页地图同步、大地图路线叠加、实时雷达与攻略卡片、手机副屏，以及 100% 被动视觉识别" width="800" />
    <br/>
    <sub><em>60 Hz 网页地图同步 · 大地图路线叠加 · 实时雷达与攻略卡片 · 手机副屏 · 约 2% CPU，100% 被动识别</em></sub>
  </p>
  <p>
    <a href="#supported-interactive-maps">支持的地图</a>
    &nbsp;·&nbsp;
    <a href="#quick-start">快速开始</a>
    &nbsp;·&nbsp;
    <a href="#hotkeys">热键</a>
    &nbsp;·&nbsp;
    <a href="#quick-troubleshooting">故障排除</a>
    &nbsp;·&nbsp;
    <a href="https://discord.gg/DdA4qyvqH3">Discord</a>
    &nbsp;·&nbsp;
    <a href="#support-the-project">☕ 支持/捐助</a>
  </p>
</div>

> [!TIP]
> **不想看长文？直接看[网页图鉴（14 个视频指南 · VI / EN / JA / RU / 简）](https://tuanminh26596.github.io/Genshin-helper/?lang=zh-hans)！**
> 每个功能都有 10–20 秒短片，配有可点击的步骤说明、即时搜索和一键设置链接。

| 主题 | 直达视频指南 |
| --- | --- |
| **从零开始安装应用与扩展** | [▶ 完整安装视频与加载 `extension`（`Chrome / Edge / Brave / Firefox`）](https://tuanminh26596.github.io/Genshin-helper/?lang=zh-hans#sec-install) |
| **`M` 自动同步与 `Alt+F` 标记** | [▶ 为什么 `M` 只同步位置 + AppSample 自动跳过与 360° 追踪](https://tuanminh26596.github.io/Genshin-helper/?lang=zh-hans#sec-sync) |
| **迷你 HUD、攻略卡片与实时雷达** | [▶ `Alt+H` 攻略卡片、<code>Alt+`</code> 雷达（+2.8× 缩放）与无边框提示](https://tuanminh26596.github.io/Genshin-helper/?lang=zh-hans#sec-hud-radar) |
| **采集路线与大地图 (`M`) 叠加** | [▶ 四标签路线中心、`#gh-route-drawer`、免筛选 `Alt+F` 与绕行 `Alt+V`](https://tuanminh26596.github.io/Genshin-helper/?lang=zh-hans#sec-routes) · [创建并导出 `.ghroute.json`](https://tuanminh26596.github.io/Genshin-helper/?lang=zh-hans#sec-route-export) |
| **12 向跨地图同步与 Paimon.moe 一键导入** | [▶ 迁移点位（`HoYoLAB ↔ 米游社 ↔ AppSample ↔ 空荧酒馆`）+ 一键导入祈愿](https://tuanminh26596.github.io/Genshin-helper/?lang=zh-hans#sec-crossmap) |
| **17 个热键、手柄与问题报告** | [▶ 改键/手柄安全预设 + 保护 UID 的 `Alt+F12` `.zip`](https://tuanminh26596.github.io/Genshin-helper/?lang=zh-hans#sec-hotkeys) |

---

<a id="supported-interactive-maps"></a>

## 支持的互动地图

**Genshin-Helper** 原生支持**四大互动地图**，并在**扩展弹窗 → 第 2 个标签（工具）**中内置 **12 向跨地图进度导入**（`HoYoLAB ↔ 米游社 ↔ AppSample ↔ 空荧酒馆`），可**一键撤销**：

| 互动地图 | 60 Hz 实时同步与雷达 | 内置采集路线 | 标记与攻略（`Alt+F` / `Alt+H` / `Alt+N`） | 12 向进度同步 |
| --- | :---: | :---: | :---: | :---: |
| [**HoYoLAB 互动地图**](https://act.hoyolab.com/ys/app/interactive-map/index.html#/map/2) | ✅ 完整 | ✅ 完整 | ✅ 官方 + 社区 | ✅ 来源与目标 |
| [**米游社大地图**](https://act.mihoyo.com/ys/app/interactive-map/index.html#/map/2) *(国服)* | ✅ 完整 | ✅ 完整 | ✅ 官方中文描述 + 社区 | ✅ 来源与目标 |
| [**AppSample 原神地图**](https://genshin-impact-map.appsample.com/#/) | ✅ 完整 | ✅ 原生路线 | ✅ 自动同步 + 评论 | ✅ 来源与目标 |
| [**空荧酒馆 v3**](https://v3.yuanshen.site/#/) *(yuanshen.site)* | ✅ 完整 | ➖ 通过网页地图 | ✅ 自动同步 + 图片 | ✅ 来源与目标 |

> **提示（导入 Overwolf Travel Guide）：** 在导入器的 **Appsample** 面板中，保持任意 **AppSample** 标签页打开（访客模式即可，无需登录），拖入 `%LOCALAPPDATA%\Overwolf\CefBrowserCache\Default\Local Storage\leveldb` 中的 `.ldb` 和 `.log` 文件（界面内有分步指南），或 `{ collected: { "<id>": <timestamp> } }` 格式的 `.json` 备份。扩展只在浏览器本地解析 Travel Guide 的 `genshin-collected` 键，通过 AppSample 解析坐标，然后同步到 **HoYoLAB** 或**空荧酒馆**（也可经 `HoYoLAB → AppSample` 同步到 AppSample）。

---

## 主要功能（`v5.17.1`）

**Genshin-Helper** 是仅在本地运行、**100% 被动计算机视觉**的**原神（Windows 10/11 x64）**辅助工具。它采用纯 Rust 编写（`0` 个外部 DLL，约 `2%` CPU，待机时 `0%`），实时追踪你的位置和 360° 镜头朝向，不读取游戏内存、不注入 DLL，也不发送模拟输入。

- **多地图 60 Hz 同步（`VI / EN / JA / RU / 简`）、空之神殿与手动楼层锁定：** 在 HoYoLAB、米游社、AppSample 与空荧酒馆间即时同步（包括空之神殿/地图 37），完整本地化，流畅的 60 fps 追踪 + HDR 色调映射，自动恢复地图数据，识别传送目的地（网页地图在加载画面期间即切换），并可用 `Alt + B` / `Shift + 右键点击` 锁定地下楼层。
- **动态专注模式（`★`）与 4K 实时雷达（``Alt + ` ``）：** 在网页地图筛选面板中为分类加星，迷你 HUD 与雷达就只引导专注的目标（其他可见点位仍可用 `Alt + V` 前往）；默认关闭的 60 fps 雷达可清晰适配 4K/HiDPI，带雪地对比描边、官方图标、`▲`/`▼`/`↕` 楼层标识，并可在全屏地图 (`M`) 上投射路线。
- **游戏内点位视频（`Alt + H`，可选开启）：** 直接在迷你 HUD 上观看宝箱获取或解谜方法：只循环播放当前点位的片段，按住 `Alt` 可暂停、拖动进度或开启声音（视频来自 AppSample 评论与空荧酒馆）。
- **跟着攻略视频走（视频跟随播放，实验性，可选开启）：** 在 YouTube 或 Bilibili 打开宝箱全收集视频：应用读取视频里的小地图，在雷达和地图上显示 UP 主的位置，落后时暂停，追上后继续。视频也能以鼠标穿透的窗口悬浮在游戏上（按住 `Alt` 控制）。战斗时迷你 HUD、雷达和视频会自动变淡。
- **路线中心（16 个神瞳路线包与角色搜索）、12 向同步与 Paimon.moe：** 16 个一键自动排序的神瞳/供奉物路线包（跳过 HoYoLAB / 米游社已标记点位，可预览地表/地下），扩充的 BetterGI 目录（食材、木材、钓鱼 + 6 个精选包），角色名搜索（`芙宁娜`、`玛薇卡`、`那维莱特`…），分页，走到采集点即自动计为完成，已刷新的路段自动重新开始（`12h`/`24h`/`48h`/`72h`），12 向点位迁移（+ Overwolf Travel Guide `.ldb`/`.log`/`.json`），一键导出你在 HoYoLAB / 米游社 / AppSample 上的全部自建点位（`.ghpins.json`），以及无需 PowerShell 的 Paimon.moe 祈愿导入。
- **内置大地图（`Alt + M` — 免浏览器模式）：** 无需打开浏览器，直接在应用内打开交互式大地图 — 完整点位筛选、攻略、路线、设置、144 Hz 流畅滑动、传送瞬间定位，日后打开 HoYoLAB、米游社、空荧酒馆或 AppSample 时免登录自动双向同步。
- **控制中心、精简托盘、随 Windows 启动、OBS 提示与手柄：** 无需滚动的弹窗（语言下拉菜单、键盘与手柄热键自动保存）；精简为 5 项的 Windows 托盘（状态、大地图、启动原神、暂停/恢复、退出；双击打开大地图）；在弹窗（工具标签）与大地图设置间同步的 **随 Windows 启动** 开关；遵循 OBS 设置的提示，`Esc` 退出 `Alt + F3` 编辑模式；滚轮缩放迷你 HUD（80–200%）；问题报告小地图预览；只读 `XInput` + HID（`DualSense`、`DualShock 4`、`Switch Pro`）。
- **手机局域网副屏（`:8766`）、已签名 `.xpi` 与经校验的更新：** Wi-Fi 二维码手机地图，6 位 PIN 自动提交，底部楼层选择面板与拇指操作栏，Mozilla 签名的 Firefox `.xpi`，`SHA256SUMS.txt` + GitHub 构建来源证明，静默自动更新恢复，以及免 UAC 的计划任务（`GenshinHelper_Elevated`）。

> 完整技术说明与截图：请看**[图鉴](https://tuanminh26596.github.io/Genshin-helper/?lang=zh-hans#sec-popup)**。

| 游戏内迷你 HUD、攻略卡片与实时雷达路线 | 100% 被动识别实证（约 2% CPU · 181 MB 内存） |
| :---: | :---: |
| <img src="docs/media/v57-radar-guide-en.jpg" alt="游戏内迷你 HUD、攻略卡片，以及带路线叠加的悬浮实时雷达" width="100%" /><br/><sub>360° 迷你 HUD、攻略卡片（<code>Alt + H</code>）与实时雷达上的彩色路线</sub> | <img src="docs/media/v57-cv-proof-en.jpg" alt="任务管理器显示约 2% CPU、181 MB 内存，且被动识别在播放视频时也能工作" width="100%" /><br/><sub>播放录制视频时也能追踪，完全不访问游戏进程/内存</sub> |

<details>
<summary><strong>📸 更多截图：大地图路线叠加、手机副屏与扩展控制中心</strong></summary>
<br/>

| 路线直接绘制在大地图 (`M`) 上 | 手机局域网副屏（路线 + 点位攻略） |
| :---: | :---: |
| <img src="docs/media/v57-mmap-route-en.jpg" alt="HoYoLAB 采集路线直接叠加在游戏内全屏地图 M 上" width="100%" /><br/><sub>当前采集路线与最近的传送点直接显示在地图（<code>M</code>）上</sub> | <img src="docs/media/v57-lan-mobile-en.jpg" alt="手机局域网副屏显示同步的路线地图和点位攻略面板" width="100%" /><br/><sub>用手机/平板扫描本地 Wi-Fi 二维码，即可查看 1:1 实时地图、点位攻略并快速标记</sub> |

<p align="center">
  <img src="docs/media/extension-popup.jpg" alt="简洁的 HoYoLAB 互动地图与扩展控制中心弹窗" width="88%" />
  <br/>
  <sub><em>简洁互动地图上的 MV3 扩展控制中心弹窗</em></sub>
</p>
</details>

---

<a id="quick-start"></a>

## 快速开始

> ▶ **更喜欢看视频？** 请跟随**[完整安装视频指南](https://tuanminh26596.github.io/Genshin-helper/?lang=zh-hans#sec-install)**（含 `chrome://extensions` / `about:addons` 一键复制按钮）。

1. **安装桌面应用：** 从 [**GitHub Releases**](https://github.com/tuanminh26596/Genshin-helper/releases/latest) 下载 **`GenshinHelper-Setup-v5.17.1.exe`**（约 `10.3 MB`），以**管理员身份**运行 *（没有主窗口，在系统托盘 `^` 中安静运行；首次运行会下载约 15 MB 公开地图数据）*。
2. **加载扩展（只需一次）：** 安装程序会自动打开安装指南：
   - **Chrome / Edge / Brave：** 打开 `chrome://extensions` → **开发者模式** → **加载已解压的扩展程序** → 选择安装目录中的 **`extension` 文件夹**（`C:\Program Files\Genshin Helper\extension`，不是 `manifest.json`）→ 固定图标。
   - **Firefox 140+：** 将 Releases 中经 Mozilla 签名的 **`GenshinHelper-Firefox-v5.17.1.xpi`** 拖到 Firefox / `about:addons`。
3. **打开地图并确认 `ON`：** 打开 **HoYoLAB**、**米游社**、**AppSample** 或**空荧酒馆 v3**（已打开则按 `F5`），确认弹窗中显示绿色 **`ON`**。
4. **无边框 + 按 `M`：** 将原神设为**无边框窗口** *（或点击第 2 个标签中的**无边框启动**）* → 按一次 **`M`**（约 1 秒）→ 开始探索！ *（更新时：重新运行安装包，然后在 `chrome://extensions` 点击**重新加载 ↻**。）*

> 切换为简体中文：点击扩展弹窗右上角的 **`简`**，或在托盘菜单中选择**语言 → 简体中文**。系统语言为简体中文时会自动使用。

<details>
<summary><strong>🛠️ 从源码构建（Rust 1.92+ / Edition 2024）、命令行参数与配置</strong></summary>
<br/>

前置条件：[Rustup（`msvc` stable）](https://rustup.rs/) 和 Visual Studio Build Tools（C++ 工作负载）。

```powershell
git clone https://github.com/tuanminh26596/Genshin-helper.git
cd Genshin-helper

Copy-Item config.example.json config.json
cargo build --manifest-path rust/Cargo.toml --release -p gh-app -p gh-host
# 可选：预先下载地图数据（首次启动时也会自动执行）：
cargo run --manifest-path rust/Cargo.toml --release -p gh-app -- --sync-data
# 为未打包的 extension/ 注册开发用 Native Messaging 主机：
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/register_dev_native_host.ps1
```

直接启动 `GenshinHelper.exe`（会自动请求 UAC；用 `--no-elevate` 或 `GH_NO_ELEVATE=1` 跳过；用 Inno Setup 6 运行 `installer/build_release.ps1` 可构建 `dist/installer/GenshinHelper-Setup-v5.17.1.exe`）。

- **命令行参数：** `--sync-data`、`--no-tray`、`--standby`、`--minimized`、`--record-minimap <SECONDS>`、`--port <PORT>`、`--lan-port <LAN_PORT>`、`--config <PATH>`、`--no-mutex`、`--no-elevate`。
- **`hoyolab_sync`（`config.json`）：** 启动时自动检查 HoYoLAB `map_version`（`"auto_check_on_startup": true`，`"auto_update_mode": "notify_only"` | `"auto_download"` | `"off"`）。

</details>

> 🐧 **Linux（实验性，由社区维护，尽力支持；维护者仅在 Windows 上测试）：** 桌面应用也可在 Linux 上运行，游戏通过 Proton/Wine (XWayland) 运行，并需要支持 layer-shell 的 Wayland 合成器（已在 Hyprland 与 Firefox 上测试）。使用 `scripts/install_linux.sh` 构建和安装；设置方法与当前限制见 [**docs/linux.md**](docs/linux.md)。

---

<a id="hotkeys"></a>

## 默认热键（`v5.17.1`）

左手 `Alt` 组合键，不含 Shift/Ctrl，可在**扩展弹窗 → 第 4 个标签（热键）**中完全自定义（包括**手柄**组合键）：

| 操作 | 默认 | 用途 |
| --- | --- | --- |
| **内置大地图（免浏览器）** | `Alt + M` | 打开/关闭应用内置交互式大地图（无需浏览器；与网页地图双向自动同步）。 |
| **标记/撤销 HUD 目标** | `Alt + F` / `Alt + T` | 在桌面与网页地图上标记当前目标（>25 m 需再按一次确认）/撤销上次标记。 |
| **攻略卡片/切换攻略** | `Alt + H` / `Alt + N` | 开关攻略卡片（提示、截图或点位视频）/在任意地图上切换下一条提示或图片。 |
| **锁定目标/取消锁定** | `Alt + E` / `Alt + F2` | 像网页地图的「导航」一样锁定当前显示的点位，直到你标记它。再按可移动锁定：先是镜头前方的点位（由近到远），然后是周围的点位。在两次按键之间转动镜头即可瞄准，每轮每个点位只出现一次/清除锁定并回到最近的点位。 |
| **上一/下一路段** | `Alt + F5` / `Alt + F6` | 切换到当前采集路线的上一段或下一段（循环）。 |
| **绕行附近点位/停止路线** | `Alt + V` / `Alt + F7` | 临时锁定/切换附近路线外的宝箱或神瞳，不丢失路线进度/立即清除当前路线。 |
| **实时雷达/迷你 HUD** | ``Alt + ` `` / `Alt + X` | 开关 60 fps 悬浮实时雷达（默认关闭）/显示或隐藏迷你 HUD。 |
| **编辑布局/切换窗口** | `Alt + F3` / `Alt + Q` | 拖动迷你 HUD 与雷达；在迷你 HUD 上滚动滚轮可缩放（80–200%），拖动雷达边缘可调整大小（首次同步前也可用）/在游戏与地图标签页之间切换焦点。 |
| **切换洞穴楼层/问题报告（`.zip`）** | `Alt + B` / `Alt + F12` | 无需 Alt-Tab，依次切换重叠的洞穴楼层 → 地表 (`G`) → 自动/生成已模糊 UID 的诊断 `.zip`，用于 Discord `#report-a-bug`。（打开地图 `M` 会自动同步位置与洞穴楼层。） |

- **全部 17 个热键 + 手柄安全预设与实时冲突提示：** 见**[图鉴](https://tuanminh26596.github.io/Genshin-helper/?lang=zh-hans#sec-hotkeys)**（`M` 只同步位置，`Alt + F` 才会标记收集点位）。

<details>
<summary><strong>⚙️ 游戏按键保护、手动楼层锁定与 OBS / NVIDIA 录制提示</strong></summary>
<br/>

- **游戏按键不受影响：** `Alt + F2` / `Alt + F3` / `Alt + F5` / `Alt + F6` 与原神的 F2（多人游戏）、F3（祈愿）、F5（活动）和 F6（千星奇域）共用按键，但游戏处于前台时应用会拦截该键，因此不会打开菜单，即使按住 `Shift` 冲刺也一样。如果其他程序（NVIDIA / AMD 浮窗、Discord、Steam 或任何使用全局快捷键的应用）占用了你的热键，热键标签会发出警告并推荐空闲按键。更新会保留你自己设置的热键。
- **手动设置位置与楼层锁定：** 在游戏内按 **`Alt + B`**，无需 Alt-Tab 即可依次切换重叠的地下楼层 → 地表 (`G`) → 自动；或在网页地图任意位置 **`Shift + 右键点击`**（或使用工具栏的**设置位置**按钮），手动设置角色位置并锁定楼层。
- **录制提示：** 使用 OBS / `Win+Shift+S` / 屏幕共享时，请在弹窗的控制标签中开启**在截图和录像中显示**。使用 NVIDIA `Alt + F9` 时，还需在 NVIDIA 浮窗 (`Alt + Z`) → 设置 → 隐私控制中开启**桌面捕获**。

</details>

---

## 快速故障排除

<details id="quick-troubleshooting">
<summary><strong>❓ 常见安装问题与解决方法（扩展文件夹、HUD 不显示、地下楼层、云游戏）</strong></summary>
<br/>

1. **「我该在 Chrome 中加载哪个扩展？」**
   **无需**从 Chrome 应用商店另外下载任何东西。安装程序已将扩展复制到 `C:\Program Files\Genshin Helper\extension`。在 `chrome://extensions` 开启**开发者模式** → **加载已解压的扩展程序** → 选择该 **`extension` 文件夹本身**（不是其中的文件）。需要再次查看路径？打开**开始菜单 → Genshin Helper → 浏览器扩展安装指南**。
2. **「启动 GenshinHelper.exe 后什么都没打开！」**
   这是设计如此：启动时**没有主窗口** — 请在 **Windows 系统托盘**（时钟旁的 `^` 箭头）中找到 Genshin Helper 猫咪图标。按 **`Alt + M`** 或双击托盘图标即可打开内置大地图（无需浏览器），网页地图同步则通过已固定的**浏览器扩展弹窗**控制。
3. **「迷你 HUD 或实时雷达没有显示在原神上」**
   - 确认原神设为**无边框窗口**（独占全屏会阻止 Windows 分层浮窗；可用弹窗中的**无边框启动**）。
   - 请记住**实时雷达默认关闭** — 按 ``Alt + ` ``（或在弹窗中开启），并确认迷你 HUD 没有被 `Alt + X` 隐藏。
   - 确认 `GenshinHelper.exe` 以**管理员身份**运行（UIPI 要求）。
4. **「地下/多层位置不同步」**
   短按 **`M`** 重新定位，或在网页地图上 **`Shift + 右键点击`** 设置准确位置并锁定当前楼层。
5. **「能用于 GeForce NOW / 录制的视频吗？」与报告问题**
   可以 — 因为视觉识别只读取屏幕像素，只要小地图清晰且未被遮挡，就能在 **GeForce NOW** / 串流 / 视频播放中追踪。如有异常，请按 **`Alt + F12`**（或点击弹窗中的**报告问题**）生成已模糊 UID 的 `.zip`，并在 Discord [#report-a-bug](https://discord.gg/FSG2untYs5) 开一对一私密工单。

</details>

---

## 工作原理、隐私与风险

- **100% 被动设计 — 如实说明风险：** 作者每天自用，**零游戏内存读写**、**零 DLL 注入**、**零 DirectX 钩子**，也**不向游戏发送任何 `SendInput`**。但这仍是与 HoYoverse 无关的**非官方第三方工具** — 没有人能保证封号风险为 0%；**请自行斟酌并自负责任。**
- **零登录/零遥测：** 除你主动触发的地图操作外，绝不读取 HoYoLAB/AppSample/空荧酒馆的密码或浏览器 Cookie；仅绑定本机 `127.0.0.1:8765`；诊断包（`Alt + F12`）会自动模糊 UID 角落。
- **开放构建与 SmartScreen：** 未签名且使用全局热键（`WH_KEYBOARD_LL`）的开源程序可能触发 Windows SmartScreen。官方版本附有 `SHA256SUMS.txt` + GitHub 构建来源证明，可以审查，也可以从源码自行构建。

<details>
<summary><strong>📋 完整兼容性表、免责声明与系统架构</strong></summary>
<br/>

| 设置/环境 | 状态 | 行为与建议 |
| --- | --- | --- |
| **无边框窗口/窗口化** | 完全支持 | 推荐用于迷你 HUD、实时雷达、大地图路线叠加与单显示器游玩。 |
| **独占全屏** *（系统限制）* | 无浮窗 | Windows DWM 会阻止分层 HUD。请使用内置的**无边框启动**按钮（`-popupwindow -screen-fullscreen 0`）。 |
| **管理员/UIPI** *（Windows 限制）* | 需同为管理员 | 安装程序会创建 `GenshinHelper_Elevated` 计划任务，免 UAC 唤醒（卸载时完全移除）。 |
| **Windows HDR / 自动 HDR** | 完全支持 *（自动 WGC）* | 通过 DXGI（`IDXGIOutput6`）自动检测 HDR，捕获 16-bit 浮点 WGC 并进行色调映射；SDR 下回退到 GDI `SRCCOPY`。 |
| **宽高比/DPI/输入/旋转** | 完全支持 | 支持 `16:9`、`16:10`、`21:9`、`4:3`，`100%–200%` DPI，键鼠与手柄（XInput + HID），小地图锁定正北与跟随视角。 |

- **NVIDIA 浮窗改绑：** 仅在弹窗中明确确认后执行，自动备份并可一键恢复。
- **范围与许可证：** Windows 10/11 64 位 PC 客户端（Linux：实验性，见 [docs/linux.md](docs/linux.md)）；以 [MIT 许可证](LICENSE)**按原样 (AS IS)** 发布。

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

- **社区（Discord）：** [加入 Discord 服务器](https://discord.gg/DdA4qyvqH3)
- **文档：** [extension/README.md](extension/README.md) · [CONTRIBUTING.md](CONTRIBUTING.md) · [SECURITY.md](SECURITY.md) · [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)

</details>

---

<a id="support-the-project"></a>

## 支持本项目

Genshin-Helper **100% 免费、开源、无广告**。无论是否捐助，所有功能都对所有人开放。如果觉得好用，可以请我喝杯咖啡，支持编写和维护所花的时间。捐助完全自愿，并非购买本软件或任何原神内容：

| 国际支持者 | 越南支持者（MoMo / VietQR） |
| :---: | :---: |
| <a href="https://ko-fi.com/minmories"><img src="https://img.shields.io/badge/Support%20on%20Ko--fi-minmories-FF5E5B?style=for-the-badge&logo=kofi&logoColor=white" alt="在 Ko-fi 支持" /></a><br/><br/><strong>Ko-fi：</strong> <https://ko-fi.com/minmories><br/><strong>GitHub Sponsors：</strong> <code>@tuanminh26596</code> <em>（等待审核）</em><br/><strong>Discord：</strong> <https://discord.gg/DdA4qyvqH3><br/><br/><sub>完全自愿 — 感谢你让这个项目持续下去！</sub> | <img src="assets/donate/momo_qr.jpg" alt="MoMo VietQR 支持" width="180" /><br/><sub>使用 MoMo 或任意越南银行应用扫码</sub> |
