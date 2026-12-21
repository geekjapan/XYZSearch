# 候補を確認してから専用のテーマ索引を更新する

既存の MCP ツールと `POST /api/v1/tools/{name}` で同じ操作ができる。`map_site` は読み取り専用で、ジョブも索引も作らない。候補を確認し、許可した範囲だけ `crawl_theme` で登録する。`search_theme` は指定したテーマの公開済み世代だけを検索する。

## 1. 管理者が権限と範囲を決める

[エージェント別の接続設定](../README.md)で利用者ごとに異なる名前とトークンを設定する。サーバー側のツールプロファイルにも対象のツールが必要。以下は `XYZ_TOOLS=full` のサーバーで、各 `[[mcp.agents]]` に与える権限の例。

| 利用者 | `tools` | `fetch` | `index` |
|---|---|---|---|
| viewer | `map_site`, `search`, `search_theme` | false | false |
| curator | `map_site`, `search`, `search_theme`, `crawl_theme`, `get_job_status`, `get_job_results`, `list_jobs`, `cancel_job`, `resume_job` | true | true |

管理者は `/themes` の「専用索引と利用者」を開き、「専用索引だけに登録する」を選ぶ。管理用トークンを使って `POST /api/v1/themes` に送るときは次のように指定する。

```json
{
  "action": "save",
  "theme": {
    "name": "rust-guide",
    "seeds": ["https://doc.rust-lang.org/book/"],
    "keywords": ["Rust", "ownership", "所有権"],
    "exclude": ["archive.example.org"],
    "include_sitemaps": true,
    "include_feeds": true,
    "max_depth": 1,
    "max_pages": 8,
    "per_host": 5,
    "interval_hours": 0,
    "access": {
      "readers": ["viewer"],
      "managers": ["curator"],
      "origins": ["https://rust-lang.org"]
    }
  }
}
```

- `access` を付けると専用索引になる。空の `{}` は管理者だけに許可する。閲覧者は候補の確認と検索、更新担当者はさらに巡回を実行できる。名前付き利用者には各ツールの許可も必要。設定変更は管理者だけが行える。`null` や未知の設定項目は拒否する。
- 起点と同じオリジン、および `origins` に列挙した追加オリジンだけが対象。スキーム、ホスト、実効ポートを照合する。オリジンにパスやクエリを付けない。除外ドメインとそのサブドメイン、認証情報を含む URL は登録できない。外部リンクの関連性や robots の適用は[テーマ巡回の探索と終了条件](theme-discovery.md)を参照。
- `access` を省略した従来のテーマは管理者が巡回し、従来どおりテーマ別索引と共有索引を更新する。共有テーマを専用に変える場合は別の名前を使う。過去の共有資料は別途管理する。
- `crawl_site` の `index=true` や `batch_scrape` で共有索引も更新できる。専用テーマだけを担当させる場合は、それらのツールを付与しない。テーマ名で共有索引やベクトル世代への書き込みを許可する仕組みはない。

## 2. 書き込まずに候補を探す

`map_site` の引数に保存済みのテーマ名を指定する。

```json
{"theme":"rust-guide","max_fetches":4,"search_results":true,"mode":"local","limit":30}
```

URL だけで候補を調べる場合は `propose=true` を指定する。キーワードを省略すると外部リンクも語句で絞らずに提示する。普通の URL マップは[サイトの URL を探す](map.md)を参照。

```json
{"url":"https://doc.rust-lang.org/book/","propose":true,"keywords":["ownership"],"max_fetches":4}
```

