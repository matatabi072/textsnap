//! TextSnap GUI 本体。
//!
//! レイアウト：
//!   ┌─ Toolbar (open / re-run / engine label / dict status / save dict) ─┐
//!   ├──────────────┬─────────────────────────────────────────────────────┤
//!   │ Image panel  │ Result panel (line ごとに TextEdit + 補正の差分表示) │
//!   └──────────────┴─────────────────────────────────────────────────────┘
//!
//! OCR は同期実行。Windows OCR API は単発で 100〜500ms なので、まずは
//! ブロック呼び出しで体感上問題ない（ONNX 後付け時に async 化を検討）。

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use eframe::egui;
use image::DynamicImage;

use textsnap_core::engines::windows_ocr::WindowsOcrEngine;
use textsnap_core::merge::merge_results;
use textsnap_core::postprocess::{Dictionary, Postprocessor};
use textsnap_core::sidecar::{self, SidecarEngine};
use textsnap_core::{OcrEngine, OcrOptions, OcrResult};

use crate::dict_store;
use crate::settings::{self, Settings};

/// 1行ぶんの編集状態。
struct LineEdit {
    /// OCR が返した原文（補正辞書適用後の表示テキスト）
    original: String,
    /// ユーザーが編集した結果
    edited: String,
}

/// OCR ジョブの結果（ワーカースレッド → UI）。
type OcrMsg = (u64, std::result::Result<OcrResult, String>);

pub struct App {
    image_path: Option<PathBuf>,
    image: Option<DynamicImage>,
    texture: Option<egui::TextureHandle>,

    lines: Vec<LineEdit>,
    last_error: Option<String>,
    status: String,

    engine_name: String,
    dict_path: PathBuf,
    dict: Dictionary,

    /// 使えるサイドカー（例：ONNX Japan+DBNet）。起動時に発見。
    sidecar: Option<SidecarEngine>,
    /// 統合モード：有効なら Windows OCR とサイドカーを両方走らせて統合。
    merge_enabled: bool,

    /// 進行中のOCRジョブの世代。新しい画像を投げるたびに +1。
    /// 古い世代の結果は無視する（キャンセル相当）。
    ocr_gen: u64,
    ocr_running: bool,
    ocr_rx: Option<mpsc::Receiver<OcrMsg>>,

    /// ウィンドウ位置・サイズの直近観測値（毎フレーム更新、close時に保存）
    win_pos: Option<[f32; 2]>,
    win_size: Option<[f32; 2]>,

    /// 「高精度OCR」ポップアップの表示フラグ
    show_web_services: bool,
}

/// 推奨する外部 Web OCR サービス。TextSnap 自身は通信しない — ユーザーが
/// ブラウザで自発的に利用する導線として提示するのみ。
struct WebService {
    name: &'static str,
    url: &'static str,
    note: &'static str,
}

