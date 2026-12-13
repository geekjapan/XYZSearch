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
| `get_feed` | RSS または Atom の URL を指定する。タイトル、リンク、公開日、更新日を返す。 |
| `get_sitemap` | XML サイトマップかサイトマップ索引の URL を指定する。子サイトマップは自動でたどらない。 |
| `get_site_graph` | ページから同じオリジンへの直接リンクを `from` と `to` で返す。 |
| `extract_tables`、`extract_lists`、`extract_schema` | HTML の表の行、リスト項目、有効な JSON-LD ブロックをそれぞれ文書順に返す。 |
| `extract_content`、`refresh_page`、`read_pdf` | `read_page` と同じ文字単位の `offset` と `max_chars` を使う。`refresh_page` はセッションの本文キャッシュを使わず再取得する。PDF は Poppler の `pdftotext` が必要で、OCR は行わない。 |
| `get_screenshot` | `url` の取得可否を確認し、[セルフホスト版 Firecrawl](deploy.md) の `/v2/scrape` に最終 URL を送る。`data[0].screenshot` はサービスの応答値。応答が 2 MB を超える場合はエラーになる。 |

フィード、サイトマップ、グラフ、表、リスト、JSON-LD では、例えば `{"url":"https://example.org/feed.xml","limit":5,"offset":0}` を渡す。`source` はリダイレクト後の取得元。`next_offset` に数値があれば次回の `offset` に使う。1回につき最大50件、24,000バイト、対象は先頭1,000件まで。各回に再取得するため更新で順序が変わる場合がある。

スクリーンショットには `FIRECRAWL_URL` と、必要に応じて `FIRECRAWL_API_KEY` を設定する。Firecrawl が独自にアドレスを解決し、ブラウザがページ内のリソースを読み込むため、Firecrawl 側でも内部ネットワークへの通信を制限する。

## ローカルでの検証

Poppler の `pdftotext` をインストールし、`cargo test --locked --lib mcp::media` を実行する。MCP クライアントからループバック上の模擬サイトを使って次の動作を検証する。

- 画像・動画・地図・サイト内検索の各カテゴリから、出典と検索エンジン名を確認しながら2件を1件ずつ読む。
- リダイレクト後の RSS の相対 URL、サイトマップ、HTML リストの出典とページ送りを確認する。
- 日本語 PDF を3文字ずつ読み、続きの位置と取得元を確認する。
- メタ情報に本文が混ざらないことと、候補サービスが未設定なら検索候補が空になることを確認する。
- スクリーンショットの試験では専用の子プロセスで `FIRECRAWL_URL` を模擬サーバーに設定し、リダイレクト先の URL と `formats` の送信、結果の画像 URL を確認する。`screenshot_worker` は親テストから自動実行される。

実際のブラウザによる撮影や外部検索サービスへの接続はこの試験の範囲外。
