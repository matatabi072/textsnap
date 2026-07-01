//! TextSnap ONNX サイドカーエンジン（フェーズ 2.0 骨組み）。
//!
//! 仕様書 §4 Tier2 の本命。**この段階では実OCRはまだ動かない**：
//!   - サイドカー契約（[`DescribeResponse`] / `--input`/`--output`）の実装と
//!   - `onnxruntime.dll` 解決＆ ort `Session` 構築までの導通確認
//! が目的。実際の DBNet 検出と CRNN 認識はフェーズ 2.1/2.2 で実装する。
//!
//! ## 実行時依存
//! - `onnxruntime.dll` を以下のいずれかで解決：
//!     1. 環境変数 `ORT_DYLIB_PATH` に絶対パス
//!     2. `<this exe同階層>/onnxruntime.dll`
//!     3. PATH 上の `onnxruntime.dll`
//!
//! ## モデル配置（フェーズ 2.1 以降で使用）
//! - `<this exe同階層>/rec.onnx` … 認識モデル
//! - `<this exe同階層>/det.onnx` … 検出モデル
//! - `<this exe同階層>/dict.txt` … 認識モデルの文字辞書

mod detector;
mod recognizer;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use image::{DynamicImage, GenericImageView};
use textsnap_core::sidecar::DescribeResponse;
use textsnap_core::{OcrLine, OcrResult, Rect};

