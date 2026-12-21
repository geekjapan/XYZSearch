# 予備系で自前検索を継続する

`firecrawl:3002` の[既存の入口](azure-cutover.md)を保ったまま、旧機のループバックに Rust 単体版を1台追加する。既定では無効。旧 Firecrawl のサービス、ポート、認証には依存しない。旧機自体や Tailscale Serve、入口のプロセスが止まると両系を利用できない。

## どの要求が切り替わるか

- 主系への接続に失敗した場合だけ、明示的な `POST /v2/search` の `mode=local` または `local_only` を予備で処理する。対象は既知の Web 検索項目を持つ JSON で、本文の長さが既知かつ 64 KiB 以下のもの。クエリー文字列、圧縮、本文取得の指定があれば対象外。
- 専用認証と、段階設定で許可された互換利用者を別々に確認する。どちらにも主系で確認した検索権限が必要。互換利用者には入口の変換用アカウントが適用される。予備と旧 Firecrawl に主系のトークンを渡さない。
- HTTP エラー、投稿後の切断、応答のタイムアウトでは再送しない。Crawl、Map、Scrape、Browser、MCP セッション、書き込み、外部検索は対象外。予備の世代や権限が不明なときと両系停止時は 502。通常の外部検索フォールバックと別に扱う。
- 障害後は対象の次の要求で主系の `/readyz` を確認し、ローカル索引が利用可能になったら戻す。予備の応答は `X-XYZSearch-Backend: standby`、入口の記録は `reason=primary_unreachable` で識別する。

## 準備と更新

Linux、Python 3.11 以降、同じ版の `xyzsearch` と `rustxng-index`、主系の[検証済み世代](index-release.md)を使う。同期対象は許可した閲覧者全員が同じ範囲を検索できる公開資料に限る。秘密値、アクセス制御された私有文書や利用者固有の索引を混ぜない。時計を合わせる。

1. 旧機で専用の保存先を一度だけ作る。予備専用の検索トークンはここで生成する。設定ファイルやトークンは表示しない。

```sh
umask 077
python3 tools/index_standby.py init --target "$REPLICA"
```

2. 主系で現在の設定ファイルと同じ検索対象、名前付きの閲覧者を指定する。設定ファイルは所有者だけが読めるようにする。追加の閲覧者ごとに `--reader` を繰り返す。検索権限が明記され、実際に自前検索が通ったアカウントだけが対象。十分にランダムな専用トークンを使う。

```sh
umask 077
python3 tools/index_standby.py export --source "$STORE" --settings "$SETTINGS" \
  --origin http://127.0.0.1:18081 --reader reader --bundle "$NEW_BUNDLE"
```

3. 新しいディレクトリ全体を認証済みの管理経路で旧機の非公開領域にコピーする。主系で表示した `grants_sha256` を同じ管理者が照合し、受信したファイルから計算し直した値は使わない。主系の設定やトークンは転送しない。

```sh
python3 tools/index_standby.py sync --target "$REPLICA" --bundle "$INCOMING" \
  --expect "$GRANTS_SHA256"
```

4. 予備は専用のサービスアカウントで、外部通信を禁じ、公開済み世代を変更できない設定で起動する。Tantivy が使うロックファイルへの書き込みは許可する。書き込める作業ディレクトリは別に設ける。稼働中の更新では起動済みの予備に SIGHUP を送る。予備の `/readyz` の `generation` と送信元の `generation` を照合する。

```sh
XYZ_ALLOW_INDEX=0 XYZ_ALLOW_FETCH=0 XYZ_JOB_DIR="$SCRATCH" \
  xyzsearch serve --profile clean --bind 127.0.0.1 --port 18082 \
  --config "$REPLICA/reader.toml"
```

5. 入口の既存の引数に次の3つを追加する。systemd の DynamicUser を使う場合はトークンを `LoadCredential` で渡し、許可一覧は更新のたびに専用グループが読める場所へ原子的に設置する。入口に書き込み権限を与えない。

```sh
-standby http://127.0.0.1:18082 -standby-token-file "$READER_TOKEN_FILE" \
  -standby-grants "$GRANTS_FILE"
```

同期処理は世代、索引の整合性、品質記録、閲覧者の照合値を検証してから世代を切り替える。世代と許可一覧が一致するまで予備は利用できない。主系の有効世代と権限の最終確認から24時間未満を許容する。ページの発行日や収集日とは別の期限。更新時は手順2から再実施する。権限剥奪時は先に入口の許可一覧を無効化する。主系の変更だけでは期限まで前回の許可が有効になる。異常時は一覧を無効にし、検証済みの主系から再同期してから戻す。旧世代の保管容量は[世代管理](index-release.md)に従って管理する。

## 隔離演習

```sh
(cd deploy/cutover && go build -o /tmp/xyz-edge .)
python3 tools/exercise_standby.py --binary target/release/xyzsearch \
  --edge /tmp/xyz-edge --candidate "$CANDIDATE"
```

2026年12月21日、旧機の一時ディレクトリで専用の主系、予備、入口と旧系への接続を数える受け口を起動した。公開資料1,012件で、主系と予備の各90問が[品質基準](python-docs.md)を満たし、順位変動は0件。主系停止時の初回応答は5.535 ms、主系起動から復帰まで56.475 msで目標5分以内だった。主系の p95 は2.615 ms、予備は2.814 ms。予備の最大 RSS は45,792 KiB。書き出しと検査を含む同一ホストでの同期は330.295 ms。Azure との転送時間と実際の回線断の検出時間は含まない。

権限不足、期限超過、世代不一致、両系停止、破損したコピーを検査した。旧サービスへの接続は0件。ジョブやセッションを予備に再送せず、主系を再起動して同じ入口で検索できた。稼働環境の設定は変更していない。
