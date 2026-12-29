//! Linux stubs for native route JSON file dialogs (shortcut: not wired to xdg-desktop-portal yet).

use std::path::PathBuf;

pub fn open_route_json_files_dialog(_title: &str, _hwnd_owner: Option<isize>) -> Option<Vec<PathBuf>> {
    None
}

pub fn save_route_json_dialog(
    _default_filename: &str,
    _title: &str,
    _hwnd_owner: Option<isize>,
) -> Option<PathBuf> {
    None
}
