//! TextSnap GUI — 単体OCRツール。
//!
//! 画像投入 → OCR → 行ごとに修正 → 補正辞書に蓄積、というループを GUI で回す。
//! `textsnap_core` を直接呼び、CLI/プラグインと OCR ロジックを完全共有する。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod dict_store;
mod settings;

use eframe::egui;

/// 二重起動防止（SimpleTask と同じ作法）。
#[cfg(windows)]
fn already_running() -> bool {
    use std::ffi::{c_void, OsStr};
    use std::os::windows::ffi::OsStrExt;

    extern "system" {
        fn CreateMutexW(attr: *const c_void, owner: i32, name: *const u16) -> *mut c_void;
        fn GetLastError() -> u32;
        fn FindWindowW(class_name: *const u16, window_name: *const u16) -> *mut c_void;
        fn ShowWindow(hwnd: *mut c_void, cmd: i32) -> i32;
        fn SetForegroundWindow(hwnd: *mut c_void) -> i32;
    }
    const ERROR_ALREADY_EXISTS: u32 = 183;
    const SW_RESTORE: i32 = 9;

    let to_wide = |s: &str| -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    };

    unsafe {
        let name = to_wide("TextSnap_GUI_SingleInstance_Mutex");
        let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if handle.is_null() {
            return false;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let title = to_wide("TextSnap");
            let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
            if !hwnd.is_null() {
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
            }
            return true;
        }
        false
    }
}

#[cfg(not(windows))]
fn already_running() -> bool {
    false
}

fn main() -> eframe::Result<()> {
    if already_running() {
        return Ok(());
    }

    let saved = settings::load();
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size(saved.window_size.unwrap_or([960.0, 640.0]))
        .with_min_inner_size([520.0, 360.0])
        .with_title("TextSnap");
    if let Some(pos) = saved.window_pos {
        viewport = viewport.with_position(pos);
    }

    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "TextSnap",
        native_options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}
