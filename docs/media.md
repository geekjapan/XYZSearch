# MCP でページの内容を調べる

`XYZ_TOOLS=full` で MCP サーバーを起動する。通常は同じセッションで `search` が返した URL を指定する。公開 URL を直接指定する場合だけ `XYZ_ALLOW_FETCH=1` を設定する。

| ツール | 入力と結果 |
| --- | --- |
| `search_images`、`search_videos` | `query` を画像・動画のカテゴリで検索する。結果の `url` と `engines` から出典を確認できる。続きは `next_offset` を `offset` に指定する。 |
| `search_site` | `query` と対象のドメイン一覧 `include_domains` を渡す。 |
| `get_metadata` | `url` を渡すと、本文を除いたタイトルや説明などを返す。 |
| `search_maps` | 地名などを `query` に渡す。`map` カテゴリを使う。外部検索を許可する場合は地図検索エンジンを有効にする。 |
| `search_suggest` | `query` と任意の `locale`、`limit`（最大10）。設定済みの補完サービスに入力を送る。最初に候補を返したサービス名を `source` に記す。 |
| `find_similar` | `url` のタイトルの語で検索し、元の URL を除く。外部検索を避けるには `mode` を `local` にする。検索結果から元ページを除く前の順位でページを区切る。 |
| `get_feed` | RSS 1.0・2.0、Atom、JSON Feed の URL を指定する。タイトル、リンク、公開日、更新日、取得できた項目 ID と言語を返す。期間指定と重複の整理には[公開フィードの調査](public-feeds.md)を使う。 |
| `get_sitemap` | XML サイトマップかサイトマップ索引の URL を指定する。子サイトマップは自動でたどらない。 |
| `get_site_graph` | ページから同じオリジンへの直接リンクを `from` と `to` で返す。 |
| `extract_tables`、`extract_lists`、`extract_schema` | HTML の表の行、リスト項目、有効な JSON-LD ブロックをそれぞれ文書順に返す。表は[型付きセルとグラフの出典](tables.md)も選べる。 |
| `extract_content`、`refresh_page`、`read_pdf` | `read_page` と同じ文字単位の `offset` と `max_chars` を使う。`refresh_page` はセッションの本文キャッシュを使わず再取得する。PDF は Poppler の `pdftotext` が必要で、OCR は行わない。 |
| `get_screenshot` | `url` の最終 URL を確認し、`data[0].screenshot` に撮影結果を返す。Compose 標準の出力は 1280 × 800 の JPEG データ URL。応答全体の上限は 2 MB。 |

YouTube の動画リンクは `social.kind` が `video`、`social.evidence` が `url_only` になる。通常の検索は動画や字幕の内容を確認しない。既知の動画の情報や編集権限がある字幕を調べるときは、[YouTube の照会手順](recent.md#youtube-videos) に従い、`research_sources` で `sources` と `lookup` を指定する。

フィード、サイトマップ、グラフ、表、リスト、JSON-LD では、例えば `{"url":"https://example.org/feed.xml","limit":5,"offset":0}` を渡す。`source` はリダイレクト後の取得元。`next_offset` に数値があれば次回の `offset` に使う。1回につき最大50件、24,000バイト、対象は先頭1,000件まで。各回に再取得するため更新で順序が変わる場合がある。

Compose では `capture` サービスが Firecrawl の Playwright 実装を拡張し、撮影ごとに新しいブラウザーコンテキストを使用する。取得元のページが外部リソースを読み込むため、運用時に内部ネットワークへの送信を制限する。

Rust 単体版の撮影には `XYZ_SCREENSHOT_URL` に互換サービスのベース URL を指定する。未設定または空の場合は `FIRECRAWL_URL` と任意の `FIRECRAWL_API_KEY` を使う。この場合は撮影形式に対応する Firecrawl が必要。専用の撮影サービスには Firecrawl の認証情報を送らない。

既存の Firecrawl が撮影非対応の場合、Compose では `docker compose up -d --build capture xyzsearch` で撮影サービスを併用できる。軽量版から同じホストで利用する場合は、次のコマンドで撮影サービスだけをループバックに公開してから、XYZSearch を起動する。

```sh
docker compose build capture
docker compose run -d --no-deps --name xyzsearch-capture-local -p 127.0.0.1:3100:3000 capture
export XYZ_SCREENSHOT_URL=http://127.0.0.1:3100
xyzsearch serve
```

撮影には同一 MCP セッション内の検索結果、または直接取得の権限が必要。HTTP の成功応答に画像がない場合は `XYZ_SCREENSHOT_URL` の設定を確認する。接続失敗時はサービスの起動と接続先を確認する。JPEG または PNG をデコードし、成功時のみ `data[0]` に `screenshot`、`width`、`height` を返す。画像 URL が返るサービスでは、公開 URL の検査を経て画像本体を取得する。応答とダウンロードはそれぞれ2 MB、幅と高さは各8192ピクセル、デコード時のメモリ上限設定は64 MiB。破損・上限超過時は小さな画像で再試行する。

## ローカルでの検証

Poppler の `pdftotext` をインストールし、`cargo test --locked --lib mcp::media` を実行する。MCP クライアントからループバック上の模擬サイトを使って次の動作を検証する。

- 画像・動画・地図・サイト内検索の各カテゴリから、出典と検索エンジン名を確認しながら2件を1件ずつ読む。
- リダイレクト後の RSS の相対 URL、サイトマップ、HTML リストの出典とページ送りを確認する。
- 日本語 PDF を3文字ずつ読み、続きの位置と取得元を確認する。
- メタ情報に本文が混ざらないことと、候補サービスが未設定なら検索候補が空になることを確認する。
- スクリーンショットの試験では専用の子プロセスで `XYZ_SCREENSHOT_URL` を模擬サーバーに設定し、リダイレクト先の URL と `formats` の送信、認証情報が送られないこと、結果の画像 URL を確認する。`screenshot_worker` は親テストから自動実行される。

実際のブラウザによる撮影や外部検索サービスへの接続はこの試験の範囲外。
