# ローカル索引と巡回ジョブのバックアップ

日常の無停止更新には[世代の公開と切り戻し](index-release.md)を使う。以下はジョブを含めて一式を保管する手順。
検索を継続するための主系からの複製は[読み取り専用の予備系](standby.md)を参照。


`tools/backup.py` は Python 3.9 以上の標準ライブラリで動きます。XYZSearch サーバー、MCP の stdio プロセス、索引作成 CLI、定期実行処理を停止してから実行してください。コピー中に書き込みがあると、各ファイルの内容が異なる時点を示す可能性があります。

対象は指定ディレクトリ直下の `index-docs`、`index-wikipedia`、`.xyz-jobs`、`jobs` です。存在するものだけをコピーします。索引内のリンク情報、テーマ別索引、再巡回時刻に使うファイルの更新日時、ジョブの所有者と結果も引き継ぎます。標準と異なるパスを使う場合は、これらの名前に合わせて停止中のデータを準備してください。

- 親ディレクトリの設定ファイルや `.env` は対象外です。設定と認証情報は別に管理し、復元後もエージェント名と利用者の対応を維持してください。
- 対象ディレクトリ内の全ファイルが含まれます。取得した本文や URL、ジョブ履歴に機密情報が含まれる場合があります。管理者だけが読める信頼済みの保存先を使用してください。
- Qdrant、Ollama、Firecrawl のデータと PostgreSQL は別途保全してください。

## Rust 単体版

通常の作業ディレクトリに索引と `.xyz-jobs` がある場合の例です。サーバーを実行するユーザーで操作します。指定する出力ディレクトリは新規作成されます。親ディレクトリは事前に作成しておきます。

```sh
python3 tools/backup.py create . ../xyz-snapshot
python3 tools/backup.py verify ../xyz-snapshot
python3 tools/backup.py restore ../xyz-snapshot ../xyz-restored
```

ツールはファイルごとに SHA-256 を記録し、復元前とコピー後に照合します。チェックサムは偶発的な破損の検出用です。暗号化や署名は行いません。破損、既存の出力先、リンク、特殊ファイルを検出した場合は終了コードが非ゼロになります。元データは残るため、別の保存先で再試行できます。

復元先から、まず外部検索を無効にして既知の語を検索します。実行ファイルを PATH に追加しておきます。

```sh
cd ../xyz-restored
export XYZ_JOB_DIR="$PWD/.xyz-jobs"
xyzsearch serve --profile clean --bind 127.0.0.1 --port 8080
```

別の端末で `検索` を索引にある語に置き換えてください。

```sh
curl -fsSG http://127.0.0.1:8080/api/v1/search -d mode=local --data-urlencode q=検索
```

確認後は検証サーバーを停止し、運用設定の索引パスとジョブ保存先を復元先に向けて再起動します。中断したジョブは所有者のトークンで `list_jobs` と `get_job_status` を確認し、必要に応じて `resume_job` で再開します。

## Compose 版

`xyz-data` ボリュームのルートが対象です。ジョブ保存先は `jobs` です。以下は既存の XYZSearch イメージに含まれる Python を使う例です。ホストの `$HOME/xyz-backups` はコンテナの実行ユーザー（UID 10001）が読み書きできる専用ディレクトリにしてください。

```sh
docker compose stop xyzsearch
docker compose run --rm --no-deps --entrypoint python3 \
  -v "$PWD/tools/backup.py:/backup.py:ro" -v "$HOME/xyz-backups:/snapshots" \
  xyzsearch /backup.py create /data /snapshots/first
docker compose run --rm --no-deps --entrypoint python3 \
  -v "$PWD/tools/backup.py:/backup.py:ro" -v "$HOME/xyz-backups:/snapshots" \
  xyzsearch /backup.py restore /snapshots/first /snapshots/restored
```

復元したディレクトリを使うには、Compose の `xyzsearch` サービスで `xyz-data:/data` を復元先へのバインドマウントに置き換え、`docker compose up -d xyzsearch` で起動します。動作確認が済むまで元のボリュームを残します。

## 再現試験

`cargo build --locked --bins` の後、curl と bzip2 がある環境で `python3 tools/test_restore.py target/debug/xyzsearch` を実行します。ローカルの小さな XML ダンプから索引を作成し、バックアップ前と復元後に別プロセスで日英検索とテーマ設定を確認します。破損、リンク、復元先の上書きも試験します。
