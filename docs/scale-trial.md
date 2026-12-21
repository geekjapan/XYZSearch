# 公開資料を3万、5万、10万件に増やす試験

単一サーバーの検索品質、同時巡回時の応答時間、更新と復旧を測る。[測定結果](scale-results.md) には、途中で棄却した候補と資料の準備中に起きた問題も記録する。

## 準備

- Linux x86_64、Python 3.11 以降、Rust、Compose を使う。試験専用のユーザーとディレクトリを用意する。現用の保存先、設定、認証情報は使わない。過去の世代は参照専用にし、試験結果の保存先は毎回新しく用意する。
- 試験機の外向き通信は遮断し、ループバックを有効にする。入力の準備と、確認済みの成果物を別の試験機へ送る作業は分ける。Compose 版は `network_mode: none` で既存のローカルイメージを使う。
- 必要な依存関係を用意してからプロジェクトのルートで実行する。`work` は試験専用の空ディレクトリの絶対パス、`bin` は `xyzsearch`、`rustxng-index`、`revisit` があるディレクトリの絶対パスとする。両版には同一の実行ファイルを使う。イメージ内の libc と互換性がある環境でビルドする。

```bash
set -euo pipefail
umask 077
work=$(mktemp -d)
cargo build --locked --offline --release --bin xyzsearch --bin rustxng-index --example revisit
bin=$(realpath "${CARGO_TARGET_DIR:-target}/release")
install -m755 "$bin/examples/revisit" "$bin/revisit"
python3 -m unittest discover -s tools -p 'test_scale*.py'
cargo test --offline --locked --example revisit
```

掲載した順位を再現する場合は、3万件は `7fc0f8a`、5万件は `37ae6e6`、10万件は `dea0120` で実行ファイル3点をそれぞれビルドし、段階ごとに `bin` を切り替える。実行ファイルのビルドには別々の作業ディレクトリを使う。試験プログラム、Compose の設定、設問はすべての段階で `dea0120` のものを使う。全段階を現行版で再測定する場合も、直前の合格世代と比較する。

## 前の世代と出典をそろえる

最初は [Rust と MDN](manuals.md) などを登録した [評価用 v4](evaluation.md) の検証済みコピーを `base` とする。`index/`、`rustxng-index inventory` の出力 `inventory.json`、`quality_gate.py` の `gate90.json` と `eval_extended.py --split all --repeat 2` の `extended618.json` が必要になる。1万件以上、3万件未満から始められる。前世代が変われば内容ハッシュ、評価、入力の照合をやり直す。

`prior` は前世代の対象資料に出典を付けたディレクトリ。`pages.jsonl`、同じ順の `manifest.jsonl`、`report.json`、必要な権利表示を置く。今回の19,324件から再現する場合、`saved` に次の保存物を置き、[既存資料の変換器](../tools/scale_baseline.py) を使う。

| 場所 | 必要なもの |
| --- | --- |
| `official/` | [固定した版](manual-results.json) と照合した `manual_archives.py` のページ・出典・権利表示・レポート |
| `archives/en.zip`、`archives/ja.zip` | 同じ版の [Python 公式 HTML アーカイブ](python-docs.md) |
| `retained.jsonl` | 前世代のうち Rust・MDN と Python 以外の4件の `url`、`title`、`lang`、`body` |
| `demo/` | 情報検索を扱う Wikipedia 日英版の保存済み HTML と `manifest.json`。`inputs` の各要素に `url`、数値名の `file`（例 `1.html`）と `sha256` を入れる。版 ID と権利表示を照合する |

```bash
prior="$work/prior"
python3 tools/scale_baseline.py "$saved" "$prior"
```

引用文・書籍の練習用2件は開発資料の件数に入れない。他の旧資料は残す。出典には URL、版、言語、権利者、ライセンスとリンク、加工内容、本文ハッシュを残す。対象資料と権利表示は公開リポジトリに複製しない。原典、採用した版、改変箇所、権利表示を確認できる状態で扱う。

## 候補を選ぶ

