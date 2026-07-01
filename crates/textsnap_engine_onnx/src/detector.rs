//! DBNet 検出モデル（PaddleOCR PP-OCRv4 det 互換）のラッパー。
//!
//! ## 想定モデル仕様
//! - 入力形状: `(1, 3, H, W)`  H/W は 32 の倍数の可変。長辺 ≤ [`DET_LIMIT_SIDE`]
//! - チャネル順: **BGR**（PaddleOCR は cv2 由来）
//! - 正規化: ImageNet 統計 `(x/255 - mean) / std`
//!     mean=`[0.485, 0.456, 0.406]`, std=`[0.229, 0.224, 0.225]`（B, G, R の順）
//! - 出力形状: `(1, 1, H, W)` 確率マップ（[0,1] 前後）
//!
//! ## 後処理（簡略版）
//! - 閾値 [`BIN_THRESH`] で二値化
//! - 連結成分ラベリング → 各成分の軸並行 bbox を抽出
//! - 極小成分（面積 < `MIN_AREA` px）は除去
//! - `unclip_ratio` で少し外側に拡張（文字端の切れ防止）
//! - 元画像座標に戻す（リサイズ時のスケールを逆適用）
//!
//! 回転bbox・遠近補正はまだ入れていない（水平テキストは十分カバー）。

use std::path::Path;

use image::{imageops::FilterType, DynamicImage, GenericImageView, GrayImage, Luma};
use imageproc::region_labelling::{connected_components, Connectivity};
use ndarray::{Array, Array4};
use ort::session::Session;
use textsnap_core::Rect;

/// 前処理での長辺の上限。PaddleOCR 既定は 960 だが、4K 写真中の小さい
/// パッケージ文字等を拾いたいので 1600 まで引き上げる（計算量は増えるが
/// 単発実行なので許容）。
const DET_LIMIT_SIDE: u32 = 1600;
/// 確率マップ二値化閾値。
const BIN_THRESH: f32 = 0.3;
/// 極小成分の除去用（元画像座標での面積の目安）。
const MIN_AREA_ORIG_PX: u32 = 16;
/// 検出された bbox を外側に拡張する比率（1.0=そのまま）。
const UNCLIP_RATIO: f32 = 1.5;

pub struct Detector {
    session: Session,
    input_name: String,
    output_name: String,
}

impl Detector {
    pub fn load(model_path: &Path) -> Result<Self, String> {
        let session = Session::builder()
            .map_err(|e| format!("session builder: {e}"))?
            .commit_from_file(model_path)
            .map_err(|e| format!("commit_from_file({}): {e}", model_path.display()))?;
        let input_name = session
            .inputs
            .first()
            .map(|i| i.name.clone())
            .ok_or_else(|| "det model has no inputs".to_string())?;
        let output_name = session
            .outputs
            .first()
            .map(|o| o.name.clone())
            .ok_or_else(|| "det model has no outputs".to_string())?;
        Ok(Self {
            session,
            input_name,
            output_name,
        })
    }

    /// 画像全体からテキスト領域の軸並行 bbox を検出して返す。
    /// 座標は入力 `img` の座標系。
    pub fn detect(&mut self, img: &DynamicImage) -> Result<Vec<Rect>, String> {
        let (w0, h0) = img.dimensions();
        let (input, target_w, target_h, scale) = preprocess(img);

        let value = ort::value::Value::from_array(input)
            .map_err(|e| format!("Value::from_array: {e}"))?;
        let outputs = self
            .session
            .run(ort::inputs![self.input_name.clone() => value])
            .map_err(|e| format!("session.run: {e}"))?;
        let out = outputs
            .get(self.output_name.as_str())
            .ok_or_else(|| format!("output '{}' not found", self.output_name))?;
        let (shape, data) = out
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("extract tensor: {e}"))?;
        // shape: [1, 1, H, W]
        if shape.len() != 4 {
            return Err(format!("unexpected det output shape: {}", shape.len()));
        }
        let h = shape[2] as u32;
        let w = shape[3] as u32;
        if h != target_h || w != target_w {
            // モデルが独自に量子化してサイズ変換した場合の再スケール比を再計算
        }

