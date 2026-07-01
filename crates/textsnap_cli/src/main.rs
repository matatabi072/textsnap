//! TextSnap 動作確認用CLI（PoC段階）。
//!
//! 使い方:
//!   textsnap <image>                       テキストのみ
//!   textsnap <image> --json                行ごとに [x,y wxh] text を表示
//!   textsnap --check                       内包エンジンの利用可能性
//!   textsnap --lang ja <image>             認識言語を指定
//!   textsnap --dict path.json <image>      補正辞書を適用
//!   textsnap --no-postprocess <image>      後処理を無効化
//!   textsnap --list-engines                /engines のサイドカーを列挙
//!   textsnap --engines-dir <dir>           サイドカー探索先（既定: exeと同階層の engines/）
//!   textsnap --engine <name> <image>       使うエンジンを名前指定（既定: 自動選択）
//!
//! 自動選択順：サイドカー(優先順)を試して使えるもの → 内包 windows-ocr。

use std::path::PathBuf;
use std::process::ExitCode;

use textsnap_core::engines::windows_ocr::WindowsOcrEngine;
use textsnap_core::merge::merge_results;
use textsnap_core::postprocess::{Dictionary, Postprocessor};
use textsnap_core::sidecar::{self, SidecarEngine};
use textsnap_core::{OcrEngine, OcrOptions, OcrResult};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        print_usage();
        return ExitCode::from(2);
    }

    let mut check = false;
    let mut json = false;
    let mut no_post = false;
    let mut list = false;
    let mut merge = false;
    let mut web_services = false;
    let mut lang: Option<String> = None;
    let mut dict_path: Option<PathBuf> = None;
    let mut engines_dir: Option<PathBuf> = None;
    let mut engine_name: Option<String> = None;
    let mut image: Option<PathBuf> = None;

    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--check" => check = true,
            "--json" => json = true,
            "--no-postprocess" => no_post = true,
            "--list-engines" => list = true,
            "--merge" => merge = true,
            "--web-services" => web_services = true,
            "--lang" => match it.next() {
                Some(v) => lang = Some(v),
                None => return arg_err("--lang requires an argument"),
            },
            "--dict" => match it.next() {
                Some(v) => dict_path = Some(PathBuf::from(v)),
                None => return arg_err("--dict requires a path"),
            },
            "--engines-dir" => match it.next() {
                Some(v) => engines_dir = Some(PathBuf::from(v)),
                None => return arg_err("--engines-dir requires a path"),
            },
            "--engine" => match it.next() {
                Some(v) => engine_name = Some(v),
                None => return arg_err("--engine requires a name"),
            },
            "-h" | "--help" => {
                print_usage();
                return ExitCode::SUCCESS;
            }
            other if other.starts_with("--") => {
                return arg_err(&format!("unknown option: {other}"));
            }
            other => {
                if image.is_some() {
                    return arg_err(&format!("unexpected argument: {other}"));
                }
                image = Some(PathBuf::from(other));
            }
        }
    }

    let dir = engines_dir.unwrap_or_else(default_engines_dir);
    let sidecars = sidecar::discover_in(&dir);

    if web_services {
        print_web_services();
        return ExitCode::SUCCESS;
    }

    if list {
        println!("engines-dir: {}", dir.display());
        println!("-- built-in --");
        let win = WindowsOcrEngine::new();
        println!(
            "  {}  available={}  languages={}",
            win.name(),
            win.is_available(),
            win.capabilities().languages.join(",")
        );
        println!("-- sidecars ({}) --", sidecars.len());
        for s in &sidecars {
            let d = s.describe();
            println!(
                "  {} v{}  languages={}  vertical={}  exe={}",
                d.name,
                d.version,
                d.languages.join(","),
                d.vertical,
                s.exe().display()
            );
        }
        return ExitCode::SUCCESS;
    }

    if check {
        let win = WindowsOcrEngine::new();
        let caps = win.capabilities();
        println!("engine     : {}", win.name());
        println!("available  : {}", win.is_available());
        println!("languages  : {}", caps.languages.join(", "));
        return ExitCode::SUCCESS;
    }

    let Some(path) = image else {
        return arg_err("image path required");
    };

    let img = match image::open(&path) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("failed to open image '{}': {e}", path.display());
            return ExitCode::from(1);
        }
    };
    let opts = OcrOptions { language: lang.clone() };

    let raw: OcrResult = if merge {
        // --merge: Windows OCR とサイドカー(指定 or 自動選択) を並行実行し
        // bbox の IoU で重複を統合する（テキストは長い方を採用）。
        let win = WindowsOcrEngine::new();
        if !win.is_available() {
            eprintln!("--merge requires windows-ocr to be available");
            return ExitCode::from(1);
        }
        let sidecar = match select_sidecar(engine_name.as_deref(), sidecars) {
            Ok(s) => s,
            Err(m) => {
                eprintln!("{m}");
                return ExitCode::from(1);
            }
        };
        let win_r = match win.recognize(&img, &opts) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("windows-ocr failed: {e}");
                return ExitCode::from(1);
            }
        };
        let side_r = match sidecar.recognize(&img, &opts) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("sidecar failed ({}): {e}", sidecar.name());
                return ExitCode::from(1);
            }
        };
        merge_results(win_r, side_r)
    } else {
        let engine: Box<dyn OcrEngine> = match select_engine(engine_name.as_deref(), sidecars, &lang) {
            Ok(e) => e,
            Err(msg) => {
                eprintln!("{msg}");
                return ExitCode::from(1);
            }
        };
        match engine.recognize(&img, &opts) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("recognize failed ({}): {e}", engine.name());
                return ExitCode::from(1);
            }
        }
    };

    let result = if no_post {
        raw
    } else {
        let mut pp = Postprocessor::default_pipeline();
        if let Some(dp) = &dict_path {
            match Dictionary::from_path(dp) {
                Ok(d) => pp = pp.with_dictionary(d),
                Err(e) => {
                    eprintln!("failed to load dictionary '{}': {e}", dp.display());
                    return ExitCode::from(1);
                }
            }
        }
        pp.apply(raw)
    };

    if json {
        for line in &result.lines {
            println!(
                "[{:>5},{:>5} {:>4}x{:>4}] {}",
                line.bbox.x, line.bbox.y, line.bbox.w, line.bbox.h, line.text
            );
        }
    } else {
        print!("{}", result.text());
        if !result.text().ends_with('\n') {
            println!();
        }
    }

    ExitCode::SUCCESS
}