[開発資料の基本組と追加組](developer-archives.md)、[OS と Kubernetes](system-archives.md)、[PHP](php-archives.md)、[.NET](dotnet-archives.md)、[Boost](boost-archives.md)、[Rust クレート](rustdoc-archives.md) の手順で確認した入力を使う。許可、ライセンス、収録範囲、改変条件が不明なものは保留する。取得前に配布元と転送先ごとに robots と取得間隔を確認する。判定には [共通の実装](../tools/archive_policy.py) を使う。自動転送や制限を回避する取得は使わない。

以下では各変換結果を `inputs` 以下に置く。`report.json` は生成時に信頼できる場所に保管する。変換後に原本のハッシュが一致したことや URL の使用許可を、受け取ったディレクトリだけからは保証できない。

```bash
select_materials() {
  local count=$1 inventory=$2 previous=$3 output=$4
  shift 4
  local name args=()
  for name in "$@"
  do
    args+=(--approved "$inputs/$name")
  done
  python3 tools/scale_corpus.py --inventory "$inventory" --prior "$previous" \
    "${args[@]}" --target "$count" --out "$output"
}
select_materials 30000 "$base/inventory.json" "$prior" "$work/s30" developer
```

入力の順、許可済みの資料、前世代の内容を固定する。公開 URL と NFKC・大文字小文字・空白の違いを正規化した本文で重複を除き、残りから URL の SHA-256 昇順で不足数を選ぶ。設問と正解ラベルは抽出に使わない。別言語の翻訳は区別する。入力不足や、本文と出典の不一致があれば候補を出力しない。採用数と `report_sha256` を控える。

## 同じ候補を Rust と Compose で試す

ここでは `s30_hash` を生成時に控えた値とする。受信側で検査対象から算出した値をそのまま期待値にすると転送中の差し替えを検出できない。`XYZ_IMAGE` は Python 3.11 以降を含むローカルの実行用イメージを指定する。CPU の競合を避けるため、同じホスト上の2試験は順番に実行する。

```bash
measure_release() {
  local stage=$1 selected=$2 expected=$3 rust_previous=$4 compose_previous=$5
  local rust="$work/rust-$stage" compose="$work/compose-$stage"
  mkdir -m700 "$rust" "$compose"
  env -i PATH="$PATH" HOME="$rust" PYTHONDONTWRITEBYTECODE=1 \
    python3 tools/scale_trial.py --binary "$bin/xyzsearch" --work "$rust/measure" \
    --report-sha256 "$expected" trial --previous "$rust_previous" \
    --selection "$selected" --revisit "$bin/revisit" > "$rust/report.json"
  XYZ_UID=$(id -u) XYZ_GID=$(id -g) XYZ_IMAGE="$XYZ_IMAGE" XYZ_BIN_DIR="$bin" \
    XYZ_CODE="$PWD" XYZ_PREVIOUS="$compose_previous" XYZ_SELECTION="$selected" \
    XYZ_REPORT_SHA256="$expected" XYZ_OUTPUT="$compose" \
    docker compose -f deploy/trial/scale.yaml run --rm -T --pull never --no-deps trial \
    > "$compose/report.json"
  cmp "$rust/measure/candidate/inventory.json" "$compose/measure/candidate/inventory.json"
}
measure_release 30 "$work/s30" "$s30_hash" "$base" "$base"
```

[試験プログラム](../tools/scale_trial.py) が実行する順序は次のとおり。

1. 前世代を試験領域に複製し、公開中の世代を確認する。入力の URL、言語、タイトル・本文の指紋、帰属情報、ファイルのハッシュを前世代と照合する。
2. 検索を継続しながら [オフライン更新](index-update.md) を実行し、更新前後で旧世代の順位を再確認する。候補に対してローカル限定で固定90問と [拡張618問](evaluation.md) を実行する。618問は2回の全順位が一致し、前の合格世代と比べて日英・混在の各6指標が低下しないことを確認する。設問の変更や不合格の除外は行わない。
3. [試験領域内の有効世代](index-release.md) を切り替えて順位を照合する。固定90問を3周し、同時数1と5で HTTP 応答時間を測る。10万件の同時数1は丸める前の p95 が20 ms以下であること。p95 は昇順の `ceil(0.95 × 件数)` 番目。
4. [ループバックでの日英再巡回](revisit.md) と並行して同じ問題を解く。最初の90問を終えてから最後の90問を始めるまでに18ページの処理が2組以上終わるよう、必要なら間に90問単位で追加する。追加分も応答時間に含める。`completed_pages` はその間に完了したページ数。`overlap_lower_bound` は開始済みの可能性がある先頭1組を引いた下限で、個々の HTTP 要求と重なった件数は表さない。
5. 旧世代へ切り戻し、再度新世代に進み、プロセスを再起動する。各回の順位を照合し、[予備系](standby.md) の同期と起動も試す。すべてに成功した場合だけ `pending/` に検査記録 `completed.json` を加え、`candidate/` に改名する。
6. 2つの `measure/result.json` の `snapshot`、`report_sha256`、`gate90.ranks`、`extended` と、`candidate/extended618.json` の `rows` を照合する。世代 ID は作成時刻などで異なり得る。各版の前世代の証跡を対応する版で保持する。

