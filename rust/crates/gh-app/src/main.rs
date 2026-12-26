//! Main desktop GUI binary (`GenshinHelper.exe`); the app itself is `gh_app::app_main`.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    gh_app::app_main::run_from_cli();
}
