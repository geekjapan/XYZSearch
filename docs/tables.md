# 表のセルとグラフの値を出典まで確認する

単一 MCP の `extract_tables` に公開 URL を渡す。通常は同じセッションの検索結果を使い、直接取得する場合は取得権限が必要。既存の [メディア抽出](media.md) と同じ接続で、`format` によって資料の読み方を選べる。

| format | data の 1 件 | index の意味 |
| --- | --- | --- |
| 省略、`rows` | 従来どおり表示文字列の配列 | 指定しない |
| `cells` | 表題、表番号、行番号、行見出し、列位置と型を含む 1 行 | 表番号 |
| `series` | 確認できたグラフの 1 点、または値不明の図 | 図の番号 |

`source` は転送後の URL。すべての番号は 0 始まりで、`index` を省くと対象を文書順に走査する。範囲内で該当する表や行がない場合は空配列を返す。要求ごとに同じ本文の DOM を 1 度使い、図の URL や画像を追加取得しない。Firecrawl 互換の `/v2/scrape`、Markdown の表、数式、JSON-LD のレコード、PDF・Office 抽出は従来の API を使う。

## 例

```json
{"url":"https://example.org/statistics","format":"cells","index":0,"offset":2,"limit":1}
```

この URL は入力例。[日英の固定資料](../src/mcp/media/statistics.html) を読むと、東京の売上のセルには次の情報がある。

```json
{"column":1,"rowspan":1,"colspan":1,"header":false,"headers":["2025","売上 (円)"],"raw":"1,250","kind":"number","value":1250.0,"unit":"円"}
```

- 結合セルは開始位置に一度だけ現れる。`rowspan` は行グループ末尾までに制限し、0 は末尾までと解釈する。多段の列見出しを上から `headers` に、現在行に及ぶ行見出しを `row_headers` に載せる。入れ子の表は個別の表として読む。
- `raw` は空白を整理した表示文字列。値の推定に使った数字の桁、先頭ゼロ、通貨記号、% は残す。表示の対象外の要素、入力欄やスクリプトを含めない。元 HTML の確認には `rawHtml` を使う。
- `kind` は `number`、実在する年月日 `date`（YYYY-MM-DD）、空欄やダッシュなどの `missing`、`text`。後二者の `value` は null。4.8% は 4.8 と単位 % の組で、換算しない。
- 識別子と既知の単位は、表示される列見出しとその行にかかる行見出しの両方で判定する。例えば行見出しが「商品コード」なら 123 は文字列、「売上 (円)」なら 1,234 は 1234 円になる。見出し同士やセルと単位が食い違う値、識別子、先頭ゼロ、曖昧な区切りや日付、脚注付きの値は文字列に残す。複数列にまたがる値や HTML の `headers` 属性で別の要素を参照する値は型を推定しない。

```json
{"url":"https://example.org/statistics","format":"series","limit":10}
```

SVG では `role="img"` または `data-chart` の付いた図で、`data-label` と `data-value` のある点に明示された系列 `data-series` を読む。軸、凡例、単位は同じ点またはその祖先にある `data-x-axis`、`data-y-axis`、`data-legend`、`data-unit` に限る。数値はラベルと同じ点から取得し、色や座標から復元しない。図中の `[data-value]` の文書順で `svg[0]/point[1]/@data-value` のように位置を示す。

Vega-Lite はインラインの `application/vnd.vegalite.v5+json` と v6 の単一系列または色で分けた系列を扱う。`encoding.x` と量的な `encoding.y` から `data.values` を直接たどれる場合に限り、元の JSON Pointer を `vega_lite[0]#/data/values/0/n` の形で示す。外部データ、変換、集約、任意の JavaScript、複数レイヤーは評価しない。図中の番号は形式ごとの順序、`chart_index` は対象形式を通算した番号。画像だけの `figure` とラベル付きの値を持たない SVG は `value: null`。表示される本文と同様に、図中の注記は取得先の主張として扱う。

## 上限と検証

詳細表示では表・図はそれぞれ 32 個まで。33 個以上なら `index` で先頭 32 個から選ぶ。1 表は 32 列、列見出し 8 段、明示行スパン 1,000 行まで。値は 2,048 バイト、見出しや軸ラベルは 256 バイト、埋め込み JSON は 128 KiB まで。範囲外の指定、重なったセル、処理できない大きさはエラーとする。既存の `limit` は 1〜50、`offset` は 0〜999。応答は 24,000 バイト以内で `next_offset` から続ける。`truncated` が真で続きがないときは 1,000 件の上限。

[参照した表](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-extract/src/tables.rs) と [グラフ](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-extract/src/charts.rs) のうち、既存の DOM と公開値の根拠が使える機能を XYZSearch 内で実装した。上流コードや依存を同梱していない。

```sh
cargo test --locked --lib mcp::media::
for fmt in legacy rows cells; do
  STATISTICS_FORMAT=$fmt cargo test --locked --release --lib \
    mcp::media::tables::tests::measure_statistics -- --exact --ignored --nocapture
done
```

## 2026年12月21日のローカル測定

実装 5cf24e7 で 1,000 行 6 列、112,787 バイトの日英 HTML を毎回解析し、末尾 10 行を JSON にした。共有 Linux ホストの同一 release テストバイナリを形式ごとに別プロセスで実行し、実行順を反転して 5 巡した。各回は初回を除き 25 回。表の時間は各回の中央値・p95 の中央値、メモリは全 5 回で最大のプロセス RSS。ネットワークとブラウザーを含まない。RSS を再測定する場合は Cargo が出力するテスト実行ファイルを直接 `/usr/bin/time -f '%M'` で囲む。

| 方式 | 中央値 ms | p95 ms | 最大 RSS KiB |
| --- | ---: | ---: | ---: |
| 変更前の行抽出をテスト内で再現 | 2.480 | 2.529 | 12,088 |
| 既定の行配列 | 3.540 | 3.602 | 12,512 |
| 型付きセル | 3.256 | 3.288 | 13,348 |

既定形式には非表示要素の検査と深さ制限で約 1 ms の追加時間があった。詳細形式は読み飛ばす行では見出しと列配置だけを更新する。初回実装の中央値 11.234 ms から 3.256 ms に短縮した。表示可能な固定資料を 50 行ずつ比較し、全 20 ページで従来の JSON とバイト単位で一致した。非表示の字句や入力値は返さない。

実際の MCP 接続で、空欄と通貨、先頭ゼロ、閏日、結合セル、多段見出し、2 軸 SVG の 2 点とインラインデータの 1 点を固定資料と照合した。画像からの数値推定、座標・集約結果からの数値生成、誤った数値は 0 件。脚注 `18<sup>2</sup>` を 182 としてしまう初期実装を修正し、同じ例を回帰試験に含めた。