const ENGINE_NAME: &str = "onnx";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.iter().any(|a| a == "--describe") {
        let d = DescribeResponse {
            name: ENGINE_NAME.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            languages: vec!["ja".into(), "en".into()],
            vertical: false, // 縦書きは 2.2 で対応予定
        };
        match serde_json::to_string(&d) {
            Ok(s) => {
                println!("{s}");
                return ExitCode::SUCCESS;
            }
            Err(e) => {
                eprintln!("encode describe: {e}");
                return ExitCode::from(1);
            }
        }
    }

    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut lang: Option<String> = None;
    let mut rec_direct: Option<PathBuf> = None;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--input" => input = it.next().map(PathBuf::from),
            "--output" => output = it.next().map(PathBuf::from),
            "--lang" => lang = it.next(),
            // デバッグ用：検出をスキップして指定画像を直接 recognizer に流す
            "--rec-direct" => rec_direct = it.next().map(PathBuf::from),
            other if other.starts_with("--") => {
                eprintln!("unknown option: {other}");
                return ExitCode::from(2);
            }
            _ => {}
        }
    }

    if let Some(path) = rec_direct {
        return run_rec_direct(&path);
    }

    let Some(input_path) = input else {
        eprintln!("--input required");
        return ExitCode::from(2);
    };
    let Some(output_path) = output else {
        eprintln!("--output required");
        return ExitCode::from(2);
    };

    let img = match image::open(&input_path) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("failed to open image '{}': {e}", input_path.display());
            return ExitCode::from(1);
        }
    };
    let (w, h) = (img.width(), img.height());

    let engine_dir = engine_dir();
    let mut report = String::new();
    report.push_str(&format!(
        "[onnx-engine v{} | phase 2.0 skeleton]\n",
        env!("CARGO_PKG_VERSION")
    ));
    report.push_str(&format!(
        "image: {} ({w}x{h}, lang={})\n",
        input_path.display(),
        lang.as_deref().unwrap_or("(auto)")
    ));

    // --- onnxruntime.dll を探す ---
    // 自動PATH探索はしない（無関係DLLを掴んで panic するため）。
    // 利用条件：ORT_DYLIB_PATH 環境変数 か、エンジン exe と同階層の onnxruntime.dll。
    // さらに `OrtGetApiBase` シンボルの存在まで Win32 で事前検証（本物の ONNX Runtime か判定）。
    let dll_local = engine_dir.join("onnxruntime.dll");
    let dll_env = std::env::var_os("ORT_DYLIB_PATH").map(PathBuf::from);
    let ort_dll = dll_env
        .filter(|p| p.exists())
        .or_else(|| dll_local.exists().then(|| dll_local.clone()));

    let ort_ok = match &ort_dll {
        None => {
            report.push_str(
                "ort runtime: NOT AVAILABLE (no onnxruntime.dll)\n\
                 → place onnxruntime.dll next to this exe, or set ORT_DYLIB_PATH.\n",
            );
            false
        }
        Some(p) if !dll_has_ort_symbol(p) => {
            report.push_str(&format!(
                "ort runtime: INVALID DLL at {} (OrtGetApiBase symbol missing — \
                 not a real ONNX Runtime build)\n",
                p.display()
            ));
            false
        }
        Some(p) => {
            if std::env::var_os("ORT_DYLIB_PATH").is_none() {
                std::env::set_var("ORT_DYLIB_PATH", p);
            }
            match probe_ort_runtime() {
                Ok(s) => {
                    report.push_str(&format!("ort runtime: {s} ({})\n", p.display()));
                    true
                }
                Err(e) => {
                    report.push_str(&format!("ort runtime: LOAD FAILED ({e})\n"));
                    false
                }
            }
        }
    };

    // --- モデルの存在チェック ＋ あれば Session 構築まで ---
    for (label, fname) in [("rec", "rec.onnx"), ("det", "det.onnx")] {
        let p = engine_dir.join(fname);
        if !p.exists() {
            report.push_str(&format!("{label}.onnx: NOT FOUND ({})\n", p.display()));
            continue;
        }
        if !ort_ok {
            report.push_str(&format!("{label}.onnx: SKIP (ort unavailable)\n"));
            continue;
        }
        match try_load_model(&p) {
            Ok(info) => report.push_str(&format!("{label}.onnx: OK ({info})\n")),
            Err(e) => report.push_str(&format!("{label}.onnx: LOAD FAILED ({e})\n")),
        }
    }

    let dict_p = engine_dir.join("dict.txt");
    let rec_p = engine_dir.join("rec.onnx");
    let det_p = engine_dir.join("det.onnx");
    let have_rec = rec_p.exists();
    let have_dict = dict_p.exists();
    let have_det = det_p.exists();
    report.push_str(&format!(
        "dict.txt: {}\n",
        if have_dict { "OK" } else { "NOT FOUND" }
    ));

    // --- パイプライン選択 ---
    // 1) det.onnx + rec.onnx + dict.txt すべて揃う → 完全 ONNX（フェーズ 2.2）
    // 2) rec.onnx + dict.txt のみ → ハイブリッド（Win OCR 検出 + ONNX 認識、フェーズ 2.1）
    // 3) それ以外 → skeleton レポート
    let result: OcrResult = if ort_ok && have_rec && have_dict && have_det {
        match run_full_pipeline(&img, &det_p, &rec_p, &dict_p) {
            Ok(r) => r,
            Err(e) => {
                report.push_str(&format!("full pipeline FAILED: {e}\n"));
                report.push_str("fallback: trying hybrid pipeline.\n");
                match run_hybrid_pipeline(&img, &rec_p, &dict_p) {
                    Ok(r) => r,
                    Err(e2) => {
                        report.push_str(&format!("hybrid pipeline FAILED: {e2}\n"));
                        skeleton_result(&report, w, h)
                    }
                }
            }
        }
    } else if ort_ok && have_rec && have_dict {
        match run_hybrid_pipeline(&img, &rec_p, &dict_p) {
            Ok(r) => r,
            Err(e) => {
                report.push_str(&format!("hybrid pipeline FAILED: {e}\n"));
                skeleton_result(&report, w, h)
            }
        }
    } else {
        report.push_str(&format!(
            "\n** OCR not run (ort_ok={ort_ok}, det.onnx={have_det}, rec.onnx={have_rec}, dict.txt={have_dict}). **\n"
        ));
        report.push_str("→ place det.onnx + rec.onnx + dict.txt next to this exe.\n");
        skeleton_result(&report, w, h)
    };

    let bytes = match serde_json::to_vec_pretty(&result) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("encode result: {e}");
            return ExitCode::from(1);
        }
    };
    if let Err(e) = std::fs::write(&output_path, bytes) {
        eprintln!("write {} failed: {e}", output_path.display());
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

/// フェーズ 2.2 の完全 ONNX パイプライン：
/// DBNet 検出 → 各 bbox で ONNX 認識。Windows OCR API に依存しない。
fn run_full_pipeline(
    img: &DynamicImage,
    det_model: &Path,
    rec_model: &Path,
    dict_path: &Path,
) -> Result<OcrResult, String> {
    let mut detector = detector::Detector::load(det_model)?;
    let bboxes = detector.detect(img)?;
    eprintln!("[det] {} bboxes", bboxes.len());
    if bboxes.is_empty() {
        return Ok(OcrResult { lines: Vec::new() });
    }

    let mut recognizer = recognizer::Recognizer::load(rec_model, dict_path)?;

    let mut out_lines: Vec<OcrLine> = Vec::with_capacity(bboxes.len());
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for bbox in bboxes {
        let crop = crop_to_dynamic_image(img, &bbox);
        // 縦書き判定：高さ幅比 h/w > 1.5 なら縦書きの可能性が高い。
        // 縦書きの場合は 90°反時計回りに回転（rotate270）してから rec に流す。
        // 誤判定リスクを下げるため、横向きの結果と両方試して、
        // より情報量の多い方（文字数の多い方）を採用する。
        let is_probably_vertical = bbox.h > 0 && (bbox.h as f32) / (bbox.w.max(1) as f32) > 1.5;
        let text = if is_probably_vertical {
            let rotated = image::DynamicImage::ImageRgba8(
                image::imageops::rotate270(&crop.to_rgba8()),
            );
            let h_text = recognizer.recognize(&crop).unwrap_or_default();
            let v_text = recognizer.recognize(&rotated).unwrap_or_default();
            // 空でなく、より文字数が多い方を採用（同数なら縦書き優先）
            let h_len = h_text.chars().count();
            let v_len = v_text.chars().count();
            let chosen = if v_len >= h_len { v_text } else { h_text };
            if chosen.is_empty() {
                continue;
            }
            chosen
        } else {
            match recognizer.recognize(&crop) {
                Ok(t) if !t.is_empty() => t,
                _ => continue,
            }
        };
        if is_noise_output(&text, &bbox) {
            continue;
        }
        // 同一テキストが既に検出済みなら捨てる（写真ノイズ由来の同一文字ゴミが
        // 大量に出るのを抑制）。実文書での意図的な繰り返しは失われるが、
        // 単発画像 OCR の用途では実害小。
        let key = text.trim().to_string();
        if !seen.insert(key) {
            continue;
        }
        out_lines.push(OcrLine {
            text,
            bbox,
            confidence: None,
            words: Vec::new(),
        });
    }
    Ok(OcrResult { lines: out_lines })
}

/// 認識結果が「明らかなゴミ」かを判定する保守的フィルタ。
///
/// 誤って本文を削らないよう、以下だけを落とす：
/// - 1文字だけの ASCII 英数字（"m" "3" "S" 等の写真ノイズ由来）
/// - 記号／句読点のみ
/// - bbox が極小（面積 < 200 px²）
///
/// 日本語1文字（例：「昔」「懷」「食感」の断片）は温存する。
fn is_noise_output(text: &str, bbox: &Rect) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    // 極小 bbox（写真の埃・模様レベル）
    if (bbox.w as u64) * (bbox.h as u64) < 200 {
        return true;
    }
    let chars: Vec<char> = trimmed.chars().collect();
    // 1文字 ASCII 英数字
    if chars.len() == 1 && chars[0].is_ascii() && chars[0].is_alphanumeric() {
        return true;
    }
    // 2文字 ASCII 小文字のみ（CRNN が曖昧なストロークを小文字英字として出す
    // ケースが多いため。実用的な短縮語 "OK" "PC" は大文字で残る）
    if chars.len() == 2 && chars.iter().all(|c| c.is_ascii_lowercase()) {
        return true;
    }
    // 記号／句読点／空白のみ
    let all_punct = chars.iter().all(|c| {
        c.is_ascii_punctuation()
            || c.is_whitespace()
            || matches!(
                *c,
                '。' | '、' | '，' | '．' | '「' | '」' | '『' | '』'
                | '（' | '）' | '【' | '】' | '・' | '？' | '！' | '〜' | '～'
            )
    });
    if all_punct {
        return true;
    }
    false
}