const WEB_SERVICES: &[WebService] = &[
    WebService {
        name: "Google Docs (via Drive)",
        url: "https://drive.google.com/",
        note: "画像を Drive に上げて Google ドキュメントとして開くと OCR される。日本語精度は最上位クラス、完全無料。",
    },
    WebService {
        name: "Azure Vision Studio",
        url: "https://portal.vision.cognitive.azure.com/demo/extract-text-from-images",
        note: "Microsoft の無料デモ。ログイン要だが Microsoft アカウントで可。単発利用に手軽。",
    },
    WebService {
        name: "i2OCR",
        url: "https://www.i2ocr.com/free-online-japanese-ocr",
        note: "登録不要・完全無料の Web OCR。多言語対応。品質は上記2つより一段落ちるが手軽。",
    },
];

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        apply_jp_font(&cc.egui_ctx);
        let dict_path = dict_store::default_path();
        let dict = dict_store::load_or_empty(&dict_path);
        // 前回起動時の設定を読み込む（ウィンドウ位置・サイズは main.rs で使用済）
        let saved = settings::load();
        // 起動時にサイドカーを発見。onnx が最有力候補。
        let engines_dir = default_engines_dir();
        let sidecars = sidecar::discover_in(&engines_dir);
        let sidecar = sidecars
            .into_iter()
            .find(|s| s.describe().name == "onnx")
            .or_else(|| sidecar::discover_in(&engines_dir).into_iter().next());
        let status = match &sidecar {
            Some(s) => format!(
                "辞書 {} 件, サイドカー: {}（統合モード可）",
                dict.replacements.len(),
                s.describe().name
            ),
            None => format!(
                "辞書 {} 件, サイドカー未検出（Windows OCR のみ）",
                dict.replacements.len()
            ),
        };
        Self {
            image_path: None,
            image: None,
            texture: None,
            lines: Vec::new(),
            last_error: None,
            status,
            engine_name: WindowsOcrEngine::new().name().to_string(),
            dict_path,
            dict,
            sidecar,
            // サイドカーが無ければ強制的にOFF。有れば前回の状態を復元。
            merge_enabled: saved.merge_enabled,
            ocr_gen: 0,
            ocr_running: false,
            ocr_rx: None,
            win_pos: saved.window_pos,
            win_size: saved.window_size,
            show_web_services: false,
        }
    }

    /// 直近の観測値を JSON に保存する（close 時に呼ぶ）。
    fn persist_settings(&self) {
        let s = Settings {
            window_pos: self.win_pos,
            window_size: self.win_size,
            merge_enabled: self.merge_enabled,
        };
        settings::save(&s);
    }

    fn load_image_path(&mut self, path: &Path) {
        match image::open(path) {
            Ok(img) => {
                self.image_path = Some(path.to_path_buf());
                self.image = Some(img.clone());
                self.texture = None; // 次フレームで作り直し
                self.last_error = None;
                self.status = format!("読込: {}", path.display());
                self.spawn_ocr(img);
            }
            Err(e) => {
                self.last_error = Some(format!("画像を開けません: {e}"));
            }
        }
    }

    /// 現在保持中の画像で OCR を再実行（辞書反映後など）。
    fn run_ocr(&mut self) {
        if let Some(img) = self.image.clone() {
            self.spawn_ocr(img);
        }
    }

    /// OCR をワーカースレッドで実行する。
    ///
    /// eframe の UI スレッドは STA で動くため、本スレッドで
    /// `WindowsOcrEngine::recognize`（中で `IAsyncOperation::get()` を呼ぶ）を
    /// 実行するとデッドロックする。APT 未初期化のフレッシュスレッドに逃がすことで
    /// 暗黙の MTA 扱いになり、`CoIncrementMTAUsage` と協調して正しく動く。
    ///
    /// [`merge_enabled`](Self::merge_enabled) が真かつサイドカーが使えるなら、
    /// Win OCR とサイドカーを並行実行して結果を統合する。
    fn spawn_ocr(&mut self, img: DynamicImage) {
        self.ocr_gen += 1;
        let gen = self.ocr_gen;
        let dict = self.dict.clone();
        let sidecar = if self.merge_enabled {
            self.sidecar.clone()
        } else {
            None
        };
        let (tx, rx) = mpsc::channel::<OcrMsg>();
        self.ocr_rx = Some(rx);
        self.ocr_running = true;
        self.status = if sidecar.is_some() {
            "統合モードで OCR 実行中…".to_string()
        } else {
            "OCR 実行中…".to_string()
        };

        std::thread::spawn(move || {
            let engine = WindowsOcrEngine::new();
            if !engine.is_available() {
                let _ = tx.send((
                    gen,
                    Err(
                        "windows-ocr が使えません。設定 → アプリ → オプション機能 で \
                         日本語OCRをインストールしてください。"
                            .into(),
                    ),
                ));
                return;
            }
            let opts = OcrOptions::default();
            let win_r = match engine.recognize(&img, &opts) {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send((gen, Err(format!("Win OCR 失敗: {e}"))));
                    return;
                }
            };
            let raw = if let Some(s) = sidecar {
                match s.recognize(&img, &opts) {
                    Ok(side_r) => merge_results(win_r, side_r),
                    Err(e) => {
                        // サイドカー失敗時は Win OCR 結果だけ返す（劣化しない）
                        eprintln!("sidecar failed, falling back to windows-only: {e}");
                        win_r
                    }
                }
            } else {
                win_r
            };
            let result = Postprocessor::default_pipeline()
                .with_dictionary(dict)
                .apply(raw);
            let _ = tx.send((gen, Ok(result)));
        });
    }

    /// ワーカーからの結果をUIに反映。古い世代のものは捨てる。
    fn poll_ocr(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.ocr_rx.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok((gen, payload)) => {
                self.ocr_rx = None;
                self.ocr_running = false;
                if gen != self.ocr_gen {
                    return; // 古いジョブ（新しい画像が投げられた後）
                }
                match payload {
                    Ok(result) => {
                        self.lines = result
                            .lines
                            .into_iter()
                            .map(|l| LineEdit {
                                edited: l.text.clone(),
                                original: l.text,
                            })
                            .collect();
                        self.last_error = None;
                        self.status = format!(
                            "{} 行を認識（エンジン: {}, 辞書: {} 件）",
                            self.lines.len(),
                            self.engine_name,
                            self.dict.replacements.len()
                        );
                    }
                    Err(e) => {
                        self.last_error = Some(e);
                        self.lines.clear();
                    }
                }
            }
            Err(mpsc::TryRecvError::Empty) => {
                // 結果待ち：UIを動かし続けるため再描画を予約
                ctx.request_repaint_after(Duration::from_millis(50));
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                // ワーカーが panic 等で死亡
                self.ocr_rx = None;
                self.ocr_running = false;
                self.last_error = Some("OCR ワーカーが終了しました".into());
            }
        }
    }

    fn pending_corrections(&self) -> usize {
        self.lines
            .iter()
            .filter(|l| !l.original.is_empty() && l.original != l.edited)
            .count()
    }

    fn save_dict_from_edits(&mut self) {
        let mut added = 0;
        for l in &self.lines {
            if l.original != l.edited && !l.original.is_empty() {
                dict_store::upsert(&mut self.dict, &l.original, &l.edited);
                added += 1;
            }
        }
        match dict_store::save(&self.dict_path, &self.dict) {
            Ok(()) => {
                self.status = format!(
                    "辞書に {} 件保存 → {} （計 {} 件）",
                    added,
                    self.dict_path.display(),
                    self.dict.replacements.len()
                );
                // 表示も最新の編集結果を「原文」とみなして揃える
                for l in &mut self.lines {
                    l.original = l.edited.clone();
                }
            }
            Err(e) => {
                self.last_error = Some(format!("辞書保存失敗: {e}"));
            }
        }
    }

    fn ensure_texture(&mut self, ctx: &egui::Context) {
        if self.texture.is_some() {
            return;
        }
        let Some(img) = self.image.as_ref() else {
            return;
        };
        let rgba = img.to_rgba8();
        let (w, h) = (rgba.width() as usize, rgba.height() as usize);
        let color = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
        let handle = ctx.load_texture("textsnap-current-image", color, egui::TextureOptions::LINEAR);
        self.texture = Some(handle);
    }

    fn handle_drop(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if dropped.is_empty() {
            return;
        }
        if let Some(p) = dropped.into_iter().find_map(|f| f.path) {
            self.load_image_path(&p);
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // ウィンドウ位置・サイズを観測（close 時に保存する）
        ctx.input(|i| {
            let vp = i.viewport();
            if let Some(outer) = vp.outer_rect {
                self.win_pos = Some([outer.min.x, outer.min.y]);
            }
            if let Some(inner) = vp.inner_rect {
                self.win_size = Some([inner.width(), inner.height()]);
            }
        });

        self.poll_ocr(ctx);
        self.handle_drop(ctx);
        self.ensure_texture(ctx);

        // -- toolbar --
        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.button("画像を開く…").clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter("Image", &["png", "jpg", "jpeg", "bmp"])
                        .pick_file()
                    {
                        self.load_image_path(&path);
                    }
                }
                let enabled = self.image.is_some() && !self.ocr_running;
                if ui
                    .add_enabled(enabled, egui::Button::new("再OCR"))
                    .on_hover_text("辞書反映後に再認識します")
                    .clicked()
                {
                    self.run_ocr();
                }
                ui.separator();
                let has_sidecar = self.sidecar.is_some();
                let toggle = egui::Checkbox::new(&mut self.merge_enabled, "統合モード");
                let resp = ui.add_enabled(has_sidecar && !self.ocr_running, toggle);
                match &self.sidecar {
                    Some(s) => {
                        resp.on_hover_text(format!(
                            "Windows OCR と {} を両方走らせて統合します",
                            s.describe().name
                        ));
                    }
                    None => {
                        resp.on_hover_text(
                            "engines/ フォルダにサイドカーが見つかりません",
                        );
                    }
                }
                ui.separator();
                ui.label(format!("エンジン: {}", self.engine_name));
                if self.ocr_running {
                    ui.separator();
                    ui.spinner();
                    ui.label("OCR 実行中…");
                }
                ui.separator();
                let pending = self.pending_corrections();
                ui.label(format!("補正待ち: {pending}"));
                let save_btn = egui::Button::new("辞書に保存");
                if ui
                    .add_enabled(pending > 0, save_btn)
                    .on_hover_text(self.dict_path.to_string_lossy())
                    .clicked()
                {
                    self.save_dict_from_edits();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .button("高精度OCR…")
                        .on_hover_text(
                            "本ツールで精度が足りない場合の外部 Web サービス案内",
                        )
                        .clicked()
                    {
                        self.show_web_services = true;
                    }
                });
            });
        });

        // -- 高精度OCR ポップアップ --
        if self.show_web_services {
            let mut open = true;
            egui::Window::new("外部 Web OCR サービス")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label(
                        "TextSnap の内蔵エンジンで精度が足りない場合、以下の Web サービスを\n\
                         ブラウザで利用できます。TextSnap 自身は画像を送信しません — \n\
                         あなたがブラウザ上でアップロードする形になります。",
                    );
                    ui.separator();
                    for svc in WEB_SERVICES {
                        ui.horizontal(|ui| {
                            ui.label("・");
                            ui.hyperlink_to(svc.name, svc.url);
                        });
                        ui.indent(("svc", svc.name), |ui| {
                            ui.small(svc.note);
                        });
                        ui.add_space(4.0);
                    }
                    ui.separator();
                    ui.small(
                        "※これらは第三者サービスです。利用規約・プライバシーポリシー\n\
                         を各自でご確認の上ご利用ください。",
                    );
                    if ui.button("閉じる").clicked() {
                        self.show_web_services = false;
                    }
                });
            if !open {
                self.show_web_services = false;
            }
        }

        // ウィンドウを閉じる直前に設定を保存
        if ctx.input(|i| i.viewport().close_requested()) {
            self.persist_settings();
        }

        // -- bottom status / error --
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            if let Some(e) = &self.last_error {
                ui.colored_label(egui::Color32::from_rgb(220, 80, 80), e);
            } else {
                ui.label(&self.status);
            }
        });

        // -- left: image preview --
        egui::SidePanel::left("image_panel")
            .resizable(true)
            .default_width(420.0)
            .min_width(220.0)
            .show(ctx, |ui| {
                ui.heading("画像");
                if let Some(tex) = &self.texture {
                    let max = ui.available_size();
                    let size = fit_inside(tex.size_vec2(), max);
                    ui.add(egui::Image::new(tex).fit_to_exact_size(size));
                } else {
                    ui.add_space(20.0);
                    ui.label("画像をここにドラッグ＆ドロップ、または「画像を開く…」");
                }
            });

        // -- center: result lines (editable) --
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("OCR結果（行をクリックで編集 → 「辞書に保存」で次回から自動補正）");
            ui.separator();
            if self.lines.is_empty() {
                ui.label("（まだ認識結果がありません）");
            } else {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    let pending: Vec<usize> = (0..self.lines.len())
                        .filter(|&i| {
                            let l = &self.lines[i];
                            !l.original.is_empty() && l.original != l.edited
                        })
                        .collect();
                    for (idx, line) in self.lines.iter_mut().enumerate() {
                        let dirty = !line.original.is_empty() && line.original != line.edited;
                        ui.horizontal(|ui| {
                            ui.label(format!("{:>3}", idx + 1));
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut line.edited)
                                    .desired_width(f32::INFINITY),
                            );
                            if dirty {
                                resp.on_hover_text(format!("元: {}", line.original));
                            }
                        });
                        if dirty {
                            ui.indent(("orig", idx), |ui| {
                                ui.colored_label(
                                    egui::Color32::from_rgb(140, 140, 140),
                                    format!("元: {}", line.original),
                                );
                            });
                        }
                    }
                    if !pending.is_empty() {
                        ui.separator();
                        ui.label(format!(
                            "{} 行に未保存の修正があります。「辞書に保存」で蓄積されます。",
                            pending.len()
                        ));
                    }
                });
            }
        });
    }
}

