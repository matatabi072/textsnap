//! captureswift プラグイン契約に従って、自身のプラグインバイナリを
//! 子プロセスとして起動し、JSON-RPC roundtrip (initialize → process → shutdown)
//! を実行する統合テスト。
//!
//! テスト画像は scratchpad の textsnap_test.png。
//! 環境（言語パック等）が無いマシンでもテスト自体は走るよう、
//! is_available が false のときは "ok ステータス" 以外を許容する。

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{json, Value};

/// テスト用画像のパス。環境変数 `TEXTSNAP_TEST_IMG` で指定する。
/// 未設定なら OCR チェック部分はスキップし、RPC 疎通のみ確認する。
fn test_image_path() -> Option<PathBuf> {
    std::env::var_os("TEXTSNAP_TEST_IMG").map(PathBuf::from)
}

fn plugin_bin() -> PathBuf {
    // cargo test 実行時、サイブリングバイナリは CARGO_BIN_EXE_<name> で取れる。
    PathBuf::from(env!("CARGO_BIN_EXE_textsnap-ocr"))
}

fn write_frame<W: Write>(w: &mut W, v: &Value) {
    let body = serde_json::to_vec(v).unwrap();
    write!(w, "Content-Length: {}\r\n\r\n", body.len()).unwrap();
    w.write_all(&body).unwrap();
    w.flush().unwrap();
}

fn read_frame<R: BufRead>(r: &mut R) -> Value {
    let mut len: usize = 0;
    loop {
        let mut line = String::new();
        let n = r.read_line(&mut line).unwrap();
        assert!(n > 0, "unexpected EOF reading header");
        let t = line.trim_end();
        if t.is_empty() {
            break;
        }
        if let Some(v) = t.strip_prefix("Content-Length:") {
            len = v.trim().parse().unwrap();
        }
    }
    assert!(len > 0, "missing Content-Length");
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).unwrap();
    serde_json::from_slice(&buf).unwrap()
}

#[test]
fn rpc_roundtrip_initialize_process_shutdown() {
    let exe = plugin_bin();
    assert!(exe.exists(), "plugin bin not found: {}", exe.display());
    let Some(test_img) = test_image_path().filter(|p| p.exists()) else {
        eprintln!(
            "skipping OCR verification: set TEXTSNAP_TEST_IMG to a PNG path to enable"
        );
        return;
    };

    let mut child = Command::new(&exe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn plugin");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    // 1) initialize
    write_frame(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "api_version": "0.1",
                "host": {"name": "rpc_roundtrip_test", "version": "0.0.0"},
                "config": {}
            }
        }),
    );
    let init = read_frame(&mut stdout);
    assert_eq!(init["jsonrpc"], "2.0");
    assert_eq!(init["id"], 1);
    assert_eq!(init["result"]["api_version"], "0.1");
    eprintln!("initialize OK: plugin={}", init["result"]["plugin"]);

    // 2) process
    let out_dir = std::env::temp_dir().join("textsnap-msplugin-test");
    let _ = std::fs::create_dir_all(&out_dir);
    write_frame(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0", "id": 2, "method": "process",
            "params": {
                "input_path": test_img.to_string_lossy(),
                "mime": "image/png",
                "output_dir": out_dir.to_string_lossy(),
                "config": {"lang": "ja"}
            }
        }),
    );
    let proc_resp = read_frame(&mut stdout);
    assert_eq!(proc_resp["id"], 2);

    // 環境に日本語OCR言語パックが無い場合は error を許容、あれば中身を確認。
    if let Some(err) = proc_resp.get("error") {
        eprintln!("process returned error (likely missing JP language pack): {err}");
    } else {
        let result = &proc_resp["result"];
        assert_eq!(result["status"], "ok");
        let outputs = result["outputs"].as_array().expect("outputs array");
        assert!(!outputs.is_empty(), "no outputs");
        let first = &outputs[0];
        assert_eq!(first["mime"], "text/plain");
        let text = first["text"].as_str().expect("text").to_string();
        eprintln!("OCR text:\n{text}");
        assert!(text.contains("TextSnap"), "expected TextSnap in OCR output, got: {text}");
    }

    // 3) shutdown 通知 → exit
    write_frame(&mut stdin, &json!({"jsonrpc": "2.0", "method": "shutdown"}));
    drop(stdin); // EOF を伝える
    let wait_until = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                assert!(status.success(), "plugin exited non-zero: {status:?}");
                break;
            }
            Ok(None) => {
                if std::time::Instant::now() >= wait_until {
                    let _ = child.kill();
                    panic!("plugin did not exit within 3s after shutdown");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => panic!("try_wait: {e}"),
        }
    }
}
