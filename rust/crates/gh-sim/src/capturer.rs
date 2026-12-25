//! Deterministic [`FrameCapturer`] implementation backed by recorded frames.
//!
//! Strictly returns `None` for any capture region not fully contained within the current
//! recorded frame bounds (never synthesizing black fallback images) and tracks exact
//! served/unserved counts by region category for transparency in `report.json`.

use gh_app::capture_backend::FrameCapturer;
use gh_core::frame::{FrameBuf, PixelFormat, RectI32};
use gh_cv::map_state::MapScreenStateMachine;
use gh_win32::wgc_hdr::WgcWindowCaptureOutcome;
use serde::{Deserialize, Serialize};
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServedCaptures {
    pub region_bgr: u64,
    pub region_bgra: u64,
    pub wgc_window: u64,
}

impl ServedCaptures {
    pub fn total(&self) -> u64 {
        self.region_bgr + self.region_bgra + self.wgc_window
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnservedCaptures {
    pub close_or_slider_probe: u64,
    pub full_frame: u64,
    pub minimap_oob: u64,
    pub wgc_window: u64,
    pub other_oob: u64,
    pub empty_frame: u64,
}

impl UnservedCaptures {
    pub fn total(&self) -> u64 {
        self.close_or_slider_probe
            + self.full_frame
            + self.minimap_oob
            + self.wgc_window
            + self.other_oob
            + self.empty_frame
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureCoverageStats {
    pub served: ServedCaptures,
    pub unserved: UnservedCaptures,
}

struct Slot {
    frame: Option<FrameBuf>,
    multi_roi: Option<Vec<(RectI32, FrameBuf)>>,
    origin_x: i32,
    origin_y: i32,
    client_w: i32,
    client_h: i32,
    is_hdr: bool,
    roi_cache_miss: bool,
    track_rois: Option<Vec<RectI32>>,
    tick_needed_full: bool,
    tick_used_roi_mask: u32,
    stats: CaptureCoverageStats,
}

fn rect_contains(outer: RectI32, left: i32, top: i32, width: i32, height: i32) -> bool {
    let Some(req_ex) = left.checked_add(width) else {
        return false;
    };
    let Some(req_ey) = top.checked_add(height) else {
        return false;
    };
    let Some(out_ex) = outer.x.checked_add(outer.width) else {
        return false;
    };
    let Some(out_ey) = outer.y.checked_add(outer.height) else {
        return false;
    };
    left >= outer.x && top >= outer.y && req_ex <= out_ex && req_ey <= out_ey
}

pub struct ReplayCapturer {
    slot: Mutex<Slot>,
}

impl Default for ReplayCapturer {
    fn default() -> Self {
        Self::new()
    }
}

impl ReplayCapturer {
    pub fn new() -> Self {
        Self {
            slot: Mutex::new(Slot {
                frame: None,
                multi_roi: None,
                origin_x: 0,
                origin_y: 0,
                client_w: 0,
                client_h: 0,
                is_hdr: false,
                roi_cache_miss: false,
                track_rois: None,
                tick_needed_full: false,
                tick_used_roi_mask: 0,
                stats: CaptureCoverageStats::default(),
            }),
        }
    }

    /// Configures fixed ROIs to monitor when recording full-frame sessions into `.ghfc`.
    pub fn set_standard_rois(&self, rois: Vec<RectI32>) {
        let mut s = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        s.track_rois = Some(rois);
    }

    /// Loads the frame for the current tick. `(origin_x, origin_y)` is the top-left coordinate
    /// of `frame` inside the `(client_w, client_h)` virtual game client (usually `(0, 0)`).
    pub fn set_frame(
        &self,
        frame: Option<FrameBuf>,
        origin_x: i32,
        origin_y: i32,
        client_w: i32,
        client_h: i32,
        is_hdr: bool,
    ) {
        let _ = self.swap_frame(frame, origin_x, origin_y, client_w, client_h, is_hdr);
    }

    /// Replaces the stored full frame and returns the previous buffer so callers can recycle it.
    pub fn swap_frame(
        &self,
        frame: Option<FrameBuf>,
        origin_x: i32,
        origin_y: i32,
        client_w: i32,
        client_h: i32,
        is_hdr: bool,
    ) -> Option<FrameBuf> {
        let mut s = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        s.multi_roi = None;
        let prev = std::mem::replace(&mut s.frame, frame);
        s.origin_x = origin_x;
        s.origin_y = origin_y;
        s.client_w = client_w;
        s.client_h = client_h;
        s.is_hdr = is_hdr;
        s.tick_needed_full = false;
        s.tick_used_roi_mask = 0;
        prev
    }

    /// Loads pre-cropped multi-ROI regions for a cached non-M-Map tick at `(client_w, client_h)`.
    pub fn set_multi_roi_frame(
        &self,
        rois: Vec<(RectI32, FrameBuf)>,
        client_w: i32,
        client_h: i32,
        is_hdr: bool,
    ) {
        let mut s = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        s.frame = None;
        s.multi_roi = Some(rois);
        s.origin_x = 0;
        s.origin_y = 0;
        s.client_w = client_w;
        s.client_h = client_h;
        s.is_hdr = is_hdr;
        s.tick_needed_full = false;
        s.tick_used_roi_mask = 0;
    }

    /// Returns the previously loaded frame buffer (if any) so callers can recycle allocations.
    pub fn take_frame(&self) -> Option<FrameBuf> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).frame.take()
    }

    /// Returns the previously loaded multi-ROI buffers (if any) so readers can recycle allocations.
    pub fn take_multi_roi_frame(&self) -> Option<Vec<(RectI32, FrameBuf)>> {
        self.slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .multi_roi
            .take()
    }

    /// Returns `(needed_full, used_roi_mask)` for the most recent tick and resets both flags.
    pub fn take_tick_roi_usage(&self) -> (bool, u32) {
        let mut s = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        let out = (s.tick_needed_full, s.tick_used_roi_mask);
        s.tick_needed_full = false;
        s.tick_used_roi_mask = 0;
        out
    }

    /// Returns whether the most recent tick accessed any in-bounds region outside `track_rois`.
    pub fn take_tick_needed_full(&self) -> bool {
        self.take_tick_roi_usage().0
    }

    /// Returns `true` if a `multi_roi` cached frame encountered an in-bounds request not covered by
    /// any stored ROI (indicating the caller should transparently re-run from live `ffmpeg`).
    pub fn had_roi_cache_miss(&self) -> bool {
        self.slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .roi_cache_miss
    }

    pub fn stats(&self) -> CaptureCoverageStats {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).stats
    }

    fn classify_oob(slot: &Slot, left: i32, top: i32, width: i32, height: i32) -> &'static str {
        if slot.client_w > 0
            && slot.client_h > 0
            && width >= slot.client_w
            && height >= slot.client_h
        {
            return "full_frame";
        }
        if slot.client_w > 0 && slot.client_h > 0 {
            let close_r = MapScreenStateMachine::get_close_probe_rect(
                slot.origin_x,
                slot.origin_y,
                slot.client_w,
                slot.client_h,
            );
            let slider_r = MapScreenStateMachine::get_slider_probe_rect(
                slot.origin_x,
                slot.origin_y,
                slot.client_w,
                slot.client_h,
            );
            if (left == close_r.x && top == close_r.y && width == close_r.width && height == close_r.height)
                || (left == slider_r.x && top == slider_r.y && width == slider_r.width && height == slider_r.height)
            {
                return "close_or_slider_probe";
            }
            if left >= slot.client_w / 2 && top < slot.client_h / 2 {
                return "close_or_slider_probe";
            }
            if left < slot.client_w / 2 && top < slot.client_h / 2 {
                return "minimap_oob";
            }
        }
        "other_oob"
    }

