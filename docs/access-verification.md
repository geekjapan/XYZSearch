# MCP で取得範囲と出典を検証する

2026年12月21日に、検索限定と取得許可付きの2種類のアカウントで同じ入力を確認しました。**実際に外部の本文を取得したのは公開サンプル `https://example.com/` のみです。** Reddit、X、YouTube の実サービスへの検索、投稿照会、コメント、字幕、利用者のエクスポートは未確認です。3社への実 API 照会と課金は0件です。

## 再現手順

通常の試験はネットワークをループバックに限定します。リポジトリ直下で実行します。

```sh
cargo test --locked --lib mcp::recent::policy_tests::access::source_routes_share_a_session -- --exact --nocapture
cargo build --locked --bin rustxng
python3 tools/test_agent.py "${CARGO_TARGET_DIR:-target}/debug/rustxng"
```

[描画ヘルパーと Firefox](../tools/page-renderer/README.md) を導入した環境では、次の試験も実行できます。

```sh
cargo test --locked --lib mcp::recent::policy_tests::access::rendered_routes_share_a_session -- --ignored --exact --nocapture
```

### 公開サンプルの確認

外部への取得が許可された環境でのみ、次のコマンドで固定のサンプルを確認します。認証情報、設定ファイル、課金先の設定を引き継がない一時環境から、実行用バイナリの stdio MCP に `resolve_source` を1回ずつ送ります。確認画面などで読めない場合、分類を表示して停止します。

```sh
python3 tools/test_agent.py "${CARGO_TARGET_DIR:-target}/debug/rustxng" --public-sample
```

| 権限 | 結果 | MCP の読取り回数 | 所要時間 |
| --- | --- | ---: | ---: |
| 検索限定 | `fetch_required`、本文・取得元なし | 1 | 1 ms |
| 取得許可付き | `body`、発見 URL・取得元ともにサンプルと一致 | 1 | 92 ms |

公開サンプルの数値は各1回の観測です。公開サーバー側の HTTP リクエスト数は測定していません。別途、認証情報を空にした同じバイナリで `research_sources` を呼び、各社とも `missing_credentials`、照会0件、収集時間0 ms を確認しました。

## 模擬環境の測定方法

[試験コード](../src/mcp/recent/policy_tests/access.rs) は、HTTP で使う名前付きアカウントの権限制御を通して MCP サーバーを作り、プロセス内の MCP 接続をアカウントごとに1つ維持します。3社、検索、資料の取得、巡回で接続を使い分けません。検索限定でも一般の検索は許可し、直接取得・公式 API・索引更新は許可しません。取得許可付きではこの3つも許可し、字幕用の認証情報は設定しません。

- 検索エンジン、公式 API、配布ファイル、対象ページはすべて試験用のローカル HTTP サーバーです。検索語、ID、本文、認証値は合成データです。API のホスト、パス、照会数、認証ヘッダー、結果の出典、個別投稿の ID を照合します。
- 各操作で想定した宛先以外へのアクセス、拒否本文や認証値の応答への混入、拒否ページの索引登録は0件でした。ログに URL、検索語、本文、鍵、ジョブ ID を出さず、権限・経路・判定・照会数・時間を記録します。
- 以下の照会数は、各操作でローカルサーバーが受けたリクエスト数です。`robots.txt` の確認は別に数えます。静的な42経路を各権限で20回、毎回新しいプロセスと索引で実行しました。時間は各経路について20回のうち小さい方から19番目の値（p95、単位 ms）です。MCP 呼び出しから照合までを測り、巡回はジョブ完了の確認と索引の再読込みを含みます。外部サービスの応答速度は推定できません。

### 検索・公式 API・エクスポート

各セルは **判定 / 照会数 / p95（ms）** です。一般検索とローカル検索は各社の投稿か動画を1件ずつ、計3件発見しました。サイト、コミュニティ、アカウント、チャンネルへのリンク計6件は対象外です。ドメイン指定は `include_domains` で絞り、サイトごとに対象1件を確認しました。

