# 配布前に日英10万文書で検証する

`tools/verify-local.sh` は Rust のテスト、MCP・CLI・REST の疎通、利用者分離、バックアップ復元を検証します。`LOAD_TEST=1` を設定するとプロセス内の HTTP ルーターでの負荷試験も実行します。以下はサーバーを実際に起動し、同じ索引に対する検索を HTTP 経由で検証する手順です。

## 共通の試験データ

リポジトリのルートから実行します。テスト専用の空ディレクトリに、日英各5万件の合成文書から作った Tantivy 索引を残します。新規ディレクトリはシステムの一時ディレクトリと同じファイルシステムに置きます。

```sh
export XYZ_BENCH_PARENT="$(mktemp -d)"
cargo test --locked --test integration local_search_100k -- --ignored --nocapture
export BENCH_ROOT="$(find "$XYZ_BENCH_PARENT" -mindepth 1 -maxdepth 1 -type d)"
```

同じ100件のクエリを1並列と5並列で送ります。各測定で検索プロセス内の検索器を作り直し、先頭の URL から復元した文書番号とホストが指定トピックと合うこと、検索モードが自前限定で外部への切り替えがないこと、95番目の応答時間が500 ms未満であることを検査します。外部検索、ページ取得、ブラウザ起動、ベクトル検索の所要時間は含みません。実際のサイトと同じリンク構造や本文長での負荷試験は別途必要です。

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

## 旧 Firecrawl と XYZSearch の HTTP 応答を比較する

`tools/compare_firecrawl.py` は2台へ同じ公開サンプルを送る。候補側には `tools/compare-seeds.txt` の10件を収集した試験索引、取得権限と[独立した描画サービス](deploy.md)が必要。旧機の検索は公開の例題を外部に送る場合がある。候補の検索には `mode=local` を付ける。

接続先は信頼するサーバーのルート URL を指定する。候補の鍵は `XYZ_MCP_TOKEN`、旧機の鍵が必要なときは `FIRECRAWL_API_KEY` を環境変数に設定する。SSH トンネルを使う場合も、候補の `SEARXNG_BASE_URL` と利用者から見える URL を一致させる。

```sh
python3 tools/test_compare_firecrawl.py
python3 tools/compare_firecrawl.py --baseline http://firecrawl:3002 \
  --candidate http://127.0.0.1:18080 > comparison.json
```

既定では匿名取得、認証付き取得、v1 取得、オプション付き取得、JS 描画、検索、Map を確認する。旧機が匿名で応答しても、候補には 401 を要求する。JS はスクリプト中の人名を除き、描画された著者要素と URL、HTTP 状態を検査する。旧機の Map は警告付き0件も記録対象とし、候補には有効なリンクを要求する。

`--jobs` を追加すると各サーバーで Crawl と Batch を各1回開始し、同じサーバーで完了まで照会する。ジョブが保存されるので実運用の要求を流用しない。応答で指定された URL には追従せず、照会 URL の不一致は不合格とする。時刻3項目の有無を `timing_fields` に記録し、処理完了の判定と分ける。

出力は判定と件数、応答時間などの JSON。鍵、本文、検索語、ジョブ ID は出力しない。いずれかのケースが失敗した場合も JSON を出して終了コード1を返す。各時間は1回の観測で、外部サイトの状態やキャッシュ、ポーリングの待ち時間も含む。

## Python SDK で取得結果を検証する

上記と同じ試験索引・取得権限・描画サービスを用意し、信頼できる XYZSearch に対して実施する。SDK の検索には XYZSearch 独自の `mode` を付けないため、索引が空だと公開の試験語が外部に送られる可能性がある。認証には環境変数 `XYZ_MCP_TOKEN` を使う。次の例では比較用に転送したポートを指定している。

```sh
python3 -m venv /tmp/xyz-sdk-check
/tmp/xyz-sdk-check/bin/python -m pip install firecrawl-py==4.63.0
/tmp/xyz-sdk-check/bin/python tools/check_firecrawl_sdk.py --candidate http://127.0.0.1:18080
```

v2 の取得メタデータ、描画後の本文、Map、検索、本文付き検索、v1 取得、非公開 URL に対する例外を SDK の返すオブジェクトで確認する。通常の回帰試験では SDK をインストールせず、同じ既定値を含むリクエストを `tools/test_v2.py` で検証する。

## 自前検索の改修前後を反復測定する

同じ10件の試験索引を持つ隔離した XYZSearch を2つ用意する。改修前の鍵は `XYZ_PREVIOUS_TOKEN`、候補の鍵は `XYZ_MCP_TOKEN` に設定する。旧 Firecrawl や本番には実行しない。

```sh
python3 tools/compare_local_search.py --previous http://127.0.0.1:18081 \
  --candidate http://127.0.0.1:18080
```

各サーバーに同時数1と5で100件ずつ、先に測る側を入れ替えながら5回実行する。日英の検索で期待言語の公式チュートリアルが上位2件に入ることと `fallbackUsed=false` を確認し、失敗したら停止する。全2,000件が成功すると各回の p95 とその中央値をミリ秒で出力する。
