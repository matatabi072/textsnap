//! 複数エンジンの OCR 結果をマージするユーティリティ。
//!
//! `--merge` （CLI）や GUI の「統合モード」で使う。
//! - bbox の IoU が [`DEFAULT_MERGE_IOU`] 以上のペアを 1 行に統合
//! - テキストは **CJK空白詰め後の文字数**を基準に比較し、長い方を採用
//!   （Windows OCR API は日本語文字間に半角空白を入れるので、生の文字数は
//!    不当に長く見えてしまう。詰めて比較すれば公平）
//! - 同一長なら b（=通常サイドカー、ONNX Japan 等）を優先
//! - 統合されなかった行は両方保持
//! - 最後に読み順（行高でbin、Y優先→X）で並べ替え

use crate::postprocess::collapse_cjk_spaces;
use crate::{OcrLine, OcrResult, Rect};

/// 既定の統合 IoU 閾値。
pub const DEFAULT_MERGE_IOU: f32 = 0.3;

/// 2つの [`OcrResult`] をマージする。
///
/// `a` が Win OCR、`b` がサイドカー(ONNX)であることを想定した tie-break になっている。
pub fn merge_results(a: OcrResult, b: OcrResult) -> OcrResult {
    merge_results_with_iou(a, b, DEFAULT_MERGE_IOU)
}

pub fn merge_results_with_iou(a: OcrResult, b: OcrResult, iou_thresh: f32) -> OcrResult {
    let mut lines_a = a.lines;
    let lines_b = b.lines;
    let mut used_b = vec![false; lines_b.len()];
    let mut merged: Vec<OcrLine> = Vec::new();

    for la in lines_a.drain(..) {
        let mut best_i: Option<usize> = None;
        let mut best_iou = 0.0_f32;
        for (i, lb) in lines_b.iter().enumerate() {
            if used_b[i] {
                continue;
            }
            let iou = bbox_iou(&la.bbox, &lb.bbox);
            if iou > best_iou {
                best_iou = iou;
                best_i = Some(i);
            }
        }
        if best_iou >= iou_thresh {
            let i = best_i.unwrap();
            used_b[i] = true;
            let lb = lines_b[i].clone();
            let a_cnt = collapse_cjk_spaces(&la.text).chars().count();
            let b_cnt = collapse_cjk_spaces(&lb.text).chars().count();
            let text = if b_cnt >= a_cnt { lb.text } else { la.text };
            merged.push(OcrLine {
                text,
                bbox: bbox_union(&la.bbox, &lb.bbox),
                confidence: la.confidence.or(lb.confidence),
                words: if la.words.is_empty() { lb.words } else { la.words },
            });
        } else {
            merged.push(la);
        }
    }
    for (i, lb) in lines_b.into_iter().enumerate() {
        if !used_b[i] {
            merged.push(lb);
        }
    }
    // 読み順で並べ替え
    merged.sort_by(|x, y| {
        let bin = 20i32;
        let xy = x.bbox.y / bin;
        let yy = y.bbox.y / bin;
        xy.cmp(&yy).then(x.bbox.x.cmp(&y.bbox.x))
    });
    OcrResult { lines: merged }
}

pub fn bbox_iou(a: &Rect, b: &Rect) -> f32 {
    let x1 = a.x.max(b.x);
    let y1 = a.y.max(b.y);
    let x2 = (a.x + a.w as i32).min(b.x + b.w as i32);
    let y2 = (a.y + a.h as i32).min(b.y + b.h as i32);
    let iw = (x2 - x1).max(0) as f32;
    let ih = (y2 - y1).max(0) as f32;
    let inter = iw * ih;
    let area_a = (a.w * a.h) as f32;
    let area_b = (b.w * b.h) as f32;
    let union = area_a + area_b - inter;
    if union > 0.0 {
        inter / union
    } else {
        0.0
    }
}

pub fn bbox_union(a: &Rect, b: &Rect) -> Rect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.w as i32).max(b.x + b.w as i32);
    let y1 = (a.y + a.h as i32).max(b.y + b.h as i32);
    Rect {
        x: x0,
        y: y0,
        w: (x1 - x0).max(1) as u32,
        h: (y1 - y0).max(1) as u32,
    }
}