入力の不整合、順位の低下、更新中の障害、外部転送、同期失敗などがあれば中断し、その試験出力を次の世代に使わない。有効化後の計測が失敗しても `finally` で旧世代への切り戻しを試みる。中断・再起動の障害などで完了を確認できなければ試験領域を隔離し、前の合格世代と新規の作業先から再実行する。試験は稼働中のサービスに接続しない。

## 別ホストへの同期

試験を終えた Rust 版の `measure/bundle` と `measure/credits` を権限のある試験機へ同じ親ディレクトリに置く。`settings.toml` や平文トークンは転送しない。`active` と `export.grants_sha256` は送信元の `result.json` から別経路で照合する。受信側では試験用の閲覧権限を発行する。同期と起動の時間にはホスト間のファイル転送を含めない。

```bash
python3 tools/scale_trial.py --binary "$bin/xyzsearch" --work "$peer_work" \
  --report-sha256 "$s30_hash" standby --bundle "$received/bundle" \
  --expect "$grants_sha256" --generation "$active" > "$peer_report"
```

予備系が報告する世代と送信元が一致し、`measured` が90であることを確認する。同期後の全件指紋と資料の出典も照合される。読み取り用の秘密値が作業領域にあるので、結果を共有するときは件数、処理時間、ハッシュなどの検証用集計に限る。

## 次の規模へ進む

3万件が両版と別ホストの同期で合格したら5万件へ進む。試験に使うハッシュは候補の作成ごとに控える。

```bash
s30_rust="$work/rust-30/measure/candidate"
s30_compose="$work/compose-30/measure/candidate"
select_materials 50000 "$s30_rust/inventory.json" "$work/s30" "$work/s50" \
  developer developer-extra system
measure_release 50 "$work/s50" "$s50_hash" "$s30_rust" "$s30_compose"
```

5万件でも同様に別ホストへの同期を確認したら、次の候補を作る。

```bash
s50_rust="$work/rust-50/measure/candidate"
s50_compose="$work/compose-50/measure/candidate"
select_materials 100000 "$s50_rust/inventory.json" "$work/s50" "$work/s100" \
  developer developer-extra system php dotnet boost rustdoc
measure_release 100 "$work/s100" "$s100_hash" "$s50_rust" "$s50_compose"
```

10万件でも別ホストで確認する。続いて、同じ内容の停止済み複製を `mode=local` 専用のサービスで起動し、[追加の24サイトを対象にした60問](../tools/eval/scale.jsonl) を実行する。`XYZ_MCP_TOKEN` には試験用の検索専用権限を用いる。これらの設問は順位調整や既存618問の集計に混ぜない。

```bash
python3 tools/eval_extended.py --candidate "$local_origin" \
  --inventory "$work/rust-100/measure/candidate/inventory.json" \
  --pages "$work/s100/pages.jsonl" --questions tools/eval/scale.jsonl \
  --split holdout --repeat 2 > "$work/coverage.json"
```

## 合成データと実資料を区別する

合成データは `cargo test --locked --offline --release --test integration local_search_100k -- --ignored --nocapture` で実行する。毎回新しい10万件を用意し、同時数ごとに100個の異なる検索語で先頭の資料、トピック、ホスト、自前限定モード、外部転送なしを確認する。プロセス内での測定なので、HTTP を含む実資料の所要時間とは区別する。
