# Firecrawl SDK での切り替え試験

2026年12月21日、旧機のループバックに別プロジェクトで起動した Firecrawl v2.11.162 と、XYZSearch `96348f0` のリリースビルドを firecrawl-py 4.63.0 で比較した。本番のジョブやデータベースは使用していない。使用中の入口と残る作業は[移行計画](firecrawl-migration.md)に記載した。

## 移行できる操作

| 操作 | 取得結果と利用条件 |
| --- | --- |
| 検索、Map、v1 と v2 の Scrape | 日英の検索結果、Markdown、リンク、JS 描画、タイムアウトと取得条件を照合する。旧形式を使える範囲は[入口の許可リスト](azure-cutover.md)に従う。プライベート URL、TLS 検査や robots 判定の無効化は拒否する |
| Crawl、Batch | 専用資格情報を使い、発行元で照会・中断する。初回の `url` と `next` は利用者から見える入口と一致させる。別のオリジンへ認証情報を転送しない |
| Browser、Interact | 同じ所有者の同じセッションで操作を継続できる。明示終了や期限切れの後は使えない。任意コード実行は受け付けない |
| Extract、Agent | Python の同期メソッドで型付きの完了応答を取得できる。開始だけ行い後で ID を照会する使い方にはクライアント変更が必要。LLM による抽出にはモデルとスキーマ検証の設定が必要 |
| Webhook | 管理者が明示登録した受信先への完了通知に限定する。任意ヘッダー、途中経過、再送・配信保証は対象外。[送信条件](v2.md#任意の完了通知)を参照 |
| 単一 MCP | 1回の初期化で自前検索、本文の読み取り、ブラウザー起動、次ページへの移動、要素の出現待ち、終了を確認した |

専用資格情報の付かない既存ジョブは引き続き旧系で処理する。この試験で旧系の停止可否は決められない。

## 実機比較

[測定値](sdk-trial-results.json)は本文、キー、ジョブ ID を含まない。互いに独立した SDK クライアントを用意し、同時数ごとに1ラウンドを除外してから、両方で100件ずつ検索した。ラウンドごとに先行するサーバーを入れ替えた。旧系は固定の公開 URL 2件を返す試験用検索サービス、候補は v4 の実資料1,012件を使った。ここでは SDK と検索 API の処理を測った。外部検索サービスの待ち時間、Tailscale 経路、収録範囲の差は評価していない。

| 同時数 | 成功件数 旧 / 候補 | 中央値 旧 / 候補（ms） | p95 旧 / 候補（ms） |
| ---: | ---: | ---: | ---: |
| 1 | 100 / 100 | 1.950 / 1.870 | 2.591 / 2.352 |
| 5 | 100 / 100 | 5.206 / 3.840 | 7.590 / 5.170 |

負荷試験の基準は成功率の低下が1ポイント以内、p95 が旧系の1.2倍以内。両方の同時数で満たした。上位95パーセンタイルは成功した応答を速い順に並べた95番目を使った。

公開サンプルはアクセスを抑えるため各操作を1回ずつ交互に実行した。以下は各回の所要時間で、ジョブの値には400 ms 間隔の状態確認を含む。静的取得と JS は候補の方が遅く、[#45](https://github.com/geekjapan/XYZSearch/issues/45) で経路を分けて測る。公開先には負荷試験を行っていない。

| 操作 | 旧系（ms） | 候補（ms） |
| --- | ---: | ---: |
| Search | 1.977 | 2.096 |
| v2 Scrape | 102.549 | 599.467 |
| v1 Scrape | 120.434 | 374.904 |
| Map | 期待した3リンクに不一致 | 2,164.160 |
| JS Scrape | 1,771.234 | 3,488.209 |
| Crawl 1件 | 8,536.130 | 408.362 |
| Batch 1件 | 14,985.499 | 407.210 |
| Crawl 12件 | 31,825.724 | 27,990.991 |

両系の作成応答にある3つの URL は各入口に一致した。12件の候補は10件と2件に分かれ、旧系は1ページ。いずれも12件すべてを重複なく取得した。XYZSearch 本体の最大 RSS は46,896 KiB。旧 API コンテナのメモリ最大値は3,427,606,528バイト、候補の描画コンテナは188,899,328バイト。コンテナの値は起動から試験を通した cgroup の最大値であり、DB や各プロセスをそろえて合算した比較はできない。

## 再現する

通常の試験は外部サービスへ接続せずに実行できる。SDK 用に用意する仮想環境には `firecrawl-py==4.63.0` を入れ、ローカルの模擬ワーカーが使う TCP 8090 を空けておく。

```sh
export FIRECRAWL_SDK_PYTHON="$VIRTUAL_ENV/bin/python"
"$FIRECRAWL_SDK_PYTHON" tools/test_sdk_trial.py
cargo build --locked --bin xyzsearch --bin rustxng-wikidump
"$FIRECRAWL_SDK_PYTHON" tools/test_v2.py "${CARGO_TARGET_DIR:-target}/debug/xyzsearch" --firecrawl-sdk
cargo test --locked --test sdk_lifecycle python_sdk_lifecycle -- --ignored --nocapture
(cd deploy/cutover && go test -race ./... && go vet ./...)
```

[`--firecrawl-sdk` の検索試験](../tools/test_v2.py) は、一時的な自前索引に対して検索のみを許可した認証で `sources=["web"]` を SDK に渡し、先頭の URL を確認する。[`tools/verify-local.sh`](../tools/verify-local.sh) でも `FIRECRAWL_SDK_PYTHON` を指定すると実行する。詳細は [検索元と権限の比較結果](retirement.md#sdk-の検索元指定と権限の再試験) を参照。

[SDK 試験](../tools/test_sdk_lifecycle.py)は実行ごとに別の保存領域とテスト用の公開名を割り当て、接続をループバックの模擬サイトに固定する。重複 URL、部分失敗、キャンセル、再起動後の回収、期限切れ、別所有者の拒否、投稿後のタイムアウトを含める。[完了通知の試験](../tools/test_sdk_completion.py)はモデル、スキーマ検証、ブラウザー、受信先を模擬し、4種類のイベントと繰り返し照会時の件数を確認する。実際の有料モデルや第三者への送信は行わない。

実機比較では次の手順を使う。

1. [比較用 Compose](../deploy/trial/firecrawl.yaml) のローカルイメージを確認し、新しいプロジェクト名と使い捨ての `TRIAL_DB_SECRET`、`TRIAL_QUEUE_SECRET` で起動する。公開ポートはループバックの空きポートだけにする。API の準備完了を待ち、`FIRE_BASE` をこのオリジンにする。
2. 候補を `--profile clean` で起動し、外部検索を設定せずに検査済みの索引コピーを指定する。`XYZ_BASE` と `server.base_url` は候補の同じループバックオリジン、`XYZ_MCP_TOKEN` は使い捨ての管理者トークンとする。描画ワーカーと `full` プロファイル、公開 URL 取得を有効にする。Linux で本体の PID を `TRIAL_PID` に渡すと最大 RSS も記録する。
3. `python tools/compare_sdk_trial.py --load` を実行する。公開先への要求を許可できる場合だけ `--public --long-crawl` を加える。対象は example.org、Books to Scrape、Quotes to Scrape の JS 版。実行時にも公開先の取得条件を守る。
4. セッション期限を5,500 ms に設定した別の描画ワーカーと、取得・操作権限を持つ試験用の別所有者 `XYZ_READER` を使い、`python tools/test_trial_sessions.py` を実行する。匿名ユーザーには管理者権限を与えない。
5. 使い捨てプロジェクトだけを終了し、そのプロジェクトの一時データを破棄する。
