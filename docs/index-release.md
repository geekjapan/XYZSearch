# v4 の公開と切り戻し

Linux で [更新候補](index-update.md)と公開領域を分ける。通常の索引ディレクトリは引き続き使える。世代管理を有効にする場合は、専用のローカルファイルシステムを用意し、以下の初回公開後に `[search].local_index_path` を公開領域の絶対パスに設定する。`XYZ_ALLOW_INDEX=0` で起動する。公開済み世代への書き込みは禁止される。収集、テーマ別の索引、認証、設定、ジョブの保存場所は領域外に置く。

```bash
set -euo pipefail
umask 077
export PATH="$PWD/target/release:$PATH"
store="$PWD/published"
python3 tools/index_release.py publish --store "$store" --bootstrap \
  --candidate generations/g1 --expected-docs 1012
```

`--expected-docs` は収集計画と独立に照合した件数を渡す。候補のスキーマとトークナイザーが v4、件数が一致し、検証報告に警告・チェックサム不一致がないことを確認する。さらにコピーした索引を一時ポートの clean プロファイルで開き、[90問](python-docs.md#公開前の合否判定)を検査する。既存の公開領域では直前の合格結果と比較する。候補コピーのほかに64 MiB以上の空きを要求する。`--reserve-bytes` で変更できる。

## 稼働中の更新

同じホストの `xyzsearch serve` のPIDとループバックの HTTP 接続先を指定する。管理者が所有するプロセスを使い、実行ファイルを `--binary` で明示することもできる。既存の読み取りは開始時の世代を保持する。

```bash
python3 tools/index_release.py publish --store "$store" \
  --candidate generations/g2 --expected-docs 1012 \
  --pid "$server_pid" --origin http://127.0.0.1:8080
python3 tools/index_release.py status --store "$store"
curl -fsS http://127.0.0.1:8080/readyz
python3 tools/index_release.py rollback --store "$store" \
  --pid "$server_pid" --origin http://127.0.0.1:8080
```

候補の全ファイルとディレクトリを同期してから `xyz-active` を一度の rename で置換する。1行目が現行、2行目が直前の正常世代。ID は `generations/<ID>/manifest.json` の SHA-256。マニフェストには索引ファイルと来歴・品質レポートのハッシュを含める。書き込み権限を持つ第三者から守る仕組みはファイルシステム側で設定する。

`--pid` と `--origin` は一緒に指定する。同じ実行ファイルと現在の世代を確認後、切り替え時に SIGHUP を送り、`/readyz` の `generation` が変わるまで待つ。応答がなければ元の参照に戻す。両引数を省くとディスク上の参照だけが変わる。Compose は親ディレクトリ全体をマウントし、同じ UID で読み取れるようにする。Tantivy のロックファイルに書き込みが必要。コンテナ内の PID 1 が xyzsearch の場合は `docker compose kill -s HUP xyzsearch` で読み直し、`/readyz` と `status` のIDを照合する。

## 復旧と保存上限

- 中断した場合は `status` と `/readyz` を照合する。ディスク上の切り替え後、通知前なら再度 HUP を送れる。起動時にも新旧の順で検査する。現行が破損したときは直前の検証済み世代を開き、どちらも開けない場合はローカル索引を利用不可とする。破損時は再起動を繰り返さず、正常な `/readyz` の識別子が直前世代と一致することを確認して、ディスクのみの `rollback` で戻す。破損した世代は再利用せず、確認済みの1世代だけを稼働参照と復旧用参照に残す。`status` は現行と直前の両方を検査する。
- `xyz-active` 自体が読めない場合は予備参照 `xyz-previous` から起動できる。領域のバックアップから参照を復元し、検証をやり直す。参照のないディレクトリを公開候補に昇格させない。
- 通常の保存上限は公開領域3世代とする。切り替え時の追加1世代分も見込む。稼働・直前の2世代を保持し、古い世代の読取が終了し、他のプロセスや予備への同期が使用していないことを確認してから、上限超過分を運用者が退避する。自動削除は行わない。

## 再現試験

```bash
python3 tools/test_index_release.py target/release/rustxng-index
python3 tools/exercise_release.py --binary target/release/xyzsearch --candidate generations/g1
```

後者は捨てられるコピーに新旧を判別する資料を2件ずつ加え、5クライアントから検索を続ける。`--public-job` で example.org 1件のクロールも行う。2026年12月21日 UTC、1,012件のコピーに対する[リリース版の測定](index-release-results.json)では765検索、混在・空応答・エラー・外部切替・ジョブ消失はすべて0件。検索 p95 は公開前8.149 ms、公開中5.373 ms、切り替え後5.246 ms。品質検査を含む公開478.405 ms、切り戻し81.104 ms、破損後のプロセス起動から正常検索まで58.056 ms。切り戻し後90問の順位変化は0。別の隔離演習では参照の rename 直前と直後に公開プロセスを SIGKILL し、各回の再起動でそれぞれ旧世代と新世代を開き90問に合格した。容量不足は予約領域を空き容量より大きくして再現した。