- `data[0].candidates` に `url`、発見経路 `source`、発見元 `from`、候補にした理由 `reason` が入る。起点、通常リンク、外部リンク、サイトマップ、フィード、検索の順序はサイト構造と入力に依存する。検索は `from="search"`。重複は正規化後の URL 単位で数え、最初の経路を残す。候補の本文や信頼性は未確認。
- `excluded` は `excluded_host`、`outside_origins`、`host_budget`、`page_budget` のいずれか。件数に関する理由は提示順で採用した場合の目安。選び直した URL は実行時に改めて検証する。資格情報を含む URL や追跡禁止リンクは候補に含めない。
- `observed` は重複除去前の件数、`duplicates` は重複数、`fetches` は起点・目次などの読込回数、`searches` は検索回数。取得できなかった場合は `warnings`、上限で打ち切った場合は `truncated` を確認する。
- `limit` は1～200件で既定100件。`max_fetches` は0～10件で既定6件。テーマでは `max_pages` と `per_host` も守る。robots の事前確認や転送による通信は別に発生し得る。全体の制限時間は60秒。候補のリンク先本文を自動で取得する処理はない。
- 起点などの直接取得には `XYZ_ALLOW_FETCH=1` と `fetch=true` が必要。直接取得を許可しない利用者、または `max_fetches=0` では、起点と許可された検索結果だけを調べる。候補の提示や専用索引の検索は URL 取得権限を追加しない。
- `search_results=true` または `search` に検索語を指定したときだけ、許可された `search` を1回実行し、最大10件を補う。既定の `mode` は `local`。検索語を省略すると設定語句、語句がなければ起点のホストを使う。外部検索モードでは語句を外部に送る場合がある。`sitemap=only` は通常リンク、フィード、検索を無効にする。`include_subdomains=true` は候補提示では使わず、テーマの `origins` に明記する。

## 3. 選んだ起点から巡回し、検索で確認する

実行には `XYZ_ALLOW_FETCH=1`、`XYZ_ALLOW_INDEX=1` と、利用者の `fetch=true`、`index=true`、`crawl_theme`、対象テーマの `managers` がすべて必要。`get_capabilities` の `tools`、`direct_fetch`、`index_write` は利用可能な操作を示す。個別テーマの権限は実行時にも確認する。

```json
{"name":"rust-guide","urls":["https://doc.rust-lang.org/book/ch04-01-what-is-ownership.html"]}
```

`urls` を省くと設定済みの起点を使う。指定できるのは専用テーマに限る。URL は候補から選ぶことも、直接指定することもできる。範囲外・件数超過は開始前に拒否する。起点だけを読むときはテーマの `max_depth=0` とする。通常は設定の深さまでリンクも探索し、目次を含めて最大100件。登録にはタイトルか本文のキーワード一致が必要。

| ツール | 入力例 | 確認する項目 |
|---|---|---|
| `get_job_status` | `{"job_id":"…"}` | `processed`, `indexed`, `errors`, `status`, `exploration`, `generation` |
| `get_job_results` | `{"job_id":"…","cursor":0}` | `page`, `page.error_kind`, `more`, `next_cursor` |
| `cancel_job`, `resume_job` | `{"job_id":"…"}` | 取り消し後の状態と再開可否 |
| `search_theme` | `{"name":"rust-guide","query":"ownership"}` | `results` と公開済みの `generation` |

`XYZ_ALLOW_INDEX` を無効にしても、許可済みの検索と候補提示は利用できる。書き込みと自動巡回は開始できない。

## 公開と権限変更

通常の更新は終了時にまとめて処理する。再巡回で別々の資料が同じ内容になった場合は代表の URL を残し、重複した URL の旧本文を取り下げる。複数の URL が同じ転送先に集約された場合は転送先を残す。途中の `processed` は処理件数、`indexed` は公開済みの登録件数。部分失敗では `partially_completed` と失敗件数を返し、成功分を公開する。取り消し時には未公開分の判定と結果位置をチェックポイントに残す。同じ設定の最新ジョブだけ再開できる。手動開始、定期実行、再開が同じテーマを同時に更新することはない。同じ所有者の再要求には実行中の状態を返す。

