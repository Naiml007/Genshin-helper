//! Decides when to read the selected teleport point off the open M-Map.
//!
//! Every M-Map tick pays only for [`is_teleport_panel_open`] (microseconds, on the frame that tick
//! captured anyway). The reading itself (~50 ms) runs once per selection on a short-lived thread, so
//! nothing stays resident between teleports and the tracking loop is never held up.

use gh_core::frame::FrameBuf;
use gh_cv::locator::MapLocator;
use gh_cv::minimap_tracker::HybridMinimapTracker;
use gh_cv::ops::color::frame_view_as_bgr_or_bgra;
use gh_cv::teleport_select::{
    TeleportSelection, destination_signature, is_ring_still_at, is_teleport_panel_open,
    read_teleport_selection,
};
use gh_cv::zoom_slider::ZoomSliderResult;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// Readings per opened panel. The first frame nearly always settles it; a few more cover a frame
/// caught mid-animation without letting an unreadable panel burn CPU for as long as it stays open.
const MAX_READS_PER_PANEL: u32 = 4;

#[derive(Default)]
struct Panel {
    open: bool,
    reads: u32,
    last_seen_ts: f64,
    /// Look of the destination line on the last reading, and the ring it found.
    signature: Vec<u8>,
    ring_px: Option<(f64, f64)>,
    solved: bool,
}

#[derive(Default)]
struct Shared {
    busy: AtomicBool,
    /// Finished reading and the time its frame was captured.
    result: Mutex<Option<(f64, TeleportSelection)>>,
    has_result: AtomicBool,
}

pub struct TeleportIntent {
    panel: Mutex<Panel>,
    shared: Arc<Shared>,
    /// Read inline instead of on a thread (deterministic replay).
    inline: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl TeleportIntent {
    pub fn new() -> Self {
        Self::with_mode(false)
    }

    pub fn new_inline() -> Self {
        Self::with_mode(true)
    }

    fn with_mode(inline: bool) -> Self {
        Self {
            panel: Mutex::default(),
            shared: Arc::default(),
            inline,
        }
    }

    /// Feeds one captured frame of the open M-Map.
    pub fn on_map_frame(
        &self,
        frame: &Arc<FrameBuf>,
        slider: Option<&ZoomSliderResult>,
        locator: impl FnOnce() -> Option<Arc<MapLocator>>,
        ts: f64,
    ) {
        let Some(bgr) = frame_view_as_bgr_or_bgra(frame.as_view()) else {
            return;
        };
        let mut panel = lock(&self.panel);
        if !is_teleport_panel_open(bgr) {
            panel.open = false;
            return;
        }
        if !panel.open {
            *panel = Panel {
                open: true,
                ..Panel::default()
            };
        }
        panel.last_seen_ts = ts;
        // Another point can be selected while the panel stays open. A moved ring tells; the name is
        // only needed without one, as it still changes while the panel fades in.
        let signature = destination_signature(bgr);
        let changed = match panel.ring_px {
            Some(px) if panel.solved => !is_ring_still_at(bgr, px),
            _ => !panel.signature.is_empty() && !same_signature(&panel.signature, &signature),
        };
        if changed {
            panel.solved = false;
            panel.reads = 0;
        }
        if panel.solved {
            return;
        }
        if panel.reads >= MAX_READS_PER_PANEL || self.shared.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let Some(locator) = locator() else {
            self.shared.busy.store(false, Ordering::Release);
            return;
        };
        panel.reads += 1;
        panel.signature = signature;
        drop(panel);

        let shared = Arc::clone(&self.shared);
        let frame = Arc::clone(frame);
        let slider = slider.cloned();
        let read = move || {
            // Released on every path, including a panic, or no selection would be read again.
            struct Idle(Arc<Shared>);
            impl Drop for Idle {
                fn drop(&mut self) {
                    self.0.busy.store(false, Ordering::Release);
                }
            }
            let idle = Idle(shared);
            let sel = frame_view_as_bgr_or_bgra(frame.as_view())
                .and_then(|bgr| read_teleport_selection(&locator, bgr, slider.as_ref()));
            if let Some(sel) = sel {
                *lock(&idle.0.result) = Some((ts, sel));
                idle.0.has_result.store(true, Ordering::Release);
            } else {
                tracing::info!("[Teleport] panel open, destination not readable on this frame");
            }
        };
        if self.inline {
            read();
        } else if std::thread::Builder::new()
            .name("gh-teleport-read".into())
            .spawn(read)
            .is_err()
        {
            self.shared.busy.store(false, Ordering::Release);
        }
    }

    /// `true` when a reading waits for [`Self::sync_tracker`].
    pub fn has_result(&self) -> bool {
        self.shared.has_result.load(Ordering::Acquire)
    }

    /// Hands a finished reading to the tracker and keeps it fresh while the panel is open.
    pub fn sync_tracker(&self, tracker: &mut HybridMinimapTracker) {
        let mut panel = lock(&self.panel);
        if self.shared.has_result.swap(false, Ordering::AcqRel)
            && let Some((ts, sel)) = lock(&self.shared.result).take()
        {
            if panel.open {
                panel.solved = sel.certain;
                panel.ring_px = sel.ring_px;
                if !sel.certain {
                    // Another look rarely narrows it further: allow one.
                    panel.reads = panel.reads.max(MAX_READS_PER_PANEL - 1);
                }
            }
            tracing::info!(
                "[Teleport] destination {}: {} ({})",
                if sel.certain { "read" } else { "narrowed" },
                sel.candidates
                    .iter()
                    .map(|c| format!("{}/{}", c.map_id, c.waypoint_id))
                    .collect::<Vec<_>>()
                    .join(", "),
                sel.how,
            );
            tracker.set_teleport_target(&sel, ts);
        }
        if panel.open {
            tracker.touch_teleport_target(panel.last_seen_ts);
        }
    }
}

fn same_signature(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).filter(|(x, y)| x.abs_diff(**y) > 40).count() * 20 <= a.len()
}

