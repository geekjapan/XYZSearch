# 配布前に日英10万文書で検証する

`tools/verify-local.sh` は Rust のテスト、MCP・CLI・REST の疎通、利用者分離、バックアップ復元を検証します。`LOAD_TEST=1` を設定するとプロセス内の HTTP ルーターでの負荷試験も実行します。以下はサーバーを実際に起動し、同じ索引に対する検索を HTTP 経由で検証する手順です。

## 共通の試験データ

リポジトリのルートから実行します。テスト専用の空ディレクトリに、日英各5万件の合成文書から作った Tantivy 索引を残します。新規ディレクトリはシステムの一時ディレクトリと同じファイルシステムに置きます。

```sh
export XYZ_BENCH_PARENT="$(mktemp -d)"
cargo test --locked --test integration local_search_100k -- --ignored --nocapture
export BENCH_ROOT="$(find "$XYZ_BENCH_PARENT" -mindepth 1 -maxdepth 1 -type d)"
```

100件のクエリを5並列で送り、先頭の結果が指定トピックと試験用ドメインに該当すること、外部への切り替えが発生しないこと、95番目の応答時間が500 ms未満であることを確認します。外部検索、ページ取得、ブラウザ起動、ベクトル検索の所要時間は含みません。実際のサイトと同じリンク構造や本文長での負荷試験は別途必要です。

## 軽量版

```sh
cargo build --locked --no-default-features --bins
binary="$(realpath "${CARGO_TARGET_DIR:-target}/debug/xyzsearch")"
(cd "$BENCH_ROOT" && exec "$binary" serve --profile clean --port 18080) &
server_pid=$!
curl -fsS --retry 10 --retry-connrefused http://127.0.0.1:18080/healthz
python3 tools/test_stack.py --port 18080
kill "$server_pid"
```

## Compose 版

空の専用プロジェクトを使い、既存のデータと同じボリュームにはコピーしないでください。ポート8080と3002を使用します。検証中は管理者が公開 URL を指定して取得できる設定です。

```sh
export COMPOSE_PROJECT_NAME="xyzcheck-$(date +%s)"
export XYZ_MCP_TOKEN="$(openssl rand -hex 32)"
export XYZ_ALLOW_FETCH=1 XYZ_TOOLS=full XYZ_EXTRACTOR_URL=http://extractor:8090
docker compose --profile extraction build
docker compose --profile extraction create
docker compose cp "$BENCH_ROOT/index-docs" xyzsearch:/data/index-docs
docker compose run --rm --no-deps --user 0 --cap-add CHOWN --entrypoint chown xyzsearch -R 10001 /data/index-docs
docker compose --profile extraction up -d
docker compose logs --tail 15 xyzsearch firecrawl
```

XYZSearch と Firecrawl の API が起動したら次を実行します。`--firecrawl` は、自己ホストした Firecrawl から試験用索引を検索し、XYZSearch から `https://quotes.toscrape.com/js/` を取得します。Playwright による撮影も検証し、さらに「rustlang.org」を両サービスで外部検索します。`--extract` は同じ公開ページからローカルワーカーで著者名を抽出します。外部アクセスなしで検索性能だけを測る場合は両オプションを省略します。

```sh
python3 tools/test_stack.py --firecrawl --extract
docker compose exec -T xyzsearch xyzsearch call search '{"query":"検索 topic2","mode":"local"}'
```

追加でベクトル検索とレポート生成を確認する場合は同じプロジェクトで以下を実行します。この試験は公開ページを1件追加します。LLM による文面は毎回異なる可能性があります。正しい出典番号が返らない場合はレポートを公開せず、試験は失敗とします。

```sh
docker compose --profile ai up -d ollama qdrant
docker compose exec -T ollama ollama pull all-minilm
docker compose exec -T ollama ollama pull qwen2.5:1.5b
export XYZ_ALLOW_INDEX=1 XYZ_EMBED_MODEL=all-minilm XYZ_QDRANT_URL=http://qdrant:6333
export XYZ_LLM_MODEL=qwen2.5:1.5b
docker compose --profile ai --profile extraction up -d
python3 tools/test_stack.py --vectors --report
```

終了後はプロジェクト名と使用中のボリュームを確認してから、テスト専用の環境だけを破棄します。

```sh
docker compose --profile extraction ps
docker compose --profile ai --profile extraction down --volumes
unset XYZ_ALLOW_INDEX XYZ_EMBED_MODEL XYZ_QDRANT_URL XYZ_LLM_MODEL
unset COMPOSE_PROJECT_NAME XYZ_MCP_TOKEN XYZ_ALLOW_FETCH XYZ_TOOLS XYZ_EXTRACTOR_URL
```
