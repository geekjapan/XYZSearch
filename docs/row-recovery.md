# 行内で値を再検出する条件と検証結果

[使い方と保存範囲](extraction.md#recover-fields-after-markup-changes)

2026年12月21日、既存のローカル抽出ワーカーと、比較専用の Rust プログラムに同じ12件の合成 HTML を入力しました。再検出ありのワーカーは、値が残る4種類の変更で正しい価格を返し、判断できない7種類をすべて保留しました。実サイトでの成功率は未測定です。

## 参照した実装と採否

RustScrapling の固定コミット [e63d770](https://github.com/iiinno/RustScrapling/tree/e63d7706680e727c5e52bfca7bf58faa72a58518) を使いました。[ワークスペース](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/Cargo.toml) の版は 0.3.0、ライセンスは [BSD-3-Clause](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/LICENSE) です。

- [generate.rs](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-select/src/generate.rs#L46-L90) の階層と同種の兄弟内位置を使う考え方を参照しました。ワーカーは行の位置と行を起点にしたフィールドの位置を CSS と XPath で生成します。ページ上の ID や生の属性値は式に含めません。
- [dict.rs](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-adaptive/src/dict.rs) と [scoring.rs](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-adaptive/src/scoring.rs#L1823-L1992) の候補採用・保留を比較しました。ワーカーは保存特徴をタグ、親、隣接要素、クラス、役割、子タグ、商品の識別子の各ハッシュと値の種別に限定しています。原文と入力値は保存しません。
- サービスには既存の lxml DOM を使う独立実装を採用しました。上流のコード・データは取り込んでいません。[比較用プログラム](../tools/row-recovery/upstream.rs) だけが上流の公開 API を呼びます。既定の Cargo 依存と抽出ワーカーの requirements は変更していません。

### 誤採用を抑える条件

指定式が1件に一致しても、保存時と現在で明示された役割が異なる場合は値を null にし、理由に `role_mismatch` を返します。価格欄が送料に変わる例では、別の価格候補を自動採用しません。片方の役割が省略されている場合は既存の商品と型の検査を続けます。対象の行が1件もないときだけ、保存済みの行タグと公開商品 ID の両方に一致する一意な行を探します。ID がない場合は行の復元を保留します。同じ行に複数の商品が含まれる場合、異なる ID を持つ入れ子の範囲を除外します。

フィールドの式が0件のときだけ、現在の行で同じタグと商品 ID を持つ候補を探します。役割は `itemprop`、`data-field`、`data-role` の順で選びます。保存した役割があればその一致を、なければ空でないクラスの一致を要求します。識別に使える特徴がない行や、新しく追加された未登録の商品には推定値を入れません。

候補の順位は、役割の一致に7点、クラスに5点、親・直前・直後の各タグに2点ずつ、子タグの並びに1点を加えて決めます。同点と上位2件の差が2点以内の場合は保留します。値の種別やフィールドの Schema が合わない場合も理由と null を返します。役割や識別子が誤った要素に再利用された場合まで区別できる保証はありません。

### 応答量と保管期限

属性、選択式の生成、再検出を有効にした場合にも、各フィールドを読み取りながらバイト数を確認します。行ごとに構造と選択式を含む JSON の合計を検査し、120,000 バイトを超える応答は HTTP 413 で打ち切ります。

保存期限は既定1日、最長30日です。期限を過ぎたルールは読み取り時点で無効です。同じ版の再保存で期限を延長しません。HTTP と stdio の各サーバーは、書き込みが有効な場合や保管先がある場合に、起動時と以後60秒ごとに期限を確認します。削除前にはロック下で現在の版の期限を再確認します。

## 結果

比較では元の1件、クラス変更、階層移動、類似商品追加、行のクラス変更を伴う移動の4件、フィールド消滅、行消滅、別商品の入れ子、価格と別の役割への変更、同点、僅差、型不一致の7件を用いました。保留の分母は元の1件も含む12件です。再検出率の分母は値が残る変更4件です。

| 処理 | 再検出 | 保留 | 誤採用 | p95 中央値と範囲（µs） | CPU p95 中央値（µs） |
| --- | ---: | ---: | ---: | ---: | ---: |
| 変更前 d25c6d1 | 0/4 | 10/12 | 1 | 454.8（425.7–533.9） | 437.9 |
| 通常の抽出 | 0/4 | 11/12 | 0 | 465.6（435.0–498.4） | 446.7 |
| 再検出あり | 4/4 | 7/12 | 0 | 255.0（251.5–309.8） | 254.0 |
| 上流の比較用プログラム | 2/4 | 5/12 | 4 | 69.2（39.3–133.4） | 未計測 |

変更前は入れ子の商品価格を誤採用しました。上流の比較では行消滅、入れ子、役割の変更、型不一致の各1件を誤採用しました。比較用プログラムは行、フィールドの順で CSS に一致する単一要素を選び、0件なら `relocate_with_report` の引数に 40、3、0.5 を用い、返された候補が1件の場合だけ採用しました。全処理で Schema は `{}`、期待値は固定です。この結果は指定した呼出し方と標本に限ります。

- Linux x86_64、Python 3.12.3、Cargo 1.95.0。5回の独立した実行で、各例を1回準備実行してから各200回、処理ごとに計2,400回の p95 を求めました。上表はその5回の中央値と範囲です。各回の HTML 解析と値の選択を測り、通信、ファイル保存、事前の特徴作成、プロセス起動は含めません。
- 通常の抽出には Crawl4AI での行断片の処理を含みます。再検出では lxml の行を直接調べます。Rust の比較は JSON Schema の検査やワーカーの通信処理を含みません。これらの時間からサービス全体の速度差は推定できません。
- 1件ごとに50回測定した別実行で、最大 RSS は変更前114,756 KiB、通常115,448 KiB、再検出115,260 KiB、Rust の比較用プロセス3,908 KiB でした。起動から Python のワーカー import 完了までを含む終了時間は5回の中央値で変更前844 ms、変更後885 ms、Rust の比較は元の特徴作成までで1.4 ms でした。Python 側は既存の抽出依存全体をロードします。
- `cargo tree -e normal,build` で自身を除いた名前と版の組は既定の Rust ビルド319組、単独の比較用プログラム105組です。比較側には既定にない18種類のパッケージ名が含まれます。例として [DOM](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-dom/Cargo.toml) の libxml、[adaptive](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-adaptive/Cargo.toml) の rusqlite があります。比較のビルドには libxml2 と ICU の開発ヘッダー、libclang を使いました。シンボル除去後の比較用実行ファイルは1,892,232バイトです。ワーカーの Python 本体3ファイルは合計17,058バイト、従来は4,540バイトでした。コンテナ全体のサイズは未計測です。

## 再現する

[抽出ワーカーの環境](extraction.md#reproduce-the-worker-http-tests-on-linux) で、リポジトリ直下から実行します。通常の比較は合成データだけを使い、外部には送信しません。

```sh
python -m unittest discover -s deploy/extractor -v
python tools/row-recovery/compare.py --samples 200
cargo test --locked --lib mcp::extraction
```

ワーカーを別端末で `python deploy/extractor/worker.py` として起動した場合は、同じループバック上で次の結合試験を実行できます。

```sh
cargo test --locked --test row_rules -- --ignored --nocapture
```

実ワーカーと認証付き REST から共通 MCP ルーターを通して、従来の XPath、CSS の生成と再検出、転送後の出典、権限制御、別所有者・別オリジン・別版への混入防止、HTTP と HTML の noindex、期限切れ、取得元の停止後の削除を確認しました。転送元1回と最終ページ1回を確認し、特徴の作成による再取得、権限のない保存時の送信、別所有者への混入はいずれも0件でした。Compose 環境では未実施です。

### 上流との比較も行う場合

固定 SHA の公開ソースを別ディレクトリに用意し、`UPSTREAM` にその絶対パスを設定します。比較用の Cargo パッケージだけを一時ディレクトリに作成します。依存の取得にはネットワークが必要な場合があります。

```sh
probe=$(mktemp -d)
cargo init --quiet --vcs none --edition 2021 --bin --name compare-rows "$probe"
cp tools/row-recovery/upstream.rs "$probe/src/main.rs"
for package in rustscrapling-dom rustscrapling-select rustscrapling-adaptive
do
  printf '%s = { path = "%s/crates/%s" }\n' "$package" "$UPSTREAM" "$package" >> "$probe/Cargo.toml"
done
printf 'serde_json = "1"\n' >> "$probe/Cargo.toml"
CARGO_TARGET_DIR="$probe/target" CARGO_PROFILE_RELEASE_OPT_LEVEL=2 CARGO_PROFILE_RELEASE_STRIP=symbols \
  cargo build --manifest-path "$probe/Cargo.toml" --release
git show d25c6d1:deploy/extractor/worker.py > "$probe/legacy.py"
python tools/row-recovery/compare.py --samples 200 \
  --upstream "$probe/target/release/compare-rows" --baseline "$probe/legacy.py"
```
