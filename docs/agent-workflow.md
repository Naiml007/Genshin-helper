# Hồ sơ workflow agent: Genshin-Helper

Khung chung: `Docs/review-workflow.md` trong repo crew (commit `20eb3a9`). File này chỉ ghi phần riêng của
Genshin-Helper. **Chỉ người dùng được sửa** mục "Cấp tin cậy" và mục "Cửa một chiều".

## Mục tiêu

Yêu cầu gốc của người dùng (2026-11-26):

> hiện tại dự án đã phình to và bắt đầu phức tạp và tôi không thể nào ngồi test thật hết tất cả các tính năng mới ra. May mắn thay engine chính của chúng ta có thể hoạt động ngay cả khi không bật game mà có thể dùng video. Tôi nghĩ đã đến lúc chúng ta cần phải build một bộ test hay giả lập Khủng để cho các agent thay tôi làm công việt test thật đảm bảo đầu ra chính xác gần bằng hoặc như thực tế . tôi cần bạn suy luận phân tích sâu  để đưa ra kiến trúc/ giải pháp cho yêu cầu của tôi .

Diễn giải thành việc đo được: agent thay người dùng test thật bằng cách phát lại các bản quay qua đúng code
production (`run_tick_worker`) bằng `gh-sim`. "Đúng" nghĩa là kết quả replay khớp với baseline đã được người dùng
duyệt. Mỗi vùng tính năng chưa có phiên quay phủ thì chưa được tính là "đã test" (xem mục "Ngoài phạm vi gate").
Đích cuối: gate phủ đủ các tính năng để agent tự commit hoặc merge những thay đổi thuộc cửa hai chiều (khung §2).
## Cấp tin cậy hiện tại

`1` (làm trong worktree, người duyệt rồi commit). Đặt ngày 2026-11-27. Lý do: chưa có số liệu trong
`crew_scorecard`, vì việc đến giờ chạy trong IDE, không qua crew.

## Gate

Lệnh kiểm duy nhất và trung lập công cụ cho mọi agent hoặc người dùng: `pwsh -NoProfile -File scripts/check.ps1`. Mặc định (`-Tier auto`) tự chọn bước kiểm dựa trên các file đã đổi so với `main`, chạy từ rẻ đến đắt theo thứ tự cố định và dừng ngay ở lỗi đầu tiên. Dùng `-Tier full` trước khi gộp nhánh, `-Checks <list>` / `-QaOnly <session>` khi lặp nhanh, `-DryRun` để xem kế hoạch, `-SelfTest` để tự kiểm script, và thêm `-WebBench` / `-ProviderLive` khi cần chạy kiểm thử mạng/cổng live.

