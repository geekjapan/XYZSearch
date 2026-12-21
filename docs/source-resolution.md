# 読める資料と出典を確認する

`resolve_source` は、検索語ならローカル索引で候補を探し、公開 URL なら指定した資料だけを読みます。MCP と認証付き `POST /api/v1/tools/resolve_source` で同じ引数を使います。`search`、`research`、`crawler`、`full` プロファイルで提供し、`custom` ではツール名を明示します。

## 候補を探す

```json
{"input":"site:example.org 統計資料","limit":5}
```

検索には `search` 権限が必要です。既定の検索モードが外部検索でも、この操作は `local` 固定です。エンジンや埋め込みサービスに検索語を送りません。`scope=url_only` と `alternatives` の URL を受け取った時点では、候補の本文も現在の公開状態も未確認です。候補がなければ `scope=unavailable` になります。

## 選んだ資料だけを読む

```json
{"input":"https://example.org/report","max_chars":4000}
```

`XYZ_ALLOW_FETCH=1` が必要です。制限付きエージェントには `resolve_source` と `fetch=true` を許可します。同じセッションの検索結果にある URL でもこの条件は変わりません。`limit` は候補数またはフィードの項目数で 1〜10、既定は 5 です。`max_chars` は本文の上限で 1〜20,000、既定は 4,000 です。`truncated=true` は省略があります。

提供元が案内する資料は `alternatives` の `url` と `kind` で確認できます。`markdown`、`rss`、`atom`、`json_feed`、PDF などの `distribution` を区別します。リンクの宣言は提供者、内容、同等性の保証にはなりません。別の資料を確認するときは、確認したい URL を一つ選びます。

```json
{"input":"https://example.org/report","alternative_url":"https://example.org/published/report.md"}
```

この呼び出しは `alternative_url` を新規に検証します。元の `input` への要求やそこへ戻る転送は行いません。URL の形式、公開先、DNS、robots.txt、転送先、応答の制限を確認します。認証情報を含む URL は使用できません。引用には取得した資料の `source_url` を使います。

## 結果を読む

| `scope` | 確認できた範囲 |
| --- | --- |
| `url_only` | ローカル検索結果や資料一覧が示した URL |
| `metadata` | フィードの表題、参照先、公開・更新日時など。記事本文は未取得 |
| `body` | 指定した資料の読み取れた本文 |
| `alternative` | 別途選んだ公開資料の本文。元の資料との同等性は未確認 |
| `unavailable` | 該当する候補がない、権限がない、または取得・解析に失敗 |

`discovery_url` は入力した資料の URL、`source_url` は実際の転送先、`source_kind` は受信した形式です。検索語だけの結果は両 URL が `null` です。`checked_at` は操作の確認時刻、`retrieved_at` は資料の取得時刻です。時刻は RFC 3339 で、未取得の資料には取得時刻を付けません。フィードの `entries[].url` は参照先です。項目の公開日時、フィードを取得した日時、記事本文の取得日時を区別してください。

`restrictions` は `noindex`、`nofollow`、`nosnippet`、`max-snippet:N` の組み合わせです。`noindex` の資料は明示した参照に限り、本文・検証用ヘッダー・抽出結果をキャッシュに残しません。索引、埋め込み、ジョブの本文やダイジェスト、監視の再訪対象からも除外します。`nofollow` は候補の展開を止め、`nosnippet` は索引の抜粋を制限します。詳しくは[巡回方針](crawl-policy.md)を参照してください。

失敗時は `error_kind` と `reason` を確認します。`fetch_required` は直接取得権限、`search_required` は検索権限が必要です。`robots`、`challenge`、`login_required`、`access_denied`、`rate_limited` などで取得を停止します。429 や 503 の待機指定はホストの次回要求に反映し、秒数を読み取れた場合は `retry_after_seconds` を返します。今回の資料を自動再送しません。

`suggestions` には、提供元が認めた配布資料、公開フィード、利用権限のあるエクスポート、独立した一次資料などの確認方法を示します。ページや索引に記載された候補の URL は `alternatives` で区別します。制限画面からリンクや本文を採取せず、他のサービスへの問い合わせやエクスポートの読み込みも自動では行いません。

## 既存ツールとの使い分け

- [map_site](map.md) は起点ページを読むときに提供元が案内する別資料を `alternatives` として返します。通常の巡回先 `urls` と分けます。スクレイプと巡回の結果では従来の `feeds` も使えます。
- `get_feed` の `data` はフィードの項目です。`source` と `source_url` は取得したフィードで、リンク先は読みません。
- `read_page` は本文の続きや関連箇所を読みます。直接取得時は要求した `url` と、実際の `source_url`、`source_kind`、`scope`、`retrieved_at`、`restrictions` を確認できます。フィードの説明を引用するときは、出典をフィードと明示します。

結果分類は RustScrapling の[取得結果と対処方法の区別](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-cli/src/sources_common.rs#L441-L548)、資料の発見は同版の[代替リンクの読み取り](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-fetch/src/ssr.rs#L104-L141)を参考にしています。処理と試験データは XYZSearch の既存機能を使って独自に実装しました。

## ローカルで再現する

```sh
cargo test --test source_resolution -- --nocapture
cargo test --test redirect_policy revalidation_retains_nofollow
cargo test --test source_resolution rendered_noindex_is_not_cached -- --ignored
```

最後の試験には同梱のページ描画ワーカーと Firefox が必要です。模擬サイトをループバックに固定し、外部検索が既定の設定から認証付き REST 経由で MCP ツールを実行します。実サービスや有料 API は使用しません。

修正後、デバッグビルドで独立した模擬環境を 20 回起動し、各回に各条件を 1 回実行しました。所要時間はツール内部の `elapsed_ms` で、ミリ秒未満は切り捨てています。本文要求数は robots.txt を除き、HTTP 転送を含めています。

| 条件 | 本文要求の合計 | 所要時間 p95 | 実行後の索引件数 |
| --- | ---: | ---: | ---: |
| 通常 | 20 | 1 ms | 1 |
| noindex | 20 | 2 ms | 1 |
| nofollow | 20 | 2 ms | 1 |
| nosnippet | 20 | 1 ms | 1 |
| robots 拒否 | 0 | 1 ms 未満 | 1 |
| 確認画面 | 20 | 2 ms | 1 |
| 要ログイン | 20 | 1 ms | 1 |
| 404 で代替資料なし | 20 | 1 ms | 1 |
| 429、Retry-After が 0 秒 | 20 | 1 ms | 1 |
| 別資料を選択、配布先まで 1 回転送 | 40 | 1 ms | 1 |

各回の初期索引は 1 件です。修正前に 429 で発生した 2 回目の要求は 0 件、別資料の選択時に元ページへ送った要求と元 URL への誤帰属も 0 件でした。別試験では既存の登録 1 件を追加し、`noindex` の再取得後に元の 1 件だけが残ること、ベクトル処理は登録の削除だけを依頼すること、保存済み本文とダイジェストがともに 0 件であることを確認します。
