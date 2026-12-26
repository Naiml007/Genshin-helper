//! Pure-Rust Computer Vision crate (zero `opencv_world` DLL, zero Win32, zero HTTP).
//!
//! Acyclic dependency: depends ONLY on `gh-core`.

pub use rayon;

pub mod chat_ui;
pub mod global_relocator;
pub mod heading360;
pub mod image_io;
pub mod locator;
pub mod map_state;
pub mod minimap_clean;
pub mod minimap_tracker;
pub mod ops;
pub mod region_classifier;
pub mod teleport_select;
pub mod tile_cache;
pub mod ug_layered_sift;
pub mod view_tracker;
pub mod zoom_slider;

/// Zero-copy (when standard-layout) wrapper around [`gh_core::ui_layout::detect_black_borders`]
/// for BGR/BGRA ndarray views.
pub(crate) fn detect_black_borders_bgr(
    frame_bgr: ndarray::ArrayView3<'_, u8>,
) -> Option<gh_core::frame::RectI32> {
    let (h, w, c) = frame_bgr.dim();
    let format = match c {
        3 => gh_core::frame::PixelFormat::Bgr8,
        4 => gh_core::frame::PixelFormat::Bgra8,
        _ => return None,
    };
    if let Some(data) = frame_bgr.as_slice() {
        let view = gh_core::frame::FrameView {
            width: w as u32,
            height: h as u32,
            stride: w * c,
            format,
            data,
        };
        return gh_core::ui_layout::detect_black_borders(view);
    }
    gh_core::ui_layout::detect_black_borders_by(w, h, |y, x| {
        frame_bgr[[y, x, 0]]
            .max(frame_bgr[[y, x, 1]])
            .max(frame_bgr[[y, x, 2]])
    })
}