        // 二値化 → GrayImage
        let mut bin = GrayImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) as usize;
                let v = data.get(idx).copied().unwrap_or(0.0);
                let pv = if v > BIN_THRESH { 255u8 } else { 0u8 };
                bin.put_pixel(x, y, Luma([pv]));
            }
        }

        // 連結成分ラベリング → 各ラベルごとに軸並行 bbox を集計
        let labels = connected_components(&bin, Connectivity::Eight, Luma([0u8]));
        let mut boxes: std::collections::HashMap<u32, (u32, u32, u32, u32)> =
            std::collections::HashMap::new(); // label → (x1, y1, x2, y2)
        for y in 0..h {
            for x in 0..w {
                let label = labels.get_pixel(x, y).0[0];
                if label == 0 {
                    continue; // background
                }
                let e = boxes.entry(label).or_insert((x, y, x, y));
                if x < e.0 {
                    e.0 = x;
                }
                if y < e.1 {
                    e.1 = y;
                }
                if x > e.2 {
                    e.2 = x;
                }
                if y > e.3 {
                    e.3 = y;
                }
            }
        }

        // モデル出力座標 → 元画像座標に戻す + unclip 拡張 + 極小除去
        let scale_x = w0 as f32 / w as f32;
        let scale_y = h0 as f32 / h as f32;
        let mut out_boxes: Vec<Rect> = Vec::new();
        for (_, (x1, y1, x2, y2)) in boxes {
            let bw = (x2 - x1) as f32 * scale_x;
            let bh = (y2 - y1) as f32 * scale_y;
            if bw * bh < MIN_AREA_ORIG_PX as f32 {
                continue;
            }
            let cx = (x1 + x2) as f32 * 0.5 * scale_x;
            let cy = (y1 + y2) as f32 * 0.5 * scale_y;
            let ew = bw * UNCLIP_RATIO;
            let eh = bh * UNCLIP_RATIO;
            let nx = (cx - ew * 0.5).round() as i32;
            let ny = (cy - eh * 0.5).round() as i32;
            let x0 = nx.max(0);
            let y0 = ny.max(0);
            let x1i = ((cx + ew * 0.5).round() as i32).min(w0 as i32);
            let y1i = ((cy + eh * 0.5).round() as i32).min(h0 as i32);
            let rw = (x1i - x0).max(1) as u32;
            let rh = (y1i - y0).max(1) as u32;
            out_boxes.push(Rect { x: x0, y: y0, w: rw, h: rh });
        }

        // 読み順で並べる：上→下（Y優先）、次に左→右（X）。
        // 行としての Y をおおざっぱに揃えるため、Y は行高で切り捨てる。
        let bin_h = 20i32;
        out_boxes.sort_by(|a, b| {
            let ay = a.y / bin_h;
            let by = b.y / bin_h;
            ay.cmp(&by).then(a.x.cmp(&b.x))
        });

        // 使わない一時変数の警告抑止
        let _ = scale;

        Ok(out_boxes)
    }
}

/// 前処理：長辺 ≤ 960 に縮小し、H/W とも 32 の倍数に切り上げ、
/// ImageNet 正規化して `(1, 3, H, W)` のテンソル BGR 順で返す。
/// 併せてターゲット `(W, H)` と、元 → ターゲットのスケール比を返す。
fn preprocess(img: &DynamicImage) -> (Array4<f32>, u32, u32, f32) {
    let (w0, h0) = img.dimensions();
    let long_side = w0.max(h0);
    let scale = if long_side <= DET_LIMIT_SIDE {
        1.0_f32
    } else {
        DET_LIMIT_SIDE as f32 / long_side as f32
    };
    let mut tw = (w0 as f32 * scale).round() as u32;
    let mut th = (h0 as f32 * scale).round() as u32;
    tw = tw.max(32);
    th = th.max(32);
    // 32 の倍数に切り上げ（切り下げにするとエッジが欠けやすい）
    tw = tw.div_ceil(32) * 32;
    th = th.div_ceil(32) * 32;

    let resized = img.resize_exact(tw, th, FilterType::Triangle);
    let rgb = resized.to_rgb8();

    // ImageNet 統計、BGR 順で
    let mean = [0.406_f32, 0.456_f32, 0.485_f32]; // B, G, R
    let std = [0.225_f32, 0.224_f32, 0.229_f32];

    let mut arr: Array4<f32> = Array::zeros((1, 3, th as usize, tw as usize));
    for y in 0..th as usize {
        for x in 0..tw as usize {
            let p = rgb.get_pixel(x as u32, y as u32);
            let b = p[2] as f32 / 255.0;
            let g = p[1] as f32 / 255.0;
            let r = p[0] as f32 / 255.0;
            arr[[0, 0, y, x]] = (b - mean[0]) / std[0];
            arr[[0, 1, y, x]] = (g - mean[1]) / std[1];
            arr[[0, 2, y, x]] = (r - mean[2]) / std[2];
        }
    }
    (arr, tw, th, scale)
}
