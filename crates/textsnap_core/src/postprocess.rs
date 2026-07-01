//! OCR結果の後処理。
//!
//! 仕様書 §9 の方針：自己学習(PyTorch)は採用せず、ユーザー修正を
//! JSONサイドカーの「補正辞書」として蓄積し、認識結果に適用する。
//!
//! 本モジュールは2系統の処理を提供する：
//!   - [`collapse_cjk_spaces`] : Windows OCR API が文字間に挟む空白を詰める
//!   - [`Dictionary`] による文字列置換：典型誤認識(`HelIo`→`Hello` 等)を修正
//!
//! いずれも行テキストにのみ作用し、bbox は変更しない（多少の不整合は許容）。

use crate::{OcrResult, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// 後処理パイプライン。`OcrResult` を受け取り後処理後の結果を返す。
#[derive(Debug, Clone, Default)]
pub struct Postprocessor {
    pub collapse_cjk_spaces: bool,
    pub dictionary: Option<Dictionary>,
}

impl Postprocessor {
    /// 既定の後処理（CJK空白詰めON・辞書なし）
    pub fn default_pipeline() -> Self {
        Self {
            collapse_cjk_spaces: true,
            dictionary: None,
        }
    }

    pub fn with_dictionary(mut self, dict: Dictionary) -> Self {
        self.dictionary = Some(dict);
        self
    }

    pub fn apply(&self, mut result: OcrResult) -> OcrResult {
        for line in &mut result.lines {
            if self.collapse_cjk_spaces {
                line.text = collapse_cjk_spaces(&line.text);
            }
            if let Some(d) = &self.dictionary {
                line.text = d.apply(&line.text);
            }
        }
        result
    }
}

/// 補正辞書（JSONサイドカーの内容を保持）。
///
/// JSON フォーマット:
/// ```json
/// {
///   "replacements": [
///     { "from": "HelIo", "to": "Hello" },
///     { "from": "POC",   "to": "PoC"   }
///   ]
/// }
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Dictionary {
    #[serde(default)]
    pub replacements: Vec<Replacement>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Replacement {
    pub from: String,
    pub to: String,
}

impl Dictionary {
    pub fn from_path<P: AsRef<Path>>(path: P) -> Result<Self> {
        let bytes = std::fs::read(path)?;
        let d: Dictionary = serde_json::from_slice(&bytes)
            .map_err(|e| crate::OcrError::Backend(format!("dictionary parse: {e}")))?;
        Ok(d)
    }

    /// 文字列置換を順に適用する。
    /// 単純な `str::replace` ベース（PoC段階。regexは将来検討）。
    pub fn apply(&self, text: &str) -> String {
        let mut out = text.to_string();
        for r in &self.replacements {
            if r.from.is_empty() {
                continue;
            }
            out = out.replace(&r.from, &r.to);
        }
        out
    }
}

/// Windows OCR API が CJK 文字間に挿入する半角空白を詰める。
///
/// 規則：単一の半角空白について、**両側がCJK文字**（ひらがな・カタカナ・
/// 漢字・全半角形等）の場合のみ削除する。Latin↔CJK 境界の空白は保持。
///
/// 例：
///   "こ ん に ち は 日 本 語 OCR" → "こんにちは日本語 OCR"
///   "Hello World"              → "Hello World"      （CJK無し、不変）
///   "日本語 OCR"                → "日本語 OCR"        （CJK↔Latin、保持）
pub fn collapse_cjk_spaces(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == ' ' && i > 0 && i + 1 < chars.len() {
            let prev = chars[i - 1];
            let next = chars[i + 1];
            if is_cjk(prev) && is_cjk(next) {
                i += 1; // 空白をスキップ
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

/// CJK系文字の判定（後処理用途の簡易判定）。
fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x309F |  // ひらがな
        0x30A0..=0x30FF |  // カタカナ
        0x3400..=0x4DBF |  // CJK統合漢字 拡張A
        0x4E00..=0x9FFF |  // CJK統合漢字
        0xF900..=0xFAFF |  // CJK互換漢字
        0xFF00..=0xFFEF    // 半角/全角形（全角英数等を含む）
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapse_basic() {
        assert_eq!(
            collapse_cjk_spaces("こ ん に ち は 日 本 語 OCR"),
            "こんにちは日本語 OCR"
        );
    }

    #[test]
    fn collapse_keeps_latin_spaces() {
        assert_eq!(collapse_cjk_spaces("Hello World"), "Hello World");
    }

    #[test]
    fn collapse_cjk_latin_boundary_preserved() {
        assert_eq!(collapse_cjk_spaces("日本語 OCR"), "日本語 OCR");
        assert_eq!(collapse_cjk_spaces("OCR 日本語"), "OCR 日本語");
    }

    #[test]
    fn dictionary_replaces() {
        let d = Dictionary {
            replacements: vec![
                Replacement { from: "HelIo".into(), to: "Hello".into() },
                Replacement { from: "POC".into(),   to: "PoC".into() },
            ],
        };
        assert_eq!(d.apply("HelIoWorld"), "HelloWorld");
        assert_eq!(d.apply("TextSnap POC"), "TextSnap PoC");
    }
}
