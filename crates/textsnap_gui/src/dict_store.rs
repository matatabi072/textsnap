//! 補正辞書の永続化。exe同階層の `textsnap.dict.json` に保存する
//! （レジストリ不使用・ポータブル方針）。
//!
//! 内容は `textsnap_core::postprocess::Dictionary` そのもの。
//! 既存エントリと from が一致するものは to を上書き、それ以外は追記する。

use std::path::PathBuf;
use textsnap_core::postprocess::{Dictionary, Replacement};

/// 既定の辞書パス：`<exe同階層>/textsnap.dict.json`。
/// 取れない場合はカレントディレクトリにフォールバック。
pub fn default_path() -> PathBuf {
    let mut p = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|q| q.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    p.push("textsnap.dict.json");
    p
}

/// 存在しなければ空の辞書を返す。
pub fn load_or_empty(path: &std::path::Path) -> Dictionary {
    if !path.exists() {
        return Dictionary::default();
    }
    Dictionary::from_path(path).unwrap_or_default()
}

pub fn save(path: &std::path::Path, dict: &Dictionary) -> std::io::Result<()> {
    let json = serde_json::to_vec_pretty(dict).map_err(std::io::Error::other)?;
    std::fs::write(path, json)
}

/// `dict` に新しい補正（from → to）を upsert（既存なら to を更新、無ければ追加）。
/// `from == to` や `from.is_empty()` は無視する。
pub fn upsert(dict: &mut Dictionary, from: &str, to: &str) {
    if from.is_empty() || from == to {
        return;
    }
    for r in &mut dict.replacements {
        if r.from == from {
            r.to = to.to_string();
            return;
        }
    }
    dict.replacements.push(Replacement {
        from: from.to_string(),
        to: to.to_string(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upsert_inserts_and_updates() {
        let mut d = Dictionary::default();
        upsert(&mut d, "HelIo", "Hello");
        upsert(&mut d, "POC", "PoC");
        assert_eq!(d.replacements.len(), 2);

        upsert(&mut d, "HelIo", "HELLO"); // 更新
        assert_eq!(d.replacements.len(), 2);
        assert_eq!(d.replacements[0].to, "HELLO");

        upsert(&mut d, "", "x");      // 無視
        upsert(&mut d, "a", "a");     // 無視
        assert_eq!(d.replacements.len(), 2);
    }
}