/// レポート1本だけを行として返す簡易 OcrResult（モデル未配置時に使う）。
fn skeleton_result(report: &str, w: u32, h: u32) -> OcrResult {
    OcrResult {
        lines: vec![OcrLine {
            text: report.to_string(),
            bbox: Rect { x: 0, y: 0, w, h },
            confidence: None,
            words: Vec::new(),
        }],
    }
}

/// フェーズ 2.1 のハイブリッドパイプライン：
/// 1. Windows OCR API で行 bbox を検出
/// 2. 各 bbox を切り出して ONNX 認識モデルに通す
/// 3. テキストだけを差し替えた OcrResult を返す（bbox/confidence は検出側を流用）
///
/// 当面 Windows 専用（DBNet 検出をフェーズ 2.2 で入れたら剥がせる）。
#[cfg(target_os = "windows")]
fn run_hybrid_pipeline(
    img: &DynamicImage,
    rec_model: &Path,
    dict_path: &Path,
) -> Result<OcrResult, String> {
    use textsnap_core::engines::windows_ocr::WindowsOcrEngine;
    use textsnap_core::{OcrEngine as _, OcrOptions};

    let engine = WindowsOcrEngine::new();
    if !engine.is_available() {
        return Err(
            "windows-ocr is not available for detection (install JP language pack)".into(),
        );
    }
    let det = engine
        .recognize(img, &OcrOptions::default())
        .map_err(|e| format!("windows-ocr detection: {e}"))?;

    let mut recognizer = recognizer::Recognizer::load(rec_model, dict_path)?;

    let mut out_lines: Vec<OcrLine> = Vec::with_capacity(det.lines.len());
    for line in det.lines {
        // word bbox を「大きなギャップで分割」してグループ化してから rec に渡す。
        // - 近接 word はマージ（単一文字crop の誤読を回避）
        // - 大ギャップ間は分割（CRNN ストール＝前半が落ちる現象を回避）
        let groups = group_words_by_gap(&line.words, line.bbox.h);
        let text = if groups.len() >= 2 {
            // 全グループで認識し、1つでも空が出たら全体的に信頼できないとみなして
            // Windows OCR API のテキストへフォールバック（部分欠落より全部使う方がマシ）。
            let mut parts: Vec<String> = Vec::new();
            let mut any_empty = false;
            for g in &groups {
                let crop = crop_to_dynamic_image(img, g);
                match recognizer.recognize(&crop) {
                    Ok(t) if !t.is_empty() => parts.push(t),
                    _ => any_empty = true,
                }
            }
            if any_empty || parts.is_empty() {
                line.text.clone()
            } else {
                parts.join(" ")
            }
        } else {
            // 1グループ or word情報無し → 行全体（または唯一のグループ）で認識
            let target = groups.into_iter().next().unwrap_or(line.bbox);
            match recognizer.recognize(&crop_to_dynamic_image(img, &target)) {
                Ok(t) if !t.is_empty() => t,
                Ok(_) => line.text.clone(),
                Err(e) => {
                    eprintln!("rec failed (bbox={:?}): {e}", target);
                    line.text.clone()
                }
            }
        };
        out_lines.push(OcrLine {
            text,
            bbox: line.bbox,
            confidence: line.confidence,
            words: line.words,
        });
    }
    Ok(OcrResult { lines: out_lines })
}

