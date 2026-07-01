# TextSnap

**ローカル実行型・軽量・オフラインで動く日本語 OCR ツール**

Windows OCR API を基本エンジンとし、必要に応じて ONNX の日本語特化モデル（PP-OCRv4）を追加できます。**単一 exe・レジストリ不使用・インターネット通信ゼロ**が基本方針です。

## 特徴

- **完全オフライン**：既定構成ではネットワーク送信ゼロ。画像はローカルでのみ処理
- **超軽量**：本体 CLI は 1MB 未満、GUI でも 3.5MB
- **高精度オプション**：ONNX パック（別配布）を追加すると DBNet 検出 + Japan 特化 rec で精度向上
- **縦書き対応**：単一列の縦書き日本語を自動判定・回転して認識
- **統合モード**：Windows OCR と ONNX を並走させて重複除去（カバレッジ最大化）
- **補正辞書**：GUI で誤認識を修正して保存 → 次回から自動補正
- **マルチスクリーンショット連携**：`multiscreenshot` プラグインとして組み込める

## 構成

```
[軽量版] （基本配布）                    [ONNX パック] （高精度オプション・別配布）
├── textsnap.exe          CLI            ├── textsnap-engine-onnx.exe   高精度エンジン
├── textsnap-gui.exe      GUI            ├── onnxruntime.dll             ONNX Runtime
├── textsnap-ocr.exe      マルチスクショ ├── det.onnx                    DBNet 検出モデル
│                          プラグイン     ├── rec.onnx                    Japan 認識モデル
└── plugins/                              └── dict.txt                    日本語文字辞書
    └── textsnap-ocr/
        └── manifest.json
```

**軽量版だけでも動きます**（Windows OCR API のみ）。より高い精度が欲しい場合に ONNX パックを engines/ に展開してください。

## インストール

### 軽量版のみ（推奨開始点）
1. [Releases](https://github.com/matatabi072/textsnap/releases) から `textsnap-lite-x.y.z-x64.zip` をダウンロード
2. 任意のフォルダに展開
3. `textsnap-gui.exe` を起動（GUI）または `textsnap.exe <画像>` （CLI）

### ONNX パック追加（高精度化）
1. [Releases](https://github.com/matatabi072/textsnap/releases) から `textsnap-onnx-pack-x.y.z-x64.zip` をダウンロード
2. 展開して `engines/` フォルダごと軽量版と同じ場所に配置
3. GUI ツールバーの「統合モード」チェックが有効になれば OK

### 前提
- Windows 10/11 x64
- **日本語 OCR 言語パック**（Windows OCR API 用）
  - 設定 → アプリ → オプション機能 → 「日本語 OCR」を追加

## 使い方

### GUI

```
textsnap-gui.exe
```

1. **画像を開く…** ボタンまたは画像をドラッグ&ドロップ
2. 自動で OCR 実行 → 行ごとに編集可能テキストが表示
3. 誤認識を修正して **辞書に保存** → 次回から自動補正
4. **統合モード** チェックで Windows OCR ＋ ONNX の両方を活用

**高精度が必要な場合**：ツールバー右端の「高精度OCR…」から外部 Web サービスへの案内が開きます。TextSnap 自身は通信しません。

### CLI

```
# 単純実行（Windows OCR API）
textsnap image.png

# 高精度モード（ONNX パックが必要）
textsnap --engine onnx image.png

# 統合モード（Win OCR ＋ ONNX の合成）
textsnap --merge --engine onnx image.png

# JSON 形式で bbox 付き出力
textsnap --json image.png

# 補正辞書を使う
textsnap --dict my_dict.json image.png

# 利用可能なエンジン一覧
textsnap --list-engines

# 高精度が必要な場合の外部 Web サービス案内
textsnap --web-services
```

### 補正辞書 JSON フォーマット

```json
{
  "replacements": [
    { "from": "HelIo", "to": "Hello" },
    { "from": "POC", "to": "PoC" }
  ]
}
```

## 制限事項（正直な範囲）

| 用途 | 対応度 |
|---|---|
| 印刷活字（文書、スクリーンショット、PDF） | ✅ 実用 |
| 半角英数字の典型誤読（POC→PoC 等）補正 | ✅ 良好 |
| 写真中のパッケージロゴ・英字 | ⭕ 部分的 |
| 写真中の小さい日本語 | △ 断片 |
| 縦書き（単一列） | ⭕ 実用 |
| 縦書き（漫画セリフ等の多列吹き出し） | △ 部分的 |
| 手書きメモ | ❌ 対応外 |
| 極端な傾き・歪みのある写真 | ❌ 弱い |

より高い精度が必要な場合、GUI の「高精度OCR…」ボタン、または CLI の `--web-services` で外部 Web サービスへの案内が表示されます。

## マルチスクリーンショット連携

TextSnap は [multiscreenshot](https://github.com/matatabi072/multiscreenshot) の processor プラグインとして動作します。`textsnap-ocr.exe` を `multiscreenshot/plugins/textsnap-ocr/` に配置し、`multiscreenshot.exe --plugins` で認識されれば連携完了です。詳細は [docs/plugin-contract.md](docs/plugin-contract.md) を参照。

## ビルド（開発者向け）

```
# 前提: Rust 1.75+、Windows x64（MSVCまたは GNU toolchain）
cargo build --release

# 出力: target/release/textsnap.exe / textsnap-gui.exe / textsnap-ocr.exe /
#       textsnap-engine-onnx.exe / textsnap-engine-stub.exe
```

## クレジット

- **Windows OCR API**：Windows 10/11 に標準搭載
- **ONNX Runtime**：Microsoft、MIT License
- **PaddleOCR / RapidOCR モデル**：Apache License 2.0
  - `det.onnx`：ch_PP-OCRv4_det_infer（[HuggingFace SWHL/RapidOCR](https://huggingface.co/SWHL/RapidOCR)）
  - `rec.onnx`：japan_PP-OCRv4_rec_mobile（[ModelScope RapidAI/RapidOCR](https://www.modelscope.cn/models/RapidAI/RapidOCR)）
  - `dict.txt`：japan_dict（同上）
- **egui / eframe**：Emil Ernerfeldt、MIT License

## ライセンス

MIT License. [LICENSE](LICENSE) を参照してください。
