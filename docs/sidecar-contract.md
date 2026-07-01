# TextSnap サイドカー契約

TextSnap は OCR エンジンをサイドカー方式で差し替えられる設計です。**独立 exe＋CLI/JSON 契約**で疎結合にすることで、クラッシュ隔離・言語独立・単純さを両立しています（DLL 方式は使いません）。

第三者が別の OCR エンジン（Tesseract、Cloud API 経由、独自モデル等）を追加したい場合、以下の契約に従った exe を用意すれば TextSnap から利用できます。

## 置き場所

```
<textsnap.exe の同階層>/engines/textsnap-engine-*.exe
```

`--engines-dir <path>` で別ディレクトリも指定可。TextSnap は起動時にこのディレクトリをスキャンし、`textsnap-engine-` プレフィックスの exe を候補として拾います。

## プロトコル

エンジン exe は次の 2 つの CLI モードを実装します：

### `--describe`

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
- `vertical`：縦書き対応可否（情報として渡す）

### `--input <path> --output <path> [--lang <bcp47>]`

`--input` の画像を認識し、結果を `--output` に JSON 書き込みます。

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
- `words`：単語単位の bbox（省略可、後段の集約に使える）

## 発見の挙動

- `--describe` 失敗、JSON 不正、exit ≠ 0 の exe は **黙って除外**（壊れた 1 個で全体を止めないため）
- 明示 `--engine <name>` 指定が最優先。無ければ列挙順のサイドカー → 内包 `windows-ocr`

## 参照実装

- `crates/textsnap_engine_stub/`：決定論的なダミー実装。契約検証用
- `crates/textsnap_engine_onnx/`：DBNet + PP-OCRv4 rec の本実装

第三者が新エンジンを作る場合、**上の 2 つのモード（`--describe` と `--input/--output`）と JSON スキーマだけ守れば** TextSnap から利用可能になります。言語・ランタイム・実装方式は自由です。

## 将来的な外部 API サイドカー

高精度な有料/従量課金の外部 OCR API（Azure Read、Google Vision 等）を使いたい場合は、上記契約に沿ったサイドカー exe を追加すれば統合できます。TextSnap 本体は依然としてネットワーク非依存を維持し、通信はサイドカー内に閉じ込められます。

現状は必要が出るまで実装保留。代わりに GUI ツールバーの「高精度OCR…」ボタン、CLI の `--web-services` で外部 Web サービスを案内しています。
