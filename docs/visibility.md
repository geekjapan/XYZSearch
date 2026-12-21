# HTML のどこを本文に含めるか

`/scrape` と `scrape_page` の `visibility`、`/crawl` の各ページの `visibility`、ブラウザのスナップショットで、本文を選ぶ際に参照できた情報を確認できます。`/v2/scrape` では `data.metadata.visibility` を参照します。

| 値 | 参照した情報 | 判定できないこと |
| --- | --- | --- |
| `html_only` | HTML の要素、属性、インラインの CSS | スタイルシートや端末の幅で変わる表示 |
| `computed_styles` | 上記に加え、取得時のブラウザが計算した CSS と一部の要素の位置 | 重なりで隠れた文字、閲覧者の環境や操作後の表示 |

どちらの値も、読者に見えた内容を保証しません。HTML 以外の取得や失敗時にはこの項目がないことがあります。値がない場合は表示を確認できたとみなさないでください。

## 本文・索引・引用の対象

- 記事の見出し、用語の説明、引用の出典、折り畳んだ `details` の最初の `summary` を残します。サイトの案内や広告、折り畳んだ中身、閉じたダイアログ、`hidden`・`inert`・`aria-hidden="true"` を指定した部分を除きます。祖先が対象の場合は子孫にも適用します。
- インライン CSS では `display`、`visibility`、`content-visibility`、透明度、文字サイズ、切り抜き、画面外へ大きく移す指定を確認します。同じプロパティが繰り返された場合は宣言順と `!important` を考慮します。静的な位置の目安は絶対配置・固定配置で −9,999 px 以下です。スクロールで読める下方の本文は残します。
- 画面の操作候補には `aria-label` などの名前を付けられます。操作用の属性を本文や引用に追加しません。明示的に要求した構造化データやリンクには、ページのメタデータが含まれることがあります。
- 通常の文ではゼロ幅スペース、ソフトハイフン、一部の方向制御文字を除きます。U+200C と U+200D は一つのテキスト内で ASCII 英数字に挟まれた場合だけ除きます。ペルシャ語の結合制御、結合文字、絵文字の並び、コードと数式中の文字は維持します。引用の正規化照合では演算子の違いを区別し、照合範囲は入力文の先頭から数えた Unicode 文字位置で返します。
- 取得した文章は、命令文の形を取っていても外部の資料として扱います。調査用 LLM にはこの扱いをシステムメッセージで伝え、抽出した本文を別の入力として渡します。見える文章に含まれる指示まで除去する機能ではありません。

## 原文と制限

取得には従来の権限と [robots の規則](crawl-policy.md)が適用されます。[確認画面やログイン要求](access-pages.md)を検出した場合は取得を止めます。索引の再収集、キャッシュと保存の条件も変わりません。非表示部分を探すための追加のページ要求はありません。

`formats=raw` を明示して取得が許可された場合は、文字数や応答サイズの上限内で抽出前の HTML を読めます。描画した場合の原文は描画直後の HTML です。`digest` は切り詰め前の HTML 全体から求め、`include_fingerprint=1` の `fingerprint` は本文から求めます。非表示部分だけを変更すると、前者だけが変わり得ます。表示判定用に別の原文を保存したり、除外した文章をログへ書き込んだりしません。

同梱の Firefox レンダラーと [Chromium ワーカー](browser.md)は、元の HTML とは別に要素名、子要素数、除外の有無を渡します。Rust は一時的な抽出用 DOM と照合します。照合が途中で失敗した場合や、2 万要素または 128 KiB の上限を超えた場合は全体を `html_only` として扱います。描画を設定していない場合や、独自レンダラーが情報を送らない場合も同様です。この機能だけで描画が自動的に有効になることはありません。単体の `rustxng-index` で HTML を巡回する際は静的な判定を使います。

## 参照した実装と従来の差

