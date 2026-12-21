# XYZSearch と Firecrawl の起動

Docker Compose v2.39.4 と BuildKit を使う。Firecrawl API は公式の v2.11.162 イメージをダイジェストで固定し、Playwright と NuQ PostgreSQL は対応するコミットからビルドする。検索・巡回に外部 API キーは不要。

```sh
docker compose config -q
docker compose up -d --build
docker compose logs -f xyzsearch firecrawl
```

- 検索画面は http://127.0.0.1:8080/ 、Streamable HTTP の MCP は http://127.0.0.1:8080/mcp で利用する。
- Firecrawl の API は http://127.0.0.1:3002/v2/ 以下で使える。検索先を XYZSearch の `local_index` に固定し、結果がない場合は Firecrawl 標準の DuckDuckGo 検索に移る。検索語を外部に送らずに検索するには XYZSearch の `mode=local` を使う。
- [撮影用サービス](media.md)は同じ Playwright イメージをベースにビルドする。
- 初期索引は空。Tantivy の索引とジョブは `xyz-data`、Firecrawl の NuQ PostgreSQL は `nuq-data` に保存する。

```sh
docker compose cp seeds.txt xyzsearch:/data/seeds.txt
docker compose exec -T xyzsearch rustxng-index crawl --seeds /data/seeds.txt --out /data/index-docs --max-pages 100 --max-depth 2 --sitemaps
docker compose restart xyzsearch
curl -G http://127.0.0.1:8080/search --data-urlencode q=Rust -d mode=local -d format=json
curl http://127.0.0.1:3002/v2/search -H 'Content-Type: application/json' -d '{"query":"Rust","limit":5}'
```

上記の巡回前に起点 URL を 1 行ずつ記入した `seeds.txt` を用意する。同じ索引への書き込みを同時に実行しない。

## アクセス範囲

個人が管理するホストでの利用を想定する。ポートはループバック限定。既定では Firecrawl と Web API に認証がなく、MCP の公開 URL 直接取得と索引登録は無効。共有前に認証付きリバースプロキシと送信先の制限を設ける。MCP に Bearer 認証を設定するには、`.env` に `XYZ_MCP_TOKEN` を設定してコンテナを再作成する。権限はサーバー単位で `XYZ_ALLOW_FETCH=1`、`XYZ_ALLOW_INDEX=1` に変更できる。NuQ 用には初回起動前に `NUQ_PASSWORD` を設定できる。

## Firecrawl サーバーを起動せずに描画する

同梱の Playwright をベースにした `capture` へ直接接続できる。試験用の独立したプロジェクトで、空きポートと専用のデータ領域を使う。既定の 8080 番を使う場合は、既存環境との競合を先に確認する。

```sh
export XYZ_MCP_TOKEN="$(openssl rand -hex 32)"
export XYZ_ALLOW_FETCH=1 XYZ_RENDER=auto
export XYZ_RENDER_URL=http://capture:3000 FIRECRAWL_URL=
export SEARXNG_BASE_URL=http://127.0.0.1:8080
docker compose -p xyztrial up -d --build --no-deps capture xyzsearch
```

`XYZ_RENDER_URL` は内部サービスのベース URL。設定すると描画は `/session/scrape` を使い、Firecrawl の鍵を送らない。描画先と API の双方を同じ版に更新する。描画後の URL の変更、HTTP エラー、サイズ超過は拒否する。描画失敗時は従来どおり静的 HTML を返す場合がある。描画の成否は本文や DOM で確認する。

[Azure の Compose 設定](../deploy/cutover/azure.yaml)では、自動描画で検査済みの初回 HTML をブラウザーに渡せる。専用の16 MiB のメモリ領域を検索側に読み書き可能、描画側に読み取り専用でマウントする。対象はリダイレクトを経ていない HTTPS の200応答のうち、本文が512 KiB 以下で変換を要しない UTF-8 で、Cookie や追加のポリシー指定がない場合に限る。クエリ、フラグメント、条件付き取得、手動のブラウザー操作には適用しない。描画側は参照の有効期間を15秒とし、同じ URL の最初のメイン文書だけに使用する。同じ URL の再読み込みでは、新しく検査した文書の本文と HTTP ステータスを採用する。再読み込みの完了を確認できない場合は描画を失敗として扱う。受け渡せない場合は通常の検査付きナビゲーションを行う。終了時にファイルを削除する。プロセスが強制終了した場合、30秒を超えたファイルは次回の対象描画で回収する。

`FIRECRAWL_URL` を明示的に空にすると `search_firecrawl` の接続先もなくなる。未設定なら従来どおり `http://firecrawl:3002` を使う。自分自身の XYZSearch API を描画先に指定しない。通常の検索の外部フォールバックは独立した設定で、索引に限定するには `mode=local` を指定する。

