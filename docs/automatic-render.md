# 取得した本文とブラウザの使い分け

`XYZ_RENDER=auto` では、取得した文書から本文を選べるときはブラウザを起動しません。本文の選択は、公開 URL、権限、robots.txt、転送先、HTTP 応答、確認画面の検査を通った後に行います。認証や追加確認が必要な応答を別の資料で補いません。描画後にもアクセス制限を確認します。

## 本文の出所を確認する

`/scrape`、`/crawl` の各ページ、`/research` の各資料と、対応する MCP ツールで `body_source` を確認できます。`read_page` と `resolve_source` も同じ名前を使います。`/v2/scrape` は `data.metadata.bodySource` に記録します。検索結果の抜粋や未対応の形式では省略します。

| 値 | 選んだ本文 |
| --- | --- |
| `markdown` | 受信した Markdown |
| `html` | 受信した HTML の表示本文 |
| `json_ld` | 同じページの公開記事の `articleBody` |
| `next_js`、`nuxt`、`svelte_kit` | 同じページの公開記事の `body` |
| `browser` | 描画済みの文書の表示本文 |

`source_url` は取得先、`source_kind` は文書の形式です。例えば HTML 中の公開記事を採用した場合、`source_kind` は `page`、`body_source` は `json_ld` になります。選んだ本文をチャンク、本文の指紋、調査の引用に使います。リンク、ページのメタデータ、表、取得先の URL は元の文書を参照します。

`digest` は従来どおり、受け取った文書または描画済みスナップショットのハッシュです。`raw` と `rawHtml` には選択前の文書が返ります。スクリプトや非表示の値も含むため、本文だけが必要な場合は指定を外してください。[表示判定の限界](visibility.md)も確認してください。

## 選択の順序

1. 受信した Content-Type を確認します。`text/markdown`、`text/x-markdown`、または `text/plain` でファイル名が `.md`・`.mdx` か先頭付近に Markdown の見出しがある文書を読みます。空の文書や `<` で始まる文書は対象外です。コードフェンスの外にスクリプトや属性付きの HTML が混在する場合は、表示対象の HTML として読みます。この場合は Markdown の記法が変わることがあります。`<link rel="alternate">` の URL を自動で取得しません。利用者が代替資料を指定した場合は `resolve_source` がその URL を個別に検査します。
2. HTML にスクリプトがなければそのまま使います。スクリプトがある場合は [表示対象](visibility.md)に絞った主な領域で、下表の上から順に最初に該当した種類の条件を使います。文字数から空白は除きます。
3. HTML だけでは不足する場合に、JSON-LD、次に対応する初期データを読みます。候補同士が矛盾する場合は採用しません。
4. 根拠が不足する場合は、設定済みの描画経路へ進みます。描画の設定がなければ表示対象の HTML だけを使います。ブラウザの操作や撮影、`XYZ_RENDER=always`、指定済みの直接描画パスでは、本文選択による省略を行いません。HEAD だけで直接描画へ進むパスで選択用の GET を追加しません。

| 種類 | HTML だけで読めると判断する条件 |
| --- | --- |
| 商品 | 見出しと、数字を含む価格欄または数字を含む 2 行以上の表 |
| 技術文書 | 見出しと空でないコード例があり、24 文字以上 |
| 掲示板 | 投稿または返信が 2 件以上あり、40 文字以上 |
| コレクション | 記事カードとリンクが各 2 件以上あり、20 文字以上 |
| 一覧 | リスト項目とリンクが各 3 件以上あり、18 文字以上 |
| サービス | セクション、見出し、段落が各 2 件以上あり、50 文字以上 |
| 記事・一般文書 | 見出しと段落があり 64 文字以上、または本文が 200 文字以上 |

