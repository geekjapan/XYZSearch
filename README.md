# XYZSearch

AIエージェント向けの検索・本文抽出・巡回サーバー。[RustXNG v1.0.0](https://github.com/RustXNG/RustXNG/releases/tag/v1.0.0) を基に、Tantivyのローカル索引、メタ検索、MCPの一括調査、再開できる巡回ジョブを一つのバイナリで利用できます。

## Rust単体版

Rust 1.95、Cコンパイラを用意します。PDFのテキスト抽出には Poppler の pdftotext が必要です。

```bash
cargo build --locked --bins
export PATH="$PWD/target/debug:$PATH"
xyzsearch serve --bind 127.0.0.1 --port 8080
```

標準ビルドは軽量版です。自前の Tantivy 索引と MCP を含みます。SQLite、PostgreSQL、MySQL、MariaDB、MongoDB の検索エンジンを使う場合は `cargo build --locked --bins --features db-engines` を実行してください。

既存環境を更新する場合は [RustXNG v1.0.0 への移行手順](docs/rustxng-upgrade.md)で設定と索引の互換性を確認してください。

ブラウザで http://127.0.0.1:8080/ を開きます。初期索引は空です。公開URLを1行ずつ書いた seeds.txt から次のように索引を作れます。初回は作成後に検索サーバーを起動します。

```bash
rustxng-index crawl --seeds seeds.txt --out index-docs --max-pages 100 --max-depth 2 --sitemaps
rustxng-index search --index index-docs "Rust"
curl -G http://127.0.0.1:8080/api/v1/search --data-urlencode q=Rust -d mode=local
```

既定の `auto` は自前検索が0件、タイムアウト、障害のときに検索語を外部検索元へ送ります。検索語を端末内にとどめるには `--profile clean` を使います。明示した URL の取得と巡回は対象サイトにアクセスします。

| `mode` | 検索先 |
|---|---|
| `auto` | 自前を優先し、結果が得られないときに外部も検索 |
| `local` または `local_only` | 自前索引のみ |
| `external` または `external_only` | 外部のみ。明示的な `engines=local_index` や `engines=wikipedia_index` は優先 |
| `hybrid` | 自前と外部の結果を統合 |
| `local_first` | 自前の件数かスコアが設定した基準を下回った場合に外部も検索 |

自前の検索結果が1件でもあれば外部検索を避けたい場合は `auto` を使ってください。`local_first` の既定の基準は5件、スコア1.0です。管理者が `[search]` に `mode = "local_only"` を設定した場合、リクエストから外部検索へ切り替えることはできません。

### 日英ページの正規URLと既存索引

`rustxng-index crawl` は同じ canonical URL を宣言するページを言語ごとにまとめます。日本語版が英語版を canonical に指定していても、両方の本文と原文 URL を検索できます。同じ言語の別名 URL は1件にまとめます。

`rustxng-index stats --index index-docs` でスキーマを確認できます。旧 XYZSearch の v3 と v4 は引き続き読み書きできます。同じ v4 でもフィールド構成が異なります。`rustxng-index verify --index index-docs` で旧形式の警告を確認できます。過去に上書きされた翻訳を復元し、巡回をまたいで言語ごとに別名をまとめるには、両言語の起点を含む `seeds.txt` から新しい空のディレクトリに v4 索引を構築してください。

```sh
rustxng-index crawl --seeds seeds.txt --out index-docs-v4 --max-pages 100 --max-depth 2 --sitemaps
rustxng-index stats --index index-docs-v4
rustxng-index search --index index-docs-v4 "Python チュートリアル"
rustxng-index search --index index-docs-v4 "Python tutorial"
```

件数と日英の結果を確認後、サーバー設定の `[search]` に `local_index_path = "index-docs-v4"` を指定して再起動します。旧ディレクトリを残すと設定を戻して復旧できます。上限や深さは従来の収集範囲に合わせます。

[Python 公式ドキュメントの日英版を一括登録する手順](docs/python-docs.md)では、公開 HTML ZIP から既存の v4 索引へ追加し、日英の検索順位を確認できます。

[実資料を10万件まで増やす試験](docs/scale-trial.md) では、日英の検索品質、再巡回中の応答時間、世代の切り戻し、別ホストへの同期を確認できます。[測定結果](docs/scale-results.md) に Rust 単体版と Compose 版の比較を掲載しています。

## AIエージェントから利用できる機能

[RustScrapling の採用範囲と経路別の検証](docs/rustscrapling.md)に、既存機能との対応と追加サービスが必要な処理をまとめています。

同じツールを MCP と認証付き `POST /api/v1/tools/{name}` から呼び出せます。利用する機能に合わせて追加のワーカーを起動してください。

|目的|入口|追加の設定|
|---|---|---|
|[ブラウザの継続操作と取得前の操作](docs/browser.md)|browser_create、interact、browser_close、scrape_page の actions|capture と直接取得権限|
|[Firecrawl 互換 API](docs/v2.md)|8080 番の /v1/scrape、/v2/search、/v2/scrape、/v2/crawl など|Bearer トークン、対応するツールの権限|
|[読める資料と出典の確認](docs/source-resolution.md)|resolve_source|検索語はローカル検索、公開 URL は直接取得権限が必要|
|[サイト内の URL 探索](docs/map.md)|map_site|検索補完の既定はローカル索引|
|[LLM による構造化抽出](docs/extraction.md)|extract_llm|設定済みのモデルと検証ワーカー|
|[定期監視と変更通知](docs/monitor.md)|monitor_create、monitor_check、monitor_history、monitor_list、monitor_stop|自動実行には serve、通知には Webhook|
|[画像 PDF と Office 文書の解析](docs/documents.md)|parse_document|Linux、Python 3、PDF には Poppler、OCR には Tesseract|
|[出典付きブラウザ調査](docs/web-agent.md)|browser_agent|ブラウザ操作の権限。単純な項目取得はモデル不要|

Compose の 3002 番は同梱の Firecrawl です。8080 番では XYZSearch の権限制御、ジョブ、索引を使います。v2 の対応パラメーターと同期応答の違いは[互換範囲](docs/v2.md)を確認してください。

## RustXNG API と SDK

[HTTP 仕様](docs/openapi.yaml)は `/search`、`/scrape`、`/map`、`/crawl`、`/extract`、`/research` などの公式経路を扱います。[Python](sdk/python/README.md)、[TypeScript](sdk/typescript/README.md)、[Rust](src/client.rs) の各クライアントでは、上の起動例に合わせて接続先を `http://127.0.0.1:8080` に指定します。[エージェント向けの実行例](examples/agent/README.md)も用意しています。Firecrawl クライアントには [v2 互換 API](docs/v2.md) を使ってください。

## MCP

stdio 対応クライアントの設定例です。作業ディレクトリで索引とジョブの保存先が変わるため、複数のクライアントから使う場合は絶対パスを指定してください。

```json
{
  "mcpServers": {
    "xyzsearch": {
      "command": "xyzsearch",
      "args": ["mcp", "--tools", "full"],
      "env": {"XYZ_ALLOW_FETCH": "1", "XYZ_ALLOW_INDEX": "1"}
    }
  }
}
```

- `get_capabilities` で利用可能なツールを確認します。既定は essential です。full、search、crawler、research、custom を選べます。custom では XYZ_CUSTOM_TOOLS にカンマ区切りで指定します。
- `search` から `read_page`、`scrape_page` と進むか、`search_and_read` で上位の本文を一度に取得します。検索結果以外のURLからの取得とジョブ実行には XYZ_ALLOW_FETCH=1 が必要です。
- [主張の検証と比較](docs/comparison.md)には `search_and_verify` と `search_and_compare` を使います。出典、矛盾、判断を保留した項目を Markdown と JSON で確認できます。
- [引用と再確認](docs/evidence.md)には `search_and_read` の `format: "evidence"` を使い、同じ接続の `get_evidence` に引用 ID を渡します。
- `search_and_extract` は JSON-LD、表、定義リストのフィールドを object スキーマの properties で絞ります。任意のJSON Schemaを検証する機能は未実装です。
- `research` は `query` を受け取り、`depth=2` で追加検索と根拠の抽出を行います。`depth=3` で関連ページも巡回する場合は直接取得権限が必要です。ローカル限定の構成では関連ページの取得を省略します。
- `deep_research` はLLM未設定時に根拠資料を返します。LLMを設定した場合、検索語や取得した本文が設定先に送られることがあります。レポートの引用番号を検証し、取得済みの URL から出典一覧を生成します。番号の欠落・範囲外などでレポートを採用できないときは根拠資料を返します。引用先が主張を裏付けるかどうかは確認してください。
- 直近30日の出典付きレポートには `research_recent` に `{"question":"Rustの最近のリリース","mode":"auto","output":"report"}` を渡します。日付不明の結果は除外します。`mode=local` は設定済みのLLMも呼び出さず、根拠資料を返します。SNSを指定して反響や記事数を比較するには、別途 [research_sources と compare_sources](docs/recent.md) を使います。
- [取得、索引、リンク探索の制限](docs/crawl-policy.md)に、robots.txt を確認できない場合の保留、抜粋の制限、再収集時の削除、ホストごとの待機時間をまとめています。
- `crawl_site` の入力例は `{"url":"https://example.org/","max_depth":2,"max_pages":25,"index":true}` です。同一オリジン内で最大100ページ、深さ5まで巡回します。複数URLの個別取得には `batch_scrape` を使います。索引書き込みは XYZ_ALLOW_INDEX=1 と index=true の両方が必要です。
- `get_job_status` と `get_job_results` に job_id を渡し、cursor=0 から1件ずつ取得します。キャンセルは `cancel_job`、再開は `resume_job` です。stdio終了時に中断されたジョブも同じ保存先とIDで再開できます。
- 巡回ジョブでは `processed` が処理した URL 数、`errors` が失敗数です。成功分を取得本文の SHA-256 で照合し、`unique_bodies` と `duplicates` に分けます。`indexed` は登録件数です。重複ページも上限に含め、リンクをたどります。同じジョブ内で登録済みの本文は通常は再登録せず、索引の削除や抜粋制限が必要な場合は反映します。`page.requested_url` は要求した URL、`page.url` は取得先、重複時の `page.duplicate_of` は最初の要求 URL です。照合履歴は再開後も保持します。更新前に開始したジョブには過去の照合履歴がないため、全体を比較する場合は新しいジョブで再収集してください。
- ジョブは XYZ_JOB_DIR（既定 .xyz-jobs）に保存されます。同じ管理者トークンや保存先を共有すると互いのジョブを読めます。チームで使う場合は下記のエージェント別トークンを設定し、保存先へのアクセスを制限してください。

[Docker ComposeとFirecrawlの導入手順](docs/deploy.md)に Streamable HTTP と任意の Ollama 設定があります。実装中の項目は [GitHub Issues](https://github.com/geekjapan/XYZSearch/issues) を参照してください。

既存の Tailscale 接続先を維持したまま Azure の XYZSearch を使うには、[段階的な切り替えと復旧手順](docs/azure-cutover.md)を参照してください。[日英1,012件の実機試験](docs/azure-bilingual-results.md)では、検索順位、旧機との取得速度、障害時の転送先を確認できます。

## ローカル検証

Rust、Python 3.11 以上、Poppler、curl、bzip2 を用意し、`bash tools/verify-local.sh` を実行します。PyYAML があると OpenAPI の整合性とクライアント生成も検査します。[追加試験の実行方法](docs/rustxng-upgrade.md#追加の回帰試験)に DB 連携、ブラウザ、10 万件の索引の指定方法をまとめています。

Issueの受入条件をローカルで検証し、確認した変更を main に直接マージします。GitHub PR と GitHub CI は使用しません。

## License

AGPL-3.0-or-later. Based on [RustXNG/RustXNG v1.0.0 at aa38231](https://github.com/RustXNG/RustXNG/tree/aa38231ac8e99802a2b95e944924859f55220530). See [NOTICE](NOTICE) and [LICENSE](LICENSE).

## テーマ管理と追加ツール

`/themes` で複数のテーマを管理できます。設定ファイルの `[mcp]` に `auth_token` を設定し、画面で同じ値を入力します。Composeでは XYZ_MCP_TOKEN を使用します。登録にはトークンが必要です。実行には XYZ_ALLOW_FETCH=1 と XYZ_ALLOW_INDEX=1 も設定します。再巡回間隔が正の場合、サーバーは毎分、実行期限が来たテーマを確認します。

テーマ巡回では、タイトルまたは本文にキーワードがあるページを登録します。起点と関連ページから同一サイトのリンクと、リンク文字列またはパスにキーワードを含む外部リンクをたどります。除外ドメインとホストごとの上限を設定できます。`crawl_theme` と `search_theme` は登録したテーマ名を受け取ります。1回の実行上限は100件で、大規模な索引作成には rustxng-index を使用します。[テーマ巡回の探索と終了条件](docs/theme-discovery.md) と [Rust・MDN の日英資料と計測](docs/manuals.md) を参照してください。

- [CSS・XPathによる表の抽出とJSON Schema検証](docs/extraction.md)
- [メディア・サイトマップ・フィード・類似検索](docs/media.md)
- [最近の話題と情報源の比較](docs/recent.md)

テーマ画面の疎通確認は `python3 tools/test_themes.py target/debug/xyzsearch`、合成文書10万件に対するローカル検索の負荷試験は `cargo test --locked --test integration local_search_100k -- --ignored --nocapture` で実行します。

## エージェントごとのアクセス制御

HTTP MCP で個別の接続先を作るには、以下の形式で設定ファイルに記載し、`xyzsearch serve --config settings.private.toml` で起動します。トークンは別々のランダムな値に置き換え、設定ファイルは所有者だけが読めるようにしてください。

```toml
[mcp]
http = true
auth_token = "replace-with-admin-secret"

[[mcp.agents]]
name = "researcher"
token = "replace-with-researcher-secret"
tools = ["search", "read_page", "search_and_read", "deep_research"]
fetch = false
index = false
```

管理者は `/mcp`、この例の利用者は `/agents/researcher/mcp` に各自の Bearer トークンで接続します。全体のプロファイルで有効なツールから、指定したものと get_capabilities が使えます。fetch と index はサーバー側の許可も必要です。ジョブは名前ごとに分かれます。名前を再利用すると旧ジョブも読めるため、別人には別の名前を割り当ててください。list_jobs で直近50件を確認できます。共有テーマの巡回は管理者が開始します。専用テーマでは [候補の確認と更新権限の設定](docs/theme-sources.md) に従い、指定したエージェントに巡回を許可できます。

MCP と `/api/v1/tools/{name}` は、設定したエージェントごとに検索応答のキャッシュを分けます。各エージェントは `cache.max_bytes` を上限とするメモリを使います。サーバーの共有キャッシュに Redis を指定していても、エージェントの応答は Redis に保存しません。本文と既読 URL の履歴は MCP セッション単位です。

チーム内で共有するものは検索索引、通常の Web 検索とそのキャッシュです。個別の権限で操作するクライアントには MCP と `/api/v1/tools/{name}` を使ってください。エージェントを1人以上設定すると、従来の取得・巡回・調査 API、検索時の `include_raw_content=true`、統計とメトリクスには管理者の Bearer トークンが必要になります。Firecrawl には別途アクセス制限を設けてください。

管理者は `/admin` で索引の鮮度、巡回の状況、検索経路とツール別の利用量を確認できます。サーバー内の履歴は最大 168 時間分をメモリに保持します。[運用状況の確認](docs/dashboard.md)に期間と分母、入口の転送記録の取り込み方を記載しています。

管理者は `GET /api/v1/admin/stats` に管理者の Bearer トークンを付けると、`agents` に各エージェント、`shared` に通常の Web と管理者の集計を取得できます。検索回数・エンジンへの要求数とエラー数・キャッシュ統計は起動後の値です。ジョブ数は保存先のチェックポイントを数えます。管理者トークンを設定するまでこの API は無効です。

- [索引・テーマ・ジョブのバックアップと復元](docs/recovery.md)
- [保存許可のある資料を WARC からオフラインで再解析する管理 CLI](docs/warc.md)

- [ローカル検索結果の再順位付け](docs/ranking.md)
- [Ollama と Qdrant による意味検索](docs/vectors.md)
- エージェント分離のテストは `python3 tools/test_access.py target/debug/xyzsearch` です。

## REST・CLI からのツール実行

サーバーに `mcp.auth_token` またはエージェント別のトークンを設定した上で、同じツールを HTTP POST と CLI から実行できます。CLI は起動中のサーバーに接続します。以下の例はポート8080を指定して起動した場合です。

```sh
export XYZ_SERVER_URL=http://127.0.0.1:8080
read -rs XYZ_MCP_TOKEN
export XYZ_MCP_TOKEN
xyzsearch call get_capabilities
xyzsearch call search '{"query":"情報検索","mode":"local"}'
curl "$XYZ_SERVER_URL/api/v1/tools/search" \
  -H "Authorization: Bearer $XYZ_MCP_TOKEN" -H 'Content-Type: application/json' \
  -d '{"query":"情報検索","mode":"local"}'
```

リクエストごとに新しいセッションを使います。過去の検索結果を引き継ぐにはMCP接続を維持するか、一括ツールを使用します。非同期ジョブは同じトークンで取得できます。

[利用シナリオ別の試験結果と再実行手順](docs/scenarios.md)に、日英検索、ブラウザ操作、v2、文書解析、実モデルの回答と引用の確認方法をまとめています。

一連の検証は `tools/verify-local.sh` から実行できます。追加オプションは負荷試験の `LOAD_TEST=1`、抽出ワーカーの依存を導入したPythonの `EXTRACT_PYTHON`、Compose v2の `COMPOSE_BIN` です。

ブラウザ試験を含めるには Playwright for Python と Chromium をインストールした環境の Python を `BROWSER_PYTHON` に指定します。`tools/test_browser.py` は実際の検索画面とテーマ保存を操作し、ローカルの模擬 Firecrawl エンドポイントで Chromium が生成した本文を検証します。復元試験には curl と bzip2 が必要です。

[軽量版と Compose 版を同じ10万文書で検証する手順](docs/acceptance.md)