    fn record_oob(slot: &mut Slot, left: i32, top: i32, width: i32, height: i32) {
        match Self::classify_oob(slot, left, top, width, height) {
            "full_frame" => slot.stats.unserved.full_frame += 1,
            "close_or_slider_probe" => slot.stats.unserved.close_or_slider_probe += 1,
            "minimap_oob" => slot.stats.unserved.minimap_oob += 1,
            _ => slot.stats.unserved.other_oob += 1,
        }
    }

    fn slice_region(&self, left: i32, top: i32, width: i32, height: i32, want_bgra: bool) -> Option<FrameBuf> {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if width <= 0 || height <= 0 {
            slot.stats.unserved.other_oob += 1;
            return None;
        }
        let target_fmt = if want_bgra {
            PixelFormat::Bgra8
        } else {
            PixelFormat::Bgr8
        };

        let rel_x = left.checked_sub(slot.origin_x);
        let rel_y = top.checked_sub(slot.origin_y);
        let (Some(rx), Some(ry)) = (rel_x, rel_y) else {
            Self::record_oob(&mut slot, left, top, width, height);
            return None;
        };

        if let Some(ref frame) = slot.frame {
            let fw = frame.width as i32;
            let fh = frame.height as i32;
            let end_x = rx.checked_add(width);
            let end_y = ry.checked_add(height);
            if rx < 0
                || ry < 0
                || end_x.is_none_or(|ex| ex > fw)
                || end_y.is_none_or(|ey| ey > fh)
            {
                Self::record_oob(&mut slot, left, top, width, height);
                return None;
            }
            let dst = crop_frame_format(
                frame,
                rx as usize,
                ry as usize,
                width as usize,
                height as usize,
                target_fmt,
            )?;
            if let Some(ref track) = slot.track_rois {
                if let Some(idx) = track
                    .iter()
                    .position(|&r| rect_contains(r, left, top, width, height))
                {
                    if idx < 32 {
                        slot.tick_used_roi_mask |= 1u32 << idx;
                    }
                } else {
                    slot.tick_needed_full = true;
                }
            }
            if want_bgra {
                slot.stats.served.region_bgra += 1;
            } else {
                slot.stats.served.region_bgr += 1;
            }
            return Some(dst);
        }

        if let Some(ref rois) = slot.multi_roi {
            let fw = slot.client_w;
            let fh = slot.client_h;
            let end_x = rx.checked_add(width);
            let end_y = ry.checked_add(height);
            if fw <= 0
                || fh <= 0
                || rx < 0
                || ry < 0
                || end_x.is_none_or(|ex| ex > fw)
                || end_y.is_none_or(|ey| ey > fh)
            {
                Self::record_oob(&mut slot, left, top, width, height);
                return None;
            }
            let Some((outer, rbuf)) = rois
                .iter()
                .find(|(outer, _)| rect_contains(*outer, left, top, width, height))
            else {
                slot.roi_cache_miss = true;
                return None;
            };
            let dst = crop_frame_format(
                rbuf,
                (left - outer.x) as usize,
                (top - outer.y) as usize,
                width as usize,
                height as usize,
                target_fmt,
            )?;
            if want_bgra {
                slot.stats.served.region_bgra += 1;
            } else {
                slot.stats.served.region_bgr += 1;
            }
            return Some(dst);
        }

        slot.stats.unserved.empty_frame += 1;
        None
    }
}