| Tên | Lệnh | Phạm vi | Trong `check.ps1` |
|---|---|---|---|
| guards | chặn `rust/target`, tăng `#[ignore]`, sửa `qa_baseline.json`/`verified_gt.json` (trừ `-AllowBaselineChange`) | toàn repo | luôn chạy |
| audit | `.\.venv\Scripts\python.exe scripts/audit_release.py --strict-ip` | toàn repo | luôn chạy |
| ext-i18n | `.\.venv\Scripts\python.exe tests/verify_i18n_and_ext_v5.py` | `extension/**` | auto theo path |
| multimap-unit | `node tests/multimap_unit.mjs` (đối chiếu 44 vector `tests/fixtures/multimap/transform_vectors.json` từ Rust, sandbox `node:vm` trên `coord_transform.js` + `providers_registry.js`; chỉ `fail` chặn, `known-fail` chỉ báo) | `extension/**`, `tests/multimap_unit.mjs`, `tests/fixtures/multimap/**`, `rust/crates/gh-core/src/map_bridge.rs` | auto theo path |
| clippy | `cargo clippy --manifest-path rust/Cargo.toml --workspace --all-targets -- -D warnings` | `rust/**` | auto theo path |
| nextest | `cargo nextest run --manifest-path rust/Cargo.toml --workspace` | `rust/**` | auto theo path |
| frames | `gh-sim frames` (bộ fixture ảnh tĩnh trong `tests/frame_fixtures/*.json`: bố cục HUD 16:9/21:9 và định vị M-Map; chỉ `fail` chặn, `known-fail`/`xpass` chỉ báo) | `rust/crates/gh-sim/**`, `rust/crates/gh-core/src/ui_layout.rs`, `rust/crates/gh-cv/**`, `tests/frame_fixtures/**` | auto theo path |
| provider-fixtures | `node tests/provider_dom_fixtures.mjs` (chạy offline `provider_runtime.js` + `coord_transform.js` trong Chromium headless với DOM/store thật đã làm sạch của AppSample & Kongying v3 trong `tests/fixtures/providers/**`, cách ly HoYoLAB, khóa mục tiêu và đánh dấu/bỏ đánh dấu; chỉ `fail` chặn, `known-fail` chỉ báo) | `extension/**`, `tests/provider_dom_fixtures.mjs`, `tests/fixtures/providers/**`, `tests/fixtures/multimap/**` | auto theo path |
| player | `node tests/player/run.mjs` (người chơi giả: cả app thật + extension thật trên trang HoYoLAB thật, game phát từ bản quay theo thời gian thực; xem `tests/player/README.md`; cần mạng) | `extension/**`, `rust/**` (trừ `gh-linux`, `gh-host`), `assets/**`, `tests/player/**` | auto theo path |
| player-long | `node tests/player/long_session.mjs` (18 bản quay phát liền trong một app và một trình duyệt, khoảng 5 phút; trượt khi bộ nhớ, handle, luồng, DOM hoặc độ trễ cứ tăng dần) | trước khi phát hành; khi sửa cache, luồng nền hoặc listener của trang | chạy tay (`-LongSession`) |
| replay-qa | `gh-sim qa --sessions scratch\qa_sessions --data-dir data --ffmpeg <ABS>` (gate từng frame + độ giật mũi tên/nón; cột `Prov` kiểm tra diff trên `ENGINE_PROVENANCE_PATHS`, cột `Truth` kiểm tra độ chính xác tham khảo đối chiếu `tests/verified_gt.json`/anchor/vật lý; chạy các kịch bản trong `tests/scenarios`, chỉ `fail` làm qa thất bại, `known-fail` và `xpass` chỉ báo) | `rust/crates/gh-cv/**`, `rust/crates/gh-app/**`, `rust/crates/gh-sim/**`, `rust/crates/gh-core/src/ui_layout.rs`, `tests/scenarios/**` | auto theo path (`qa`) |
| e6 (đang `#[ignore]`) | lệnh chạy e6 kèm `--run-ignored`, cần xác nhận lại | `rust/crates/gh-cv/**` | chạy tay (`--run-ignored`) |
| web-bench | `pwsh -File scripts\web_bench.ps1 -Scenario scratch\web_scenario_all.json` (thêm `-Minimize` để mô phỏng tab bị ẩn sau game); cần tắt GenshinHelper vì dùng cổng 8765 | `extension/**`, `rust/crates/gh-net/**`, `rust/crates/gh-app/src/{tracking_loop,callbacks}.rs` | tùy chọn (`-WebBench`) |
| provider-live | `node tests/miyoushe_live_smoke.mjs` (Miyoushe thật, khách: khởi động, mũi tên, ghim, Alt+F, link tuyến) và `node tests/provider_live_smoke.mjs` (Chromium headless tải `extension/` thật với AppSample, Kongying v3 và HoYoLAB; kiểm hiệu chuẩn, `SYNC_POSITION_ONLY`, đánh dấu khách, đi bộ 8 hướng đo mũi tên/nón camera qua `latLngToContainerPoint`, và replay tham khảo ~200 frame `sess_20261127_211043`; cần mạng) | `extension/**`, `tests/provider_live_smoke.mjs` | tùy chọn (`-ProviderLive`) |
| ext-smoke | `node tests/extension_dom_fixtures.mjs` + `node tests/extension_browser_smoke.mjs` (DOM popup HoYoLAB EN/VI trong `tests/fixtures/hoyolab_popup/**` và Chromium headless mô phỏng app; DOM chỉ `fail` chặn, `known-fail`/`xpass` chỉ báo) | `extension/**`, `tests/extension_browser_smoke.mjs`, `tests/extension_dom_fixtures.mjs`, `tests/fixtures/hoyolab_popup/**` | auto theo path |
| blackbox | `.\.venv\Scripts\python.exe tests/test_blackbox_contracts.py --server-exe <exe> --host-exe <exe>` (81 test, 4 tầng: route, biên, phối hợp nhiều tính năng, kịch bản) | `rust/crates/gh-net/**`, `rust/crates/gh-app/**` | auto theo path |