## ブラウザ描画

`XYZ_RENDER=auto` は、[取得済みの本文と公開記事データ](automatic-render.md)で内容を確認できないスクリプト付き HTML を描画する。`XYZ_RENDER_URL` が未設定の場合、描画先は Firecrawl の `/v2/scrape` となり、対象ページを再取得する。`off` は描画を無効化する。描画が必要と分かっているパスを指定すると、静的本文の先行ダウンロードを省ける。

```sh
XYZ_RENDER_PREFIXES=https://quotes.toscrape.com/js/ docker compose up -d xyzsearch
```

`XYZ_RENDER_PREFIXES` はクエリやフラグメントを含まない絶対 URL のカンマ区切り。同一オリジンでパスが一致するか、その配下のページに適用する。`XYZ_RENDER=always` はすべての対象 HTML に適用する。直接描画の前に robots.txt と転送先を確認し、HEAD で HTML と判定する。条件付き取得や言語指定がある場合、HEAD 非対応の場合などは通常の取得経路を使う。Compose の設定では描画障害時に静的 HTML を返す。

Rust 単体版でこの連携を使うには、設定ファイルの `[search]` に `page_renderer_command = ["python3", "/絶対パス/deploy/render.py"]` と `page_renderer_fallback = "static"` を指定し、`FIRECRAWL_URL` を設定する。Firecrawl は対象 URL を独自に解決し、リダイレクトやブラウザ内の通信を処理する。信頼できるインスタンスを使い、内部ネットワークへのアクセスを送信側でも遮断する。

既存のセルフホスト版を使う場合は、コンテナから到達できるベース URL を渡す。認証が必要なら `FIRECRAWL_API_KEY` も指定する。

```sh
FIRECRAWL_URL=https://firecrawl.example.org docker compose up -d --build xyzsearch
```

この方法は XYZSearch のみを起動する。撮影には別途 `capture` を起動するか、撮影対応の既存 Firecrawl を使う場合は `XYZ_SCREENSHOT_URL=` を明示的に空に設定する。既存 Firecrawl 側の検索先は別途、管理ネットワーク内で到達できる XYZSearch のベース URL を `SEARXNG_ENDPOINT` に、`local_index` を `SEARXNG_ENGINES` に設定する。

## エージェントから Firecrawl の検索を指定する

`search_firecrawl` は full または search プロファイルで使える。設定済みの `FIRECRAWL_URL` の `/v2/search` に検索語を送る。必要なら `FIRECRAWL_API_KEY` を設定する。明示的にこのツールを選んだときだけ使うため、通常の `search` の自前検索や外部フォールバックには影響しない。Compose 付属の Firecrawl は XYZSearch の `local_index` に問い合わせ、結果が空か問い合わせに失敗すると DuckDuckGo を試す。外部に検索語を送らない運用では、XYZSearch の search または 8080 番の /v2/search で mode=local を指定する。

```sh
xyzsearch call search_firecrawl '{"query":"Python チュートリアル","limit":5}'
xyzsearch call search_firecrawl '{"query":"Python tutorial","lang":"en","country":"GB"}'
xyzsearch call search_firecrawl '{"query":"Rust","auto_locale":false}'
```

既定では、かなを含む語または漢字2文字以上を含む日英の検索語に `ja` と `JP`、漢字やかなを含まず英字2文字以上の語に `en` と `US` を補う。記号だけの語や「A本」など判定できない語は補完しない。この簡易判定は中国語などを誤判定する場合がある。明示した2文字の言語・国コードを優先し、`auto_locale=false` の場合は指定した項目だけを送る。出力の `lang` と `country` には実際の指定値が入り、未指定なら空文字になる。

## ローカル AI

```sh
docker compose --profile ai up -d ollama qdrant
docker compose exec ollama ollama pull qwen3:4b
docker compose exec ollama ollama pull bge-m3
XYZ_LLM_MODEL=qwen3:4b XYZ_EMBED_MODEL=bge-m3 XYZ_QDRANT_URL=http://qdrant:6333 docker compose --profile ai up -d
```

`XYZ_LLM_MODEL` は調査レポート生成、`XYZ_EMBED_MODEL` は埋め込みを使う再ランキングを有効にする。既定の接続先は `http://ollama:11434/v1`。外部に変更する場合は `XYZ_LLM_URL` と `XYZ_LLM_KEY` を設定する。埋め込み側は認証不要のエンドポイント用。XYZ_QDRANT_URL を設定すると、新規のMCP索引登録時にベクトルを同期し、semantic_search で検索できます。