fn bpp_for(fmt: PixelFormat) -> Option<usize> {
    match fmt {
        PixelFormat::Bgr8 => Some(3),
        PixelFormat::Bgra8 => Some(4),
        PixelFormat::Gray8 => Some(1),
        _ => None,
    }
}

fn crop_frame_format(
    src: &FrameBuf,
    rx: usize,
    ry: usize,
    w: usize,
    h: usize,
    target_fmt: PixelFormat,
) -> Option<FrameBuf> {
    let dst_bpp = bpp_for(target_fmt)?;
    if rx == 0
        && ry == 0
        && w == src.width as usize
        && h == src.height as usize
        && src.format == target_fmt
    {
        return Some(src.clone());
    }
    let out_stride = w * dst_bpp;
    let mut data = Vec::with_capacity(h * out_stride);

    match (src.format, target_fmt) {
        (PixelFormat::Bgr8, PixelFormat::Bgr8) | (PixelFormat::Bgra8, PixelFormat::Bgra8) => {
            let bpp = bpp_for(src.format)?;
            let row_bytes = w * bpp;
            for y in 0..h {
                let s_off = (ry + y) * src.stride + rx * bpp;
                data.extend_from_slice(&src.data[s_off..s_off + row_bytes]);
            }
        }
        (PixelFormat::Bgra8, PixelFormat::Bgr8) => {
            for y in 0..h {
                let s_row = &src.data[(ry + y) * src.stride + rx * 4..];
                for px in s_row[..w * 4].as_chunks::<4>().0 {
                    data.extend_from_slice(&[px[0], px[1], px[2]]);
                }
            }
        }
        (PixelFormat::Bgr8, PixelFormat::Bgra8) => {
            for y in 0..h {
                let s_row = &src.data[(ry + y) * src.stride + rx * 3..];
                for px in s_row[..w * 3].as_chunks::<3>().0 {
                    data.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
            }
        }
        _ => return None,
    }
    Some(FrameBuf {
        width: w as u32,
        height: h as u32,
        stride: out_stride,
        format: target_fmt,
        data,
    })
}

impl FrameCapturer for ReplayCapturer {
    fn capture_region(&self, left: i32, top: i32, width: i32, height: i32) -> Option<FrameBuf> {
        self.slice_region(left, top, width, height, false)
    }

    fn capture_region_bgra(
        &self,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
    ) -> Option<FrameBuf> {
        self.slice_region(left, top, width, height, true)
    }

    fn capture_window_client_outcome(
        &self,
        _hwnd: isize,
        _left: i32,
        _top: i32,
        _width: i32,
        _height: i32,
    ) -> WgcWindowCaptureOutcome {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        slot.stats.unserved.wgc_window += 1;
        WgcWindowCaptureOutcome::Failed
    }

    fn window_capture_status(&self) -> String {
        "replay_disabled".to_owned()
    }

    fn release_window_capture(&self) {}

    fn close(&self) {}

    fn is_region_hdr(&self, _left: i32, _top: i32, _width: i32, _height: i32) -> bool {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).is_hdr
    }

    fn top_left_hud_bounds(&self) -> Option<(i32, i32)> {
        let slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref frame) = slot.frame
            && slot.origin_x == 0
            && slot.origin_y == 0
        {
            return Some((frame.width as i32, frame.height as i32));
        }
        if slot.multi_roi.is_some() && slot.origin_x == 0 && slot.origin_y == 0 {
            return Some((slot.client_w, slot.client_h));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_capturer_serves_in_bounds_and_returns_none_with_counters_for_oob() {
        let cap = ReplayCapturer::new();
        let mut hud = FrameBuf::new_zeroed(434, 348, PixelFormat::Bgra8);
        // Stamp distinctive pixel at (10, 20)
        let off = 20 * hud.stride + 10 * 4;
        hud.data[off..off + 4].copy_from_slice(&[11, 22, 33, 240]);
        cap.set_frame(Some(hud), 0, 0, 2560, 1440, false);

        // In-bounds HUD crop succeeds and preserves pixels
        let got_bgra = cap.capture_region_bgra(0, 0, 434, 348).expect("in-bounds bgra");
        assert_eq!(&got_bgra.data[off..off + 4], &[11, 22, 33, 240]);
        let got_bgr = cap.capture_region(10, 20, 4, 4).expect("in-bounds bgr");
        assert_eq!(&got_bgr.data[0..3], &[11, 22, 33]);

        // Right-half probes (close-X / zoom slider) must return None, never black pixels
        assert!(cap.capture_region(2400, 20, 120, 120).is_none());
        assert!(cap.capture_region(2300, 400, 140, 500).is_none());
        // Full-frame request on crop-only recording returns None
        assert!(cap.capture_region(0, 0, 2560, 1440).is_none());
        // Oversized top-left request returns None as minimap_oob
        assert!(cap.capture_region(0, 0, 500, 400).is_none());
        // WGC window capture returns Failed and increments counter
        assert!(matches!(
            cap.capture_window_client_outcome(1, 0, 0, 2560, 1440),
            WgcWindowCaptureOutcome::Failed
        ));

        let stats = cap.stats();
        assert_eq!(stats.served.region_bgra, 1);
        assert_eq!(stats.served.region_bgr, 1);
        assert_eq!(stats.unserved.close_or_slider_probe, 2);
        assert_eq!(stats.unserved.full_frame, 1);
        assert_eq!(stats.unserved.minimap_oob, 1);
        assert_eq!(stats.unserved.wgc_window, 1);
        assert_eq!(stats.unserved.total(), 5);
    }

    #[test]
    fn replay_capturer_multi_roi_and_standard_roi_tracking_match_full_frame() {
        let (w, h) = (320i32, 240i32);
        let mut full = FrameBuf::new_zeroed(w as u32, h as u32, PixelFormat::Bgr8);
        for y in 0..h as usize {
            for x in 0..w as usize {
                let off = y * full.stride + x * 3;
                full.data[off] = (x % 251) as u8;
                full.data[off + 1] = (y % 251) as u8;
                full.data[off + 2] = ((x ^ y) % 251) as u8;
            }
        }
        let rois = vec![
            RectI32 {
                x: 0,
                y: 0,
                width: 80,
                height: 60,
            },
            RectI32 {
                x: 250,
                y: 0,
                width: 70,
                height: 40,
            },
        ];

        let cap_full = ReplayCapturer::new();
        cap_full.set_standard_rois(rois.clone());
        cap_full.set_frame(Some(full.clone()), 0, 0, w, h, false);
        let full_hud = cap_full.capture_region_bgra(10, 12, 40, 30).unwrap();
        let full_probe = cap_full.capture_region(260, 5, 30, 20).unwrap();
        assert_eq!(cap_full.take_tick_roi_usage(), (false, 0b11));
        assert_eq!(cap_full.take_tick_roi_usage(), (false, 0));

        // Reading only ROI 0 marks only bit 0
        cap_full.set_frame(Some(full.clone()), 0, 0, w, h, false);
        let _ = cap_full.capture_region_bgra(10, 12, 40, 30).unwrap();
        assert_eq!(cap_full.take_tick_roi_usage(), (false, 0b01));

        let cloned_full = cap_full.capture_region(0, 0, w, h).unwrap();
        assert_eq!(cloned_full.data, full.data);
        assert!(cap_full.take_tick_needed_full());

        let roi_bufs: Vec<(RectI32, FrameBuf)> = rois
            .iter()
            .map(|&r| {
                (
                    r,
                    crop_frame_format(
                        &full,
                        r.x as usize,
                        r.y as usize,
                        r.width as usize,
                        r.height as usize,
                        PixelFormat::Bgr8,
                    )
                    .unwrap(),
                )
            })
            .collect();
        let cap_roi = ReplayCapturer::new();
        cap_roi.set_multi_roi_frame(roi_bufs, w, h, false);
        assert_eq!(cap_roi.top_left_hud_bounds(), Some((w, h)));
        assert_eq!(cap_roi.capture_region_bgra(10, 12, 40, 30).unwrap().data, full_hud.data);
        assert_eq!(cap_roi.capture_region(260, 5, 30, 20).unwrap().data, full_probe.data);
        assert!(!cap_roi.had_roi_cache_miss());

        // In-bounds full-frame read on a Multi-ROI frame triggers miss flag cleanly
        assert!(cap_roi.capture_region(0, 0, w, h).is_none());
        assert!(cap_roi.had_roi_cache_miss());
    }

    #[test]
    fn swap_frame_returns_previous_buffer_for_recycling() {
        let cap = ReplayCapturer::new();
        let f1 = FrameBuf::new_zeroed(4, 4, PixelFormat::Bgr8);
        let mut f2 = FrameBuf::new_zeroed(4, 4, PixelFormat::Bgr8);
        f2.data[0] = 77;
        assert!(cap.swap_frame(Some(f1), 0, 0, 4, 4, false).is_none());
        let prev1 = cap.swap_frame(Some(f2), 0, 0, 4, 4, false).expect("returns f1");
        assert_eq!(prev1.data[0], 0);
        let prev2 = cap.swap_frame(None, 0, 0, 4, 4, false).expect("returns f2");
        assert_eq!(prev2.data[0], 77);
    }
}
