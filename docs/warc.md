# 保存許可のある資料をオフラインで再解析する

`rustxng-index warc` は、管理者がすでに取得した公開資料から抽出結果・検索順位・引用を記録し、後で同じ入力を再解析して変化した項目だけを返します。対応環境は Linux x86_64 と aarch64 です。通常の検索、巡回、ジョブ再開、[バックアップ](recovery.md)で WARC を作ることはありません。

原本の取扱いを OS の所有者に限定するため、REST、MCP、ブラウザーには公開しません。管理 CLI は Web サーバーと別のプロセスで動きます。取得、DNS 問合せ、外部モデル、ブラウザー、外部の形態素解析器を使いません。稼働索引、訪問履歴、キャッシュ、通知、ジョブも更新しません。

## 記録前に確認すること

- 管理者は取得元、元の応答ヘッダー、robots、保存・変換・引用の許諾、削除期限を確認し、個人情報や秘密を含まない資料だけを渡します。入力は信頼できる手元の資料に限ります。コマンドは権利の有無や、取得時点のサイトの状態を外部に問い合わせません。
- 1 回の入力は UTF-8 の JSON 配列です。各要素に `url`、`fetched_at`、`rights`、`retain_until`、`origin`、`body` が必要です。時刻は RFC 3339、取得時刻は現在以前、権利は `owned`、`licensed`、`public_domain` のいずれかです。全資料の最短の許可期限をアーカイブの期限とし、作成時から最長 30 日とします。
- HTTP の場合は最終公開 URL と元の応答の全ヘッダーを渡します。重複を保持するためヘッダーは名前と値の組の配列です。取得許可を確認した `robots_allowed: true` の HTTP 200 だけを受け付けます。認証が必要な応答は対象外です。
- 公式配布物から許可を得て変換した場合は配布 URL、配布物の SHA-256（16 進 64 桁）、変換結果のメディア型を `origin` に指定します。変換元のハッシュは管理者が計算して渡します。下記の実測用ツールは変換元 ZIP と変換結果の双方を確認します。

## Rust 単体版で試す

次は実際の取得を行わず、自作の模擬応答 1 件を 10 分だけ許可する例です。検索語は公開可能な語を使います。アーカイブに残すのは検索語のハッシュですが、引数はシェルの履歴などに残る可能性があります。

```bash
set -euo pipefail
umask 077
cargo build --locked --bin rustxng-index
index_cli="${CARGO_TARGET_DIR:-target}/debug/rustxng-index"
work=$(mktemp -d)
archive="$work/archive"
python3 - <<'PY' > "$work/sample.json"
from datetime import datetime, timedelta, timezone
import json
now = datetime.now(timezone.utc)
print(json.dumps([{
    "url": "https://example.org/guide",
    "origin": {
        "kind": "http", "status": 200, "robots_allowed": True,
        "headers": [["Content-Type", "text/html; charset=utf-8"]]
    },
    "fetched_at": now.isoformat(),
    "rights": "owned",
    "retain_until": (now + timedelta(minutes=10)).isoformat(),
    "body": "<article><h1>Guide</h1><p>JSON stores structured data.</p></article>"
}]))
PY
saved=$("$index_cli" warc record "$archive" --allow-storage text-v1 JSON < "$work/sample.json")
id=$(python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])' <<< "$saved")
"$index_cli" warc inspect "$archive" "$id"
"$index_cli" warc replay "$archive" "$id" text-v1 JSON
"$index_cli" warc replay "$archive" "$id" markdown-v1 JSON
"$index_cli" warc delete "$archive" "$id"
"$index_cli" warc prune "$archive"
```

配布物では、入力の `origin` を次の形にします。`url` は配布元、外側の `url` は対象ページです。例のハッシュは説明用なので、実際の配布物から計算した値に置き換えます。

```json
{
  "kind": "distribution",
  "url": "https://example.org/manual.zip",
  "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
  "media_type": "text/plain"
}
```

## 結果と期限を確認する

