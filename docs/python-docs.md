# Python 公式ドキュメントの日英版を v4 索引に追加する

[差分更新手順](index-update.md)で次の候補を作成できる。以下は初期データを手動で準備する方法。

[英語版](https://docs.python.org/3/download.html)と[日本語版](https://docs.python.org/ja/3/download.html)が配布する HTML ZIP を使う。既存のチュートリアルと同じ公開 URL に揃え、日英の別ページを両方残す。配布サイトへのアクセスは ZIP の取得時だけで、変換と登録はオフラインで行う。

## 1. 公開アーカイブを変換する

リポジトリのルートで実行する。以下は Python 3.15 系の例。配布版が変わったら両ページのリンクを確認し、両方を同じリリースに揃える。ZIP、本文、索引は作業用の非公開ディレクトリに保存する。

```bash
set -euo pipefail
umask 077
work=$(mktemp -d)
for lang in en ja; do
  prefix=3
  if [ "$lang" = ja ]; then prefix=ja/3; fi
  curl --fail --silent --show-error --proto '=https' --max-filesize 83886080 \
    "https://docs.python.org/$prefix/archives/python-3.15-docs-html.zip" \
    --output "$work/$lang.zip"
done
sha256sum "$work"/{en,ja}.zip
python3 tools/python_docs.py --en "$work/en.zip" --ja "$work/ja.zip" \
  --output "$work/python.jsonl"
```

変換器は ZIP 内のマニュアルを直接読み、本文、タイトル、言語、公開 URL を取り出す。チュートリアル、ライブラリ、言語仕様、FAQ、用語集など[対象パス](../tools/python_docs.py)を限定する。リダイレクト、索引登録を拒否するページ、ナビゲーション、スクリプト、静的素材を除く。日本語の本文には英語が混在する場合がある。版の不一致、チュートリアルの欠落、重複エントリー、不正なパス、サイズ超過を検出すると中止する。出力先には存在しないファイルを指定する。

取り込み用の JSONL には抜粋上限を保存できない。HTML の `robots` または `XYZSearch` 向けメタタグが `nosnippet` や `max-snippet` を指定したページは除く。`data-nosnippet` がある場合はその要素の内側を省く。差分更新の [Python アーカイブ取得器](../tools/python_archives.py) は、HTTP 200 と 304 の各 `X-Robots-Tag` で対象の制限を確認し、制限付きの ZIP の保存と再利用を止める。上の手動取得では応答ヘッダーを別途確認する。

## 2. 元の索引を保持して別の場所で検査する

次の例は `rustxng-index` が PATH にあり、既存の索引が `index-docs` にある場合。更新ジョブの停止を確認する。実運用では索引とともにシードや更新用の補助データも独立して保管する。

`verify` の成功だけで使用中の形式を判断できない。旧 v3 と初期 XYZSearch v4 は現在の RustXNG v4 とトークナイザーが異なるため、`import-jsonl` は登録前に検出して停止する。移行の警告があれば別のディレクトリで再構築するか、[旧索引からの移行](../README.md)を確認してから、作業用コピーに対して `rustxng-index migrate --index "$work/next"` を実行する。旧索引の保存内容によっては、移行後に本文を再収集する必要がある。

```bash
rustxng-index backup "$work/backup" --index index-docs
rustxng-index restore "$work/backup" --index "$work/next"
rustxng-index verify --index "$work/next"
rustxng-index import-jsonl "$work/python.jsonl" --index "$work/next"
rustxng-index compact --index "$work/next"
rustxng-index verify --index "$work/next"
rustxng-index search --index "$work/next" "JSON エンコーダーとデコーダー"
rustxng-index search --index "$work/next" "JSON encoder and decoder"
```

`import-jsonl` の入力は信頼できる UTF-8 ファイルに限る。各行は `url`、`title`、`body`、`lang` の4つの文字列を持つ JSON オブジェクト。1行2 MiB、10万行、各 URL は入力時8,192バイト、正規化後の URL は合計32 MiB まで。認証情報を含む URL、localhost、非公開 IP リテラルを拒否する。DNS 解決やコンテンツの取得は行わないため、ホスト名の実際の接続先までは確認しない。

正規化後の URL が入力内で重複すると処理を中止する。全行の検査後に一度だけコミットする。既存の同じ URL は更新され、入力にないページは残る。差し替えたページは以前の再取得用バリデーターを使わない。次回の配布版で消えた URL の削除や埋め込みベクトルの再生成は別途行う。

## 3. 日英それぞれの順位を比較する

検査用のサーバーで `[search].local_index_path` に新しい索引を指定して起動する。検索専用トークンを `XYZ_MCP_TOKEN` にプロセス限定で渡す。

```bash
python3 tools/evaluate_search.py --candidate http://127.0.0.1:18082
python3 tools/evaluate_search.py --candidate http://127.0.0.1:18082 --suite python
python3 tools/evaluate_search.py --candidate http://127.0.0.1:18082 --suite mixed
```

すべて `mode=local` で実行する。上の2組は各言語20問ずつで、言語と国を指定する。既存の比較問題と、日英それぞれの Python マニュアルの個別ページを探す問題を分けて集計する。`success` は応答成功数、`hits_at_5` は期待 URL が上位5件に入った数。`ranks` の0は圏外を示す。外部検索に切り替わった場合は測定を中止する。

`--suite mixed` は `json` や `asyncio` など10個のモジュール名を1回ずつ、言語と国を省いて検索する。同じ応答の上位10件に日英の個別マニュアルが両方ある場合に `hits_at_10` に加算する。`ja_ranks` と `en_ranks` は各版の順位。`ranks` は両方を読むために必要な件数で、片方でも圏外なら0。設問は[評価ツールの MIXED_MODULES](../tools/evaluate_search.py)の順に並ぶ。

エラーなしに測定できた場合、候補単体のコマンドは正答数が少なくても正常に終了する。更新前の出力を保存し、言語ごとの正答数と両版が同時に見つかる件数を比較する。[Azure での実測結果](azure-bilingual-results.md)も参照。

切り替え時は新しい索引を永続領域に配置して設定を更新し、サーバーを再起動する。復旧時は以前のパスに戻し、再起動して同じ3組を測り直す。既存のジョブ領域や認証設定には手を加えない。

## 公開前の合否判定

初回だけ、検査専用サーバーで稼働世代の基準を作る。認証は上記と同じ。以後は直前に公開した正常世代の結果を指定する。次の例は各サーバーが同じ設定で別々の索引を開いている場合に使う。

```bash
set -euo pipefail
python3 tools/quality_gate.py --candidate http://127.0.0.1:18082 --bootstrap > current.json
python3 tools/quality_gate.py --candidate http://127.0.0.1:18083 --previous current.json > candidate.json
```

90問を自前検索で実行する。既存と Python を合算した上位5件の正答数が各言語38/40以上で、直前の正常版を下回らず、Python 個別40問がすべて1位、混在10問がすべて両版を上位10件に含む場合だけ終了コード0になる。エラー、外部への切り替え、応答不正、判定の欠落、異なる設問や合格数と順位が矛盾する前回レポートも不合格。失敗時は公開せず、前回結果を維持する。

`ranks` は組・言語・1始まりの出題順で引ける。混在10問は各2個の順位を持つため合計100個。圏外は0、判定不能は null。前回から変わった順位を `changes` に残す。接続確立を含む各回の経過時間を測り、判定可能な応答のうち95%が収まる時間を `p95_ms` に出す。

2026年12月21日 UTC に同じ v4 索引1,012件のコピーで[実測](quality-gate-results.json)した。Rust 単体版（ea670ff、release）は全体156.656 ms、p95 3.173 ms。Azure の隔離した Compose 版（b947795、検索コンテナのみ）は263.034 ms、p95 5.348 ms。各環境のループバックから計測し、100個の順位が一致した。日本語版の JSON マニュアルを除いた別コピーでは従来の個別計測は正常終了した。新しい判定は HTTP 200 が90件でも日本語37/40、英語38/40、個別39/40、混在9/10で終了コード1になった。
