//! サイドカーエンジン契約。
//!
//! 仕様書 §6 の約束事を Rust の型と関数で表現する。
//! 本モジュールはコア側の「呼び出す側」のみを実装する。
//! サイドカーexeを書く第三者は、JSONスキーマ（[`DescribeResponse`] と
//! [`crate::OcrResult`]）と CLI 引数仕様にのみ従えばよい。
//!
//! ## CLI 契約
//! - `engine.exe --describe`
//!     → 標準出力に [`DescribeResponse`] のJSONを書く（1行/整形不問）
//! - `engine.exe --input <path> --output <path> [--lang <bcp47>]`
//!     → `--input` の画像を認識し、`--output` に [`crate::OcrResult`] のJSONを書く
//!     → 成功時 exit 0、失敗時 非0 ＆ stderr にエラー
//!
//! ## 置き場所
//! `<engines_dir>/textsnap-engine-*.exe`（フォルダ投下で追加・削除）

use crate::{Capabilities, OcrEngine, OcrError, OcrOptions, OcrResult, Result};
use image::DynamicImage;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

/// `--describe` で返す自己申告。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DescribeResponse {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub vertical: bool,
}

/// 外部サイドカーexeをラップして [`OcrEngine`] として扱えるようにする。
///
/// `--describe` の結果と exe パスだけを保持しているので、GUI などで
/// ワーカースレッドに渡す用途では `.clone()` でOK（プロセスは
/// `recognize()` 呼び出しごとに都度 spawn される）。
#[derive(Clone)]
pub struct SidecarEngine {
    exe: PathBuf,
    describe: DescribeResponse,
}

impl SidecarEngine {
    /// 指定パスのexeに `--describe` を投げて能力情報を取得する。
    pub fn probe(exe: PathBuf) -> Result<Self> {
        if !exe.exists() {
            return Err(OcrError::NotAvailable(format!(
                "sidecar not found: {}",
                exe.display()
            )));
        }
        let output = Command::new(&exe).arg("--describe").output().map_err(|e| {
            OcrError::Backend(format!("spawn {}: {e}", exe.display()))
        })?;
        if !output.status.success() {
            return Err(OcrError::Backend(format!(
                "{} --describe exited with {:?}; stderr={}",
                exe.display(),
                output.status.code(),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        let describe: DescribeResponse =
            serde_json::from_slice(&output.stdout).map_err(|e| {
                OcrError::Backend(format!("parse --describe JSON: {e}"))
            })?;
        Ok(Self { exe, describe })
    }

    pub fn exe(&self) -> &Path {
        &self.exe
    }

    pub fn describe(&self) -> &DescribeResponse {
        &self.describe
    }
}

impl OcrEngine for SidecarEngine {
    fn name(&self) -> &str {
        &self.describe.name
    }

    fn is_available(&self) -> bool {
        self.exe.exists()
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            languages: self.describe.languages.clone(),
            vertical: self.describe.vertical,
        }
    }

    fn recognize(&self, img: &DynamicImage, opts: &OcrOptions) -> Result<OcrResult> {
        let input = TempPath::new("png");
        let output = TempPath::new("json");

        img.save(&input.path)?; // 拡張子からフォーマットを推測 (png)

        let mut cmd = Command::new(&self.exe);
        cmd.arg("--input").arg(&input.path);
        cmd.arg("--output").arg(&output.path);
        if let Some(lang) = &opts.language {
            cmd.arg("--lang").arg(lang);
        }
        let status = cmd.output().map_err(|e| {
            OcrError::Backend(format!("spawn {}: {e}", self.exe.display()))
        })?;
        if !status.status.success() {
            return Err(OcrError::Backend(format!(
                "{} exited with {:?}; stderr={}",
                self.exe.display(),
                status.status.code(),
                String::from_utf8_lossy(&status.stderr).trim()
            )));
        }

        let bytes = std::fs::read(&output.path)?;
        let result: OcrResult = serde_json::from_slice(&bytes).map_err(|e| {
            OcrError::Backend(format!("parse --output JSON: {e}"))
        })?;
        Ok(result)
    }
}

/// `<dir>/textsnap-engine-*.exe` を列挙し、`--describe` に成功したものを返す。
///
/// ディレクトリが存在しない場合は空 Vec を返す（エラーではない）。
/// `--describe` に失敗したexeは黙って除外する（壊れたエンジンで全体が止まらないように）。
pub fn discover_in(dir: &Path) -> Vec<SidecarEngine> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_engine_filename(name) {
            continue;
        }
        if let Ok(e) = SidecarEngine::probe(path) {
            out.push(e);
        }
    }
    out
}

fn is_engine_filename(name: &str) -> bool {
    if !name.starts_with("textsnap-engine-") {
        return false;
    }
    if cfg!(windows) {
        name.ends_with(".exe")
    } else {
        !name.ends_with(".exe")
    }
}

/// テンポラリパスのRAIIガード。Drop時にファイルを削除する。
struct TempPath {
    path: PathBuf,
}

impl TempPath {
    fn new(ext: &str) -> Self {
        let mut p = std::env::temp_dir();
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let count = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        p.push(format!("textsnap-{pid}-{nanos}-{count}.{ext}"));
        Self { path: p }
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