impl Default for TeleportIntent {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gh_core::frame::PixelFormat;
    use std::cell::Cell;

    /// 1440p M-Map frame, with the teleport panel naming place number `place` when given.
    fn frame(place: Option<usize>) -> Arc<FrameBuf> {
        let mut f = FrameBuf::new_zeroed(2560, 1440, PixelFormat::Bgr8);
        f.data.fill(90);
        if let Some(place) = place {
            for y in 0..1440 {
                let row = &mut f.data[y * f.stride..][..2560 * 3];
                let px: [u8; 3] = if y < 95 { [85, 70, 61] } else { [202, 214, 218] };
                row[1912 * 3..].as_chunks_mut::<3>().0.fill(px);
                if (140..180).contains(&y) {
                    for x in (1990..2500).filter(|x| (x / 20 + place) % (place + 2) == 0) {
                        row[x * 3..][..3].fill(60);
                    }
                }
            }
        }
        Arc::new(f)
    }

    #[test]
    fn reads_only_while_a_new_selection_is_on_screen() {
        // No locator, so each attempted reading is just counted.
        let reads = Cell::new(0u32);
        let intent = TeleportIntent::new_inline();
        let show = |f: &Arc<FrameBuf>, ts: f64| {
            intent.on_map_frame(
                f,
                None,
                || {
                    reads.set(reads.get() + 1);
                    None
                },
                ts,
            );
        };
        let (map, a, b) = (frame(None), frame(Some(1)), frame(Some(2)));
        for i in 0..20 {
            show(&map, f64::from(i));
        }
        assert_eq!(reads.get(), 0, "an open map alone must cost no reading");

        show(&a, 20.0);
        assert_eq!(reads.get(), 1);
        assert!(!intent.shared.busy.load(Ordering::Acquire), "must not stay busy");

        // A solved panel is left alone until it shows another place.
        {
            let mut p = lock(&intent.panel);
            p.solved = true;
            p.signature = destination_signature(frame_view_as_bgr_or_bgra(a.as_view()).unwrap());
        }
        for i in 21..40 {
            show(&a, f64::from(i));
        }
        assert_eq!(reads.get(), 1);
        show(&b, 40.0);
        assert_eq!(reads.get(), 2);
    }

    #[test]
    fn unreadable_panel_stops_after_a_few_attempts_and_recovers_on_reopen() {
        let paths = gh_cv::locator::LocatorPaths {
            db_path: Some("missing.json".into()),
            terrain_npz_path: Some("missing.npz".into()),
            cave_masks_npz_path: Some("missing.npz".into()),
            ui_anchors_npz_path: Some("missing.npz".into()),
            legacy_underground_db_path: Some("missing.json".into()),
        };
        let locator = Arc::new(MapLocator::with_paths(paths, None));
        let reads = Cell::new(0u32);
        let intent = TeleportIntent::new_inline();
        let panel = frame(Some(1));
        let mut ts = 0.0;
        let mut show = |f: &Arc<FrameBuf>, n: u32| {
            for _ in 0..n {
                ts += 0.1;
                intent.on_map_frame(
                    f,
                    None,
                    || {
                        reads.set(reads.get() + 1);
                        Some(Arc::clone(&locator))
                    },
                    ts,
                );
            }
        };
        show(&panel, 50);
        assert_eq!(reads.get(), MAX_READS_PER_PANEL);
        assert!(!intent.has_result());
        show(&frame(None), 1);
        show(&panel, 1);
        assert_eq!(reads.get(), MAX_READS_PER_PANEL + 1);
    }

    #[test]
    fn reading_thread_frees_the_slot_for_the_next_selection() {
        let locator = Arc::new(MapLocator::with_paths(
            gh_cv::locator::LocatorPaths {
                db_path: Some("missing.json".into()),
                terrain_npz_path: Some("missing.npz".into()),
                cave_masks_npz_path: Some("missing.npz".into()),
                ui_anchors_npz_path: Some("missing.npz".into()),
                legacy_underground_db_path: Some("missing.json".into()),
            },
            None,
        ));
        let intent = TeleportIntent::new();
        intent.on_map_frame(&frame(Some(1)), None, || Some(locator), 1.0);
        let t0 = std::time::Instant::now();
        while intent.shared.busy.load(Ordering::Acquire) {
            assert!(t0.elapsed().as_secs() < 15, "reading thread never finished");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
}
