# 取得、索引、リンク探索の制限

`rustxng-index` は `rustxng-index`、直接取得、REST、MCP、テーマ巡回は `rustxng` の規則を使います。対象を公開 HTTP(S) に限定し、オリジンごとに `/robots.txt` を確認します。該当するグループがないときは `*` を使います。パスとクエリに最も長く一致する規則を選び、同じ長さなら `Allow` を優先します。

## 本文を取得する前の判定

| robots.txt の応答 | 本文の扱い |
| --- | --- |
| 規則を取得できた場合 | 許可された URL だけを要求します。転送先も送信前に確認します。 |
| 404、410 などの 4xx。429 と本人確認の要求は除きます | robots.txt による追加制限はありません。本文側のアクセス拒否は引き続き有効です。 |
| 通信失敗、429、5xx、不完全な応答、500 KiB 超過、本人確認の要求 | 規則を確認できないため本文を要求しません。後の巡回で再確認します。 |

HTTP 200 でも、規則の代わりに HTML、ログイン画面や本人確認の要求が返った場合は、取得不能として扱います。`cf-mitigated: challenge` を受け取った場合も同様です。次の巡回では規則を再確認します。空の本文や通常の規則は、応答の種類が HTML と指定されていても受け付けます。

規則を保存できる期間は最長 1 時間です。`max-age` が短ければその期限を使い、`no-store`、`private`、`no-cache`、`max-age=0` の応答は再利用しません。キャッシュ済みの本文や転送後の抽出結果にも有効な規則が必要です。

`/crawl` の起点以降は同一オリジンに限定します。`include_paths` と `exclude_paths` は発見したリンクと各転送先のパスとクエリに適用し、除外を優先します。テーマ巡回では起点と次に訪れるホストにテーマの除外ドメインを適用します。

## 取得した文書の扱い

HTML の `meta[name=robots]`、対象の製品名を指定した meta、各 `X-Robots-Tag` を組み合わせ、制限の強い指定を使います。PDF では応答ヘッダーを使います。直接取得が許可された文書は索引への登録可否と別に読めます。

| 指定 | 効果 |
| --- | --- |
| `noindex` | 登録せず、再収集で以前の登録を削除します。転送によって URL が変わった場合は元の登録も削除します。 |
| `nofollow` | リンクと meta refresh による次ページの自動探索を止めます。 |
| `none` | `noindex` と `nofollow` の両方を適用します。 |
| リンクの `rel=nofollow`、`ugc`、`sponsored` | そのリンクを自動探索から外します。 |
| `nosnippet`、`max-snippet:0` | 検索対象に残し、ローカル検索、テーマ検索、ベクトル検索の抜粋を空にします。 |
| `max-snippet:N` | 抜粋を最大 N 文字に制限します。複数の指定があれば最小値を使います。 |

抜粋制限の対象は自前索引の検索結果の `snippet` と `/v2/search` の `description` です。タイトル、URL、明示した本文取得、外部検索エンジンから受け取った抜粋は対象外です。`data-nosnippet` による箇所別の除外、画像や動画のプレビュー制限は未対応です。以前の索引へ反映するには、対象 URL を `--skip-indexed` なしで再収集します。

CLI が条件付き取得の 304 で `noindex` を受けたら、そのまま登録を削除します。新しい抜粋上限を以前の抜粋が超える場合は、元の本文を保存していないため、通常の制限を確認して 1 回だけ本文を再取得します。再取得に失敗した場合やログイン画面・本人確認画面しか届かなかった場合は、古い抜粋が表示されないよう登録を取り下げます。先に 304 で制限が追加されていなければ、認証画面だけを理由に既存の記事を削除することはありません。

[明示した資料の参照](source-resolution.md)では毎回、取得先と制限を確認します。`noindex` を受け取ったら、304 で通知された場合も、本文と検証用のヘッダーをキャッシュから外します。巡回ジョブは結果の URL、日時、制限などの情報を残し、本文、表題、ダイジェストは保存しません。[監視](monitor.md)でも再訪を止めます。

## 待機と再試行

429 と 503 の `Retry-After` は秒数と HTTP 日付を解釈します。指定が上限を超える場合は指定を短縮せず、その回の要求を見送ります。本人確認を求められたページは再試行せず、その応答が指定した待機時間を同じホストへの次の要求にも適用します。

| 経路 | ホストごとの待機 |
| --- | --- |
| 直接取得、REST、MCP | `Crawl-delay` と `Retry-After` は各 6 秒まで待ちます。本文の再試行は有効な `Retry-After` がある場合に限り、転送を含めて最大 1 回です。 |
| CLI | `--delay-ms` と `Crawl-delay` の長い方を使います。`Crawl-delay` の待機上限は 30 秒、`Retry-After` は 300 秒です。再試行の上限は `--max-retries` で設定し、既定は 3 回です。 |

`resolve_source`、`get_feed`、監視の確認ではその場で本文を再送せず、次の要求に待機指定を反映します。

待機状態は各プロセス内で管理します。別プロセスや再起動後に引き継ぐ分散制御はありません。ブラウザーの適用範囲は[ブラウザ操作](browser.md)を参照してください。

## ローカルで確認する

模擬ホストに対する要求を数え、巡回直後と索引を開き直した後の検索結果を比較します。

```sh
cargo test --locked --test redirect_policy -- --nocapture
cargo test --locked --bin rustxng-index -- cli_ recrawl_obeys_snippet --nocapture
cargo test --locked --lib -- robots::tests mcp_checks_navigation
python3 -m unittest discover -s deploy -p test_bridge.py
python3 tools/test_browser_policy.py
```

Playwright と各ブラウザーが利用できる環境では、実際の描画とナビゲーションも検証できます。

```sh
NODE_PATH=tools/page-renderer/node_modules node --test deploy/capture/sessions.test.cjs
cargo test --locked --test rendered_pages -- --include-ignored
```