- 専用索引は `XYZ_JOB_DIR/themes/<name>/generations/<id>` に置く。既存のコミットを一度だけ作業用にコピーし、更新後の v4 スキーマ、構造、チェックサム、変更 URL の有無を検証する。権限、キャンセル、旧世代 ID を再確認して `current.json` を一括で切り替える。検索中の世代は読み取りロックで保護する。切り替え後に旧世代を片付ける。復元用の[バックアップ](recovery.md)は別に用意する。
- `noindex`、抜粋制限、404・410 は通常の更新を待たずに専用世代へ反映する。取り消しても以前のコピーは復活しない。利用者の専用テーマは他テーマや共有索引を編集できない。管理者が共有巡回で制限を確認した場合は、他の専用索引から同じ URL の既存コピーだけを取り下げる。
- 設定を変更すると、前の設定で動作していた専用ジョブは以後の結果を公開できず、以前のジョブ ID も失効する。利用者だけを変更した場合、公開済みの世代を新しい権限で読める。起点、キーワード、除外、リンク範囲、許可オリジンを変更すると旧世代の公開を終了する。再巡回して新しい範囲の索引を作る。
- 共有索引の `xyz-active`、リンク統計、Qdrant、[ローカルベクトル検索](vectors-local.md)は専用ジョブの更新対象に含まれない。`semantic_search` の固定スコープが専用テーマと同名なら、テーマ名省略時も共有のキーワード検索に進まず拒否する。専用世代には `search_theme` を使う。

## 再現と測定

Linux x86-64 のテストビルドで、一時ディレクトリをメモリ上に置き、同じ手順を3回実行した。模擬サイトは HTTP の名前解決をループバックに固定し、外部エンジンを無効にした。実際のサービスやネットワーク、永続ディスクでの応答時間は含まない。実行には本番の認証情報も公開サイトへの通信も不要。

```sh
cargo test --locked --test manage_sources -- --nocapture
cargo test --locked --lib compare_publication_strategies -- --ignored --nocapture
python3 tools/test_themes.py target/debug/xyzsearch
python3 tools/test_access.py target/debug/xyzsearch
python3 tools/test_vector_search.py target/debug/xyzsearch
```

| 計測区間 | 1回目 | 2回目 | 3回目 | 中央値 |
|---|---:|---:|---:|---:|
| 直接取得なしの候補提示と、取得ありの候補提示の合計 | 27 ms | 26 ms | 26 ms | 26 ms |
| 索引書き込み無効時の同じ2操作 | 27 ms | 28 ms | 27 ms | 27 ms |
| 選択した1件の登録依頼から検索で確認するまで | 74 ms | 74 ms | 71 ms | 74 ms |
| 合成10万文書のうち8件を更新、コピー1回 | 309 ms | 313 ms | 306 ms | 309 ms |
| 同じ更新を1件ずつ公開、コピー8回 | 2,501 ms | 2,431 ms | 2,384 ms | 2,431 ms |

[認証付き HTTP テスト](../tests/manage_sources.rs)では、閲覧者と更新担当者のほか、直接取得権限やツールが不足する利用者も試した。起点1件、フィード1件、サイトマップ1件を読み、許可済みのローカル検索を1回行った。候補は毎回9件、重複2件（22.2%）、正規化後7件。除外先と許可外オリジンが各1件で、採用可能な候補は5件。フラグメント違いの重複を選んでも取得と登録は1件だった。2テーマ間の混入、共有索引への誤登録、無許可の登録、上限超過は各0件。別の専用索引に同じ URL が既にある場合の取り下げ権限も検査した。

[比較用のテスト](../src/mcp/jobs/themes/generation_bench.rs)は各回、同じ合成データから作った約10.9 MB の v4 索引を両方式の初期状態にした。構築時間は除き、更新、コミット、検証、世代の切り替えまでを計測した。どちらも更新後の文書数は10万件で、変更後の語から8件を検索できた。通常の更新はコピーと検証を一度にまとめる。公開済み本文をすぐ取り下げる必要がある場合は、1件でもその都度コピーと検証を行う。大きな索引では公開中の世代と作業用コピーを同時に置ける容量が必要になる。