- `record` は全件を検査した後に 1 ファイルを作り、ID、件数、圧縮バイト数、期限 `expires_at_ms` を返します。拒否された資料があると保存しません。ID は期限とファイル全体の SHA-256 で構成します。後で照合できるよう、返された ID はファイルとは別に管理します。
- `inspect` は所有 UID、解析版、実行ファイルの版、取得日時、変換元、保存条件、本文と抽出結果のハッシュ、1 始まりの順位、引用のハッシュと文字範囲を返します。該当しない順位・引用は null です。本文は返しません。
- `replay` には元の検索語を渡します。保存時と同じ解析版で結果が一致すれば `changes` は空です。差分の `record` は入力順の 1 始まりです。変化した `text_digest`、`title_digest`、`rank`、`quote` に `before` と `after` を示します。本文のハッシュと解析結果のハッシュは区別します。
- `text-v1` は HTML を可読テキストに、`markdown-v1` は見出しやリンクを含む Markdown にします。これらは比較する解析方式の版です。プレーンテキストは両方ともそのまま使います。順位は資料内だけの Tantivy BM25 で、稼働中のリンク評価、時刻、ベクトルは反映しません。引用は抽出後に語が一致し、既存の検証を通った最上位の 1 文です。位置は Unicode 文字単位で 0 始まり、末尾を含みません。Markdown の場合は記号やリンクも文字位置に含みます。
- 保存先は自分だけが使うディレクトリ（0700）、ファイルは 0600 です。索引・ジョブ・バックアップの外に置きます。UID と権限を検査し、保存先やファイルのシンボリックリンク、ファイルのハードリンクを拒みます。同じ UID を共有する人は同じ権限を持ちます。内容は暗号化されません。ハッシュは保存した ID と照合するために使い、作成者の署名にはなりません。
- 期限後は参照・再生できません。期限切れのファイルは参照時または `prune` で削除します。常駐の削除処理はありません。削除時刻を守る必要がある場合は、管理者が期限内に `delete` を実行し、保管場所、コピーや入力ファイルにも期限を適用してください。許可が取り消されたときは直ちに `delete` します。取得元が停止していても削除でき、繰り返しても安全です。

## 形式と制限

