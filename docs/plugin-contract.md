# TextSnap プラグイン / サイドカー契約

TextSnap には **2つの異なる契約** があります。目的が違うので混同しないでください。

| 契約 | 誰が呼ぶ側 | 誰が呼ばれる側 | 用途 |
|---|---|---|---|
| **1. TextSnap 内サイドカー契約** | `textsnap.exe` / `textsnap-gui.exe` | `textsnap-engine-*.exe` | TextSnap の OCR エンジンを差し替える |
| **2. マルチスクリーンショット プラグイン契約** | `multiscreenshot.exe` | `textsnap-ocr.exe` | 別ソフトから TextSnap を呼び出す |

以下、それぞれの詳細です。

---

## 1. TextSnap 内サイドカー契約

**目的**：TextSnap 本体（軽量）に対して、別の高精度な OCR エンジンをサイドカーとして追加する。DLL ではなく **独立 exe＋CLI/JSON 契約** で疎結合にする（クラッシュ隔離・言語独立・単純さのため）。

### 置き場所

```
<textsnap.exe の同階層>/engines/textsnap-engine-*.exe
```

`--engines-dir <path>` で別ディレクトリも指定可。TextSnap は起動時にこのディレクトリをスキャンし、`textsnap-engine-` プレフィックスの exe を候補として拾います。

### プロトコル

エンジン exe は次の 2 つの CLI モードを実装します：

#### `--describe`

自分の能力情報を JSON で標準出力に 1 行返します。exit 0。

```json
{
  "name": "onnx",
  "version": "0.1.0",
  "languages": ["ja", "en"],
  "vertical": false
}
```

- `name`：エンジンを一意識別する短い ID
- `version`：エンジン自身のバージョン
- `languages`：BCP-47 タグの配列
- `vertical`：縦書き対応可否（現状は情報のみ、TextSnap 側で参照）

#### `--input <path> --output <path> [--lang <bcp47>]`

`--input` の画像を認識し、結果を `--output` にJSON 書き込みます。

- 成功時：exit 0
- 失敗時：exit 非 0 ＋ stderr にエラーメッセージ

**出力 JSON スキーマ**（`textsnap_core::OcrResult` に等しい）：

```json
{
  "lines": [
    {
      "text": "認識テキスト",
      "bbox": { "x": 0, "y": 0, "w": 100, "h": 20 },
      "confidence": 0.95,
      "words": [
        { "x": 0, "y": 0, "w": 30, "h": 20 }
      ]
    }
  ]
}
```

- `text`：認識結果テキスト
- `bbox`：行のバウンディングボックス（画像座標）
- `confidence`：信頼度（0.0〜1.0、省略可）
- `words`：単語単位のbbox（省略可、後段の集約に使える）

### 発見の挙動

- `--describe` 失敗、JSON 不正、exit ≠ 0 の exe は **黙って除外**（壊れた 1 個で全体を止めないため）
- 明示 `--engine <name>` 指定が最優先。無ければ列挙順のサイドカー → 内包 `windows-ocr`

### 参照実装

- `crates/textsnap_engine_stub/`：決定論的なダミー実装。契約検証用
- `crates/textsnap_engine_onnx/`：DBNet + PP-OCRv4 rec の本実装

第三者が新エンジンを作る場合、**この 2 つのモード（`--describe` と `--input/--output`）と JSON スキーマだけ守れば** TextSnap から利用可能になります。言語・ランタイム・実装方式は自由です。

---

## 2. マルチスクリーンショット プラグイン契約

**目的**：スクリーンショット取得ソフト [multiscreenshot](https://github.com/matatabi072/multiscreenshot) の後段パイプラインに TextSnap を差し込む。契約はマルチスクリーンショット側が定めています。

このリポジトリの `crates/textsnap_msplugin/` が `textsnap-ocr.exe` を生成します。**上の TextSnap 内サイドカー契約とは別物**（プロトコルもプロセス寿命も違う）。

### 契約サマリ

| 項目 | 値 |
|---|---|
| プラグインid | `textsnap-ocr` |
| kind | `processor`（画像入 → データ出） |
| api_version | `0.1` |
| 通信 | stdin/stdout、JSON-RPC 2.0、Content-Length framing |
| メソッド | `initialize` / `process` / `shutdown` |
| 画像渡し | tempファイルパス（`input_path`） |
| 結果渡し | `outputs[{mime, text, label}, ...]` |

### 置き場所

```
<multiscreenshot.exe の同階層>/plugins/textsnap-ocr/
├── manifest.json
└── textsnap-ocr.exe
```

`manifest.json` は `textsnap-ocr.exe --manifest` の出力と同一です。

### プロトコル

Content-Length framing の JSON-RPC 2.0。詳細はマルチスクリーンショット側の[プラグイン仕様](https://github.com/matatabi072/multiscreenshot)を参照してください。TextSnap 側の実装は `crates/textsnap_msplugin/src/main.rs` にあります。

### config スキーマ

呼び出し側から次の設定を渡せます：

```json
{
  "lang": "ja",
  "dict": "path/to/dict.json",
  "postprocess": true
}
```

- `lang`：BCP-47 言語タグ
- `dict`：補正辞書 JSON のパス
- `postprocess`：CJK 空白詰めと辞書置換を適用するか（既定 true）

### 実装上の特徴

- 内部では Windows OCR API のみを使用（軽量・高速起動優先）
- ONNX パイプラインは呼ばない（呼び出しごとの起動オーバーヘッド回避のため）
- 高精度が必要な場合は TextSnap 単独 GUI/CLI の利用を推奨

---

## 参考：将来的な外部 API サイドカー

高精度な有料/従量課金の外部 OCR API（Azure Read、Google Vision 等）を使いたい場合は、**サイドカー契約 1 に沿った** `textsnap-engine-cloud` 相当を追加すれば統合できます。TextSnap 本体はこの場合もネットワーク非依存を維持し、通信はサイドカー内に閉じ込めます。

現状は必要が出るまで実装保留。代わりに GUI ツールバーの「高精度OCR…」ボタン、CLI の `--web-services` で外部 Web サービスを案内しています。