/// word bbox を X 軸方向の大きな空白で分割してグループ化する。
/// 同一グループは1つの結合 bbox にまとめて返す。
/// ギャップ閾値は `line_h * 0.5` （行高さの半分以上空いていたら別グループ）。
#[cfg(target_os = "windows")]
fn group_words_by_gap(words: &[Rect], line_h: u32) -> Vec<Rect> {
    if words.is_empty() {
        return Vec::new();
    }
    let mut sorted: Vec<Rect> = words.to_vec();
    sorted.sort_by_key(|r| r.x);

    let gap_thresh = (line_h as f32 * 0.3) as i32;
    let mut groups: Vec<Vec<Rect>> = Vec::new();
    for w in sorted {
        let placed = if let Some(last_grp) = groups.last() {
            let last = last_grp.last().unwrap();
            let last_right = last.x + last.w as i32;
            (w.x - last_right) <= gap_thresh
        } else {
            false
        };
        if placed {
            groups.last_mut().unwrap().push(w);
        } else {
            groups.push(vec![w]);
        }
    }

    groups
        .into_iter()
        .map(|grp| {
            let x1 = grp.iter().map(|r| r.x).min().unwrap();
            let y1 = grp.iter().map(|r| r.y).min().unwrap();
            let x2 = grp.iter().map(|r| r.x + r.w as i32).max().unwrap();
            let y2 = grp.iter().map(|r| r.y + r.h as i32).max().unwrap();
            Rect {
                x: x1,
                y: y1,
                w: (x2 - x1).max(0) as u32,
                h: (y2 - y1).max(0) as u32,
            }
        })
        .collect()
}

#[cfg(not(target_os = "windows"))]
fn run_hybrid_pipeline(
    _img: &DynamicImage,
    _rec_model: &Path,
    _dict_path: &Path,
) -> Result<OcrResult, String> {
    Err("hybrid pipeline currently requires Windows (DBNet detection in phase 2.2)".into())
}

