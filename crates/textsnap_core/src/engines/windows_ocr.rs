//! Windows OCR API（`Windows.Media.Ocr`）バックエンド。
//!
//! 追加ファイル0・WinRT呼び出しのみで動く、Tier1 既定エンジン。
//! 入力 [`DynamicImage`] を一旦 PNG にエンコード → `BitmapDecoder` 経由で
//! `SoftwareBitmap` (BGRA8) に変換 → `OcrEngine::RecognizeAsync` を呼ぶ。

use crate::{Capabilities, OcrEngine, OcrError, OcrLine, OcrOptions, OcrResult, Rect, Result};
use image::{DynamicImage, GenericImageView};
use std::io::Cursor;
use std::sync::Once;
use windows::{
    core::HSTRING,
    Globalization::Language,
    Graphics::Imaging::{BitmapDecoder, BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine as WinrtOcrEngine,
    Storage::Streams::{DataWriter, InMemoryRandomAccessStream},
    Win32::System::Com::CoIncrementMTAUsage,
};

pub struct WindowsOcrEngine {
    language: Option<String>,
}

impl WindowsOcrEngine {
    pub fn new() -> Self {
        Self { language: None }
    }

    pub fn with_language<S: Into<String>>(language: S) -> Self {
        Self { language: Some(language.into()) }
    }
}

impl Default for WindowsOcrEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl OcrEngine for WindowsOcrEngine {
    fn name(&self) -> &str {
        "windows-ocr"
    }

    fn is_available(&self) -> bool {
        ensure_mta();
        match &self.language {
            Some(tag) => language_supported(tag).unwrap_or(false),
            None => {
                // 言語未指定なら、ユーザープロファイル言語のいずれかが
                // OCR対応していれば true。代表的なja/enでも実在確認する。
                if try_create_from_user_profile().is_ok() {
                    return true;
                }
                ["ja", "en"]
                    .iter()
                    .any(|t| language_supported(t).unwrap_or(false))
            }
        }
    }

    fn capabilities(&self) -> Capabilities {
        ensure_mta();
        Capabilities {
            languages: available_languages().unwrap_or_default(),
            vertical: false,
        }
    }

    fn recognize(&self, img: &DynamicImage, opts: &OcrOptions) -> Result<OcrResult> {
        ensure_mta();
        let tag = opts.language.as_deref().or(self.language.as_deref());
        let engine = create_engine(tag)?;

        // MaxImageDimension を超えるとRecognizeが失敗するため必要なら縮小。
        // bbox は元画像座標に戻すためスケールを保持。
        let max_dim = WinrtOcrEngine::MaxImageDimension().unwrap_or(4096);
        let (w, h) = img.dimensions();
        let (scaled, scale) = if w > max_dim || h > max_dim {
            let s = max_dim as f32 / w.max(h) as f32;
            let nw = (w as f32 * s) as u32;
            let nh = (h as f32 * s) as u32;
            (
                img.resize(nw, nh, image::imageops::FilterType::Triangle),
                s,
            )
        } else {
            (img.clone(), 1.0_f32)
        };

        let bitmap = dynamic_image_to_bgra8_software_bitmap(&scaled)?;

        let winrt_result = engine
            .RecognizeAsync(&bitmap)
            .map_err(|e| OcrError::Backend(format!("RecognizeAsync: {e}")))?
            .get()
            .map_err(|e| OcrError::Backend(format!("RecognizeAsync.get: {e}")))?;

        winrt_result_to_ocr_result(&winrt_result, scale)
    }
}

fn ensure_mta() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        // プロセス寿命だけMTAを保持。Cookieは破棄しないので解放されない。
        unsafe {
            let _ = CoIncrementMTAUsage();
        }
    });
}

fn make_language(tag: &str) -> Result<Language> {
    Language::CreateLanguage(&HSTRING::from(tag))
        .map_err(|e| OcrError::Backend(format!("Language::CreateLanguage({tag}): {e}")))
}

fn language_supported(tag: &str) -> Result<bool> {
    let lang = make_language(tag)?;
    WinrtOcrEngine::IsLanguageSupported(&lang)
        .map_err(|e| OcrError::Backend(format!("IsLanguageSupported: {e}")))
}

fn try_create_from_user_profile() -> Result<WinrtOcrEngine> {
    WinrtOcrEngine::TryCreateFromUserProfileLanguages()
        .map_err(|e| OcrError::Backend(format!("TryCreateFromUserProfileLanguages: {e}")))
}

fn create_engine(tag: Option<&str>) -> Result<WinrtOcrEngine> {
    if let Some(t) = tag {
        let lang = make_language(t)?;
        return WinrtOcrEngine::TryCreateFromLanguage(&lang)
            .map_err(|e| OcrError::Backend(format!("TryCreateFromLanguage({t}): {e}")));
    }
    // 言語未指定はユーザープロファイル → 失敗時 ja → en の順
    if let Ok(e) = try_create_from_user_profile() {
        return Ok(e);
    }
    for fallback in ["ja", "en"] {
        if let Ok(lang) = make_language(fallback) {
            if let Ok(e) = WinrtOcrEngine::TryCreateFromLanguage(&lang) {
                return Ok(e);
            }
        }
    }
    Err(OcrError::NotAvailable("windows-ocr".into()))
}

