//! No-op stand-in on Linux matching `gh-win32::virtual_desktop::active()` (always `None`).

pub struct VirtualDesktop;

#[inline]
pub fn active() -> Option<&'static VirtualDesktop> {
    None
}
