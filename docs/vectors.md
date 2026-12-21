# MCP で意味とキーワードからページを検索する

Rust 単体の既定のキーワード検索は追加サービスを必要としない。v4 に登録済みの URL を対象にする場合は [CPU とローカルファイルを使う手順](vectors-local.md) を参照する。

## 明示的に Qdrant と埋め込みサーバーを使う

外部検索エンジンを全て無効にした構成、`search.mode = "local_only"`、または `XYZ_VECTOR_SCOPE` などのオフライン設定がある場合、巡回先から Qdrant や埋め込み先へデータを送信しない。`semantic_search` で `mode: "local"` を指定したときも、その問い合わせを送信しない。オフラインのベクトル世代が未設定ならキーワード検索と理由を返す。以下はこれらの制限を使わずに外部接続先を明示的に許可した環境での手順。

[Compose の起動手順](deploy.md)に従って環境を用意する。次の設定では、MCP クライアントから公開 URL を取得して索引に登録できる。信頼できるクライアントだけにアクセスを許可する。

```sh
export XYZ_ALLOW_FETCH=1 XYZ_ALLOW_INDEX=1 XYZ_TOOLS=full
export XYZ_QDRANT_URL=http://qdrant:6333
export XYZ_LLM_URL=http://ollama:11434/v1
export XYZ_EMBED_MODEL=nomic-embed-text
docker compose --profile ai up -d ollama qdrant
docker compose exec ollama ollama pull "$XYZ_EMBED_MODEL"
docker compose --profile ai up -d --build xyzsearch
```

1. MCP の `crawl_site` に `{"url":"https://www.rust-lang.org/","max_pages":5,"index":true}` を渡す。
2. 返された `job_id` を `get_job_status` に渡し、登録件数 `indexed` と `message` を確認する。ベクトルの同期に失敗しても Tantivy の登録件数には含まれる。
3. `semantic_search` に `{"query":"memory safety","limit":5}` を渡す。`limit` は 1 ～ 10 件で、既定は 5 件。

Tantivy のキーワード検索と Qdrant のコサイン類似度検索から各 40 件まで取得する。各順位を 1 位から数え、URL ごとに `1 / (60 + 順位)` の合計を `score` として降順に並べる。Tantivy に残っている URL だけを返す。Qdrant が未設定の場合や埋め込み取得・検索に失敗した場合は、キーワード検索の結果と `warning` を返す。

## 送信先と再登録

`XYZ_QDRANT_URL` が空ならベクトルの同期を行わない。有効にすると、埋め込み用の `XYZ_LLM_URL/embeddings` にタイトルの先頭 200 文字と本文の先頭 500 文字、検索時には検索語を送る。認証不要の信頼できる接続先を指定する。Qdrant には抜粋と URL、埋め込みを保存する。

同じ URL を再巡回すると登録内容を更新する。既存の索引や CLI で登録したページは自動で移行しない。モデル名ごとに別のコレクションを使うため、モデル変更後も `index: true` を付けて MCP で再巡回する。旧コレクションのデータは残る。
