//! TextSnap サイドカー契約（仕様書 §6）の参照実装。
//!
//! 認識処理は行わず、決定論的なダミーの [`OcrResult`] を返すだけ。
//! 用途：
//!   - SidecarEngine とディスカバリの統合テスト
//!   - 第三者がサイドカーを実装するときの最小サンプル
//!
//! 動作：
//!   textsnap-engine-stub --describe
//!     → 標準出力に DescribeResponse(JSON) を出力
//!   textsnap-engine-stub --input <img> --output <result.json> [--lang xx]
//!     → 固定の OcrResult(JSON) を --output に書き出す（--input は触らない）

use std::path::PathBuf;
use std::process::ExitCode;

use textsnap_core::sidecar::DescribeResponse;
use textsnap_core::{OcrLine, OcrResult, Rect};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.iter().any(|a| a == "--describe") {
        let d = DescribeResponse {
            name: "stub".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            languages: vec!["en".into(), "ja".into()],
            vertical: false,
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
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--input" => input = it.next().map(PathBuf::from),
            "--output" => output = it.next().map(PathBuf::from),
            "--lang" => {
                let _ = it.next();
            }
            other if other.starts_with("--") => {
                eprintln!("unknown option: {other}");
                return ExitCode::from(2);
            }
            _ => {}
        }
    }

    if input.is_none() {
        eprintln!("--input required");
        return ExitCode::from(2);
    }
    let Some(out_path) = output else {
        eprintln!("--output required");
        return ExitCode::from(2);
    };

    let result = OcrResult {
        lines: vec![
            OcrLine {
                text: "stub: deterministic line 1".into(),
                bbox: Rect { x: 0, y: 0, w: 240, h: 20 },
                confidence: Some(1.0),
                words: Vec::new(),
            },
            OcrLine {
                text: "stub: line 2 with こんにちは".into(),
                bbox: Rect { x: 0, y: 25, w: 280, h: 22 },
                confidence: Some(0.95),
                words: Vec::new(),
            },
        ],
    };

    let bytes = match serde_json::to_vec_pretty(&result) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("encode result: {e}");
            return ExitCode::from(1);
        }
    };
    if let Err(e) = std::fs::write(&out_path, bytes) {
        eprintln!("write {} failed: {e}", out_path.display());
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}
