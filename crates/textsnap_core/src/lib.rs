//! TextSnap core.
//!
//! 全エンジンが従う契約（OcrEngine trait と OcrResult スキーマ）と、
//! OS内包バックエンドの実装を提供する。GUI/CLI/プラグインはこのcrateの
//! 薄いラッパーとして実装する想定。

pub mod engines;
pub mod merge;
pub mod postprocess;
pub mod sidecar;

use image::DynamicImage;
use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum OcrError {
    #[error("engine '{0}' is not available on this system")]
    NotAvailable(String),
    #[error("image error: {0}")]
    Image(#[from] image::ImageError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("backend error: {0}")]
    Backend(String),
}

pub type Result<T> = std::result::Result<T, OcrError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrLine {
    pub text: String,
    pub bbox: Rect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
    /// 行を構成する単語（または文字塊）の bbox 列。エンジンによっては空。
    /// 行bbox内に大きな空白がある場合、これを使って単位ごとに後段認識すると
    /// CRNN ストール（先頭が落ちる等）を回避できる。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<Rect>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OcrResult {
    pub lines: Vec<OcrLine>,
}

impl OcrResult {
    pub fn text(&self) -> String {
        self.lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Debug, Clone, Default)]
pub struct Capabilities {
    pub languages: Vec<String>,
    pub vertical: bool,
}

#[derive(Debug, Clone, Default)]
pub struct OcrOptions {
    /// BCP-47 言語タグ (例: "ja", "en")。None ならエンジン既定。
    pub language: Option<String>,
}

/// OCRエンジン共通契約。
///
/// 入力は [`DynamicImage`] とする（GrayImage に固定しない）。
/// Windows OCR API 等は色付き入力を活かせるため、必要なエンジン側で
/// グレースケール化や前処理を行う。
pub trait OcrEngine {
    fn name(&self) -> &str;
    fn is_available(&self) -> bool;
    fn capabilities(&self) -> Capabilities;
    fn recognize(&self, img: &DynamicImage, opts: &OcrOptions) -> Result<OcrResult>;
}