fn available_languages() -> Result<Vec<String>> {
    let v = WinrtOcrEngine::AvailableRecognizerLanguages()
        .map_err(|e| OcrError::Backend(format!("AvailableRecognizerLanguages: {e}")))?;
    let mut out = Vec::new();
    for lang in &v {
        if let Ok(tag) = lang.LanguageTag() {
            out.push(tag.to_string());
        }
    }
    Ok(out)
}

fn dynamic_image_to_bgra8_software_bitmap(img: &DynamicImage) -> Result<SoftwareBitmap> {
    // 一旦PNGエンコード → BitmapDecoder で SoftwareBitmap 化。
    // 中間メモリは増えるが、ピクセルフォーマット変換やストライド計算を
    // WinRT側に委ねられて確実。
    let mut png = Vec::new();
    img.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)?;

    let stream = InMemoryRandomAccessStream::new()
        .map_err(|e| OcrError::Backend(format!("InMemoryRandomAccessStream: {e}")))?;
    let writer = DataWriter::CreateDataWriter(
        &stream
            .GetOutputStreamAt(0)
            .map_err(|e| OcrError::Backend(format!("GetOutputStreamAt: {e}")))?,
    )
    .map_err(|e| OcrError::Backend(format!("CreateDataWriter: {e}")))?;
    writer
        .WriteBytes(&png)
        .map_err(|e| OcrError::Backend(format!("WriteBytes: {e}")))?;
    writer
        .StoreAsync()
        .map_err(|e| OcrError::Backend(format!("StoreAsync: {e}")))?
        .get()
        .map_err(|e| OcrError::Backend(format!("StoreAsync.get: {e}")))?;
    writer
        .FlushAsync()
        .map_err(|e| OcrError::Backend(format!("FlushAsync: {e}")))?
        .get()
        .map_err(|e| OcrError::Backend(format!("FlushAsync.get: {e}")))?;
    let _ = writer.DetachStream();
    stream
        .Seek(0)
        .map_err(|e| OcrError::Backend(format!("Seek: {e}")))?;

    let decoder = BitmapDecoder::CreateAsync(&stream)
        .map_err(|e| OcrError::Backend(format!("BitmapDecoder::CreateAsync: {e}")))?
        .get()
        .map_err(|e| OcrError::Backend(format!("BitmapDecoder::CreateAsync.get: {e}")))?;
    let bitmap = decoder
        .GetSoftwareBitmapAsync()
        .map_err(|e| OcrError::Backend(format!("GetSoftwareBitmapAsync: {e}")))?
        .get()
        .map_err(|e| OcrError::Backend(format!("GetSoftwareBitmapAsync.get: {e}")))?;

    // OCR は Bgra8 を期待。必要なら変換する。
    if bitmap
        .BitmapPixelFormat()
        .map(|f| f == BitmapPixelFormat::Bgra8)
        .unwrap_or(false)
    {
        Ok(bitmap)
    } else {
        SoftwareBitmap::Convert(&bitmap, BitmapPixelFormat::Bgra8)
            .map_err(|e| OcrError::Backend(format!("SoftwareBitmap::Convert: {e}")))
    }
}

fn winrt_result_to_ocr_result(
    r: &windows::Media::Ocr::OcrResult,
    scale: f32,
) -> Result<OcrResult> {
    let inv = if scale > 0.0 { 1.0_f32 / scale } else { 1.0 };
    let lines = r
        .Lines()
        .map_err(|e| OcrError::Backend(format!("Lines: {e}")))?;

    let mut out = Vec::new();
    for line in &lines {
        let text = line
            .Text()
            .map_err(|e| OcrError::Backend(format!("Text: {e}")))?
            .to_string();
        let words = line
            .Words()
            .map_err(|e| OcrError::Backend(format!("Words: {e}")))?;

        // 行のbboxは単語bboxの合併（WinRTの行には直接bboxが無いため）。
        // 同時に各単語の bbox を `words` として保持する。
        let mut acc: Option<(f32, f32, f32, f32)> = None; // x1,y1,x2,y2
        let mut word_rects: Vec<Rect> = Vec::new();
        for word in &words {
            let rect = word
                .BoundingRect()
                .map_err(|e| OcrError::Backend(format!("BoundingRect: {e}")))?;
            let (x1, y1, x2, y2) = (
                rect.X,
                rect.Y,
                rect.X + rect.Width,
                rect.Y + rect.Height,
            );
            acc = Some(match acc {
                Some((ax1, ay1, ax2, ay2)) => {
                    (ax1.min(x1), ay1.min(y1), ax2.max(x2), ay2.max(y2))
                }
                None => (x1, y1, x2, y2),
            });
            word_rects.push(Rect {
                x: (x1 * inv).round() as i32,
                y: (y1 * inv).round() as i32,
                w: ((x2 - x1).max(0.0) * inv).round() as u32,
                h: ((y2 - y1).max(0.0) * inv).round() as u32,
            });
        }
        let bbox = acc
            .map(|(x1, y1, x2, y2)| Rect {
                x: (x1 * inv).round() as i32,
                y: (y1 * inv).round() as i32,
                w: ((x2 - x1).max(0.0) * inv).round() as u32,
                h: ((y2 - y1).max(0.0) * inv).round() as u32,
            })
            .unwrap_or(Rect { x: 0, y: 0, w: 0, h: 0 });

        out.push(OcrLine {
            text,
            bbox,
            confidence: None, // Windows OCR API は信頼度を返さない
            words: word_rects,
        });
    }

    Ok(OcrResult { lines: out })
}