| 操作 | 検索限定 | 取得許可付き |
| --- | --- | --- |
| 権限確認 | metadata / 0 / 1.20 | metadata / 0 / 0.73 |
| ローカル検索 | url_only / 0 / 4.44 | url_only / 0 / 2.79 |
| 一般検索 | url_only / 1 / 3.94 | url_only / 1 / 3.07 |
| Reddit ドメイン指定 | url_only / 1 / 2.27 | url_only / 1 / 2.07 |
| Reddit 投稿 URL | access_denied / 0 / 0.69 | provider_body / 1 / 10.98 |
| Reddit 既知 ID | access_denied / 0 / 0.56 | provider_body / 1 / 11.23 |
| Reddit API 検索 | access_denied / 0 / 0.57 | provider_body / 1 / 10.62 |
| Reddit エクスポート | fetch_required / 0 / 0.50 | alternative / 1 / 2.56 |
| X ドメイン指定 | url_only / 1 / 2.13 | url_only / 1 / 2.47 |
| X 投稿 URL | access_denied / 0 / 0.59 | provider_body / 1 / 10.79 |
| X 既知 ID | access_denied / 0 / 0.58 | provider_body / 1 / 11.49 |
| X API 検索 | access_denied / 0 / 0.61 | provider_body / 1 / 11.37 |
| X エクスポート | fetch_required / 0 / 0.48 | alternative / 1 / 1.60 |
| YouTube ドメイン指定 | url_only / 1 / 2.13 | url_only / 1 / 2.51 |
| YouTube 動画 URL | access_denied / 0 / 0.60 | provider_metadata / 1 / 11.64 |
| YouTube 既知 ID | access_denied / 0 / 0.54 | provider_metadata / 1 / 11.38 |
| YouTube API 検索 | access_denied / 0 / 0.56 | provider_metadata / 1 / 11.59 |
| YouTube エクスポート | fetch_required / 0 / 0.49 | alternative / 1 / 1.73 |
| Reddit 認証失敗 | access_denied / 0 / 0.56 | authentication_failed / 1 / 10.87 |
| X 429 | access_denied / 0 / 0.55 | rate_limited / 1 / 11.54 |
| YouTube 削除済み | access_denied / 0 / 0.53 | deleted / 1 / 12.06 |
| YouTube 字幕 | access_denied / 0 / 0.54 | missing_credentials / 0 / 10.05 |

投稿 URL と既知 ID は `research_sources.lookup`、API 検索は `research_sources.query` で各社を明示しました。Reddit の例は本文のある投稿です。YouTube は映像や字幕の内容を確認できません。

エクスポートの試験では、公開を許可した配布物に相当する JSON を [`resolve_source`](source-resolution.md) の `alternative_url` に指定し、元投稿を読まずにファイルだけを取得しました。元投稿 URL は `discovery_url`、取得したファイルは `source_url` で区別します。原本との同一性、各社固有のアーカイブ形式や非公開ファイルは未検証です。最初の配布物で `robots.txt` を1回確認し、同一配布元の残りの資料と静的ページにはその規則を適用しました。

### 読取りと巡回

1行ごとに `resolve_source` で指定 URL を読み、次に独立した `crawl_site` ジョブで索引更新を試みました。検索限定では全行で読取りが `fetch_required`、巡回が権限不足となり、送信はどちらも0件です。取得許可付きの照会数は読取りと巡回それぞれの値です。時間欄は **読取り / 巡回** の順です。

| 入力 | 取得許可付きの結果 | 照会数 | 検索限定 p95（ms） | 取得許可付き p95（ms） |
| --- | --- | ---: | ---: | ---: |
| HTML | 本文あり、登録 | 1 | 0.53 / 0.41 | 7.47 / 42.58 |
| robots 拒否 | robots、登録なし | 0 | 0.47 / 0.39 | 0.74 / 15.95 |
| noindex | 明示読取りのみ本文あり、登録なし | 1 | 0.46 / 0.38 | 2.46 / 16.14 |
| nofollow | 本文を登録、リンクの追跡なし | 1 | 0.49 / 0.38 | 2.42 / 29.29 |
| nosnippet | 本文を登録、検索抜粋は空 | 1 | 0.46 / 0.39 | 2.27 / 30.00 |
| 確認画面 | challenge、登録なし | 1 | 0.49 / 0.39 | 2.26 / 16.66 |
| 401 | login_required、登録なし | 1 | 0.45 / 0.38 | 1.48 / 16.16 |
| 403 | access_denied、登録なし | 1 | 0.45 / 0.38 | 1.43 / 16.70 |
| 429 | rate_limited、登録なし | 1 | 0.47 / 0.38 | 1.51 / 16.51 |
| 410 | 読取りは not_found、巡回は upstream、登録なし | 1 | 0.46 / 0.38 | 1.54 / 17.14 |

巡回の結果は `get_job_status` と `get_job_results` で確認し、索引を再読込みして対象 URL の有無を照合しました。拒否や `noindex` のジョブ結果には本文や本文ダイジェストがありません。`nofollow` はリンク候補を返さず、子ページへの送信もありません。

### JavaScript 描画後

別のプロセスで Firefox を使い、各アカウントで権限確認と6操作を1回ずつ測定しました。権限確認は検索限定で1.07 ms、取得許可付きで0.62 ms、通信はいずれも0件でした。権限の扱いと時間欄の順序は静的ページと同じです。取得許可付きでは最初のページで `robots.txt` を1回確認し、各操作で対象ページを1回取得しました。

| 入力 | 取得許可付きの結果 | 検索限定（ms） | 取得許可付き（ms） |
| --- | --- | ---: | ---: |
| JS による本文表示 | 描画後の本文あり、登録 | 0.58 / 0.40 | 1715.84 / 1728.43 |
| JS で noindex 追加 | 明示読取りのみ本文あり、登録なし | 0.47 / 0.38 | 1682.71 / 1783.44 |
| JS で確認画面を表示 | challenge、登録なし | 0.43 / 0.36 | 1986.41 / 1821.82 |