この分類は目安です。後から更新される価格や遅延表示の続きが必要な場合は、[直接描画の設定](deploy.md#ブラウザ描画)を使ってください。検査済みの初回文書を渡せる範囲と、通常の再ナビゲーションが必要な場合は[描画先の設定](deploy.md#firecrawl-サーバーを起動せずに描画する)を参照してください。

## 初期データの条件

同じ表示領域にある見出し `h1` と 16 文字以上の段落が、記事名と本文先頭にそれぞれ一致し、記事の `url` が最終 URL と一致することを要求します。本文は空白を除き 64 文字以上、128 KiB 以下で、HTML を含む可能性がある値は対象外です。見出しと抜粋は表示を確認するための手掛かりで、全文の表示を保証しません。

- JSON-LD の `Article`、`TechArticle`、`NewsArticle`、`BlogPosting`、`ScholarlyArticle` は `isAccessibleForFree: true` のときに `headline` と `articleBody` を照合します。
- Next.js の `__NEXT_DATA__` は `props.pageProps.article`、Nuxt の `__NUXT_DATA__` は `data.article`、SvelteKit の `data-sveltekit-fetched` は同じ URL の成功応答中の `body` にある `article` に限定します。`visibility: public` と `status: published` の両方を要求し、`title` と `body` を照合します。Nuxt の参照表は対象の項目だけをたどります。
- 非公開、ログイン要求などの制限は対象の親要素でも確認します。非表示のスクリプト、外部スクリプト、JavaScript 式は初期データとして使いません。任意のスクリプトを評価する処理はありません。
- 本文選択で調べる型付きスクリプトは 32 個まで、JSON は 1 件 256 KiB、合計 512 KiB、深さ 24、合計 8,192 ノードまでです。解析中に経過時間を確認し、50 ms を超えた候補を採用しません。重複したキーも拒否します。明示的なレコード抽出は従来のフィールド数や総量の上限を使い、記事からは書誌情報だけを抽出します。

## 参照した実装

RustScrapling の固定版 `e63d7706680e727c5e52bfca7bf58faa72a58518` の [Markdown 識別](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-fetch/src/content.rs#L675-L780)、[初期データの形式](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-fetch/src/ssr.rs#L16-L103)、[ページの種類](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/crates/rustscrapling-extract/src/page_type.rs#L1-L91)を参照しました。上流のライセンスは [BSD-3-Clause](https://github.com/iiinno/RustScrapling/blob/e63d7706680e727c5e52bfca7bf58faa72a58518/LICENSE) です。既存の取得制御と HTML パーサーを使い、公開性と表示対象を検証できる JSON の経路に絞って独自に実装しました。上流のコード、試験資料、依存クレートは取り込んでいません。

## ローカルで再現する

[日英の 10 種類の応答](../tests/automatic_render.rs)には同じ記事と商品表、ログイン画面を使います。通常の試験はループバックの模擬描画先だけで動きます。実際の Firefox で照合するときは [Node.js と Firefox の準備](../tools/page-renderer/README.md)を済ませ、`XYZ_TEST_JS=1` を付けます。

```sh
cargo test --locked --offline --lib content::selection::
cargo test --locked --offline --test automatic_render --test source_resolution --test research_v070
XYZ_TEST_JS=1 cargo test --locked --offline --release --test automatic_render -- --nocapture
XYZ_TEST_JS=1 cargo test --locked --offline --release --test automatic_render -- --ignored --exact measure_automatic_render --nocapture
NODE_PATH="$PWD/tools/page-renderer/node_modules" node --test deploy/capture/sessions.test.cjs
```

`/scrape` で Markdown、元文書、レコード、チャンクを同時に要求します。各資料を 6 回取得し、初回を除く 5 回についてリクエスト作成から応答 JSON の読み取りまでを測ります。p95 はこの 5 回での最大値です。ブラウザ起動数と文書の GET 数、本文バイト数は初回も含みます。HTTP ヘッダーと robots.txt の通信は含めません。変更前の比較用テストは `test(render): compare automatic page selection on ten loopback responses` のコミットで再現できます。変更前のコードには新しい出所を検査する通常試験は通らないため、比較には `measure_automatic_render` を使います。

試験用の描画先は受信済み文書と同じ固定資料を Firefox にメモリから渡し、呼び出しごとに新しいブラウザを起動します。本番の Compose、既存のブラウザを共有する環境、外部ネットワークでの時間や再取得回数はこの結果から推定できません。初回文書を実際に共有できる条件と手動操作の独立性は Chromium の別試験で確認します。

### 同じ応答での測定結果

Linux x86-64、Rust 1.95.0 の release ビルドと Node.js 22.22.0、Playwright 1.65.2 の Firefox で測定しました。各欄は中央値 / p95 で、単位は ms です。

| 資料 | 変更前 | 変更後 | ブラウザ起動数の変化 |
| --- | ---: | ---: | ---: |
| 静的な記事 | 1,989.7 / 2,066.1 | 0.454 / 0.989 | 6 → 0 |
| Markdown | 0.099 / 0.139 | 0.128 / 0.233 | 0 → 0 |
| Next.js | 2,007.1 / 2,030.0 | 0.297 / 0.314 | 6 → 0 |
| Nuxt | 2,078.8 / 2,180.6 | 0.283 / 0.387 | 6 → 0 |
| SvelteKit | 2,171.2 / 2,213.1 | 0.318 / 0.362 | 6 → 0 |
| JSON-LD | 2,299.9 / 2,418.5 | 0.270 / 0.315 | 6 → 0 |
| 商品表 | 2,251.2 / 2,271.5 | 0.261 / 0.311 | 6 → 0 |
| 描画必須 | 52.042 / 57.181 | 2,219.2 / 2,259.7 | 0 → 6 |
| 壊れた JSON | 2,233.7 / 2,266.5 | 2,246.5 / 2,340.8 | 6 → 6 |
| ログイン要求 | 0.088 / 0.113 | 0.097 / 0.146 | 0 → 0 |

- 全 60 件で、Firefox の起動は 42 回から 12 回に減りました。直接取得の文書 GET は両版とも 60 回、応答本文は合計 25,398 バイトで、重複取得はありませんでした。
- 変更前は Markdown の型パラメーターと、非表示の長文により描画を省いたページの必要段落が欠け、JSON-LD の設定値がレコードに混入しました。変更後はログイン画面を除く 9 種類で必要な項目と商品行を保持し、元文書を除く出力に試験用の非公開値はありませんでした。ログイン画面は両版とも描画せずに拒否しました。描画必須ページでは段落を回収するため、ブラウザ起動分の時間が増えます。
- テスト実行全体は 89.79 秒から 26.78 秒になりました。GNU time で測った最大常駐メモリは 360,840 KiB から 360,884 KiB です。同時実行する全プロセスの合計ではありません。配布用 `xyzsearch` バイナリは 39,268,520 バイトから 39,344,384 バイト、`rustxng-index` は両版とも 17,422,640 バイトでした。