`replay-qa` chạy khoảng 5,5 phút cho 12 phiên (đo 318 s ngày 2026-11-27). Nên giữ nó làm gate cho các glob CV,
không chạy cho mọi thay đổi. Thứ tự chạy theo mục "Test ladder" trong `AGENTS.md` và `CLAUDE.md`.

## Cửa một chiều cụ thể

| Đối tượng | Nhóm | Ràng buộc hiện tại | Lớp cứng nhất? |
|---|---|---|---|
| `scratch\qa_sessions\` (7 phiên, **là bản duy nhất**: `session_rec\` gốc đã bị xóa, thư mục này bị `.gitignore`, 4 phiên `libx265` đã mất màu so với bản gốc) | xóa dữ liệu | chỉ là lời dặn "tránh `git clean -fdx`" | **chưa**. Đề xuất: sao lưu sang ổ khác và đặt ACL chỉ cho đọc |
| `gh-sim qa --bless`, `blessed_poses.jsonl` | đổi đáp án đúng | mục `policy` trong `qa_baseline.json` | chưa. Đề xuất: gate so sha256 của baseline với một bản tham chiếu chỉ người được cập nhật |
| ngưỡng trong `tests/qa_baseline.json`, `tests/verified_gt.json` | nới ngưỡng, đổi đáp án đúng | mục `policy` | chưa. Đề xuất như trên |
| thêm `#[ignore]` hoặc skip test | nới ngưỡng | không có | chưa. Đề xuất: lint hoặc gate đếm số `#[ignore]` |
| GitHub Release, `SHA256SUMS.txt`, auto-updater | phát hành | thao tác tay | gần như đủ (người tự làm) |

## Bản đồ phủ test (thước đo "xong" của mục tiêu)

Bản đồ nằm ở `tests/feature_coverage.json` và được `guards` kiểm mỗi lần chạy `check.ps1`. Danh sách chức năng
đọc thẳng từ code (phím tắt, nút trong popup và các trang, đường HTTP, menu khay, lớp phủ), nên thêm chức năng mà
quên test thì cổng báo đỏ. Mức:

- `e2e`: có hành trình trong `tests/player/journeys/` (hoặc test tương đương) dùng chức năng đó trên app và
  extension thật, như người chơi, và kiểm cái người chơi thấy.
- `part`: chỉ có test từng phần. `none`: chưa có gì.

Lệnh: `scripts/check_feature_coverage.py --report` (còn thiếu gì), `--hand-list --base main` (thay đổi này còn việc
gì phải thử trong game thật). Agent chỉ được nói "đã kiểm như chơi thật" cho chức năng mức `e2e`, và chỉ nhờ người
dùng thử đúng những việc trong `--hand-list`.

Vị trí và hướng do `qa` giữ (từng frame so với mốc đã duyệt), tốc độ theo đồng hồ thật do các hành trình `arrive-*`
giữ. GameEnv và Arena chưa làm; chỉ làm khi có lỗi cần tới.

## Nhật ký thay đổi workflow