/// bbox を画像境界内にクランプしてから切り出す。
///
/// PaddleOCR rec は周囲に多少の余白がある前提で訓練されているため padding を
/// 追加する（仮名等で上部の濁点・線が欠けるのを防ぐ）。**短辺の 1/2** を採用：
/// - 横長 bbox（普通の1行テキスト）：pad = h/2、従来同等
/// - 縦長 bbox（縦書き列）：pad = w/2、隣列を吸い込まず該当列を高解像度で残せる
fn crop_to_dynamic_image(img: &DynamicImage, bbox: &Rect) -> DynamicImage {
    let (iw, ih) = img.dimensions();
    let pad = (bbox.w.min(bbox.h) / 2).max(6);
    let bx = bbox.x.max(0) as i64;
    let by = bbox.y.max(0) as i64;
    let bw = bbox.w as i64;
    let bh = bbox.h as i64;
    let x0 = (bx - pad as i64).max(0) as u32;
    let y0 = (by - pad as i64).max(0) as u32;
    let x1 = ((bx + bw + pad as i64) as u32).min(iw);
    let y1 = ((by + bh + pad as i64) as u32).min(ih);
    let w = x1.saturating_sub(x0).max(1);
    let h = y1.saturating_sub(y0).max(1);
    img.crop_imm(x0, y0, w, h)
}

/// デバッグ用：指定画像を recognizer に直接流す（検出層をスキップ）。
fn run_rec_direct(path: &Path) -> ExitCode {
    let engine_dir = engine_dir();
    let rec = engine_dir.join("rec.onnx");
    let dict = engine_dir.join("dict.txt");
    let dll = engine_dir.join("onnxruntime.dll");
    if std::env::var_os("ORT_DYLIB_PATH").is_none() && dll.exists() {
        std::env::set_var("ORT_DYLIB_PATH", dll);
    }
    if let Err(e) = ort::init().with_name("textsnap-engine-onnx-debug").commit() {
        eprintln!("ort init: {e}");
        return ExitCode::from(1);
    }
    let img = match image::open(path) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("open image: {e}");
            return ExitCode::from(1);
        }
    };
    let mut rec = match recognizer::Recognizer::load(&rec, &dict) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("recognizer load: {e}");
            return ExitCode::from(1);
        }
    };
    let (w, h) = (img.width(), img.height());
    match rec.recognize(&img) {
        Ok(t) => println!("rec-direct({w}x{h}): {t:?}"),
        Err(e) => {
            eprintln!("rec failed: {e}");
            return ExitCode::from(1);
        }
    }
    ExitCode::SUCCESS
}

fn engine_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|q| q.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// `ort` の Environment 初期化を試す。
/// 事前に `dll_has_ort_symbol` を通っていることを前提とする（panic=abort なので
/// catch_unwind が効かない＝ ort 内 panic は致命。だからこそ事前検証が必須）。
fn probe_ort_runtime() -> Result<String, String> {
    ort::init()
        .with_name("textsnap-engine-onnx")
        .commit()
        .map_err(|e| format!("ort init: {e}"))?;
    Ok("loaded".to_string())
}

/// .onnx を `Session` として読み込み、入出力テンソル名を返す（フェーズ 2.0 検証用）。
fn try_load_model(path: &Path) -> Result<String, String> {
    use ort::session::Session;
    let session = Session::builder()
        .map_err(|e| format!("builder: {e}"))?
        .commit_from_file(path)
        .map_err(|e| format!("commit_from_file: {e}"))?;
    let inputs: Vec<String> = session.inputs.iter().map(|i| i.name.clone()).collect();
    let outputs: Vec<String> = session.outputs.iter().map(|o| o.name.clone()).collect();
    Ok(format!("inputs={inputs:?}, outputs={outputs:?}"))
}

/// Win32 `LoadLibrary` + `GetProcAddress` で onnxruntime.dll を事前検証。
/// `OrtGetApiBase` シンボルが存在しなければ本物ではない。
#[cfg(windows)]
fn dll_has_ort_symbol(path: &Path) -> bool {
    use std::ffi::{c_char, c_void, CString};
    use std::os::windows::ffi::OsStrExt;
    extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
        fn FreeLibrary(module: *mut c_void) -> i32;
    }
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let sym = match CString::new("OrtGetApiBase") {
        Ok(s) => s,
        Err(_) => return false,
    };
    unsafe {
        let h = LoadLibraryW(wide.as_ptr());
        if h.is_null() {
            return false;
        }
        let ok = !GetProcAddress(h, sym.as_ptr()).is_null();
        let _ = FreeLibrary(h);
        ok
    }
}

#[cfg(not(windows))]
fn dll_has_ort_symbol(_path: &Path) -> bool {
    // 非Windowsプラットフォームでは検証スキップ（フェーズ2.0はWindows専用）
    true
}
