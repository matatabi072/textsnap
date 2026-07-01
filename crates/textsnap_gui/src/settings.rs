//! GUI 設定の永続化。
//! ウィンドウ位置・サイズを `<exe同階層>/textsnap.settings.json` に保存し、
//! 次回起動時に復元する（レジストリ不使用のポータブル方針）。

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Settings {
    /// ウィンドウ位置 [x, y]（画面座標）
    #[serde(default)]
    pub window_pos: Option<[f32; 2]>,
    /// ウィンドウサイズ [width, height]
    #[serde(default)]
    pub window_size: Option<[f32; 2]>,
    /// 統合モードの ON/OFF（次回起動時に前回の選択を復元）
    #[serde(default)]
    pub merge_enabled: bool,
}

pub fn default_path() -> PathBuf {
    let mut p = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|q| q.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    p.push("textsnap.settings.json");
    p
}

pub fn load() -> Settings {
    let p = default_path();
    match std::fs::read_to_string(&p) {
        Ok(s) => serde_json::from_str::<Settings>(&s).unwrap_or_default(),
        Err(_) => Settings::default(),
    }
}

pub fn save(s: &Settings) {
    if let Ok(json) = serde_json::to_string_pretty(s) {
        let _ = std::fs::write(default_path(), json);
    }
}