/// サイドカー探索の既定ディレクトリ：`<gui exe同階層>/engines`。
fn default_engines_dir() -> PathBuf {
    let mut p = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
    p.pop();
    p.push("engines");
    p
}

/// 起動時に日本語フォントを egui に流し込む。
/// Windows標準フォントを優先順で探し、見つかった最初の一つを Proportional / Monospace
/// の先頭に挿入する（既定の Latin フォントはフォールバックとして温存）。
fn apply_jp_font(ctx: &egui::Context) {
    const CANDIDATES: &[&str] = &[
        r"C:\Windows\Fonts\YuGothR.ttc",
        r"C:\Windows\Fonts\meiryo.ttc",
        r"C:\Windows\Fonts\msgothic.ttc",
    ];
    let Some(bytes) = CANDIDATES.iter().find_map(|p| std::fs::read(p).ok()) else {
        return; // 全滅なら既定フォントのまま（豆腐表示になる旨はREADMEで案内）
    };
    let mut fonts = egui::FontDefinitions::default();
    fonts
        .font_data
        .insert("jp".to_owned(), egui::FontData::from_owned(bytes));
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .insert(0, "jp".to_owned());
    fonts
        .families
        .entry(egui::FontFamily::Monospace)
        .or_default()
        .insert(0, "jp".to_owned());
    ctx.set_fonts(fonts);
}

/// 元サイズ `src` を `bounds` に収めるよう、アスペクト比を保ったまま縮める。
fn fit_inside(src: egui::Vec2, bounds: egui::Vec2) -> egui::Vec2 {
    if src.x <= 0.0 || src.y <= 0.0 || bounds.x <= 0.0 || bounds.y <= 0.0 {
        return src;
    }
    let s = (bounds.x / src.x).min(bounds.y / src.y).min(1.0);
    egui::vec2(src.x * s, src.y * s)
}
