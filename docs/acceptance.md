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

## 自前検索と Firecrawl の比較試験を再現する

この試験では外部サイトにアクセスし、公開の検索語10問を Firecrawl に送信します。専用の空インデックスと、信頼できる Firecrawl v2 インスタンスを使います。標準の検索経路は変更しません。軽量版で実行する例です。FIRECRAWL_URL は実際のベース URL を設定してください。認証が必要なら FIRECRAWL_API_KEY をサーバー側と試験クライアント側に設定します。

```sh
cargo build --locked --release --no-default-features --bin xyzsearch --bin rustxng-index
export PATH="$(realpath "${CARGO_TARGET_DIR:-target}/release"):$PATH"
export XYZ_SERVER_URL=http://127.0.0.1:18481
export FIRECRAWL_URL="${FIRECRAWL_URL:-http://127.0.0.1:3002}"
export XYZ_TOOLS=full XYZ_ALLOW_FETCH=1
export XYZ_RENDER=auto XYZ_RENDER_PREFIXES=https://quotes.toscrape.com/js/
export XYZ_MCP_TOKEN="$(openssl rand -hex 32)"
export XYZ_JOB_DIR="$(mktemp -d)"
export XYZ_SCREENSHOT_URL=http://127.0.0.1:3100
rustxng-index crawl --seeds tools/compare-seeds.txt --out "$XYZ_JOB_DIR/index" --max-depth 0 --max-pages 10
(
  umask 077
  cat > "$XYZ_JOB_DIR/check.toml" <<TOML
[mcp]
auth_token = "$XYZ_MCP_TOKEN"
[search]
local_index_path = "$XYZ_JOB_DIR/index"
page_renderer_command = ["python3", "$PWD/deploy/render.py"]
page_renderer_fallback = "static"
TOML
)
xyzsearch serve --bind 127.0.0.1 --port 18481 --config "$XYZ_JOB_DIR/check.toml" &
pid=$!
curl -fsS --retry 10 --retry-connrefused "$XYZ_SERVER_URL/healthz"
python3 tools/check_firecrawl.py "$XYZ_JOB_DIR/results.jsonl" --capture
kill "$pid"
unlink "$XYZ_JOB_DIR/check.toml"
unset XYZ_MCP_TOKEN
```

[撮影サービス](media.md)を起動していない場合は `--capture` を省略します。撮影試験は専用サービスの JPEG データ URL を前提に、バイト列と寸法を記録します。出力先は毎回新しいファイル名を指定します。

- 事前収集した10ページを検索し、日英の Python チュートリアルが外部通信なしで両方見つかることを確認します。順位はホストとパスの一致またはその配下で判定します。
- 書籍一覧と JS ページで XYZSearch と Firecrawl 直接取得を各3回試し、指定した3冊または3人が本文に含まれるかどうかを測ります。前者は Markdown の上限を20,000文字に設定し、後者はキャッシュの有効期間を0に指定します。
- 書籍サイトの巡回で3 URL、2種類の本文、重複先を照合します。索引への書き込みは行いません。
- `search_firecrawl` で日英各5問を実行します。同一の語について地域指定の有無を交互に切り替え、結果数、参照先の順位、言語・地域と応答時間を記録します。順位は検索元、時刻、キャッシュの影響を受けるため、固定の合否基準には使いません。

外部サイトが変化した場合は、失敗した行と取得元を確認してください。継続的な回帰検証には固定 HTML と模擬 API を利用する `tools/verify-local.sh` を使います。
