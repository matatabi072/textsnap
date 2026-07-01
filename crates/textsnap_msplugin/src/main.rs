//! TextSnap を **マルチスクリーンショット (captureswift) のプラグイン** として
//! 動かす shim。captureswift 側の plugin host 契約に従う。
//!
//! 注意：本契約は TextSnap 自身の `textsnap-engine-*` サイドカー契約とは別物。
//! - TextSnap側サイドカー = OCRエンジン本体を差し替えるための one-shot CLI
//! - 本プラグイン        = ホスト(マルチスクリーンショット)に駐在し JSON-RPC 越しに呼ばれる
//!
//! ## ホスト契約（要点；実体は captureswift/src/plugin.rs）
//! - 通信: stdio に **Content-Length** ヘッダ付き JSON-RPC 2.0 フレーム
//! - 起動コマンド:
//!     `textsnap-ocr --manifest`  → 標準出力に manifest JSON を出力（同 manifest.json）
//!     引数なし                   → RPC ループ
//! - メソッド:
//!     `initialize` (request)  params: {api_version, host:{name,version}, config}
//!                             result: {api_version, plugin:{name,version}}
//!     `process`    (request)  params: {input_path, mime, output_dir, config}
//!                             result: {status, outputs:[{mime,text|path,label}, ...]}
//!     `shutdown`   (notify)   no id, no response（受け取り次第exit）
//! - api_version は "0.1"。

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::ExitCode;

use serde_json::{json, Value};
use textsnap_core::engines::windows_ocr::WindowsOcrEngine;
use textsnap_core::postprocess::{Dictionary, Postprocessor};
use textsnap_core::{OcrEngine, OcrOptions};

const API_VERSION: &str = "0.1";

fn main() -> ExitCode {
    // --manifest: ファイル manifest.json と同内容のJSONを stdout へ。
    if std::env::args().any(|a| a == "--manifest") {
        print!("{}", manifest_json());
        return ExitCode::SUCCESS;
    }

    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let stdout = std::io::stdout();
    let mut writer = stdout.lock();

    loop {
        let Some(req) = read_frame(&mut reader) else {
            return ExitCode::SUCCESS; // EOF
        };
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let id = req.get("id").and_then(|i| i.as_u64());

        match method {
            "initialize" => {
                let Some(id) = id else { continue }; // 通知ではない筈
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "api_version": API_VERSION,
                        "plugin": {
                            "name": "TextSnap OCR",
                            "version": env!("CARGO_PKG_VERSION"),
                        }
                    }
                });
                let _ = write_frame(&mut writer, &resp);
            }
            "process" => {
                let Some(id) = id else { continue };
                let params = req.get("params").cloned().unwrap_or(Value::Null);
                let msg = match handle_process(&params) {
                    Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
                    Err(e) => json!({
                        "jsonrpc":"2.0","id":id,
                        "error": {"code": -32000, "message": e}
                    }),
                };
                let _ = write_frame(&mut writer, &msg);
            }
            "shutdown" => return ExitCode::SUCCESS,
            "" => continue, // 不明フレーム
            other => {
                if let Some(id) = id {
                    let resp = json!({
                        "jsonrpc":"2.0","id":id,
                        "error":{"code":-32601,"message":format!("unknown method: {other}")}
                    });
                    let _ = write_frame(&mut writer, &resp);
                }
            }
        }
    }
}

fn handle_process(params: &Value) -> Result<Value, String> {
    let input_path = params
        .get("input_path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "input_path missing".to_string())?;

    let config = params.get("config").cloned().unwrap_or(Value::Null);
    let lang = config.get("lang").and_then(|v| v.as_str()).map(String::from);
    let dict_path = config.get("dict").and_then(|v| v.as_str()).map(String::from);
    let do_postprocess = config
        .get("postprocess")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    let img = image::open(Path::new(input_path))
        .map_err(|e| format!("open image '{input_path}': {e}"))?;

    let engine = match &lang {
        Some(l) => WindowsOcrEngine::with_language(l.clone()),
        None => WindowsOcrEngine::new(),
    };
    if !engine.is_available() {
        return Err(
            "windows-ocr is not available on this system \
             (install the Japanese OCR language pack)"
                .into(),
        );
    }

    let raw = engine
        .recognize(&img, &OcrOptions { language: lang })
        .map_err(|e| format!("recognize: {e}"))?;

    let result = if do_postprocess {
        let mut pp = Postprocessor::default_pipeline();
        if let Some(p) = dict_path {
            match Dictionary::from_path(&p) {
                Ok(d) => pp = pp.with_dictionary(d),
                Err(e) => {
                    // 辞書失敗は致命にしない（生結果は返せる）。stderrへ警告のみ。
                    eprintln!("dict load failed ({p}): {e}");
                }
            }
        }
        pp.apply(raw)
    } else {
        raw
    };

    Ok(json!({
        "status": "ok",
        "outputs": [{
            "mime": "text/plain",
            "text": result.text(),
            "label": "OCR テキスト",
        }],
    }))
}

fn manifest_json() -> String {
    // manifest.json と同内容（"真実の源泉は --manifest が同JSONを吐く"）
    let m = json!({
        "id": "textsnap-ocr",
        "name": "TextSnap OCR",
        "version": env!("CARGO_PKG_VERSION"),
        "api_version": API_VERSION,
        "kind": "processor",
        "entry": "textsnap-ocr.exe",
        "description": "Windows OCR API ベースの軽量OCR (TextSnap)",
        "accepts": ["image/png"],
        "produces": ["text/plain"],
        "permissions": ["read_temp"],
        "timeout_ms": 15000,
        "config_schema": {
            "type": "object",
            "properties": {
                "lang": { "type": "string", "description": "BCP-47 言語タグ (例: ja, en)" },
                "dict": { "type": "string", "description": "補正辞書 JSON のパス" },
                "postprocess": { "type": "boolean", "default": true,
                                 "description": "CJK空白詰めと辞書置換を適用するか" }
            }
        }
    });
    serde_json::to_string_pretty(&m).unwrap_or_default()
}

// ---- Content-Length フレーミング（captureswift/src/plugin.rs 互換）----

fn write_frame<W: Write>(w: &mut W, v: &Value) -> std::io::Result<()> {
    let body = serde_json::to_vec(v)?;
    write!(w, "Content-Length: {}\r\n\r\n", body.len())?;
    w.write_all(&body)?;
    w.flush()
}

fn read_frame<R: BufRead>(r: &mut R) -> Option<Value> {
    let mut len: usize = 0;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).ok()? == 0 {
            return None; // EOF
        }
        let t = line.trim_end();
        if t.is_empty() {
            break; // ヘッダ終端
        }
        if let Some(v) = t.strip_prefix("Content-Length:") {
            len = v.trim().parse().ok()?;
        }
    }
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).ok()?;
    serde_json::from_slice(&buf).ok()
}
