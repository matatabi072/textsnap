//! 文字認識モデル（CRNN系・PaddleOCR / RapidOCR PP-OCRv4 rec 互換）を扱うラッパー。
//!
//! ## 想定モデル仕様（PP-OCRv4 rec / RapidOCR Japanese）
//! - 入力形状: `(1, 3, 48, W)`  ※高さ 48 固定、幅 W は可変（アスペクト保持）
//! - 入力レンジ: `(pixel/255.0 - 0.5) / 0.5`（チャネルは RGB のまま）
//! - 出力形状: `(1, T, C+1)`  ※`T` はシーケンス長、`C` は辞書文字数、+1 は CTC blank
//! - CTC blank インデックス: **0**（PaddleOCR convention）
//!
//! ## 辞書 (`dict.txt`)
//! - UTF-8、1行1文字。空行・先頭BOM は無視。
//! - 出力インデックス `i` (1..=C) は `dict[i-1]` に対応。`0` は blank。
//! - モデルによっては `<space>` を表す末尾エントリがあるが、本実装はそれもそのまま1文字として扱う。
//!
//! 違うモデル（例：v3、blank=last index、空白入れない等）を使う場合は本ファイル冒頭の
//! 定数とロジックを差し替えること。

use std::path::Path;

use image::{imageops::FilterType, DynamicImage, GenericImageView};
use ndarray::{Array, Array4};
use ort::session::Session;
use ort::value::Value;

const REC_HEIGHT: u32 = 48;
// PaddleOCR 既定は 320 だが、行検出側（Windows OCR API）が長い行を1つに
// まとめて返すケースがあり、320 だと末尾/先頭がクランプで潰れる。
const REC_MAX_WIDTH: u32 = 640;
const CTC_BLANK: usize = 0;

pub struct Recognizer {
    session: Session,
    dict: Vec<String>, // 1-indexed: dict[i-1] が出力 index i に対応
    input_name: String,
    output_name: String,
}

impl Recognizer {
    pub fn load(model_path: &Path, dict_path: &Path) -> Result<Self, String> {
        let session = Session::builder()
            .map_err(|e| format!("session builder: {e}"))?
            .commit_from_file(model_path)
            .map_err(|e| format!("commit_from_file({}): {e}", model_path.display()))?;

        // モデルが入力1個・出力1個前提（PP-OCRv4 rec はそうなっている）。
        let input_name = session
            .inputs
            .first()
            .map(|i| i.name.clone())
            .ok_or_else(|| "rec model has no inputs".to_string())?;
        let output_name = session
            .outputs
            .first()
            .map(|o| o.name.clone())
            .ok_or_else(|| "rec model has no outputs".to_string())?;

        let dict = load_dict(dict_path)?;
        Ok(Self {
            session,
            dict,
            input_name,
            output_name,
        })
    }

    /// 1枚の切り抜き画像をテキストに変換する。空文字を返すこともある（全 blank 等）。
    pub fn recognize(&mut self, crop: &DynamicImage) -> Result<String, String> {
        let input = preprocess(crop);
        let value = Value::from_array(input)
            .map_err(|e| format!("Value::from_array: {e}"))?;

        let outputs = self
            .session
            .run(ort::inputs![self.input_name.clone() => value])
            .map_err(|e| format!("session.run: {e}"))?;

        let out = outputs
            .get(self.output_name.as_str())
            .ok_or_else(|| format!("output '{}' not found", self.output_name))?;

        // ort 2.0.0-rc.10: try_extract_tensor は (Shape, &[T]) のタプルを返す。
        let (shape, data) = out
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("extract tensor: {e}"))?;
        // Shape は Deref<Target=[i64]>。形は [1, T, C+1] を期待。
        if shape.len() != 3 {
            return Err(format!("unexpected output shape len: {}", shape.len()));
        }
        let t = shape[1] as usize;
        let c = shape[2] as usize;
        Ok(ctc_greedy_decode(data, t, c, &self.dict))
    }
}

/// 切り抜き画像を `(1,3,48,W)` の f32 テンソルに整形する。
///
/// **チャネル順は BGR**：PaddleOCR のオリジナルは cv2.imread の BGR で訓練されている。
/// **右側を 0 で padding（= 元画像空間で gray 127.5）**：PaddleOCR の resize_norm_img
/// と同じ流儀。tight crop で全 blank が出る現象を回避する。
fn preprocess(img: &DynamicImage) -> Array4<f32> {
    let (w0, h0) = img.dimensions();
    let mut target_w = if h0 == 0 {
        1
    } else {
        ((w0 as f32 * REC_HEIGHT as f32 / h0 as f32).round() as u32).max(1)
    };
    if target_w > REC_MAX_WIDTH {
        target_w = REC_MAX_WIDTH;
    }

    let resized = img.resize_exact(target_w, REC_HEIGHT, FilterType::Triangle);
    let rgb = resized.to_rgb8();

    let mut arr: Array4<f32> = Array::zeros((1, 3, REC_HEIGHT as usize, target_w as usize));
    for y in 0..REC_HEIGHT as usize {
        for x in 0..target_w as usize {
            let p = rgb.get_pixel(x as u32, y as u32); // [R, G, B]
            // BGR の順でテンソルに格納
            let b = p[2] as f32 / 255.0;
            let g = p[1] as f32 / 255.0;
            let r = p[0] as f32 / 255.0;
            arr[[0, 0, y, x]] = (b - 0.5) / 0.5;
            arr[[0, 1, y, x]] = (g - 0.5) / 0.5;
            arr[[0, 2, y, x]] = (r - 0.5) / 0.5;
        }
    }
    arr
}

/// CTC greedy decode：
///   1. 各時刻 t について argmax → クラス列を得る
///   2. 連続する同一クラスを1つに圧縮
///   3. blank (= CTC_BLANK) を除去
///   4. 残ったインデックスを辞書で文字に変換
fn ctc_greedy_decode(data: &[f32], t: usize, c: usize, dict: &[String]) -> String {
    let mut prev = usize::MAX;
    let mut out = String::new();
    for ti in 0..t {
        // argmax over c
        let base = ti * c;
        let mut best = 0usize;
        let mut best_v = f32::NEG_INFINITY;
        for ci in 0..c {
            let v = data[base + ci];
            if v > best_v {
                best_v = v;
                best = ci;
            }
        }
        if best == CTC_BLANK || best == prev {
            prev = best;
            continue;
        }
        // dict は 1-indexed
        if best >= 1 && (best - 1) < dict.len() {
            out.push_str(&dict[best - 1]);
        }
        prev = best;
    }
    out
}

fn load_dict(path: &Path) -> Result<Vec<String>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read dict {}: {e}", path.display()))?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|e| format!("dict not utf-8: {e}"))?
        // BOM を取り除く
        .trim_start_matches('\u{feff}');
    let mut v = Vec::new();
    for line in text.split('\n') {
        let s = line.trim_end_matches('\r');
        if s.is_empty() {
            continue;
        }
        v.push(s.to_string());
    }
    if v.is_empty() {
        return Err(format!("dict {} is empty", path.display()));
    }
    Ok(v)
}