[WARC/1.1](https://iipc.github.io/warc-specifications/specifications/warc-format/warc-1.1/) の各レコードを別の gzip メンバーとして連結します。先頭は許可・出典・比較結果を含む `metadata` です。HTTP は `response`、配布物由来の本文は `resource` として保存します。HTTP ステータス行は 200 に正規化し、保存するヘッダーは許可された Content-Type と再計算した Content-Length だけです。本文は入力の UTF-8 バイト列を保存します。

このコマンドが生成した形式だけを読みます。許可情報のない一般の WARC、無圧縮形式、未知のレコード、リクエスト、再訪・分割レコード、重複 URL、欠損、末尾の余分なデータ、ハッシュ不一致は拒否します。失敗時は差分を返しません。

| 対象 | 制限 |
| --- | --- |
| 件数・本文 | 1～8 件、各 256 KiB、本文合計 1 MiB |
| 入力 JSON・圧縮ファイル・展開後の WARC | それぞれ 2 MiB まで |
| 形式 | UTF-8 の text/html と text/plain。圧縮・転送符号化付き HTTP、バイナリ、部分応答は対象外 |
| URL | 正規化済みの公開 HTTP(S) URL、最大 1,024 バイト。認証情報、クエリ、フラグメント、エスケープ、鍵に見えるパスを拒否。パスの文字は英数字と `/._-` のみ |
| ヘッダー・検索語 | ヘッダー 64 件、各値 4,096 バイト、検索語 256 バイトまで |
| プロセス | アドレス空間 1 GiB、CPU 12 秒、実時間 15 秒。待機中も期限に含める |

Cookie・認証・鍵に関わるヘッダー、確認・ログイン画面、noindex、noarchive、nosnippet、private、no-store 等は禁止します。フォーム、スクリプト、動的な属性、判定できないリンクを含む HTML も対象外です。文字列検査では任意の秘密や非公開資料を識別できないため、管理者の事前確認が必要です。

プロセスは入力前に [Linux の seccomp](https://www.kernel.org/doc/html/latest/userspace-api/seccomp_filter.html) でソケットの作成や接続、外部プログラム起動などを禁止します。制限を設定できなければ処理しません。端末、通常ファイルまたはローカルのパイプから実行します。管理者が設定する標準入出力の転送先もローカルに限定してください。

## Compose を使う管理者向け

同じ Dockerfile を使う一時サービスを [Compose の単発実行](https://docs.docker.com/reference/cli/docker/compose/run/)で起動できます。業務用のボリューム、環境変数、依存サービスは渡しません。イメージのビルドは事前に済ませます。実行時は [ネットワークを無効化](https://docs.docker.com/engine/network/drivers/none/)し、ホストの所有 UID に合わせます。前の例の `work` と `sample.json` を使い、リポジトリ直下で実行します。

```bash
export WARC_HOME="$work" WARC_USER="$(id -u):$(id -g)"
cat > "$work/compose.warc.yaml" <<'YAML'
services:
  offline:
    build: .
    entrypoint: [rustxng-index, warc]
    user: "${WARC_USER}"
    network_mode: none
    read_only: true
    security_opt: [no-new-privileges:true]
    cap_drop: [ALL]
    volumes: ["${WARC_HOME}:/work"]
YAML
compose_warc=(docker compose -f compose.yaml -f "$work/compose.warc.yaml")
"${compose_warc[@]}" build offline
run_warc=("${compose_warc[@]}" run --rm -T --no-deps offline)
saved=$("${run_warc[@]}" record /work/archive --allow-storage text-v1 JSON < "$work/sample.json")
id=$(python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])' <<< "$saved")
"${run_warc[@]}" replay /work/archive "$id" markdown-v1 JSON
"${run_warc[@]}" delete /work/archive "$id"
```

## 検証と実測

[固定コミットの記録項目](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-extract/src/warc.rs#L16-L27)と[再解析の流れ](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-extract/src/warc.rs#L466-L485)を参照しました。対象は RustScrapling の SHA `e63d7706680e727c5e52bfca7bf58faa72a58518`（[BSD-3-Clause](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/LICENSE)）です。XYZSearch 側で権利確認・保存範囲を限定できるよう、既存の抽出・索引・引用処理を使って独立に実装しました。上流のコード、テストデータ、クレートは取り込んでいません。既存の間接依存 flate2 と libc を直接使い、パッケージ数は増えていません。

以下は合成データだけで検査する手順です。実測ツールには Python 3.11 以上を使います。任意の `--trace` は strace と GNU time を、`--warcio` は別環境に用意した [warcio](https://warcio.readthedocs.io/en/latest/) を使います。いずれも通常の記録・再生には不要です。

```bash
cargo test --locked --bin rustxng-index warc::
cargo test --locked --test warc
python3 tools/verify_warc.py --binary "$index_cli" --allow-storage --samples 20
```

許諾確認済みの [Python 3.15 日英 ZIP と python.jsonl](python-docs.md) を加える場合は、両方を取得した時刻と保持期限を RFC 3339 で明示してください。計測用の一時領域は実行終了時に削除されます。元の配布ファイルはそのままです。

```bash
python3 tools/verify_warc.py --binary "$index_cli" --allow-storage --samples 30 \
  --trace --warcio --python-dir "$PYTHON_DOCS_DIR" \
  --fetched-at "$FETCHED_AT" --retain-until "$RETAIN_UNTIL"
```

2026年12月21日 UTC、Linux x86_64、Rust 単体版のデバッグビルドで実測しました。自作の HTTP 応答 2 件に、[Python 公式文書のライセンス](https://docs.python.org/3/license.html)を確認した [英語](https://docs.python.org/3/library/json.html)と[日本語](https://docs.python.org/ja/3/library/json.html)の JSON マニュアル（3.15.3）の変換済み本文を加えました。検索語は `JSON` です。各版を 1 回準備実行してから新しいプロセスで繰り返し、起動から終了までの p95 を求めました。最大 RSS とネットワークの記録は別の実行です。

| 資料・各版の回数 | 本文 / WARC / gzip（バイト） | 再生版 | 中央値 / p95（ms） | 最大 RSS（KiB） | 差分 |
| --- | --- | --- | ---: | ---: | ---: |
| 模擬 2 件・20 回 | 132 / 2,762 / 1,720 | text-v1 | 27.599 / 29.946 | 34,268 | 0 件 |
| 同上 | 同上 | markdown-v1 | 27.738 / 31.632 | 34,612 | 2 件 |
| 日英含む 4 件・30 回 | 57,215 / 62,248 / 26,110 | text-v1 | 238.346 / 249.487 | 35,328 | 0 件 |
| 同上 | 同上 | markdown-v1 | 238.350 / 259.893 | 35,320 | 2 件 |

見出しの記号による引用位置の移動と、リンクの保存による検索順位の変化を検出しました。日時や UID で圧縮容量は多少変わります。warcio 1.7.5 で管理レコードを含む全 5 件のハッシュと本文を検査しました。改変、未知の記録、容量超過、権限違反を拒否し、試験した秘密の保存、外部要求、稼働データの変更はいずれも 0 件でした。標準入力を閉じずに待たせる試験は 15.038 秒で終了コード 124、保存 0 件でした。

`8c5e64f` と比較して `rustxng-index` のデバッグ実行ファイルは 52,431,432 から 53,935,960 バイトになりました。`--help` を各 60 回交互に実行した p95 は 9.952 ms と 9.812 ms でした。Compose、aarch64 では未実測です。

同日、Linux x86_64 の release 版で、上と同じ日英を含む 4 件の手順を各 30 回再実行しました。本文 57,215 バイト、WARC 62,248 バイト、gzip 26,117 バイトでした。warcio で 5 レコードすべての一致を確認し、両版の再生でネットワーク呼び出しは 0 件でした。

| 再生版 | 中央値 ms | p95 ms | 最大 RSS KiB | 差分 |
| --- | ---: | ---: | ---: | ---: |
| text-v1 | 22.533 | 24.453 | 21,312 | 0 件 |
| markdown-v1 | 21.575 | 22.197 | 21,696 | 2 件 |