| Ngày | Thay đổi | Số liệu dẫn tới |
|---|---|---|
| 2026-11-27 | Tạo hồ sơ, đặt cấp 1 | Vụ mất bản quay gốc sau một câu "đồng ý dọn dẹp" chung chung |
| 2026-11-27 | Thêm bản đồ phủ test và các gate `web-bench`, `ext-smoke`, `ext-i18n`, `blackbox`. Lỗi tìm thấy chỉ ghi vào dev note kèm ca test, không sửa ngay | Người dùng thấy agent sửa hết tính năng này tới tính năng khác thay vì hoàn thành bộ test |
| 2026-11-27 | Bản quay ghi `provenance` (commit, nguồn dữ liệu, hash dữ liệu) và chép bộ dữ liệu app đang dùng; replay dùng bộ đó, `qa` thêm cột `Prov` (chỉ để xem) | Điều tra bước 3: `011544` lệch vì baseline live từ build cũ; replay đọc `data/` của repo trong khi app cài đặt đọc `%LOCALAPPDATA%`, dùng dữ liệu đã cài thì lệch trạng thái giảm 20–30 % |
| 2026-11-27 | Bộ ghi giữ mọi tick `Settling` của M-Map và đếm tick bị bỏ (cột `Unrec`); replay phát lại hotkey và dữ liệu web qua đúng hàm của app (cột `Nav`); thêm kịch bản `tests/scenarios` với `known-fail`/`xpass` không chặn qa | 32/42 lần đồng bộ lúc chơi thật nằm trên tick không được ghi; replay chưa phát hotkey nên Nav HUD chỉ có unit test; người dùng chọn lỗi đã biết báo `known-fail` thay vì làm qa đỏ |
| 2026-11-27 | Thêm lệnh kiểm duy nhất trung lập công cụ `scripts/check.ps1` và checklist quay phiên `docs/recording-checklist.md`; gia cố các test nhạy tải (`507/507` × 2 lượt ở 48 luồng); gộp trùng SHA-256 (`gh-net` dùng lại `gh-core`); sửa lỗi `Alt+F6` (`clear_user_locks()`) | Nhu cầu một lệnh kiểm dùng chung cho mọi agent; 3 nhóm test chập chờn khi chạy song song toàn workspace; lỗi `Alt+F6` không gỡ khóa `Alt+E` trong kịch bản `011805` |
| 2026-11-27 | Thêm cổng `frames` (`gh-sim frames`, ảnh tĩnh HUD 21:9/16:9 & M-Map map 40); mở rộng `ext-smoke` với `tests/extension_dom_fixtures.mjs` trên popup DOM EN/VI thật; thêm `UiFrameSnapshot` + 4 kịch bản `Alt+H/F7/X/`` ` trên `011805`; giới hạn kiểm tra `Prov` vào `ENGINE_PROVENANCE_PATHS` và sửa `build.rs` đọc runtime `CARGO_MANIFEST_DIR`; sửa `initial_state` + đồng hồ mô phỏng xác định cho nav replay và thêm kịch bản `210432` `known_bug`; thêm cột thông tin `Truth` trong `gh-sim qa` | Đóng các khoảng trống kiểm thử ngoại tuyến (bố cục 21:9, nút `"Mark Pin"` tiếng Anh, chuyển trạng thái UI/Radar, chứng cứ provenance, sai lệch `nav` không tất định và `carried_over`, bẫy false-lock/nhảy cóc M-Map trên map 40) mà không sửa logic CV/extension đang khóa |
| 2026-11-28 | Thêm bộ kiểm thử đa nguồn bản đồ (`multimap-unit` đối chiếu 44 vector Rust↔JS, `provider-fixtures` offline trên fixture AppSample/Kongying v3 chụp thật, `provider-live` opt-in gồm đi bộ 8 hướng đo hướng mũi tên/nón camera & replay ~200 frame trên 3 map, mở rộng unit Rust + `blackbox` cách ly đa tab); tích hợp vào `scripts/check.ps1` (`-ProviderLive`, `-SelfTest`) | Phủ hoàn chỉnh tính năng đa provider (`8a94645`, `7ba18f0`) hoàn toàn từ kiểm thử và khóa 3 lỗi thực tế (`providers_registry.js` `includes('hoyolab.com')`, `provider_runtime.js` phân loại hầm theo `m.level`, `pin_guide.rs` `fetch_sync` thiếu `is_fetchable_id`) bằng `known-fail`/tài liệu không sửa code production |
| 2026-12-25 | Thêm "người chơi giả" (`tests/player`, `gh-sim play-host`) và bản đồ phủ test máy đọc được, thay bảng viết tay | Người dùng không còn thời gian thử tay từng bản build; các lỗi họ bắt được bằng tay (M không bíp, popup không mở, HUD tắt sau dịch chuyển) đều nằm ở chỗ ghép cả app lại, nơi chưa test nào chạy tới |