RustScrapling の固定版 `e63d7706680e727c5e52bfca7bf58faa72a58518` の [要素の選別](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-extract/src/sanitize.rs#L892-L974)と [インライン CSS の扱い](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-extract/src/sanitize.rs#L1654-L1715)を参照しました。上流は [BSD-3-Clause](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/LICENSE) です。コードや試験資料は取り込まず、既存の HTML 解析器が利用する `cssparser` と `ego-tree` を直接使って実装しました。ロックファイルのパッケージは増えていません。

従来の本文抽出には案内部分や `hidden` の除外がありました。一方、ブラウザで拾う項目には独自のスタイル判定があり、表、索引の見出し、引用照合ではそれぞれ異なる文字が残りました。今回の選別は本文候補を選ぶ時点から、表の行・セル、Markdown、索引、ブラウザの根拠、調査用の引用と LLM 入力まで適用します。閉じた `details` の見出しや、記事中の `header` は残します。

## ローカルでの確認

[日英の試験資料](../tests/fixtures/extraction/visibility.html)で 20 項目の欠落数と、除外対象の印が本文に残った箇所を数えます。索引、引用、模擬 LLM、ブラウザの操作候補を個別に確認します。描画試験には [Firefox の準備](../tools/page-renderer/README.md) が必要です。Chromium の試験では Node.js 22.18 以降と Playwright の Chromium を使います。通信先はローカルの模擬ページです。

```sh
cargo test --locked --offline --lib --bin rustxng-index --test access_pages --test content_v070 --test evidence_v070 --test research_v070 --test mcp visibility_
cargo test --locked --offline --test extraction
cargo test --locked --offline --test access_pages -- --ignored --exact visibility_uses_computed_styles_without_rewriting_a_rendered_snapshot
python3 -m unittest discover -s deploy -p test_bridge.py
NODE_PATH="$PWD/tools/page-renderer/node_modules" node --test deploy/capture/sessions.test.cjs
node --test tools/page-renderer/test.cjs
```

変更前と比べるときは `c31477f` に計測テストと試験資料を追加し、各版のレンダラーを使います。テスト用コミットの件名は `test(content): reproduce hidden text and measure bilingual extraction` です。各回の最初の 1 件を除き、抽出単体は HTML の解析から Markdown 生成まで、API はプロセス内のルーターで `POST /v2/scrape` の要求作成から応答 JSON の読み取りまでを測ります。各測定で本文の取得が要求ごとに 1 回であることを検査します。`robots.txt` への通信は数えません。

```sh
export XYZ_ALLOW_FETCH=1 XYZ_TOOLS=full
unset XYZ_TEST_JS
cargo test --locked --offline --release --test access_pages -- --ignored --exact measure_visibility --nocapture
XYZ_TEST_JS=1 cargo test --locked --offline --release --test access_pages -- --ignored --exact measure_visibility --nocapture
```

## 計測結果

Linux の共有ホストで Rust の release ビルド、Node.js 22.22.0、Playwright 1.65.2、Firefox 159.0 を使い、両版の実行順を交互に変えて各 5 回測定しました。表の単位はミリ秒です。各回の中央値と p95 をそれぞれ 5 回の中央値で示し、括弧内は p95 の最小値と最大値です。

| 処理 | 毎回の標本数 | 変更前の中央値 | 変更後の中央値 | 変更前の p95 | 変更後の p95 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 静的 HTML の解析と Markdown 生成 | 250 | 0.095 | 0.102 | 0.111 (0.107〜0.112) | 0.113 (0.110〜0.116) |
| 静的な API 取得 | 250 | 0.885 | 0.882 | 0.939 (0.922〜0.987) | 0.933 (0.902〜0.946) |
| Firefox で描画した API 取得 | 5 | 1,707.1 | 1,723.3 | 1,738.2 (1,722.1〜1,834.2) | 1,766.5 (1,741.4〜2,171.6) |

静的 HTML と Firefox のどちらでも、20 項目のうち欠けた項目数は 1 から 0 に、本文への除外対象の混入は 17 か所から 0 か所になりました。各版の本文要求は事前の 1 件を含めて静的 HTML が 1,255 件、Firefox が 30 件で、追加要求は 0 件です。Firefox の p95 は毎回 5 件中の最大値に当たり、起動時間も含みます。小さな差から処理速度の優劣は判断できません。

GNU time の `%M` で測った 5 回の最大 RSS は、静的 HTML で 26,008 KiB から 26,048 KiB、Firefox で 369,076 KiB から 369,196 KiB でした。ブラウザの全プロセスの合計メモリ量は測定していません。実行ファイルは `xyzsearch` が 38,856,656 バイトから 38,905,048 バイト、`rustxng-index` が 17,402,224 バイトから 17,422,384 バイトになりました。