/// --merge 用：サイドカーを1つ選ぶ（内包 windows-ocr は含めない）。
fn select_sidecar(
    name: Option<&str>,
    sidecars: Vec<SidecarEngine>,
) -> std::result::Result<Box<dyn OcrEngine>, String> {
    if let Some(n) = name {
        if n == "windows-ocr" {
            return Err("--merge already uses windows-ocr; specify a sidecar to merge with".into());
        }
        for s in sidecars {
            if s.describe().name == n {
                return Ok(Box::new(s));
            }
        }
        return Err(format!("sidecar engine '{n}' not found"));
    }
    for s in sidecars {
        if s.is_available() {
            return Ok(Box::new(s));
        }
    }
    Err("no sidecar engine available for --merge (place one in /engines)".into())
}

/// 名前指定があればそれを、無ければ「サイドカー優先、ダメなら内包」順に選ぶ。
fn select_engine(
    name: Option<&str>,
    sidecars: Vec<SidecarEngine>,
    _lang: &Option<String>,
) -> std::result::Result<Box<dyn OcrEngine>, String> {
    if let Some(n) = name {
        if n == "windows-ocr" {
            let e = WindowsOcrEngine::new();
            if !e.is_available() {
                return Err(format!("engine '{n}' not available"));
            }
            return Ok(Box::new(e));
        }
        for s in sidecars {
            if s.describe().name == n {
                return Ok(Box::new(s));
            }
        }
        return Err(format!("engine '{n}' not found"));
    }

    // 自動選択：サイドカー → 内包
    for s in sidecars {
        if s.is_available() {
            return Ok(Box::new(s));
        }
    }
    let e = WindowsOcrEngine::new();
    if e.is_available() {
        return Ok(Box::new(e));
    }
    Err("no usable OCR engine found (install JP language pack or place a sidecar in /engines)".into())
}

fn default_engines_dir() -> PathBuf {
    let mut p = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
    p.pop();
    p.push("engines");
    p
}

fn print_usage() {
    eprintln!(
        "usage: textsnap [--check|--list-engines|--web-services]
                [--engine <name>] [--engines-dir <dir>]
                [--merge]
                [--lang <bcp47>] [--dict <path>]
                [--no-postprocess] [--json]
                <image>

  --merge         : windows-ocr と --engine で指定したサイドカーを併走させ、
                    重複する行は長い方を採用してマージ（カバレッジ最大化）
  --web-services  : 高精度が必要な場合の外部 Web OCR サービスの案内を表示"
    );
}

/// TextSnap で精度が足りないユーザー向けに外部 Web サービスを案内する。
/// TextSnap 自身は通信しない — ユーザーがブラウザで自発的に利用する導線。
fn print_web_services() {
    println!("TextSnap で精度が足りない場合、以下の Web サービスをブラウザで利用できます。");
    println!("(TextSnap 自身は画像を送信しません。あなたがブラウザ上でアップロードします)");
    println!();
    println!("・Google Docs (via Drive)");
    println!("  https://drive.google.com/");
    println!("  画像を Drive に上げて Google ドキュメントとして開くと OCR される。");
    println!("  日本語精度は最上位クラス、完全無料。");
    println!();
    println!("・Azure Vision Studio");
    println!("  https://portal.vision.cognitive.azure.com/demo/extract-text-from-images");
    println!("  Microsoft の無料デモ。ログイン要だが Microsoft アカウントで可。");
    println!();
    println!("・i2OCR");
    println!("  https://www.i2ocr.com/free-online-japanese-ocr");
    println!("  登録不要・完全無料の Web OCR。多言語対応。品質は上記2つより一段落ちるが手軽。");
    println!();
    println!("※これらは第三者サービスです。利用規約・プライバシーポリシーを");
    println!("  各自でご確認の上ご利用ください。");
}

fn arg_err(msg: &str) -> ExitCode {
    eprintln!("{msg}");
    print_usage();
    ExitCode::from(2)
}
